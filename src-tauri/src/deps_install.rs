//! Unified opt-in dependency install manager.
//!
//! Fresh Code Dweller installs ship **logic only**. Every heavy dependency is
//! installed on demand into `data_root/deps/<component>/` when the user opts in
//! from an Integrations card. Two backends feed this one manager:
//!
//! 1. **Manifest download** (this module) — for artifacts Code Dweller must
//!    self-host because they have no canonical registry: the patched llama.cpp
//!    build. A JSON manifest at a pinned URL lists each file
//!    with its `sha256`; we download, verify, and place (unpacking `tar.bz2`
//!    archives). Mirrors the download/unpack shape of `voice_models.rs`.
//! 2. **Registry install** — for upstream packages (messaging-bridge npm deps,
//!    OmniVoice pip deps) we run the package manager so the *author* gets the
//!    download counts. Those installers live with their feature
//!    (`messaging.rs`, `omnivoice_sidecar.rs`) but write the same on-disk
//!    installed-marker and emit the same progress event, so the UI treats every
//!    dependency uniformly.
//!
//! Progress for both backends streams over `deps-install:progress`.

use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant, SystemTime},
};
use tauri::{AppHandle, Emitter, State};

pub const DEPS_INSTALL_PROGRESS_EVENT: &str = "deps-install:progress";

const DOWNLOAD_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) CodeDweller/0.1 (+deps-install)";

/// The self-hosted, manifest-driven components. Registry-installed dependencies
/// (messaging-bridge, omnivoice) are NOT here — they own their install command —
/// but they share the marker/state/attribution surface below.
/// Browser automation is not a manifest-installed component: `browser_*` drives
/// the in-app browser pane, while `debug_*` attaches to a caller-supplied CDP
/// endpoint. This manifest therefore contains only self-hosted runtime payloads
/// that current production code actually consumes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManifestComponent {
    LlamaRuntime,
}

impl ManifestComponent {
    pub fn id(self) -> &'static str {
        match self {
            Self::LlamaRuntime => "llama-runtime",
        }
    }

    #[cfg(test)]
    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "llama-runtime" => Some(Self::LlamaRuntime),
            _ => None,
        }
    }

    // There used to be a flat `llama/manifest.json` here, kept "as the fallback
    // for an install that cannot resolve a lane at all". It was worse than
    // useless: its `dest` paths were the pre-lane `llama/cuda13/...` layout,
    // while `runtime_binaries_dirs` probes the installed component with the
    // per-lane `llama/<lane>/...` layout. So the fallback downloaded a whole
    // runtime into a directory nothing reads -- the install reported success and
    // the sidecar then fell through to the bundled binaries, which is the exact
    // "appeared to install and then never ran" failure sidecar.rs documents
    // having already fixed once.
    //
    // A fallback that cannot work is not a safety net, it is a silent failure
    // with a progress bar. Failing the lookup is the honest outcome, and it is
    // what the same file already concluded about the `CARGO_MANIFEST_DIR`
    // fallback it deleted for the same reason.

    /// Per-lane manifest URL. Each backend is packaged and published separately
    /// so a user downloads only the runtime their hardware resolves to -- the
    /// ROCm artifact alone is ~919 MB, so a combined bundle would be indefensible.
    ///
    /// Installation uses the hardware-preferred lane, unlike launch resolution:
    /// probing only currently installed binaries would otherwise choose CPU on
    /// a first-time CUDA machine before CUDA has been downloaded.
    fn manifest_url_for_lane(self, lane: &str) -> String {
        match self {
            Self::LlamaRuntime => {
                format!("https://dl.agenticcaveman.com/llama/{lane}/manifest.json")
            }
        }
    }
}

pub const MESSAGING_BRIDGE_ID: &str = "messaging-bridge";

/// Every dependency exposed through the managed lifecycle must be registered
/// here before its generic commands can install or remove it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagedDependency {
    LlamaRuntime,
    MessagingBridge,
    Parakeet,
    Kokoro,
    OmniVoice,
    LspRust,
    LspPython,
    LspTypeScript,
    LspGo,
}

impl ManagedDependency {
    pub const ALL: &'static [Self] = &[
        Self::LlamaRuntime, Self::MessagingBridge, Self::Parakeet, Self::Kokoro,
        Self::OmniVoice, Self::LspRust, Self::LspPython, Self::LspTypeScript,
        Self::LspGo,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::LlamaRuntime => "llama-runtime",
            Self::MessagingBridge => MESSAGING_BRIDGE_ID,
            Self::Parakeet => "parakeet",
            Self::Kokoro => "kokoro",
            Self::OmniVoice => "omnivoice",
            Self::LspRust => "lsp-rust",
            Self::LspPython => "lsp-python",
            Self::LspTypeScript => "lsp-typescript",
            Self::LspGo => "lsp-go",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|component| component.id() == id)
    }

    pub(crate) fn is_voice(self) -> bool {
        matches!(self, Self::Parakeet | Self::Kokoro | Self::OmniVoice)
    }

    fn lsp_language(self) -> Option<flint_symbols::LanguageKey> {
        use flint_symbols::LanguageKey;
        match self {
            Self::LspRust => Some(LanguageKey::Rust),
            Self::LspPython => Some(LanguageKey::Python),
            Self::LspTypeScript => Some(LanguageKey::TypeScript),
            Self::LspGo => Some(LanguageKey::Go),
            _ => None,
        }
    }

    /// Lifecycle capabilities are declared with the component, not guessed by
    /// each Integrations card. Reviewed LSP installs use their plan token;
    /// voice removal is not exposed until its shared runtime has safe cleanup.
    fn install_mode(self) -> &'static str {
        if self.lsp_language().is_some() { "reviewed" } else { "direct" }
    }

    fn removable(self) -> bool {
        matches!(self, Self::LlamaRuntime | Self::MessagingBridge)
    }
}

// ---------------------------------------------------------------------------
// On-disk layout + installed marker (shared by all backends)
// ---------------------------------------------------------------------------

const MARKER_NAME: &str = ".dep-installed.json";

pub fn deps_root(paths: &CodeDwellerPaths) -> PathBuf {
    paths.data_root.join("deps")
}

/// `data_root/deps/<component-id>/`. Used by manifest components *and* by the
/// registry installers (e.g. the bridge npm install target).
pub fn component_dir(paths: &CodeDwellerPaths, id: &str) -> PathBuf {
    deps_root(paths).join(id)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct InstalledMarker {
    version: String,
    /// Source release of the installed artifact, independently of its content
    /// identity. Old markers omit this, so existing installs remain compatible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    upstream_tag: Option<String>,
    #[serde(default)]
    installed_at: String,
    /// sha256 of the component's identity file, recorded at install.
    ///
    /// `version` comes from the remote manifest, so it only describes what the
    /// installer put there. Files replaced by hand afterwards leave it saying
    /// something that is no longer true — two data roots ran a month apart while
    /// both markers still read `b9660-patched-1`, and nothing on disk said so.
    /// This is the fact that cannot drift silently.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    identity_sha256: Option<String>,
    /// Which identity algorithm produced `identity_sha256`.
    ///
    /// `impl-anchor-v1` hashed a single file (`llama-server-impl.dll`) and was
    /// blind to everything else in the runtime -- a different `ggml-cuda.dll`
    /// could be swapped in and the runtime still reported itself unchanged.
    /// `artifact-v2` hashes every file in the component. Markers written by the
    /// old scheme are treated as *legacy*, not as tampered: an algorithm change
    /// must not tell users their install was modified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    identity_scheme: Option<String>,
    /// Runtime lane this component was installed for (llama-runtime only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lane: Option<String>,
}

const IDENTITY_SCHEME_V2: &str = "artifact-v2";
const IDENTITY_SCHEME_V1: &str = "impl-anchor-v1";

#[derive(Debug)]
enum MarkerRead {
    Missing,
    Legacy(InstalledMarker),
    Current(InstalledMarker),
    Corrupt(String),
}

fn marker_path(paths: &CodeDwellerPaths, id: &str) -> PathBuf {
    component_dir(paths, id).join(MARKER_NAME)
}

/// Write the installed marker. Registry installers (bridge/omnivoice) call this
/// so their components report state through the same `dependency_state` command.
/// `lane` is the lane this install resolved to, or None for components that
/// have no lanes.
///
/// It used to be filled in as `installed_lane(paths, id)` -- read from the very
/// marker this call is about to overwrite. On a first install there is no marker
/// to read, so it wrote None, and every later install read that None straight
/// back. The field could never hold anything else, which is why nothing ever
/// noticed it was empty. The caller knows the lane; it has to pass it.
pub fn write_installed_marker(
    paths: &CodeDwellerPaths,
    id: &str,
    version: &str,
    lane: Option<&str>,
) -> CommandResult<()> {
    write_installed_marker_with_source(paths, id, version, lane, None)
}

fn write_installed_marker_with_source(
    paths: &CodeDwellerPaths,
    id: &str,
    version: &str,
    lane: Option<&str>,
    upstream_tag: Option<&str>,
) -> CommandResult<()> {
    // Prefer the whole-artifact identity; fall back to the single-file anchor
    // only if the component directory cannot be walked, so a component always
    // records which scheme its hash came from.
    let (identity_sha256, identity_scheme) = match component_artifact_sha256(paths, id) {
        Some(hash) => (Some(hash), Some(IDENTITY_SCHEME_V2.to_string())),
        None => (
            component_identity_sha256(paths, id),
            Some(IDENTITY_SCHEME_V1.to_string()),
        ),
    };
    let marker = InstalledMarker {
        version: version.to_string(),
        upstream_tag: upstream_tag.map(str::to_string),
        installed_at: chrono::Utc::now().to_rfc3339(),
        identity_sha256,
        identity_scheme,
        lane: lane.map(str::to_string),
    };
    let path = marker_path(paths, id);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(io_error)?;
    }
    let json = serde_json::to_string(&marker).map_err(|error| {
        CommandError::ModelControlFailed(format!("deps marker encode: {error}"))
    })?;
    fs::write(&path, json).map_err(io_error)?;
    Ok(())
}

fn read_marker(paths: &CodeDwellerPaths, id: &str) -> MarkerRead {
    let path = marker_path(paths, id);
    if !path.exists() {
        return MarkerRead::Missing;
    }
    if !path.is_file() {
        return MarkerRead::Corrupt("installed marker is not a regular file".to_string());
    }
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) => return MarkerRead::Corrupt(format!("could not read installed marker: {error}")),
    };
    let marker = match serde_json::from_str::<InstalledMarker>(&raw) {
        Ok(marker) => marker,
        Err(error) => return MarkerRead::Corrupt(format!("installed marker is invalid: {error}")),
    };
    match marker.identity_scheme.as_deref() {
        Some(IDENTITY_SCHEME_V2) => MarkerRead::Current(marker),
        Some(IDENTITY_SCHEME_V1) | None => MarkerRead::Legacy(marker),
        Some(scheme) => MarkerRead::Corrupt(format!("unsupported installed marker identity scheme: {scheme}")),
    }
}

