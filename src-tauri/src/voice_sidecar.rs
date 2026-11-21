//! Install-on-demand sherpa-onnx runtime and Code Dweller voice worker client.
//!
//! The base app never links sherpa-onnx. A small first-party helper is bundled
//! with Code Dweller, while the platform-native sherpa libraries are downloaded
//! from k2-fsa only when the user installs Parakeet or Kokoro. The helper talks
//! to this module over newline-delimited JSON on stdio.

use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
    voice_models::{KokoroFiles, ParakeetFiles, VoiceInstallProgress, VoiceModelKind, VOICE_INSTALL_PROGRESS_EVENT},
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager};

pub const SHERPA_VERSION: &str = "1.13.6";
const MARKER_NAME: &str = "runtime.json";
const HELPER_BASENAME: &str = "codedweller-voice-runtime";
const DOWNLOAD_USER_AGENT: &str =
    "Mozilla/5.0 CodeDweller/0.1 (+voice-runtime; https://agenticcaveman.com/)";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RuntimeMarker {
    version: String,
    archive_sha256: String,
    archive_name: String,
}

#[derive(Debug, Clone, Copy)]
struct RuntimeAsset {
    archive_name: &'static str,
    sha256: &'static str,
}

impl RuntimeAsset {
    fn url(self) -> String {
        format!(
            "https://github.com/k2-fsa/sherpa-onnx/releases/download/v{SHERPA_VERSION}/{}",
            self.archive_name
        )
    }
}

fn runtime_asset() -> Result<RuntimeAsset, String> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Ok(RuntimeAsset {
            archive_name: "sherpa-onnx-v1.13.6-win-x64-shared-MT-Release-lib.tar.bz2",
            sha256: "e539a6859e67faf6450473c4a3e0b1a6674b9f45df63c1483dbe8dca3a04f222",
        }),
        ("linux", "x86_64") => Ok(RuntimeAsset {
            archive_name: "sherpa-onnx-v1.13.6-linux-x64-shared-lib.tar.bz2",
            sha256: "bbeb203da0f69e37235b50e168d61d1f64ad2de256490cc64ed5535957415a97",
        }),
        ("linux", "aarch64") => Ok(RuntimeAsset {
            archive_name: "sherpa-onnx-v1.13.6-linux-aarch64-shared-cpu-lib.tar.bz2",
            sha256: "3575bde0543da12fc626c814c14287455f70a22b72caa483c7398d5f20f4cb12",
        }),
        ("macos", "x86_64") => Ok(RuntimeAsset {
            archive_name: "sherpa-onnx-v1.13.6-osx-x64-shared-lib.tar.bz2",
            sha256: "dbe7e7aa269f742efec7366d5c4d8020cc32fc833023b9b87e5d6282d70a62b8",
        }),
        ("macos", "aarch64") => Ok(RuntimeAsset {
            archive_name: "sherpa-onnx-v1.13.6-osx-arm64-shared-lib.tar.bz2",
            sha256: "d628e43aed6b719be163549876f41c909b75df26b8f439a5af69de03896bc6f5",
        }),
        (os, arch) => Err(format!(
            "sherpa-onnx {SHERPA_VERSION} has no Code Dweller runtime mapping for {os}/{arch}"
        )),
    }
}

/// Stable install identity: change only when the pinned native runtime
/// artifact changes, not on unrelated source edits or test additions.
pub(crate) fn desired_runtime_recipe() -> Result<String, String> {
    let asset = runtime_asset()?;
    Ok(format!("{SHERPA_VERSION}:{}:{}", asset.archive_name, asset.sha256))
}

pub fn runtime_root(paths: &CodeDwellerPaths) -> PathBuf {
    paths
        .data_root
        .join("voice")
        .join("runtime")
        .join(format!("sherpa-onnx-{SHERPA_VERSION}"))
}

fn runtime_lib_dir(paths: &CodeDwellerPaths) -> PathBuf {
    runtime_root(paths).join("lib")
}

