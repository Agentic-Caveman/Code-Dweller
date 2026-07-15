//! Unified opt-in dependency install manager.
//!
//! Fresh Code Dweller installs ship **logic only**. Every heavy dependency is
//! installed on demand into `data_root/deps/<component>/` when the user opts in
//! from an Integrations card. Two backends feed this one manager:
//!
//! 1. **Manifest download** (this module) — for artifacts Code Dweller must
//!    self-host because they have no canonical registry: the patched llama.cpp
//!    build and chrome-headless. A JSON manifest at a pinned URL lists each file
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
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, State};

pub const DEPS_INSTALL_PROGRESS_EVENT: &str = "deps-install:progress";

const DOWNLOAD_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) CodeDweller/0.1 (+deps-install)";

/// The self-hosted, manifest-driven components. Registry-installed dependencies
/// (messaging-bridge, omnivoice) are NOT here — they own their install command —
/// but they share the marker/state/attribution surface below.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManifestComponent {
    LlamaRuntime,
    ChromeHeadless,
}

impl ManifestComponent {
    pub fn id(self) -> &'static str {
        match self {
            Self::LlamaRuntime => "llama-runtime",
            Self::ChromeHeadless => "chrome-headless",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "llama-runtime" => Some(Self::LlamaRuntime),
            "chrome-headless" => Some(Self::ChromeHeadless),
            _ => None,
        }
    }

    /// Pinned manifest URL on the self-hosted R2 bucket
    /// (`dl.agenticcaveman.com`, bucket `codedweller-downloads`). The bucket is
    /// live; the llama/chrome objects are uploaded as a separate step (see the
    /// opt-in-install plan §5) — the install flow reads the manifest at runtime,
    /// so no app rebuild is needed when the content lands.
    fn manifest_url(self) -> &'static str {
        match self {
            Self::LlamaRuntime => "https://dl.agenticcaveman.com/llama/manifest.json",
            Self::ChromeHeadless => "https://dl.agenticcaveman.com/chrome/manifest.json",
        }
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
    installed_at: String,
}

fn marker_path(paths: &CodeDwellerPaths, id: &str) -> PathBuf {
    component_dir(paths, id).join(MARKER_NAME)
}