pub fn is_installed(paths: &CodeDwellerPaths, id: &str) -> bool {
    matches!(read_marker(paths, id), MarkerRead::Legacy(_) | MarkerRead::Current(_))
}

/// The file whose bytes identify what a component actually is. Only the llama
/// runtime has one today: `version` names a manifest, but the build that runs is
/// whatever DLL sits in the lane directory.
fn component_identity_file(paths: &CodeDwellerPaths, id: &str) -> Option<PathBuf> {
    if id != "llama-runtime" {
        return None;
    }
    let file = installed_lane_dir(paths, id)?.join("llama-server-impl.dll");
    file.is_file().then_some(file)
}

/// The directory an installed llama runtime actually lives in.
///
/// Every published lane installs to `llama/<artifact>/`, per the `dest` in its
/// manifest. `cuda13` was hardcoded here, which meant that for any lane but the
/// legacy bundled one this returned a path that does not exist -- so the marker
/// recorded no lane and the identity file was never found.
fn installed_lane_dir(paths: &CodeDwellerPaths, id: &str) -> Option<PathBuf> {
    let root = component_dir(paths, id).join("llama");
    for artifact in ["cuda", "rocm", "sycl", "vulkan", "cpu", "cuda13"] {
        let dir = root.join(artifact);
        if dir.is_dir() {
            return Some(dir);
        }
    }
    None
}

fn component_identity_sha256(paths: &CodeDwellerPaths, id: &str) -> Option<String> {
    let path = component_identity_file(paths, id)?;
    let bytes = fs::read(path).ok()?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    Some(format!("{:x}", hasher.finalize()))
}

/// Composite identity over the WHOLE component: every file's relative path and
/// hash, sorted by path, hashed together.
///
/// The single-file scheme it replaces could not see a backend swap. During the
/// tensor-AllReduce investigation roughly twenty different `ggml-cuda.dll` builds
/// were staged -- including deliberately broken diagnostic ones -- and the
/// runtime reported itself verified throughout, because only
/// `llama-server-impl.dll` was ever hashed.
/// Which lane a llama-runtime install is for, inferred from the backend DLL
/// actually present. Recorded in the marker so a lane change is visible without
/// re-deriving it from hardware detection.
fn installed_lane(paths: &CodeDwellerPaths, id: &str) -> Option<String> {
    if id != "llama-runtime" {
        return None;
    }
    let dir = installed_lane_dir(paths, id)?;
    for (dll, lane) in [
        ("ggml-cuda.dll", "cuda"),
        ("ggml-hip.dll", "rocm"),
        ("ggml-sycl.dll", "sycl"),
        ("ggml-vulkan.dll", "vulkan"),
    ] {
        if dir.join(dll).is_file() {
            return Some(lane.to_string());
        }
    }
    dir.is_dir().then(|| "cpu".to_string())
}

/// One file in a component: where it is, how big it is, and when it changed.
struct ComponentFile {
    rel: String,
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
}

/// Every file in the component, sorted by relative path.
///
/// One walk feeds both the cheap stamp and the real hash, so a cache hit costs a
/// directory traversal and not a single byte of file content.
fn component_files(dir: &Path) -> Option<Vec<ComponentFile>> {
    let mut entries: Vec<ComponentFile> = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        for entry in fs::read_dir(&current).ok()?.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            // The marker itself is written after hashing, so it can never be part
            // of the identity it records.
            if path.file_name().and_then(|n| n.to_str()) == Some(MARKER_NAME) {
                continue;
            }
            let rel = path
                .strip_prefix(dir)
                .ok()?
                .to_string_lossy()
                .replace('\\', "/");
            let metadata = entry.metadata().ok()?;
            entries.push(ComponentFile {
                rel,
                path,
                len: metadata.len(),
                modified: metadata.modified().ok(),
            });
        }
    }
    entries.sort_by(|a, b| a.rel.cmp(&b.rel));
    Some(entries)
}

/// A cheap fingerprint of the file set: each file's path, length and mtime, with
/// nothing read.
fn component_file_stamp(files: &[ComponentFile]) -> String {
    let mut hasher = Sha256::new();
    for file in files {
        let millis = file
            .modified
            .and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map(|since_epoch| since_epoch.as_millis())
            .unwrap_or_default();
        hasher.update(format!("{}\n{}\n{millis}\n", file.rel, file.len).as_bytes());
    }
    format!("{:x}", hasher.finalize())
}

/// Composite identities already computed this run, keyed by component directory
/// and valid only while the file set's stamp is unchanged.
///
/// `dependency_state` used to run this work synchronously on the native command
/// path. Recomputing the identity there meant every Integrations open read and
/// hashed the whole component -- 679 MB for a llama runtime lane, more while
/// stale backup directories sat inside it -- and the native window could stop
/// responding for exactly as long as that took. The command now executes this
/// filesystem work on the blocking pool; this cache still prevents needless
/// content rehashes once the cheap file-set stamp is unchanged.
///
/// Caching against the stamp keeps the property the composite hash exists for.
/// The single-file scheme it replaced could not see a swapped `ggml-cuda.dll`;
/// a swap changes that file's length or its mtime, which changes the stamp and
/// forces a real rehash. What the stamp cannot see is a replacement that
/// preserves both exactly. That takes deliberate effort with a timestamp tool,
/// and this is an integrity check against staging mistakes, not a defence
/// against someone forging mtimes inside their own data root.
static IDENTITY_CACHE: OnceLock<Mutex<HashMap<PathBuf, (String, String)>>> = OnceLock::new();

/// The composite identity itself: every file's relative path and content hash,
/// in sorted order, hashed together.
fn hash_component_files(files: &[ComponentFile]) -> Option<String> {
    let mut hasher = Sha256::new();
    for file in files {
        let bytes = fs::read(&file.path).ok()?;
        let mut file_hasher = Sha256::new();
        file_hasher.update(&bytes);
        hasher.update(file.rel.as_bytes());
        hasher.update(b"\n");
        hasher.update(format!("{:x}", file_hasher.finalize()).as_bytes());
        hasher.update(b"\n");
    }
    Some(format!("{:x}", hasher.finalize()))
}

fn component_artifact_sha256(paths: &CodeDwellerPaths, id: &str) -> Option<String> {
    let dir = component_dir(paths, id);
    if !dir.is_dir() {
        return None;
    }

    let files = component_files(&dir)?;
    let stamp = component_file_stamp(&files);
    let cache = IDENTITY_CACHE.get_or_init(Default::default);
    if let Ok(entries) = cache.lock() {
        if let Some((cached_stamp, identity)) = entries.get(&dir) {
            if *cached_stamp == stamp {
                return Some(identity.clone());
            }
        }
    }

    let identity = hash_component_files(&files)?;
    if let Ok(mut entries) = cache.lock() {
        entries.insert(dir, (stamp, identity.clone()));
    }
    Some(identity)
}

/// The marker's version string exactly as recorded, with no annotation.
///
/// `installed_version` decorates its result for display -- "(legacy identity)",
/// "(modified on disk: …)". Comparing a decorated string against a manifest
/// version would report an update for a component whose version matches
/// perfectly and is merely annotated, so the update check reads this instead.
fn installed_version_raw(paths: &CodeDwellerPaths, id: &str) -> Option<String> {
    match read_marker(paths, id) {
        MarkerRead::Legacy(marker) | MarkerRead::Current(marker) => Some(marker.version),
        MarkerRead::Missing | MarkerRead::Corrupt(_) => None,
    }
}

pub fn installed_version(paths: &CodeDwellerPaths, id: &str) -> Option<String> {
    let marker = match read_marker(paths, id) {
        MarkerRead::Legacy(marker) | MarkerRead::Current(marker) => marker,
        MarkerRead::Missing | MarkerRead::Corrupt(_) => return None,
    };
    // Markers written by the old single-file scheme cannot be compared against a
    // whole-artifact hash -- the numbers describe different things. Report those
    // as legacy and leave them alone: changing the identity algorithm must not
    // tell a user their working install was tampered with. The next legitimate
    // update rewrites the marker under the current scheme.
    if marker.identity_scheme.as_deref() == Some(IDENTITY_SCHEME_V1)
        || (marker.identity_scheme.is_none() && marker.identity_sha256.is_some())
    {
        return Some(format!("{} (legacy identity)", marker.version));
    }

    // A recorded identity that no longer matches the artifact means somebody
    // replaced part of the runtime without going through the installer. Say so
    // rather than keep reporting the manifest version, which is how a stale stamp
    // survived a month of divergence between two data roots.
    match (
        marker.identity_sha256.as_deref(),
        component_artifact_sha256(paths, id),
    ) {
        (Some(recorded), Some(actual)) if recorded != actual => Some(format!(
            "{} (modified on disk: {}…)",
            marker.version,
            &actual[..12.min(actual.len())]
        )),
        (None, Some(actual)) => Some(format!(
            "{} (unverified: {}…)",
            marker.version,
            &actual[..12.min(actual.len())]
        )),
        _ => Some(marker.version),
    }
}

/// Remove a component's directory entirely (uninstall / repair prelude).
pub fn remove_component(paths: &CodeDwellerPaths, id: &str) -> CommandResult<()> {
    let dir = component_dir(paths, id);
    if dir.exists() {
        fs::remove_dir_all(&dir).map_err(io_error)?;
    }
    Ok(())
}

const BRIDGE_IDENTITY_FILES: [&str; 7] = [
    "package.json",
    "package-lock.json",
    "server.mjs",
    "message-parts.mjs",
    "adapters/discord.mjs",
    "adapters/telegram.mjs",
    "adapters/whatsapp.mjs",
];