/// Directory the OS loader must see first for the sherpa/onnx native pair.
///
/// Windows searches the executable directory before PATH and even before many
/// caller-supplied search locations. Windows 11 itself ships an
/// `onnxruntime.dll` in System32 (currently 1.17.x on the dev machine), so
/// keeping our pinned 1.27.x runtime only under `lib/` lets the system DLL win
/// and sherpa aborts with "requested API version 27 ... only 17 supported".
/// Put the native DLLs beside the helper on Windows; Unix keeps the conventional
/// `lib/` layout and uses LD_LIBRARY_PATH / DYLD_LIBRARY_PATH.
fn runtime_native_dir(paths: &CodeDwellerPaths) -> PathBuf {
    if cfg!(windows) {
        runtime_root(paths)
    } else {
        runtime_lib_dir(paths)
    }
}

fn helper_filename() -> &'static str {
    if cfg!(windows) {
        "codedweller-voice-runtime.exe"
    } else {
        HELPER_BASENAME
    }
}

fn installed_helper(paths: &CodeDwellerPaths) -> PathBuf {
    runtime_root(paths).join(helper_filename())
}

static HELPER_SOURCE: OnceLock<PathBuf> = OnceLock::new();

/// Remember where this build's first-party helper was packaged. No native
/// sherpa library is required merely to resolve or copy this file.
pub fn configure_helper(app: &AppHandle) {
    if HELPER_SOURCE.get().is_some() {
        return;
    }
    let name = helper_filename();
    let mut candidates = Vec::new();
    if let Ok(path) = std::env::var("CODE_DWELLER_VOICE_HELPER") {
        candidates.push(PathBuf::from(path));
    }
    if let Ok(resource_dir) = app.path().resource_dir() {
        candidates.push(resource_dir.join("resources").join("voice-runtime").join(name));
        candidates.push(resource_dir.join("voice-runtime").join(name));
    }
    candidates.push(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("resources")
            .join("voice-runtime")
            .join(name),
    );
    if let Some(path) = candidates.into_iter().find(|path| path.is_file()) {
        let _ = HELPER_SOURCE.set(path);
    }
}

pub fn is_installed(paths: &CodeDwellerPaths) -> bool {
    let asset = match runtime_asset() {
        Ok(asset) => asset,
        Err(_) => return false,
    };
    let marker = match fs::read(runtime_root(paths).join(MARKER_NAME))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<RuntimeMarker>(&bytes).ok())
    {
        Some(marker) => marker,
        None => return false,
    };
    marker.version == SHERPA_VERSION
        && marker.archive_name == asset.archive_name
        && marker.archive_sha256.eq_ignore_ascii_case(asset.sha256)
        && native_libraries_present(&runtime_native_dir(paths))
}

fn native_libraries_present(lib_dir: &Path) -> bool {
    let names = match fs::read_dir(lib_dir) {
        Ok(entries) => entries
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_ascii_lowercase())
            .collect::<Vec<_>>(),
        Err(_) => return false,
    };
    let has_sherpa = names
        .iter()
        .any(|name| name.contains("sherpa-onnx-c-api"));
    let has_onnx = names.iter().any(|name| name.contains("onnxruntime"));
    has_sherpa && has_onnx
}

fn emit_progress(
    app: &AppHandle,
    kind: VoiceModelKind,
    phase: &str,
    downloaded_bytes: u64,
    total_bytes: Option<u64>,
    message: Option<String>,
) {
    let _ = app.emit(
        VOICE_INSTALL_PROGRESS_EVENT,
        VoiceInstallProgress {
            engine: kind.engine_id().to_string(),
            phase: phase.to_string(),
            downloaded_bytes,
            total_bytes,
            message,
        },
    );
}