/// Write the installed marker. Registry installers (bridge/omnivoice) call this
/// so their components report state through the same `dependency_state` command.
pub fn write_installed_marker(
    paths: &CodeDwellerPaths,
    id: &str,
    version: &str,
) -> CommandResult<()> {
    let marker = InstalledMarker {
        version: version.to_string(),
        installed_at: chrono::Utc::now().to_rfc3339(),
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

pub fn is_installed(paths: &CodeDwellerPaths, id: &str) -> bool {
    marker_path(paths, id).is_file()
}

pub fn installed_version(paths: &CodeDwellerPaths, id: &str) -> Option<String> {
    let raw = fs::read_to_string(marker_path(paths, id)).ok()?;
    serde_json::from_str::<InstalledMarker>(&raw)
        .ok()
        .map(|m| m.version)
}

/// Remove a component's directory entirely (uninstall / repair prelude).
pub fn remove_component(paths: &CodeDwellerPaths, id: &str) -> CommandResult<()> {
    let dir = component_dir(paths, id);
    if dir.exists() {
        fs::remove_dir_all(&dir).map_err(io_error)?;
    }
    Ok(())
}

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

pub fn install_manifest_component(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    component: ManifestComponent,
) -> CommandResult<()> {
    let result = install_manifest_inner(app, paths, component);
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
) -> CommandResult<()> {
    let id = component.id();
    emit_progress(app, &DepInstallProgress::new(id, "resolving"));

    let client = reqwest::blocking::Client::builder()
        .user_agent(DOWNLOAD_USER_AGENT)
        .timeout(Duration::from_secs(60 * 60))
        .build()
        .map_err(|error| CommandError::ModelControlFailed(format!("deps http client: {error}")))?;

    let manifest: Manifest = client
        .get(component.manifest_url())
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .map_err(|error| {
            CommandError::ModelControlFailed(format!(
                "could not fetch install manifest for {id}: {error}"
            ))
        })?
        .json()
        .map_err(|error| {
            CommandError::ModelControlFailed(format!(
                "install manifest for {id} was invalid: {error}"
            ))
        })?;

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
                download_parts_and_hash(app, &client, id, parts, &partial, &label)?
            }
            (_, Some(url)) => download_and_hash(app, &client, id, url, &partial, &label)?,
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

    // Every on-disk copy of the patched llama.cpp build carries its MIT notice,
    // so the R2 bundle itself can stay a bare file host.
    if matches!(component, ManifestComponent::LlamaRuntime) {
        fs::write(dir.join("LICENSE.llama.cpp.txt"), LLAMA_CPP_LICENSE_NOTICE).map_err(io_error)?;
    }

    write_installed_marker(paths, id, &manifest.version)?;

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
) -> CommandResult<String> {
    let mut response = client
        .get(url)
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .map_err(|error| {
            CommandError::ModelControlFailed(format!("download failed for {label}: {error}"))
        })?;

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
            .send()
            .and_then(reqwest::blocking::Response::error_for_status)
            .map_err(|error| {
                CommandError::ModelControlFailed(format!(
                    "download failed for {label} part {index}: {error}"
                ))
            })?;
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

/// Written next to the installed llama runtime DLLs. These binaries are a
/// patched llama.cpp build (see `src-tauri/patches/`), distributed under MIT.
const LLAMA_CPP_LICENSE_NOTICE: &str = "\
This directory contains a patched build of llama.cpp
(https://github.com/ggml-org/llama.cpp), base build b9660, modified with the
Code Dweller KV-cache-reuse patch (published in the Code Dweller repository
at src-tauri/patches/llama-kv-cache-reuse.patch).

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
        author: "ggml-org + Code Dweller KV-cache patch",
        repo_url: "https://github.com/ggml-org/llama.cpp",
        sponsor_url: None,
        source_kind: "self-hosted",
        license: "MIT",
    },
    DepAttribution {
        component: "chrome-headless",
        name: "chrome-headless-shell",
        author: "The Chromium Authors",
        repo_url: "https://github.com/chromium/chromium",
        sponsor_url: None,
        source_kind: "self-hosted",
        license: "BSD-3-Clause",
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
}

/// Installed-state for any component id (manifest- or registry-backed).
#[tauri::command]
pub fn dependency_state(paths: State<'_, CodeDwellerPaths>, id: String) -> DependencyState {
    let paths = paths.inner();
    DependencyState {
        installed: is_installed(paths, &id),
        version: installed_version(paths, &id),
        path: component_dir(paths, &id).to_string_lossy().to_string(),
        id,
    }
}

/// Kick off a manifest-backed install (llama-runtime / chrome-headless).
/// Registry-backed components (messaging-bridge, omnivoice) have their own
/// install commands. Returns immediately; watch `deps-install:progress`.
#[tauri::command]
pub fn install_dependency(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    id: String,
) -> CommandResult<()> {
    let component = ManifestComponent::from_id(&id).ok_or_else(|| {
        CommandError::ModelControlFailed(format!(
            "'{id}' is not a manifest-installed dependency (registry components install via their own card)"
        ))
    })?;
    let paths = paths.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _ = install_manifest_component(&app, &paths, component);
    });
    Ok(())
}

/// Remove an installed dependency (any component id).
#[tauri::command]
pub fn uninstall_dependency(paths: State<'_, CodeDwellerPaths>, id: String) -> CommandResult<()> {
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
    fn manifest_component_ids_round_trip() {
        for component in [
            ManifestComponent::LlamaRuntime,
            ManifestComponent::ChromeHeadless,
        ] {
            assert_eq!(ManifestComponent::from_id(component.id()), Some(component));
        }
        assert_eq!(ManifestComponent::from_id("messaging-bridge"), None);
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