/// The bridge app version is intentionally stable; npm dependencies and bundled
/// sidecar code are jointly the desired release identity. A changed adapter,
/// message handler, or grammY lock triggers the shared Upgrade action.
fn bridge_package_lock_identity(dir: &Path) -> Result<String, String> {
    let mut hasher = Sha256::new();
    for name in BRIDGE_IDENTITY_FILES {
        let path = dir.join(name);
        let bytes = fs::read(&path).map_err(|error| format!("{name}: {error}"))?;
        if name.ends_with(".json") {
            serde_json::from_slice::<serde_json::Value>(&bytes)
                .map_err(|error| format!("{name} is invalid JSON: {error}"))?;
        }
        hasher.update(name.as_bytes());
        hasher.update([0u8]);
        hasher.update(&bytes);
        hasher.update([0u8]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// Managed voice artifacts live in their existing voice directories, rather
/// than under deps/. A small recipe receipt in deps/ tracks which bundled
/// installer specification produced them. Hash only the pinned model URL and
/// native runtime identity (or bundled OmniVoice worker); changing tests or
/// an unrelated error message must not trigger a 300–640 MB re-download.
fn voice_recipe_version(component: ManagedDependency) -> String {
    let mut hasher = Sha256::new();
    hasher.update(component.id().as_bytes());
    match component {
        ManagedDependency::Parakeet | ManagedDependency::Kokoro => {
            let kind = crate::voice_models::VoiceModelKind::from_engine_id(component.id())
                .expect("registered voice model");
            hasher.update(kind.archive_url().as_bytes());
            hasher.update(kind.bundle_dir_name().as_bytes());
            hasher.update(crate::voice_sidecar::desired_runtime_recipe()
                .unwrap_or_else(|error| format!("unsupported:{error}")).as_bytes());
        }
        ManagedDependency::OmniVoice => {
            hasher.update(include_str!("../resources/voice/omnivoice_worker.py").as_bytes());
            hasher.update(crate::omnivoice_sidecar::desired_torch_route().as_bytes());
        }
        _ => unreachable!("only voice components have voice recipes"),
    }
    let hash = format!("{:x}", hasher.finalize());
    format!("recipe-{}", &hash[..16])
}

fn voice_ready(paths: &CodeDwellerPaths, component: ManagedDependency) -> bool {
    match component {
        ManagedDependency::Parakeet | ManagedDependency::Kokoro => {
            let kind = crate::voice_models::VoiceModelKind::from_engine_id(component.id())
                .expect("registered voice model");
            crate::voice_sidecar::is_installed(paths) && crate::voice_models::is_installed(paths, kind)
        }
        ManagedDependency::OmniVoice => crate::omnivoice_sidecar::is_installed(paths),
        _ => false,
    }
}

fn voice_update(paths: &CodeDwellerPaths, component: ManagedDependency) -> DependencyUpdate {
    let mut out = DependencyUpdate::new(component.id(), "not-installed");
    let recipe = voice_recipe_version(component);
    out.available_version = Some(recipe.clone());
    let installed = voice_ready(paths, component);
    match read_marker(paths, component.id()) {
        MarkerRead::Current(marker) | MarkerRead::Legacy(marker) => {
            out.installed_version = Some(marker.version.clone());
            out.status = if installed && marker.version == recipe {
                "current"
            } else {
                "update-available"
            }.to_string();
            if !installed {
                out.detail = Some("installed voice files are missing or incomplete; reinstall to repair".to_string());
            }
        }
        MarkerRead::Missing if installed => {
            out.status = "update-available".to_string();
            out.detail = Some("legacy voice installation needs a managed upgrade receipt".to_string());
        }
        MarkerRead::Corrupt(detail) => {
            out.status = "unknown".to_string();
            out.detail = Some(format!("voice installation receipt is invalid: {detail}"));
        }
        MarkerRead::Missing => {}
    }
    if component == ManagedDependency::OmniVoice && installed {
        // Unlike the pinned sherpa archives, OmniVoice is installed from an
        // upstream PyPI package with rolling releases. A matching local receipt
        // cannot prove that the upstream release is current.
        let installed_package = match crate::omnivoice_sidecar::installed_package_version(paths) {
            Some(version) => version,
            None => {
                out.status = "unknown".to_string();
                out.detail = Some("could not identify the installed OmniVoice package version".to_string());
                return out;
            }
        };
        out.installed_version = Some(installed_package.clone());
        let latest = match latest_pypi_version("omnivoice") {
            Ok(version) => version,
            Err(error) => {
                if out.status == "current" {
                    out.status = "unknown".to_string();
                }
                out.detail = Some(format!("could not check OmniVoice on PyPI: {error}"));
                return out;
            }
        };
        out.available_version = Some(latest.clone());
        if installed_package != latest {
            out.status = "update-available".to_string();
        }
    }
    out
}

fn latest_pypi_version(package: &str) -> Result<String, String> {
    // Fixed package URL: never derive this from a remote response or user
    // input. The registry is only queried when its managed card is visible.
    if package != "omnivoice" {
        return Err("unsupported managed PyPI package".into());
    }
    let client = reqwest::blocking::Client::builder()
        .user_agent(DOWNLOAD_USER_AGENT)
        .timeout(Duration::from_secs(12))
        .build()
        .map_err(|error| error.to_string())?;
    let response = client.get("https://pypi.org/pypi/omnivoice/json")
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .map_err(|error| error.to_string())?;
    let metadata: serde_json::Value = response.json().map_err(|error| error.to_string())?;
    let version = metadata.get("info").and_then(|info| info.get("version"))
        .and_then(serde_json::Value::as_str)
        .filter(|version| !version.trim().is_empty())
        .ok_or_else(|| "PyPI metadata has no valid release version".to_string())?;
    Ok(version.to_string())
}

/// LSP installation is already governed by Flint's reviewed, single-use plan
/// tokens. Share the lifecycle status, but NEVER substitute an unreviewed
/// generic installer for its operator-approved plan/apply flow.
fn lsp_update(paths: &CodeDwellerPaths, component: ManagedDependency) -> DependencyUpdate {
    let mut out = DependencyUpdate::new(component.id(), "unknown");
    let Some(language) = component.lsp_language() else { return out };
    let status = match crate::project_lsp_components::component_status(paths) {
        Ok(status) => status,
        Err(error) => {
            out.detail = Some(format!("could not verify Flint LSP components: {error}"));
            return out;
        }
    };
    out.available_version = status.catalog_sha256;
    let Some(entry) = status.languages.iter().find(|entry| entry.language == language) else {
        out.detail = Some("language is absent from the verified LSP catalog".to_string());
        return out;
    };
    if entry.components.is_empty() {
        out.detail = Some("catalog has no components for this platform".to_string());
        return out;
    }
    // Shared runtimes can serve multiple languages; a language only counts
    // as installed if its own server is present, not merely node-runtime.
    let primary_server = match language {
        flint_symbols::LanguageKey::Rust => "rust-analyzer",
        flint_symbols::LanguageKey::Python => "pyright",
        flint_symbols::LanguageKey::TypeScript => "typescript-language-server",
        flint_symbols::LanguageKey::Go => "gopls",
    };
    let installed = entry.components.iter().any(|part| {
        part.component_id == primary_server && part.installed
    });
    let verified = entry.components.iter().all(|part| part.verified);
    out.status = if verified { "current" } else if installed { "update-available" } else { "not-installed" }.to_string();
    if verified {
        out.installed_version = out.available_version.clone();
    }
    if installed && !verified {
        out.detail = Some("installed Flint LSP components need a reviewed update or repair".to_string());
    }
    out
}

fn registered_dependency(id: &str) -> CommandResult<ManagedDependency> {
    ManagedDependency::from_id(id).ok_or_else(|| {
        CommandError::ModelControlFailed(format!("unknown managed dependency '{id}'"))
    })
}

// Parakeet and Kokoro share a sherpa native runtime; OmniVoice owns a Python
// venv. Serialize managed voice installs so two cards/legacy IPC callers
// cannot race a runtime replacement or its receipt.
static VOICE_INSTALL_LOCK: Mutex<()> = Mutex::new(());

// ---------------------------------------------------------------------------
// Progress event
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DepInstallProgress {
    pub component: String,
    /// resolving | downloading | verifying | unpacking | ready | failed
    pub phase: String,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    /// which file within the manifest is in flight, if any
    pub file: Option<String>,
    pub message: Option<String>,
}

impl DepInstallProgress {
    pub fn new(component: &str, phase: &str) -> Self {
        Self {
            component: component.to_string(),
            phase: phase.to_string(),
            downloaded_bytes: 0,
            total_bytes: None,
            file: None,
            message: None,
        }
    }
}

/// Emit a progress frame. Public so registry installers reuse the same channel.
pub fn emit_progress(app: &AppHandle, progress: &DepInstallProgress) {
    let _ = app.emit(DEPS_INSTALL_PROGRESS_EVENT, progress);
}

// ---------------------------------------------------------------------------
// Manifest schema
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct Manifest {
    version: String,
    #[serde(default, rename = "upstreamTag")]
    upstream_tag: Option<String>,
    files: Vec<ManifestFile>,
}

#[derive(Debug, Deserialize)]
struct ManifestFile {
    /// Single-shot download URL. Absent when `parts` is used (files larger than
    /// the R2 CLI's 300 MiB `object put` cap are uploaded as <300 MiB chunks).
    #[serde(default)]
    url: Option<String>,
    /// lowercase hex sha256 of the *whole* assembled file (pre-unpack for
    /// archives). For `parts`, this is verified after concatenation.
    sha256: String,
    /// destination filename inside the component dir (for non-archive files).
    /// Ignored for archives, which unpack into the component dir.
    #[serde(default)]
    dest: Option<String>,
    /// archive kind: currently only "tar.bz2". Absent = place file verbatim.
    #[serde(default)]
    archive: Option<String>,
    /// Ordered chunks that concatenate into the whole file. Each is verified
    /// individually, then the assembled file is verified against `sha256`.
    #[serde(default)]
    parts: Option<Vec<ManifestPart>>,
}

#[derive(Debug, Deserialize)]
struct ManifestPart {
    url: String,
    /// lowercase hex sha256 of this chunk
    sha256: String,
}

// ---------------------------------------------------------------------------
// Manifest install (blocking; dispatch via spawn_blocking)
// ---------------------------------------------------------------------------

/// Which manifest this machine should read for a component, and the lane it
/// resolved to.
///
/// Shared by the installer and the update check ON PURPOSE. When those two
/// answered the question separately they could disagree about which manifest is
/// authoritative, and the check would then compare an installed build against a
/// manifest the installer would never have fetched -- reporting an update that
/// installing cannot deliver, or hiding one it would.
///
/// Installation and update checks both use the hardware-preferred artifact.
/// Launch selection independently probes the installed/bundled runtimes and
/// can fall back when the preferred backend is unusable.
/// `None` when this machine could not settle on a lane. There is deliberately no
/// fallback manifest to reach for — see the note on `manifest_url_for_lane`.
fn resolve_manifest_source(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    component: ManifestComponent,
) -> Option<(String, String)> {
    let lane = match component {
        ManifestComponent::LlamaRuntime => crate::runtime_lanes::resolved_lane_label(app, paths),
    }?;
    let url = component.manifest_url_for_lane(&lane);
    Some((lane, url))
}


const RUNTIME_DOWNLOAD_ORIGIN: &str = "https://dl.agenticcaveman.com";
const RUNTIME_TERMS_HEADER: &str = "X-Code-Dweller-Runtime-Terms-Accepted";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RuntimeNoticeLink {
    name: String,
    url: String,
    sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RuntimeTermsDocument {
    schema: u32,
    agreement_version: String,
    lane: String,
    version: String,
    manifest_sha256: String,
    agreement: String,
    notice_links: Vec<RuntimeNoticeLink>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeDownloadTerms {
    #[serde(flatten)]
    document: RuntimeTermsDocument,
    acceptance_sha256: String,
}

fn runtime_terms_error(message: impl Into<String>) -> CommandError {
    CommandError::ModelControlFailed(message.into())
}

fn valid_runtime_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn runtime_version_prefix(lane: &str, version: &str) -> CommandResult<String> {
    if !matches!(lane, "cuda" | "cpu" | "vulkan" | "sycl" | "rocm")
        || !version.strip_prefix(&format!("{lane}-")).is_some_and(|suffix| {
            suffix.len() == 12 && suffix.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        }) {
        return Err(runtime_terms_error("Runtime version does not have an approved immutable identity"));
    }
    Ok(format!("{RUNTIME_DOWNLOAD_ORIGIN}/llama/{lane}/{version}/"))
}

// Validate every transfer before the current installed runtime is removed.
// In particular, an acceptance digest must never be sent to another host,
// to a redirect destination, or to an unreviewed version.
fn validate_runtime_transfer_urls(manifest: &Manifest, lane: &str) -> CommandResult<HashMap<String, String>> {
    let prefix = runtime_version_prefix(lane, &manifest.version)?;
    let lane_prefix = format!("llama/{lane}/");
    let mut urls = HashMap::new();
    let mut destinations = std::collections::HashSet::new();
    for file in &manifest.files {
        let dest = file.dest.as_deref().ok_or_else(|| runtime_terms_error("Runtime file missing destination"))?;
        let rel = if dest == "LICENSE.llama.cpp.txt" { dest } else {
            dest.strip_prefix(&lane_prefix).ok_or_else(|| runtime_terms_error("Runtime file belongs to another lane"))?
        };
        if rel.split('/').any(|part| part.is_empty() || part == "." || part == ".." ||
            !part.bytes().all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b)))
            || !destinations.insert(dest.to_ascii_lowercase()) || !valid_runtime_digest(&file.sha256)
            || file.archive.is_some() {
            return Err(runtime_terms_error("Invalid runtime file path, hash, or archive"));
        }
        let mut add = |url: &str, expected: String, digest: &str| -> CommandResult<()> {
            if url != expected || !valid_runtime_digest(digest) || urls.insert(url.to_string(), digest.to_string()).is_some() {
                return Err(runtime_terms_error("Runtime download is not an exact immutable object in the reviewed manifest"));
            }
            Ok(())
        };
        match (&file.url, &file.parts) {
            (Some(url), None) => add(url, format!("{prefix}{rel}"), &file.sha256)?,
            (None, Some(parts)) if parts.len() >= 2 => {
                for (i, part) in parts.iter().enumerate() {
                    add(&part.url, format!("{prefix}parts/{rel}.part{i}"), &part.sha256)?;
                }
            }
            _ => return Err(runtime_terms_error("Invalid runtime download entry")),
        }
    }
    if urls.is_empty() { return Err(runtime_terms_error("Empty runtime manifest")); }
    Ok(urls)
}

fn runtime_http_client() -> CommandResult<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .user_agent(DOWNLOAD_USER_AGENT)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(60 * 60))
        .build().map_err(|error| runtime_terms_error(format!("Runtime HTTP client: {error}")))
}

fn runtime_http_bytes(client: &reqwest::blocking::Client, url: &str, max_bytes: u64) -> CommandResult<Vec<u8>> {
    let response = client.get(url).timeout(Duration::from_secs(30)).send()
        .map_err(|error| runtime_terms_error(format!("Runtime agreement lookup failed: {error}")))?;
    if response.status() != reqwest::StatusCode::OK {
        return Err(runtime_terms_error(format!("Runtime agreement lookup returned HTTP {}. No runtime files were changed.", response.status())));
    }
    let mut bytes = Vec::new();
    response.take(max_bytes + 1).read_to_end(&mut bytes).map_err(io_error)?;
    if bytes.len() as u64 > max_bytes {
        return Err(runtime_terms_error("Runtime agreement metadata is too large"));
    }
    Ok(bytes)
}

fn resolve_runtime_terms(
    client: &reqwest::blocking::Client, lane: &str, manifest_url: &str,
) -> CommandResult<(Manifest, RuntimeDownloadTerms)> {
    let manifest_bytes = runtime_http_bytes(client, manifest_url, 16 * 1024 * 1024)?;
    let manifest: Manifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|error| runtime_terms_error(format!("Invalid runtime manifest: {error}")))?;
    let urls = validate_runtime_transfer_urls(&manifest, lane)?;
    let prefix = runtime_version_prefix(lane, &manifest.version)?;
    let bytes = runtime_http_bytes(client, &format!("{prefix}terms.json"), 1024 * 1024)?;
    let document: RuntimeTermsDocument = serde_json::from_slice(&bytes)
        .map_err(|error| runtime_terms_error(format!("Invalid runtime download agreement: {error}")))?;
    if document.schema != 1 || document.agreement_version.is_empty()
        || document.lane != lane || document.version != manifest.version
        || document.manifest_sha256 != hex_lower(&Sha256::digest(&manifest_bytes))
        || document.agreement.trim().is_empty() || document.notice_links.is_empty()
        || document.notice_links.iter().any(|link| {
            !(link.name.starts_with("LICENSE") || link.name.starts_with("NOTICE-") || link.name == "THIRD-PARTY-RUNTIME-NOTICES.txt")
                || link.url != format!("{prefix}{}", link.name)
                || urls.get(&link.url) != Some(&link.sha256)
        }) {
        return Err(runtime_terms_error("Download agreement does not match the exact runtime manifest. Review the published runtime again."));
    }
    Ok((manifest, RuntimeDownloadTerms { document, acceptance_sha256: hex_lower(&Sha256::digest(&bytes)) }))
}