/// Ensure the shared sherpa native runtime exists. This is intentionally called
/// from the Parakeet/Kokoro install path, never from app startup or Cargo.
pub fn install(app: &AppHandle, paths: &CodeDwellerPaths, kind: VoiceModelKind) -> CommandResult<()> {
    configure_helper(app);
    repair_legacy_windows_layout(paths).map_err(CommandError::ModelControlFailed)?;
    if is_installed(paths) {
        ensure_helper_current(paths).map_err(CommandError::ModelControlFailed)?;
        return Ok(());
    }

    let asset = runtime_asset().map_err(CommandError::ModelControlFailed)?;
    reset_worker();
    emit_progress(
        app,
        kind,
        "resolving",
        0,
        None,
        Some(format!("Preparing sherpa-onnx {SHERPA_VERSION} runtime from k2-fsa…")),
    );

    let voice_root = paths.data_root.join("voice");
    fs::create_dir_all(&voice_root).map_err(io_error)?;
    let staging = tempfile::Builder::new()
        .prefix("sherpa-runtime-")
        .tempdir_in(&voice_root)
        .map_err(io_error)?;
    let archive_path = staging.path().join(asset.archive_name);
    download_runtime_archive(app, kind, asset, &archive_path)?;

    emit_progress(
        app,
        kind,
        "unpacking",
        0,
        None,
        Some(format!("Installing sherpa-onnx {SHERPA_VERSION} runtime…")),
    );
    let unpack_root = staging.path().join("unpacked");
    fs::create_dir_all(&unpack_root).map_err(io_error)?;
    unpack_tar_bz2(&archive_path, &unpack_root)?;
    let source_lib = find_runtime_lib_dir(&unpack_root).ok_or_else(|| {
        CommandError::ModelControlFailed(format!(
            "{} did not contain the expected sherpa lib directory",
            asset.archive_name
        ))
    })?;

    let root = runtime_root(paths);
    if root.exists() {
        fs::remove_dir_all(&root).map_err(io_error)?;
    }
    let native_dir = runtime_native_dir(paths);
    fs::create_dir_all(&native_dir).map_err(io_error)?;
    copy_runtime_libraries(&source_lib, &native_dir)?;
    if !native_libraries_present(&native_dir) {
        let _ = fs::remove_dir_all(&root);
        return Err(CommandError::ModelControlFailed(
            "sherpa runtime unpacked but required native libraries were not found".to_string(),
        ));
    }
    ensure_helper_current(paths).map_err(CommandError::ModelControlFailed)?;

    let marker = RuntimeMarker {
        version: SHERPA_VERSION.to_string(),
        archive_sha256: asset.sha256.to_string(),
        archive_name: asset.archive_name.to_string(),
    };
    fs::write(
        root.join(MARKER_NAME),
        serde_json::to_vec_pretty(&marker).map_err(|error| {
            CommandError::ModelControlFailed(format!("serialize sherpa runtime marker: {error}"))
        })?,
    )
    .map_err(io_error)?;

    ping(paths).map_err(|error| {
        let _ = fs::remove_file(root.join(MARKER_NAME));
        CommandError::ModelControlFailed(format!("verify sherpa voice runtime: {error}"))
    })?;
    Ok(())
}

fn download_runtime_archive(
    app: &AppHandle,
    kind: VoiceModelKind,
    asset: RuntimeAsset,
    destination: &Path,
) -> CommandResult<()> {
    let client = reqwest::blocking::Client::builder()
        .user_agent(DOWNLOAD_USER_AGENT)
        .timeout(Duration::from_secs(60 * 30))
        .build()
        .map_err(|error| CommandError::ModelControlFailed(format!("voice runtime client: {error}")))?;
    let url = asset.url();
    let mut response = client
        .get(&url)
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .map_err(|error| {
            CommandError::ModelControlFailed(format!(
                "download sherpa-onnx runtime from k2-fsa failed: {error}"
            ))
        })?;
    let total = response.content_length();
    let mut file = fs::File::create(destination).map_err(io_error)?;
    let mut hasher = Sha256::new();
    let mut downloaded = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    let mut last_emit = Instant::now();
    loop {
        let read = response.read(&mut buffer).map_err(io_error)?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read]).map_err(io_error)?;
        hasher.update(&buffer[..read]);
        downloaded += read as u64;
        if last_emit.elapsed() >= Duration::from_millis(200) {
            last_emit = Instant::now();
            emit_progress(
                app,
                kind,
                "downloading",
                downloaded,
                total,
                Some(format!("Downloading sherpa-onnx {SHERPA_VERSION} from k2-fsa…")),
            );
        }
    }
    emit_progress(
        app,
        kind,
        "downloading",
        downloaded,
        total,
        Some(format!("Downloaded sherpa-onnx {SHERPA_VERSION} runtime.")),
    );
    let actual = hex_lower(&hasher.finalize());
    if !actual.eq_ignore_ascii_case(asset.sha256) {
        let _ = fs::remove_file(destination);
        return Err(CommandError::ModelControlFailed(format!(
            "sherpa runtime checksum mismatch: expected {}, downloaded {actual}",
            asset.sha256
        )));
    }
    Ok(())
}