#[tauri::command]
pub async fn runtime_download_terms(app: AppHandle, paths: State<'_, CodeDwellerPaths>) -> CommandResult<RuntimeDownloadTerms> {
    let (lane, url) = resolve_manifest_source(&app, paths.inner(), ManifestComponent::LlamaRuntime)
        .ok_or_else(|| runtime_terms_error("Could not determine runtime lane"))?;
    tauri::async_runtime::spawn_blocking(move || {
        let client = runtime_http_client()?;
        resolve_runtime_terms(&client, &lane, &url).map(|(_, terms)| terms)
    }).await.map_err(|error| runtime_terms_error(format!("Runtime agreement task: {error}")))?
}

fn check_reviewed_runtime_terms(accepted: &str, terms: &RuntimeDownloadTerms) -> CommandResult<()> {
    if !valid_runtime_digest(accepted) || accepted != terms.acceptance_sha256 {
        return Err(runtime_terms_error("Runtime download agreement changed. Review the exact current agreement before installing; the previous runtime was not changed."));
    }
    Ok(())
}

pub fn install_manifest_component(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    component: ManifestComponent,
    accepted_sha256: &str,
) -> CommandResult<()> {
    let result = install_manifest_inner(app, paths, component, accepted_sha256);
    if let Err(error) = &result {
        let mut progress = DepInstallProgress::new(component.id(), "failed");
        progress.message = Some(format!("{error:?}"));
        emit_progress(app, &progress);
    }
    result
}

fn install_manifest_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    component: ManifestComponent,
    accepted_sha256: &str,
) -> CommandResult<()> {
    let id = component.id();
    emit_progress(app, &DepInstallProgress::new(id, "resolving"));

    // Download the hardware-preferred backend. A missing/not-yet-installed
    // binary is not evidence the hardware cannot run it.
    let (lane, manifest_url) = resolve_manifest_source(app, paths, component).ok_or_else(|| {
        CommandError::ModelControlFailed(format!(
            "could not determine a runtime lane for {id}; nothing to install"
        ))
    })?;
    let client = runtime_http_client()?;
    let (manifest, terms) = resolve_runtime_terms(&client, &lane, &manifest_url)?;
    check_reviewed_runtime_terms(accepted_sha256, &terms)?;
    let lane = Some(lane);

    // Fresh install into a clean dir so a re-install/upgrade never leaves stale
    // files behind. The marker is written last, so an interrupted install reads
    // as not-installed.
    remove_component(paths, id)?;
    let dir = component_dir(paths, id);
    fs::create_dir_all(&dir).map_err(io_error)?;

    for (index, file) in manifest.files.iter().enumerate() {
        let label = file
            .dest
            .clone()
            .or_else(|| file.url.as_deref().and_then(file_name_from_url))
            .unwrap_or_else(|| format!("file-{index}"));

        // Flatten any nested dest (e.g. "llama/cuda13/foo.dll") for the temp name.
        let partial = dir.join(format!(".{}.partial", label.replace(['/', '\\'], "_")));
        let sha = match (&file.parts, &file.url) {
            (Some(parts), _) if !parts.is_empty() => {
                download_parts_and_hash(app, &client, id, parts, &partial, &label, accepted_sha256)?
            }
            (_, Some(url)) => download_and_hash(app, &client, id, url, &partial, &label, accepted_sha256)?,
            _ => {
                return Err(CommandError::ModelControlFailed(format!(
                    "manifest entry {label} has neither a url nor parts"
                )));
            }
        };

        // verify
        let mut verify = DepInstallProgress::new(id, "verifying");
        verify.file = Some(label.clone());
        emit_progress(app, &verify);
        if !sha.eq_ignore_ascii_case(file.sha256.trim()) {
            let _ = fs::remove_file(&partial);
            return Err(CommandError::ModelControlFailed(format!(
                "checksum mismatch for {label}: manifest expected {}, downloaded {sha}",
                file.sha256.trim()
            )));
        }

        match file.archive.as_deref() {
            Some("tar.bz2") => {
                let mut unpack = DepInstallProgress::new(id, "unpacking");
                unpack.file = Some(label.clone());
                emit_progress(app, &unpack);
                unpack_tar_bz2(&partial, &dir)?;
                let _ = fs::remove_file(&partial);
            }
            Some(other) => {
                let _ = fs::remove_file(&partial);
                return Err(CommandError::ModelControlFailed(format!(
                    "unsupported archive kind '{other}' for {label}"
                )));
            }
            None => {
                let dest_name = file.dest.clone().unwrap_or(label.clone());
                let dest = safe_join(&dir, &dest_name)?;
                if let Some(parent) = dest.parent() {
                    fs::create_dir_all(parent).map_err(io_error)?;
                }
                fs::rename(&partial, &dest).map_err(io_error)?;
            }
        }
    }

    // Published runtime manifests carry a verified MIT license file.
    // Preserve its exact bytes and use a fallback only for legacy manifests
    // that lack the license. The manifest supplies the runtime's provenance.
    if matches!(component, ManifestComponent::LlamaRuntime) {
        ensure_llama_license_notice(&dir)?;
    }

    write_installed_marker_with_source(
        paths,
        id,
        &manifest.version,
        lane.as_deref(),
        manifest.upstream_tag.as_deref(),
    )?;

    let mut ready = DepInstallProgress::new(id, "ready");
    ready.message = Some(format!("Installed {} {}", id, manifest.version));
    emit_progress(app, &ready);
    Ok(())
}

/// Stream a download to `destination` while computing its sha256, emitting
/// `downloading` progress. Returns the lowercase hex digest.
fn download_and_hash(
    app: &AppHandle,
    client: &reqwest::blocking::Client,
    component_id: &str,
    url: &str,
    destination: &Path,
    label: &str,
    accepted_sha256: &str,
) -> CommandResult<String> {
    let mut response = client
        .get(url)
        .header(RUNTIME_TERMS_HEADER, accepted_sha256)
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .map_err(|error| {
            CommandError::ModelControlFailed(format!("download failed for {label}: {error}"))
        })?;

    if response.status() != reqwest::StatusCode::OK {
        return Err(runtime_terms_error(format!("Unexpected runtime download status {}", response.status())));
    }
    let mut file = fs::File::create(destination).map_err(io_error)?;
    let mut hasher = Sha256::new();
    let mut progress = DepInstallProgress::new(component_id, "downloading");
    progress.total_bytes = response.content_length();
    progress.file = Some(label.to_string());

    let mut buffer = [0u8; 64 * 1024];
    let mut last_emit = Instant::now();
    loop {
        let read = std::io::Read::read(&mut response, &mut buffer).map_err(io_error)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        file.write_all(&buffer[..read]).map_err(io_error)?;
        progress.downloaded_bytes += read as u64;
        if last_emit.elapsed() >= Duration::from_millis(200) {
            last_emit = Instant::now();
            emit_progress(app, &progress);
        }
    }
    emit_progress(app, &progress);
    Ok(hex_lower(&hasher.finalize()))
}

/// Download an ordered set of chunks, concatenating them into `destination`
/// while verifying each chunk's sha256 and computing the whole-file digest.
/// Used for files that exceed the R2 CLI's 300 MiB per-object upload cap.
fn download_parts_and_hash(
    app: &AppHandle,
    client: &reqwest::blocking::Client,
    component_id: &str,
    parts: &[ManifestPart],
    destination: &Path,
    label: &str,
    accepted_sha256: &str,
) -> CommandResult<String> {
    let mut file = fs::File::create(destination).map_err(io_error)?;
    let mut whole = Sha256::new();
    let mut progress = DepInstallProgress::new(component_id, "downloading");
    progress.file = Some(label.to_string());

    let mut buffer = [0u8; 64 * 1024];
    let mut last_emit = Instant::now();
    for (index, part) in parts.iter().enumerate() {
        let mut response = client
            .get(&part.url)
            .header(RUNTIME_TERMS_HEADER, accepted_sha256)
            .send()
            .and_then(reqwest::blocking::Response::error_for_status)
            .map_err(|error| {
                CommandError::ModelControlFailed(format!(
                    "download failed for {label} part {index}: {error}"
                ))
            })?;
        if response.status() != reqwest::StatusCode::OK {
            return Err(runtime_terms_error(format!("Unexpected runtime download status {}", response.status())));
        }
        let mut part_hasher = Sha256::new();
        loop {
            let read = std::io::Read::read(&mut response, &mut buffer).map_err(io_error)?;
            if read == 0 {
                break;
            }
            part_hasher.update(&buffer[..read]);
            whole.update(&buffer[..read]);
            file.write_all(&buffer[..read]).map_err(io_error)?;
            progress.downloaded_bytes += read as u64;
            if last_emit.elapsed() >= Duration::from_millis(200) {
                last_emit = Instant::now();
                emit_progress(app, &progress);
            }
        }
        let part_sha = hex_lower(&part_hasher.finalize());
        if !part_sha.eq_ignore_ascii_case(part.sha256.trim()) {
            return Err(CommandError::ModelControlFailed(format!(
                "checksum mismatch for {label} part {index}: manifest expected {}, downloaded {part_sha}",
                part.sha256.trim()
            )));
        }
    }
    emit_progress(app, &progress);
    Ok(hex_lower(&whole.finalize()))
}