fn unpack_tar_bz2(archive_path: &Path, destination: &Path) -> CommandResult<()> {
    let file = fs::File::open(archive_path).map_err(io_error)?;
    let decoder = bzip2::read::BzDecoder::new(file);
    let mut archive = tar::Archive::new(decoder);
    for entry in archive.entries().map_err(io_error)? {
        let mut entry = entry.map_err(io_error)?;
        let path = entry.path().map_err(io_error)?.into_owned();
        if path.components().any(|component| {
            matches!(
                component,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        }) {
            return Err(CommandError::ModelControlFailed(format!(
                "refusing unsafe path in sherpa archive: {}",
                path.display()
            )));
        }
        entry.unpack_in(destination).map_err(io_error)?;
    }
    Ok(())
}

fn find_runtime_lib_dir(root: &Path) -> Option<PathBuf> {
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        if dir.file_name().is_some_and(|name| name == "lib") && native_libraries_present(&dir) {
            return Some(dir);
        }
        for entry in fs::read_dir(&dir).ok()?.flatten() {
            if entry.file_type().ok()?.is_dir() {
                pending.push(entry.path());
            }
        }
    }
    None
}

fn copy_runtime_libraries(source: &Path, destination: &Path) -> CommandResult<()> {
    for entry in fs::read_dir(source).map_err(io_error)? {
        let entry = entry.map_err(io_error)?;
        let file_type = entry.file_type().map_err(io_error)?;
        if !(file_type.is_file() || file_type.is_symlink()) {
            continue;
        }
        let name = entry.file_name();
        fs::copy(entry.path(), destination.join(name)).map_err(io_error)?;
    }
    Ok(())
}

fn repair_legacy_windows_layout(paths: &CodeDwellerPaths) -> Result<(), String> {
    if !cfg!(windows) {
        return Ok(());
    }
    let root = runtime_root(paths);
    let legacy = runtime_lib_dir(paths);
    if native_libraries_present(&root) || !native_libraries_present(&legacy) {
        return Ok(());
    }
    fs::create_dir_all(&root)
        .map_err(|error| format!("create voice runtime directory: {error}"))?;
    for entry in fs::read_dir(&legacy)
        .map_err(|error| format!("read legacy voice runtime directory: {error}"))?
    {
        let entry = entry.map_err(|error| format!("read legacy voice runtime entry: {error}"))?;
        let file_type = entry
            .file_type()
            .map_err(|error| format!("inspect legacy voice runtime entry: {error}"))?;
        if !(file_type.is_file() || file_type.is_symlink()) {
            continue;
        }
        fs::copy(entry.path(), root.join(entry.file_name()))
            .map_err(|error| format!("migrate voice runtime library: {error}"))?;
    }
    Ok(())
}

fn helper_source() -> Result<PathBuf, String> {
    HELPER_SOURCE
        .get()
        .filter(|path| path.is_file())
        .cloned()
        .ok_or_else(|| {
            "Code Dweller voice helper is missing from this build; rebuild the app so resources/voice-runtime is populated"
                .to_string()
        })
}