fn unpack_tar_bz2(archive_path: &Path, destination: &Path) -> CommandResult<()> {
    let file = fs::File::open(archive_path).map_err(io_error)?;
    let decoder = bzip2::read::BzDecoder::new(file);
    let mut archive = tar::Archive::new(decoder);
    archive.unpack(destination).map_err(|error| {
        CommandError::ModelControlFailed(format!("dependency unpack failed: {error}"))
    })
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn file_name_from_url(url: &str) -> Option<String> {
    url.rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Join `name` under `base`, rejecting anything that would escape it (absolute
/// paths, `..`, drive letters). Manifest `dest` values are attacker-influenced
/// if the host is ever compromised, so this is a hard boundary.
fn safe_join(base: &Path, name: &str) -> CommandResult<PathBuf> {
    let candidate = Path::new(name);
    let bad = candidate.is_absolute()
        || candidate.components().any(|component| {
            matches!(
                component,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        });
    if bad {
        return Err(CommandError::ModelControlFailed(format!(
            "unsafe destination path in manifest: {name}"
        )));
    }
    Ok(base.join(candidate))
}

fn io_error(error: std::io::Error) -> CommandError {
    CommandError::ModelControlFailed(format!("deps io: {error}"))
}

/// Fallback MIT notice for legacy llama.cpp runtime manifests without a license.
/// Current published manifests provide their own verified license file.
const LLAMA_CPP_LICENSE_NOTICE: &str = "\
This directory contains llama.cpp (https://github.com/ggml-org/llama.cpp),
distributed by Code Dweller under the MIT License. Runtime source identity is
recorded separately by the distribution manifest when available.

MIT License

Copyright (c) 2023-2024 The ggml authors

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the \"Software\"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED \"AS IS\", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
";

fn ensure_llama_license_notice(dir: &Path) -> CommandResult<()> {
    let path = dir.join("LICENSE.llama.cpp.txt");
    if !path.exists() {
        fs::write(&path, LLAMA_CPP_LICENSE_NOTICE).map_err(io_error)?;
    } else if !path.is_file() {
        return Err(CommandError::ModelControlFailed(
            "llama runtime license notice path is not a regular file".to_string(),
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Attribution — first-class curated credit for every opt-in dependency.
// Hand-maintained (NOT generated from node_modules): a statement of taste and a
// way to route users/traffic back to the makers.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DepAttribution {
    /// Component id this credit attaches to (matches the card / marker id).
    pub component: &'static str,
    pub name: &'static str,
    pub author: &'static str,
    pub repo_url: &'static str,
    pub sponsor_url: Option<&'static str>,
    /// Where the dependency is fetched from: "registry" (npm/pypi — author gets
    /// the traffic) or "self-hosted" (our patched build on R2).
    pub source_kind: &'static str,
    pub license: &'static str,
}

/// The curated credits list. Keep authors/links accurate; this is user-facing.
pub const ATTRIBUTIONS: &[DepAttribution] = &[
    DepAttribution {
        component: "messaging-bridge",
        name: "Baileys",
        author: "@whiskeysockets",
        repo_url: "https://github.com/WhiskeySockets/Baileys",
        sponsor_url: None,
        source_kind: "registry",
        license: "MIT",
    },
    DepAttribution {
        component: "messaging-bridge",
        name: "grammY",
        author: "grammY authors",
        repo_url: "https://github.com/grammyjs/grammY",
        sponsor_url: None,
        source_kind: "registry",
        license: "MIT",
    },
    DepAttribution {
        component: "messaging-bridge",
        name: "discord.js",
        author: "discord.js contributors",
        repo_url: "https://github.com/discordjs/discord.js",
        sponsor_url: None,
        source_kind: "registry",
        license: "Apache-2.0",
    },
    DepAttribution {
        component: "omnivoice",
        name: "OmniVoice",
        author: "OmniVoice authors",
        repo_url: "https://pypi.org/project/omnivoice/",
        sponsor_url: None,
        source_kind: "registry",
        license: "see project",
    },
    DepAttribution {
        component: "kokoro",
        name: "sherpa-onnx (Kokoro)",
        author: "k2-fsa",
        repo_url: "https://github.com/k2-fsa/sherpa-onnx",
        sponsor_url: None,
        source_kind: "registry",
        license: "Apache-2.0",
    },
    DepAttribution {
        component: "parakeet",
        name: "sherpa-onnx (Parakeet)",
        author: "k2-fsa",
        repo_url: "https://github.com/k2-fsa/sherpa-onnx",
        sponsor_url: None,
        source_kind: "registry",
        license: "Apache-2.0",
    },
    DepAttribution {
        component: "llama-runtime",
        name: "llama.cpp (Code Dweller patched build)",
        author: "ggml-org and contributors; Code Dweller modifications",
        repo_url: "https://github.com/ggml-org/llama.cpp",
        sponsor_url: None,
        source_kind: "self-hosted",
        license: "MIT",
    },
    DepAttribution {
        component: "llama-runtime",
        name: "NVIDIA CUDA Runtime and cuBLAS (CUDA backend)",
        author: "NVIDIA Corporation",
        repo_url: "https://docs.nvidia.com/cuda/archive/13.5.0/eula/index.html",
        sponsor_url: None,
        source_kind: "self-hosted",
        license: "CUDA Toolkit EULA; separate vendor terms",
    },
    DepAttribution {
        component: "llama-runtime",
        name: "AMD ROCm (ROCm backend)",
        author: "AMD and component contributors",
        repo_url: "https://rocm.docs.amd.com/en/docs-10.0.0/about/license.html",
        sponsor_url: None,
        source_kind: "self-hosted",
        license: "Component-specific licenses",
    },
    DepAttribution {
        component: "llama-runtime",
        name: "Intel oneAPI runtimes (SYCL backend)",
        author: "Intel and component contributors",
        repo_url: "https://www.intel.com/content/www/us/en/developer/articles/tool/onemkl-license-faq.html",
        sponsor_url: None,
        source_kind: "self-hosted",
        license: "Intel and component-specific licenses",
    },
    DepAttribution {
        component: "llama-runtime",
        name: "Microsoft Visual C++ Runtime",
        author: "Microsoft Corporation",
        repo_url: "https://visualstudio.microsoft.com/license-terms/vs2022-cruntime/",
        sponsor_url: None,
        source_kind: "self-hosted",
        license: "Microsoft runtime terms",
    },
    DepAttribution {
        component: "llama-runtime",
        name: "LLVM OpenMP (where bundled)",
        author: "LLVM contributors",
        repo_url: "https://llvm.org/docs/DeveloperPolicy.html#new-llvm-project-license-framework",
        sponsor_url: None,
        source_kind: "self-hosted",
        license: "Applicable LLVM OpenMP license and exceptions",
    },
];

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DependencyState {
    pub id: String,
    pub installed: bool,
    pub version: Option<String>,
    pub path: String,
    pub install_mode: &'static str,
    pub removable: bool,
}

/// Decide what an installed version means against the published one.
///
/// Pure, so the cases that matter can be pinned without a network or a disk.
///
/// Versions are content identities, not ordered releases: `cuda-99742acec4c6`
/// is not "newer than" `cuda-08f3e4c26773`. Equality is therefore the whole
/// test, and it is the right one -- it also catches a deliberate rollback, which
/// any ordered comparison would misreport as up to date.
fn update_status(
    installed: Option<&str>,
    available: &str,
    installed_lane: Option<&str>,
    resolved_lane: Option<&str>,
    lane_aware: bool,
) -> &'static str {
    // A machine that now resolves to a different lane than it installed is not
    // "out of date" in the version sense -- the two versions describe different
    // artifacts, so comparing them says nothing. It still needs a re-install, so
    // it gets its own status rather than an update-available carrying a
    // meaningless version pair.
    //
    // Both lanes must be known. A marker written before the lane was recorded
    // has none, and guessing that absence means "changed" would tell every
    // pre-existing install to reinstall for a lane it may already be on.
    if lane_aware {
        if let (Some(had), Some(now)) = (installed_lane, resolved_lane) {
            if had != now {
                return "lane-changed";
            }
        }
    }
    match installed {
        Some(version) if version == available => "current",
        // No readable marker version, but the component is installed: treat it
        // as needing an update rather than current. Reinstalling is recoverable;
        // reporting a build we cannot identify as current is not.
        _ => "update-available",
    }
}

/// Content identities have no ordering, but upstream release tags do. A local
/// v1 build must not be advertised as needing an upgrade to a published v0.8
/// artifact merely because their content hashes differ.
fn upstream_release_triplet(tag: &str) -> Option<(u32, u32, u32)> {
    let values = tag.strip_prefix('v')?.split('.').collect::<Vec<_>>();
    if values.len() != 3 {
        return None;
    }
    Some((values[0].parse().ok()?, values[1].parse().ok()?, values[2].parse().ok()?))
}

/// Compare build tags numerically, bridging only upstream aliases verified to
/// resolve to exactly the same Git commit. Unknown cross-format tags have no
/// established order and must not be guessed from their spelling.
fn upstream_build_number(tag: &str) -> Option<u32> {
    match tag {
        "v0.8.0" => Some(11960), // 8642541b255bfb5dc39cd351a178be09013a55d6
        "v1.0.0" => Some(12359), // b1b770d90d94cad9e9ea5b993bdbc383a522fb28
        _ => {
            let number = tag.strip_prefix('b')?;
            if number.is_empty() || !number.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            number.parse().ok()
        }
    }
}

fn local_source_newer_than_published(local: Option<&str>, published: Option<&str>) -> bool {
    match (local.and_then(upstream_release_triplet), published.and_then(upstream_release_triplet)) {
        (Some(local), Some(published)) => local > published,
        _ => match (local.and_then(upstream_build_number), published.and_then(upstream_build_number)) {
            (Some(local), Some(published)) => local > published,
            _ => false,
        },
    }
}

/// Result of asking the network whether an installed component is current.
///
/// `status` is the whole answer; the other fields explain it. Deliberately NOT a
/// bare bool: "no update" and "could not tell" are different facts, and
/// collapsing them is how a component silently stops updating -- every failed
/// check would read as "you are up to date".
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DependencyUpdate {
    pub id: String,
    /// not-installed | current | update-available | local-newer | lane-changed | unknown
    pub status: String,
    pub installed_version: Option<String>,
    pub available_version: Option<String>,
    /// The lane the marker recorded at install time.
    pub installed_lane: Option<String>,
    /// The lane this machine resolves to now.
    pub resolved_lane: Option<String>,
    /// Human-readable reason, always set for `unknown`.
    pub detail: Option<String>,
}

impl DependencyUpdate {
    fn new(id: &str, status: &str) -> Self {
        Self {
            id: id.to_string(),
            status: status.to_string(),
            installed_version: None,
            available_version: None,
            installed_lane: None,
            resolved_lane: None,
            detail: None,
        }
    }
}

fn check_bridge_update(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    marker: &InstalledMarker,
) -> DependencyUpdate {
    let mut out = DependencyUpdate::new(MESSAGING_BRIDGE_ID, "unknown");
    out.installed_version = Some(marker.version.clone());

    let source = match crate::messaging::bridge_source_dir(app) {
        Ok(source) => source,
        Err(error) => {
            out.detail = Some(format!("could not locate bundled bridge: {error:?}"));
            return out;
        }
    };
    // The bridge package's own version stays at 0.2.0 when only grammY or
    // another locked dependency changes. Displaying that as the available
    // update version would be actively misleading. The lock identity below
    // is the authority, and the UI labels the result as an upgrade.

    let bundled_identity = match bridge_package_lock_identity(&source) {
        Ok(identity) => identity,
        Err(error) => {
            out.detail = Some(format!("could not read bundled bridge identity: {error}"));
            return out;
        }
    };
    let installed_dir = component_dir(paths, MESSAGING_BRIDGE_ID);
    let installed_identity = match bridge_package_lock_identity(&installed_dir) {
        Ok(identity) => identity,
        Err(error) => {
            out.detail = Some(format!("installed bridge needs repair: {error}"));
            return out;
        }
    };

    out.status = if installed_identity == bundled_identity {
        if installed_dir.join("node_modules").is_dir() {
            "current"
        } else {
            out.detail = Some("installed bridge dependencies are incomplete; reinstall to repair".to_string());
            "update-available"
        }
    } else {
        "update-available"
    }
    .to_string();
    out
}

/// Ask the registered component source whether an installed component is still current.
///
/// This exists because `is_installed` only asks whether the marker file exists.
/// Nothing compared the installed build against the published one, so a runtime
/// installed once was never updated again: new users got new builds, existing
/// users stayed where they were indefinitely, and no surface said so.
///
/// Content identities are compared for equality, while explicit upstream
/// version tags prevent an older published runtime from being falsely shown
/// as an upgrade to a newer locally built runtime.
///
/// Network cost is why this is a separate command rather than part of
/// `dependency_state`, which is synchronous and called on every render.
#[tauri::command]
pub async fn check_dependency_update(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    id: String,
) -> CommandResult<DependencyUpdate> {
    let paths = paths.inner().clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let Some(component) = ManagedDependency::from_id(&id) else {
            let mut out = DependencyUpdate::new(&id, "unknown");
            out.detail = Some("unknown managed dependency id".to_string());
            return out;
        };

        if component.is_voice() {
            return voice_update(&paths, component);
        }
        if component.lsp_language().is_some() {
            return lsp_update(&paths, component);
        }

        let marker = match read_marker(&paths, &id) {
            MarkerRead::Missing => return DependencyUpdate::new(&id, "not-installed"),
            MarkerRead::Corrupt(detail) => {
                let mut out = DependencyUpdate::new(&id, "unknown");
                out.detail = Some(format!("installed dependency needs repair: {detail}"));
                return out;
            }
            MarkerRead::Legacy(marker) | MarkerRead::Current(marker) => marker,
        };

        let manifest_component = match component {
            ManagedDependency::MessagingBridge => return check_bridge_update(&app, &paths, &marker),
            ManagedDependency::LlamaRuntime => ManifestComponent::LlamaRuntime,
            _ => unreachable!("voice and LSP components are handled before marker lookup"),
        };

        let installed = Some(marker.version.clone());
        let recorded_lane = installed_lane(&paths, &id);

        let Some((resolved_lane, manifest_url)) = resolve_manifest_source(&app, &paths, manifest_component)
        else {
            let mut out = DependencyUpdate::new(&id, "unknown");
            out.installed_version = installed;
            out.installed_lane = recorded_lane;
            out.detail = Some("no runtime lane resolved on this machine".to_string());
            return out;
        };
        let resolved_lane = Some(resolved_lane);

        let client = match reqwest::blocking::Client::builder()
            .user_agent(DOWNLOAD_USER_AGENT)
            .timeout(Duration::from_secs(30))
            .build()
        {
            Ok(client) => client,
            Err(error) => {
                let mut out = DependencyUpdate::new(&id, "unknown");
                out.installed_version = installed;
                out.detail = Some(format!("http client: {error}"));
                return out;
            }
        };

        let fetched = client
            .get(&manifest_url)
            .send()
            .and_then(reqwest::blocking::Response::error_for_status)
            .and_then(reqwest::blocking::Response::json::<Manifest>);

        let manifest = match fetched {
            Ok(manifest) => manifest,
            Err(error) => {
                // Offline, DNS failure, a 404 from a lane that was never
                // published -- all report as unknown. None of them mean current.
                let mut out = DependencyUpdate::new(&id, "unknown");
                out.installed_version = installed;
                out.installed_lane = recorded_lane;
                out.resolved_lane = resolved_lane;
                out.detail = Some(format!("could not read {manifest_url}: {error}"));
                return out;
            }
        };

        // A machine whose hardware now resolves to a different lane than the one
        // it installed is not "out of date" in the version sense -- the versions
        // are from different artifacts and comparing them says nothing. It still
        // needs a re-install, so it gets its own status rather than being folded
        // into update-available with a misleading version pair.
        let mut status = update_status(
            installed.as_deref(),
            &manifest.version,
            recorded_lane.as_deref(),
            resolved_lane.as_deref(),
            true,
        );

        if status == "update-available" && local_source_newer_than_published(
            marker.upstream_tag.as_deref(), manifest.upstream_tag.as_deref(),
        ) {
            status = "local-newer";
        }

        let mut out = DependencyUpdate::new(&id, status);
        if status == "local-newer" {
            out.detail = Some(format!(
                "Installed llama.cpp {} is newer than the published {} release",
                marker.upstream_tag.as_deref().unwrap_or("unknown"),
                manifest.upstream_tag.as_deref().unwrap_or("unknown"),
            ));
        }
        out.installed_version = installed;
        out.available_version = Some(manifest.version);
        out.installed_lane = recorded_lane;
        out.resolved_lane = resolved_lane;
        out
    })
    .await;

    result.map_err(|error| {
        CommandError::ModelControlFailed(format!("update check panicked: {error}"))
    })
}

/// Installed-state for any component id (manifest- or registry-backed).
#[tauri::command]
pub async fn dependency_state(
    paths: State<'_, CodeDwellerPaths>,
    id: String,
) -> CommandResult<DependencyState> {
    let paths = paths.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let component = registered_dependency(&id)?;
        let (installed, version) = if component.is_voice() {
            (
                voice_ready(&paths, component) || is_installed(&paths, &id),
                installed_version_raw(&paths, &id),
            )
        } else if component.lsp_language().is_some() {
            let update = lsp_update(&paths, component);
            if update.status == "unknown" {
                return Err(CommandError::ModelControlFailed(
                    update.detail.unwrap_or_else(|| "Flint LSP install state could not be verified".into())
                ));
            }
            (
                update.status == "current" || update.status == "update-available",
                update.installed_version,
            )
        } else {
            (is_installed(&paths, &id), installed_version(&paths, &id))
        };
        Ok::<_, CommandError>(DependencyState {
            installed,
            version,
            path: component_dir(&paths, &id).to_string_lossy().to_string(),
            id,
            install_mode: component.install_mode(),
            removable: component.removable(),
        })
    })
    .await
    .map_err(|error| {
        CommandError::ModelControlFailed(format!("dependency state task failed: {error}"))
    })?
}

pub(crate) fn install_voice_component(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    component: ManagedDependency,
) -> CommandResult<()> {
    let id = component.id();
    let _install_lock = VOICE_INSTALL_LOCK.lock().map_err(|_| {
        CommandError::ModelControlFailed("voice installation lock is poisoned".into())
    })?;
    emit_progress(app, &DepInstallProgress::new(id, "resolving"));
    let result = match component {
        ManagedDependency::Parakeet | ManagedDependency::Kokoro => {
            let kind = crate::voice_models::VoiceModelKind::from_engine_id(id)
                .expect("registered voice model");
            let replace = matches!(
                read_marker(paths, id),
                MarkerRead::Current(_) | MarkerRead::Legacy(_)
            );
            crate::voice_models::install_bundle(app, paths, kind, replace)
        }
        ManagedDependency::OmniVoice => {
            if crate::omnivoice_sidecar::worker_running() {
                Err(CommandError::ModelControlFailed(
                    "OmniVoice is running. Stop voice generation before upgrading.".into(),
                ))
            } else {
                crate::omnivoice_sidecar::install(app, paths)
            }
        }
        _ => unreachable!("install_voice_component only called for voice entries"),
    };
    let result = result.and_then(|()| {
        if !voice_ready(paths, component) {
            return Err(CommandError::ModelControlFailed(format!(
                "{id} installer returned success but the engine is not ready"
            )));
        }
        write_installed_marker(paths, id, &voice_recipe_version(component), None)
    });
    match &result {
        Ok(()) => {
            let mut progress = DepInstallProgress::new(id, "ready");
            progress.message = Some(format!("{id} installed and verified"));
            emit_progress(app, &progress);
        }
        Err(error) => {
            let mut progress = DepInstallProgress::new(id, "failed");
            progress.message = Some(format!("{error:?}"));
            emit_progress(app, &progress);
        }
    }
    result
}

fn require_runtime_vendor_terms(component: ManagedDependency, accepted: Option<&str>) -> CommandResult<()> {
    if component == ManagedDependency::LlamaRuntime && !accepted.is_some_and(valid_runtime_digest) {
        return Err(CommandError::ModelControlFailed(
            "Review and accept the applicable third-party runtime license terms before installation. Code Dweller's AGPL rights are unchanged.".into(),
        ));
    }
    Ok(())
}

/// Kick off an install for a registered managed dependency. Returns
/// immediately; watch `deps-install:progress`.
#[tauri::command]
pub fn install_dependency(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    id: String,
    runtime_vendor_terms_accepted_sha256: Option<String>,
) -> CommandResult<()> {
    let component = registered_dependency(&id)?;
    require_runtime_vendor_terms(component, runtime_vendor_terms_accepted_sha256.as_deref())?;
    if component.install_mode() == "reviewed" {
        return Err(CommandError::ModelControlFailed(
            "Flint LSP installation requires the existing operator-reviewed plan/apply flow".into(),
        ));
    }
    let paths = paths.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _ = match component {
            ManagedDependency::LlamaRuntime => {
                install_manifest_component(&app, &paths, ManifestComponent::LlamaRuntime, runtime_vendor_terms_accepted_sha256.as_deref().unwrap_or_default())
            }
            ManagedDependency::MessagingBridge => crate::messaging::install_bridge(&app, &paths),
            ManagedDependency::Parakeet | ManagedDependency::Kokoro | ManagedDependency::OmniVoice => {
                install_voice_component(&app, &paths, component)
            }
            ManagedDependency::LspRust | ManagedDependency::LspPython |
            ManagedDependency::LspTypeScript | ManagedDependency::LspGo => {
                let mut progress = DepInstallProgress::new(component.id(), "failed");
                progress.message = Some(
                    "Flint LSP installation requires a reviewed plan; use the language's Install/Upgrade action".into(),
                );
                emit_progress(&app, &progress);
                Err(CommandError::ModelControlFailed(
                    "Flint LSP install must use the operator-reviewed plan/apply flow".into(),
                ))
            }
        };
    });
    Ok(())
}

/// Remove an installed registered dependency.
#[tauri::command]
pub fn uninstall_dependency(app: AppHandle, paths: State<'_, CodeDwellerPaths>, id: String) -> CommandResult<()> {
    let component = registered_dependency(&id)?;
    if component.is_voice() || component.lsp_language().is_some() {
        return Err(CommandError::ModelControlFailed(
            "This component uses its specialized lifecycle for removal; generic removal is not permitted".into(),
        ));
    }
    if component == ManagedDependency::MessagingBridge {
        return crate::messaging::uninstall_bridge(&app, paths.inner());
    }
    remove_component(paths.inner(), &id)
}

/// The curated attribution list for the Integrations cards.
#[tauri::command]
pub fn dependency_attributions() -> Vec<DepAttribution> {
    ATTRIBUTIONS.to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upstream_provenance_keeps_a_local_v1_build_from_being_offered_v08() {
        assert!(local_source_newer_than_published(Some("v1.0.0"), Some("v0.8.0")));
        assert!(!local_source_newer_than_published(Some("v0.8.0"), Some("v1.0.0")));
        assert!(!local_source_newer_than_published(Some("v1.0.0"), Some("v1.0.0")));
        assert!(!local_source_newer_than_published(None, Some("v0.8.0")));
        assert!(!local_source_newer_than_published(Some("v1.0.0"), None));
        assert!(!local_source_newer_than_published(Some("v1.0.0-rc1"), Some("v0.8.0")));
        assert!(local_source_newer_than_published(Some("b12815"), Some("v0.8.0")));
        assert!(local_source_newer_than_published(Some("b12815"), Some("b12686")));
        assert!(!local_source_newer_than_published(Some("b12686"), Some("b12815")));
        assert!(!local_source_newer_than_published(Some("b11960"), Some("v0.8.0")));
        assert!(local_source_newer_than_published(Some("v0.8.0"), Some("b11959")));
        assert!(local_source_newer_than_published(Some("b12815"), Some("v1.0.0")));
        assert!(!local_source_newer_than_published(Some("b12815"), Some("v2.0.0")));

        let old: InstalledMarker = serde_json::from_str(r#"{"version":"cuda-old"}"#).unwrap();
        assert!(old.upstream_tag.is_none(), "older marker formats must still load");
        let manifest: Manifest = serde_json::from_str(
            r#"{"version":"cuda-v1","upstreamTag":"v1.0.0","files":[]}"#,
        ).unwrap();
        assert_eq!(manifest.upstream_tag.as_deref(), Some("v1.0.0"));
    }

    #[test]
    fn update_status_compares_identities_not_order() {
        // same identity -> nothing to do
        assert_eq!(
            update_status(Some("cuda-99742acec4c6"), "cuda-99742acec4c6", None, None, true),
            "current"
        );

        // different identity -> update, in EITHER direction. These are content
        // hashes, so a rollback is just as much a mismatch as a roll-forward,
        // and an ordered comparison would call the rollback "current".
        assert_eq!(
            update_status(Some("cuda-08f3e4c26773"), "cuda-99742acec4c6", None, None, true),
            "update-available"
        );
        assert_eq!(
            update_status(Some("cuda-99742acec4c6"), "cuda-08f3e4c26773", None, None, true),
            "update-available"
        );

        // an install carrying the pre-lane flat identity is out of date against
        // any lane build -- this is the case every existing user is in today
        assert_eq!(
            update_status(Some("impl-7355456230b7"), "cuda-99742acec4c6", None, None, true),
            "update-available"
        );

        // installed but no readable marker version: reinstalling is recoverable,
        // calling an unidentifiable build "current" is not
        assert_eq!(
            update_status(None, "cuda-99742acec4c6", None, None, true),
            "update-available"
        );
    }

    #[test]
    fn update_status_separates_a_lane_change_from_a_version_change() {
        // hardware now resolves elsewhere: the versions describe different
        // artifacts, so the mismatch is reported as a lane change, not as an
        // update whose version pair would be meaningless
        assert_eq!(
            update_status(
                Some("cuda-99742acec4c6"),
                "vulkan-85b09533cc08",
                Some("cuda"),
                Some("vulkan"),
                true
            ),
            "lane-changed"
        );

        // same lane, same identity -> current, lane awareness changes nothing
        assert_eq!(
            update_status(
                Some("cuda-99742acec4c6"),
                "cuda-99742acec4c6",
                Some("cuda"),
                Some("cuda"),
                true
            ),
            "current"
        );

        // A marker written before the lane was recorded has none. Guessing that
        // absence means "changed" would tell every pre-existing install to
        // reinstall for a lane it may well already be on, so an unknown lane
        // falls through to the version comparison.
        assert_eq!(
            update_status(
                Some("cuda-99742acec4c6"),
                "cuda-99742acec4c6",
                None,
                Some("cuda"),
                true
            ),
            "current"
        );

        // components without lanes ignore the lane fields entirely
        assert_eq!(
            update_status(Some("v1"), "v1", Some("cuda"), Some("vulkan"), false),
            "current"
        );
    }

    #[test]
    fn manifest_component_ids_round_trip() {
        for component in [ManifestComponent::LlamaRuntime] {
            assert_eq!(ManifestComponent::from_id(component.id()), Some(component));
        }
        assert_eq!(ManifestComponent::from_id("messaging-bridge"), None);
    }

    #[test]
    fn managed_dependency_catalog_registers_every_managed_integration() {
        assert_eq!(
            ManagedDependency::from_id("llama-runtime"),
            Some(ManagedDependency::LlamaRuntime)
        );
        assert_eq!(
            ManagedDependency::from_id("messaging-bridge"),
            Some(ManagedDependency::MessagingBridge)
        );
        for component in ManagedDependency::ALL {
            assert_eq!(ManagedDependency::from_id(component.id()), Some(*component));
        }
        assert_eq!(ManagedDependency::ALL.len(), 9);
        assert_eq!(ManagedDependency::LspRust.install_mode(), "reviewed");
        assert_eq!(ManagedDependency::Kokoro.install_mode(), "direct");
        assert!(!ManagedDependency::OmniVoice.removable());
        assert!(ManagedDependency::MessagingBridge.removable());
        assert!(registered_dependency("future-component").is_err());
    }

    #[test]
    fn voice_recipe_is_stable_and_distinguishes_engines() {
        let parakeet = voice_recipe_version(ManagedDependency::Parakeet);
        let kokoro = voice_recipe_version(ManagedDependency::Kokoro);
        let omnivoice = voice_recipe_version(ManagedDependency::OmniVoice);
        assert!(parakeet.starts_with("recipe-"));
        assert_eq!(parakeet, voice_recipe_version(ManagedDependency::Parakeet));
        assert_ne!(parakeet, kokoro);
        assert_ne!(kokoro, omnivoice);
    }

    #[test]
    fn voice_install_receipts_do_not_hide_missing_voice_runtime_files() {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(root.path().join("data"));
        let component = ManagedDependency::Parakeet;
        let absent = voice_update(&paths, component);
        assert_eq!(absent.status, "not-installed");
        write_installed_marker(&paths, component.id(), &voice_recipe_version(component), None).unwrap();
        let broken = voice_update(&paths, component);
        assert_eq!(broken.status, "update-available");
        assert!(broken.detail.unwrap_or_default().contains("incomplete"));
    }

    #[test]
    fn bridge_package_lock_identity_catches_a_dependency_change_with_a_fixed_app_version() {
        let root = tempfile::tempdir().unwrap();
        let bundled = root.path().join("bundled");
        let installed = root.path().join("installed");
        fs::create_dir_all(&bundled).unwrap();
        fs::create_dir_all(&installed).unwrap();
        for dir in [&bundled, &installed] {
            fs::write(dir.join("package.json"), r#"{"version":"0.2.0"}"#).unwrap();
            fs::create_dir_all(dir.join("adapters")).unwrap();
            for name in BRIDGE_IDENTITY_FILES.iter().copied().filter(|name| name.ends_with(".mjs")) {
                fs::write(dir.join(name), b"// unchanged").unwrap();
            }
        }
        fs::write(bundled.join("package-lock.json"), r#"{"packages":{"node_modules/grammy":{"version":"1.46.0"}}}"#).unwrap();
        fs::write(installed.join("package-lock.json"), r#"{"packages":{"node_modules/grammy":{"version":"1.44.0"}}}"#).unwrap();

        let bundled_identity = bridge_package_lock_identity(&bundled).unwrap();
        let installed_identity = bridge_package_lock_identity(&installed).unwrap();
        assert_ne!(bundled_identity, installed_identity);
        assert_eq!(
            update_status(Some(&installed_identity), &bundled_identity, None, None, false),
            "update-available"
        );
    }

    #[test]
    fn bridge_package_lock_identity_matches_when_bundled_and_installed_contents_match() {
        let root = tempfile::tempdir().unwrap();
        let bundled = root.path().join("bundled");
        let installed = root.path().join("installed");
        fs::create_dir_all(&bundled).unwrap();
        fs::create_dir_all(&installed).unwrap();
        for dir in [&bundled, &installed] {
            fs::write(dir.join("package.json"), r#"{"version":"0.2.0"}"#).unwrap();
            fs::write(dir.join("package-lock.json"), r#"{"packages":{"node_modules/grammy":{"version":"1.46.0"}}}"#).unwrap();
            fs::create_dir_all(dir.join("adapters")).unwrap();
            for name in BRIDGE_IDENTITY_FILES.iter().copied().filter(|name| name.ends_with(".mjs")) {
                fs::write(dir.join(name), b"// unchanged").unwrap();
            }
        }

        let identity = bridge_package_lock_identity(&bundled).unwrap();
        assert_eq!(identity, bridge_package_lock_identity(&installed).unwrap());
        assert_eq!(update_status(Some(&identity), &identity, None, None, false), "current");
    }

    #[test]
    fn bridge_identity_detects_code_changes_without_a_package_version_bump() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        fs::create_dir_all(dir.join("adapters")).unwrap();
        for name in BRIDGE_IDENTITY_FILES {
            let bytes = if name.ends_with(".json") { b"{}".as_slice() } else { b"// previous".as_slice() };
            fs::write(dir.join(name), bytes).unwrap();
        }
        let before = bridge_package_lock_identity(dir).unwrap();
        fs::write(dir.join("adapters/telegram.mjs"), b"// updated Telegram adapter").unwrap();
        assert_ne!(before, bridge_package_lock_identity(dir).unwrap());
    }

    #[test]
    fn legacy_markers_remain_valid_but_are_identified_as_legacy() {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(root.path().join("data"));
        let dir = component_dir(&paths, "messaging-bridge");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            marker_path(&paths, "messaging-bridge"),
            r#"{"version":"0.2.0","installedAt":"2026-01-01T00:00:00Z"}"#,
        )
        .unwrap();

        assert!(is_installed(&paths, "messaging-bridge"));
        assert!(matches!(read_marker(&paths, "messaging-bridge"), MarkerRead::Legacy(_)));
        assert_eq!(installed_version_raw(&paths, "messaging-bridge").as_deref(), Some("0.2.0"));
    }

    #[test]
    fn corrupt_markers_are_not_installed() {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(root.path().join("data"));
        let dir = component_dir(&paths, "messaging-bridge");
        fs::create_dir_all(&dir).unwrap();
        fs::write(marker_path(&paths, "messaging-bridge"), b"not-json").unwrap();

        assert!(!is_installed(&paths, "messaging-bridge"));
        assert!(matches!(read_marker(&paths, "messaging-bridge"), MarkerRead::Corrupt(_)));
    }

    #[test]
    fn a_manifest_provided_llama_source_license_is_never_overwritten() {
        let root = tempfile::tempdir().unwrap();
        let license = root.path().join("LICENSE.llama.cpp.txt");
        fs::write(&license, "Manifest-provided license and attribution").unwrap();
        super::ensure_llama_license_notice(root.path()).unwrap();
        assert_eq!(
            fs::read_to_string(&license).unwrap(),
            "Manifest-provided license and attribution"
        );

        // Legacy manifests without a licence still meet the MIT notice
        // requirement; the fallback must not assert a specific upstream version.
        fs::remove_file(&license).unwrap();
        super::ensure_llama_license_notice(root.path()).unwrap();
        assert_eq!(fs::read_to_string(&license).unwrap(), super::LLAMA_CPP_LICENSE_NOTICE);
    }

    #[test]
    fn safe_join_rejects_traversal() {
        let base = Path::new("/tmp/deps/x");
        assert!(safe_join(base, "ggml-cuda.dll").is_ok());
        assert!(safe_join(base, "sub/dir/file.dll").is_ok());
        assert!(safe_join(base, "../escape.dll").is_err());
        assert!(safe_join(base, "/abs/escape.dll").is_err());
    }

    #[test]
    fn hex_lower_pads_bytes() {
        assert_eq!(hex_lower(&[0x00, 0x0f, 0xa0, 0xff]), "000fa0ff");
    }

    #[test]
    fn component_identity_is_frozen_and_excludes_the_marker() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        fs::write(dir.join("a.txt"), b"hello").unwrap();
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("sub").join("b.txt"), b"world").unwrap();

        let files = component_files(dir).unwrap();
        assert_eq!(
            files.iter().map(|f| f.rel.as_str()).collect::<Vec<_>>(),
            ["a.txt", "sub/b.txt"]
        );

        // Pinned. Every installed marker on disk records an identity under this
        // exact byte layout, so a change here would report every working install
        // as modified.
        let identity = hash_component_files(&files).unwrap();
        assert_eq!(
            identity,
            "af9f5d0069c2894abe8374be631e0a10e05d2c8230298f39528de4358dbe334f"
        );

        // The marker is written after hashing, so it can never shift the
        // identity it records.
        fs::write(dir.join(MARKER_NAME), b"{}").unwrap();
        assert_eq!(
            hash_component_files(&component_files(dir).unwrap()).unwrap(),
            identity
        );
    }

    #[test]
    fn a_swapped_file_moves_the_stamp_so_the_cache_cannot_serve_a_stale_identity() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        fs::write(dir.join("ggml-cuda.dll"), b"the original build").unwrap();

        let before = component_files(dir).unwrap();
        let stamp_before = component_file_stamp(&before);
        let identity_before = hash_component_files(&before).unwrap();

        // Stable input, stable stamp -- otherwise the cache would never hit and
        // the panel would keep paying for the full hash.
        assert_eq!(
            component_file_stamp(&component_files(dir).unwrap()),
            stamp_before
        );

        // A swapped backend DLL is precisely what the composite identity was
        // introduced to catch, after ~20 ggml-cuda.dll builds were staged
        // against a single-file check that reported "verified" throughout.
        fs::write(dir.join("ggml-cuda.dll"), b"a deliberately different build").unwrap();
        let after = component_files(dir).unwrap();
        assert_ne!(component_file_stamp(&after), stamp_before);
        assert_ne!(hash_component_files(&after).unwrap(), identity_before);
    }

    #[test]
    fn runtime_install_requires_explicit_vendor_terms_acceptance() {
        for accepted in [None, Some("false"), Some("a")] {
            assert!(require_runtime_vendor_terms(ManagedDependency::LlamaRuntime, accepted).is_err());
            assert!(require_runtime_vendor_terms(ManagedDependency::MessagingBridge, accepted).is_ok());
            assert!(require_runtime_vendor_terms(ManagedDependency::Parakeet, accepted).is_ok());
            assert!(require_runtime_vendor_terms(ManagedDependency::LspRust, accepted).is_ok());
        }
        assert!(require_runtime_vendor_terms(ManagedDependency::LlamaRuntime, Some(&"a".repeat(64))).is_ok());
    }

    #[test]
    fn runtime_transfer_scope_and_terms_are_exact() {
        let hash = "a".repeat(64);
        let version = "cuda-0123456789ab";
        let make = |url: &str| Manifest {
            version: version.into(), upstream_tag: Some("v1.1.1".into()),
            files: vec![ManifestFile { url: Some(url.into()), sha256: hash.clone(),
                dest: Some("llama/cuda/cudart64_13.dll".into()), archive: None, parts: None }],
        };
        let url = format!("{RUNTIME_DOWNLOAD_ORIGIN}/llama/cuda/{version}/cudart64_13.dll");
        assert!(validate_runtime_transfer_urls(&make(&url), "cuda").is_ok());
        for bad in [url.replace("dl.agenticcaveman.com", "example.com"),
            format!("{url}?accepted=true"), url.replace(version, "cuda-aaaaaaaaaaaa"),
            url.replace("/cuda/", "/sycl/"), url.replace("https:", "http:")] {
            assert!(validate_runtime_transfer_urls(&make(&bad), "cuda").is_err());
        }
        let terms = RuntimeDownloadTerms { document: RuntimeTermsDocument {
            schema: 1, agreement_version: "test".into(), lane: "cuda".into(), version: version.into(),
            manifest_sha256: hash.clone(), agreement: "fixture".into(), notice_links: vec![],
        }, acceptance_sha256: hash.clone() };
        assert!(check_reviewed_runtime_terms(&hash, &terms).is_ok());
        assert!(check_reviewed_runtime_terms(&"b".repeat(64), &terms).is_err());
    }

    #[test]
    fn runtime_attributions_distinguish_each_vendor_from_mit() {
        let runtime: Vec<_> = ATTRIBUTIONS.iter().filter(|entry| entry.component == "llama-runtime").collect();
        assert_eq!(runtime.len(), 6);
        assert_eq!(runtime.iter().filter(|entry| entry.license == "MIT").count(), 1);
        for vendor in ["NVIDIA", "AMD", "Intel", "Microsoft", "LLVM"] {
            assert!(runtime.iter().any(|entry| entry.name.starts_with(vendor)));
        }
    }

    #[test]
    fn every_attribution_has_links() {
        for entry in ATTRIBUTIONS {
            assert!(
                entry.repo_url.starts_with("http"),
                "{} missing repo",
                entry.name
            );
            assert!(!entry.author.is_empty());
        }
    }
}