fn ensure_helper_current(paths: &CodeDwellerPaths) -> Result<PathBuf, String> {
    let source = helper_source()?;
    let destination = installed_helper(paths);
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("create voice runtime dir: {error}"))?;
    }
    let needs_copy = match (sha256_file(&source), sha256_file(&destination)) {
        (Ok(source_sha), Ok(destination_sha)) => source_sha != destination_sha,
        (Ok(_), Err(_)) => true,
        (Err(error), _) => return Err(error),
    };
    if needs_copy {
        fs::copy(&source, &destination)
            .map_err(|error| format!("copy Code Dweller voice helper: {error}"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut permissions = fs::metadata(&destination)
                .map_err(|error| format!("voice helper metadata: {error}"))?
                .permissions();
            permissions.set_mode(0o755);
            fs::set_permissions(&destination, permissions)
                .map_err(|error| format!("make voice helper executable: {error}"))?;
        }
    }
    Ok(destination)
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file = fs::File::open(path).map_err(|error| format!("open {}: {error}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("read {}: {error}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex_lower(&hasher.finalize()))
}

fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn io_error(error: std::io::Error) -> CommandError {
    CommandError::ModelControlFailed(error.to_string())
}

#[derive(Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Request<'a> {
    Ping,
    Transcribe {
        #[serde(rename = "sampleRate")]
        sample_rate: u32,
        #[serde(rename = "samplesF32Base64")]
        samples_f32_base64: String,
        model: ParakeetRequest<'a>,
    },
    Synthesize {
        text: &'a str,
        voice: &'a str,
        speed: f32,
        model: KokoroRequest<'a>,
    },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ParakeetRequest<'a> {
    encoder: &'a str,
    decoder: &'a str,
    joiner: &'a str,
    tokens: &'a str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct KokoroRequest<'a> {
    model: &'a str,
    voices: &'a str,
    tokens: &'a str,
    data_dir: &'a str,
    dict_dir: &'a str,
    lexicon: &'a str,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Response {
    ok: bool,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    sample_rate: Option<u32>,
    #[serde(default)]
    samples_f32_base64: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

struct WorkerHandle {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

static WORKER: Mutex<Option<WorkerHandle>> = Mutex::new(None);

fn reset_worker() {
    if let Ok(mut guard) = WORKER.lock() {
        if let Some(mut worker) = guard.take() {
            let _ = worker.child.kill();
            let _ = worker.child.wait();
        }
    }
}

fn ensure_worker<'a>(
    guard: &'a mut Option<WorkerHandle>,
    paths: &CodeDwellerPaths,
) -> Result<&'a mut WorkerHandle, String> {
    let dead = match guard.as_mut() {
        Some(worker) => worker.child.try_wait().map_err(|error| format!("voice worker status: {error}"))?.is_some(),
        None => true,
    };
    if dead {
        *guard = None;
    }
    if guard.is_none() {
        if !is_installed(paths) {
            return Err("Local Voice runtime is not installed. Use Install on Parakeet or Kokoro first.".to_string());
        }
        let helper = ensure_helper_current(paths)?;
        let lib_dir = runtime_native_dir(paths);
        let log_path = runtime_root(paths).join("voice-runtime.log");
        let stderr = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .map_err(|error| format!("open voice runtime log: {error}"))?;
        let mut command = Command::new(helper);
        crate::windows_spawn::mark_no_window(&mut command);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(stderr));
        prepend_loader_path(&mut command, &lib_dir);
        let mut child = command
            .spawn()
            .map_err(|error| format!("start Code Dweller voice runtime: {error}"))?;
        let stdin = child.stdin.take().ok_or("voice runtime stdin unavailable")?;
        let stdout = child.stdout.take().ok_or("voice runtime stdout unavailable")?;
        *guard = Some(WorkerHandle {
            child,
            stdin,
            stdout: BufReader::new(stdout),
        });
    }
    guard.as_mut().ok_or_else(|| "voice runtime unavailable".to_string())
}

fn prepend_loader_path(command: &mut Command, lib_dir: &Path) {
    let lib = lib_dir.to_string_lossy();
    if cfg!(windows) {
        let existing = std::env::var("PATH").unwrap_or_default();
        command.env("PATH", format!("{lib};{existing}"));
    } else if cfg!(target_os = "macos") {
        let existing = std::env::var("DYLD_LIBRARY_PATH").unwrap_or_default();
        command.env("DYLD_LIBRARY_PATH", join_loader_path(&lib, &existing));
    } else {
        let existing = std::env::var("LD_LIBRARY_PATH").unwrap_or_default();
        command.env("LD_LIBRARY_PATH", join_loader_path(&lib, &existing));
    }
}

fn join_loader_path(prefix: &str, existing: &str) -> String {
    if existing.is_empty() {
        prefix.to_string()
    } else {
        format!("{prefix}:{existing}")
    }
}

fn request(paths: &CodeDwellerPaths, request: &Request<'_>) -> Result<Response, String> {
    let body = serde_json::to_string(request).map_err(|error| format!("encode voice request: {error}"))?;
    let mut last_error = None;
    for _attempt in 0..2 {
        let mut guard = WORKER.lock().map_err(|_| "voice runtime slot poisoned".to_string())?;
        let worker = ensure_worker(&mut guard, paths)?;
        let outcome = (|| -> Result<Response, String> {
            worker
                .stdin
                .write_all(body.as_bytes())
                .and_then(|_| worker.stdin.write_all(b"\n"))
                .and_then(|_| worker.stdin.flush())
                .map_err(|error| format!("write voice request: {error}"))?;
            let mut line = String::new();
            let read = worker
                .stdout
                .read_line(&mut line)
                .map_err(|error| format!("read voice response: {error}"))?;
            if read == 0 {
                return Err("voice runtime exited without a response".to_string());
            }
            serde_json::from_str(line.trim_end())
                .map_err(|error| format!("decode voice response: {error}"))
        })();
        match outcome {
            Ok(response) if response.ok => return Ok(response),
            Ok(response) => return Err(response.error.unwrap_or_else(|| "voice runtime request failed".to_string())),
            Err(error) => {
                last_error = Some(error);
                if let Some(mut worker) = guard.take() {
                    let _ = worker.child.kill();
                    let _ = worker.child.wait();
                }
            }
        }
    }
    Err(last_error.unwrap_or_else(|| "voice runtime request failed".to_string()))
}

pub fn ping(paths: &CodeDwellerPaths) -> Result<(), String> {
    let response = request(paths, &Request::Ping)?;
    if response.kind.as_deref() == Some("pong") {
        Ok(())
    } else {
        Err("voice runtime returned an invalid health response".to_string())
    }
}

pub fn transcribe(
    paths: &CodeDwellerPaths,
    files: &ParakeetFiles,
    sample_rate: u32,
    samples: &[f32],
) -> Result<String, String> {
    let encoder = files.encoder.to_string_lossy();
    let decoder = files.decoder.to_string_lossy();
    let joiner = files.joiner.to_string_lossy();
    let tokens = files.tokens.to_string_lossy();
    let response = request(
        paths,
        &Request::Transcribe {
            sample_rate,
            samples_f32_base64: encode_f32(samples),
            model: ParakeetRequest {
                encoder: &encoder,
                decoder: &decoder,
                joiner: &joiner,
                tokens: &tokens,
            },
        },
    )?;
    response
        .text
        .ok_or_else(|| "voice runtime returned no transcript".to_string())
}

pub fn synthesize(
    paths: &CodeDwellerPaths,
    files: &KokoroFiles,
    text: &str,
    voice: &str,
    speed: f32,
) -> Result<(u32, Vec<f32>), String> {
    let model = files.model.to_string_lossy();
    let voices = files.voices.to_string_lossy();
    let tokens = files.tokens.to_string_lossy();
    let data_dir = files.data_dir.to_string_lossy();
    let dict_dir = files.dict_dir.to_string_lossy();
    let response = request(
        paths,
        &Request::Synthesize {
            text,
            voice,
            speed,
            model: KokoroRequest {
                model: &model,
                voices: &voices,
                tokens: &tokens,
                data_dir: &data_dir,
                dict_dir: &dict_dir,
                lexicon: &files.lexicon,
            },
        },
    )?;
    let sample_rate = response
        .sample_rate
        .ok_or_else(|| "voice runtime returned no sample rate".to_string())?;
    let encoded = response
        .samples_f32_base64
        .ok_or_else(|| "voice runtime returned no audio".to_string())?;
    Ok((sample_rate, decode_f32(&encoded)?))
}

fn encode_f32(samples: &[f32]) -> String {
    let mut bytes = Vec::with_capacity(samples.len() * 4);
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    STANDARD.encode(bytes)
}

fn decode_f32(encoded: &str) -> Result<Vec<f32>, String> {
    let bytes = STANDARD
        .decode(encoded)
        .map_err(|error| format!("decode voice audio: {error}"))?;
    if bytes.len() % 4 != 0 {
        return Err("voice runtime returned an invalid f32 payload".to_string());
    }
    Ok(bytes
        .chunks_exact(4)
        .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f32_transport_round_trips() {
        let samples = [0.0, -1.0, 0.5, f32::MIN_POSITIVE];
        let encoded = encode_f32(&samples);
        assert_eq!(decode_f32(&encoded).unwrap(), samples);
    }

    #[test]
    fn current_platform_asset_is_pinned_when_supported() {
        if let Ok(asset) = runtime_asset() {
            assert!(asset.archive_name.contains(SHERPA_VERSION));
            assert_eq!(asset.sha256.len(), 64);
            assert!(asset.sha256.bytes().all(|byte| byte.is_ascii_hexdigit()));
        }
    }
}

