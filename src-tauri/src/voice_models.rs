//! Voice model weight management for the local STT/TTS engines.
//!
//! Downloads sherpa-onnx model bundles (Parakeet TDT for STT, Kokoro for TTS)
//! into `data_root/voice/models/<engine>/`, unpacks them, and probes install
//! state for the Integrations-tab cards. The shared sherpa native runtime is
//! installed separately by `voice_sidecar` on first local-voice install, so the
//! base Code Dweller executable never links or bundles sherpa itself. Downloads
//! stream progress to the renderer over `voice-install:progress`.

use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
};
use serde::Serialize;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter};

pub const VOICE_INSTALL_PROGRESS_EVENT: &str = "voice-install:progress";

/// Browser-style User-Agent, same rationale as model_control: GitHub's CDN
/// edge throttles unknown clients.
const DOWNLOAD_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) CodeDweller/0.1 (+voice-models)";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceModelKind {
    ParakeetStt,
    KokoroTts,
}

impl VoiceModelKind {
    pub fn engine_id(self) -> &'static str {
        match self {
            Self::ParakeetStt => "parakeet",
            Self::KokoroTts => "kokoro",
        }
    }

    pub(crate) fn archive_url(self) -> &'static str {
        match self {
            Self::ParakeetStt => "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8.tar.bz2",
            Self::KokoroTts => "https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/kokoro-multi-lang-v1_0.tar.bz2",
        }
    }

    pub(crate) fn bundle_dir_name(self) -> &'static str {
        match self {
            Self::ParakeetStt => "sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8",
            Self::KokoroTts => "kokoro-multi-lang-v1_0",
        }
    }

    pub fn approx_download_label(self) -> &'static str {
        match self {
            Self::ParakeetStt => "~640 MB download",
            Self::KokoroTts => "~300 MB download",
        }
    }

    pub fn from_engine_id(id: &str) -> Option<Self> {
        match id {
            "parakeet" => Some(Self::ParakeetStt),
            "kokoro" => Some(Self::KokoroTts),
            _ => None,
        }
    }
}

/// Resolved on-disk file set for a loaded engine. File names inside sherpa
/// bundles vary between releases (`encoder.int8.onnx` vs `encoder.onnx`), so
/// installs are probed by pattern rather than exact name.
#[derive(Debug, Clone)]
pub struct ParakeetFiles {
    pub encoder: PathBuf,
    pub decoder: PathBuf,
    pub joiner: PathBuf,
    pub tokens: PathBuf,
}

#[derive(Debug, Clone)]
pub struct KokoroFiles {
    pub model: PathBuf,
    pub voices: PathBuf,
    pub tokens: PathBuf,
    pub data_dir: PathBuf,
    /// `dict` directory (jieba data for the zh voices). Empty path if absent.
    pub dict_dir: PathBuf,
    /// Comma-joined absolute paths of every `lexicon*.txt` in the bundle,
    /// the format sherpa-onnx expects for the multi-lang Kokoro models.
    pub lexicon: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceInstallProgress {
    pub engine: String,
    /// resolving | downloading | unpacking | ready | failed
    pub phase: String,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub message: Option<String>,
}

impl VoiceInstallProgress {
    fn new(kind: VoiceModelKind, phase: &str) -> Self {
        Self {
            engine: kind.engine_id().to_string(),
            phase: phase.to_string(),
            downloaded_bytes: 0,
            total_bytes: None,
            message: None,
        }
    }
}

pub fn voice_models_root(paths: &CodeDwellerPaths) -> PathBuf {
    paths.data_root.join("voice").join("models")
}

fn bundle_dir(paths: &CodeDwellerPaths, kind: VoiceModelKind) -> PathBuf {
    voice_models_root(paths).join(kind.bundle_dir_name())
}

/// Find a file directly inside `dir` whose lowercase name contains `needle`
/// and ends with `suffix`. Prefers int8 variants when several match so the
/// CPU route loads the quantized model.
fn find_model_file(dir: &Path, needle: &str, suffix: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut fallback: Option<PathBuf> = None;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if !name.contains(needle) || !name.ends_with(suffix) {
            continue;
        }
        if name.contains("int8") {
            return Some(entry.path());
        }
        fallback.get_or_insert(entry.path());
    }
    fallback
}

pub fn parakeet_files(paths: &CodeDwellerPaths) -> Option<ParakeetFiles> {
    let dir = bundle_dir(paths, VoiceModelKind::ParakeetStt);
    Some(ParakeetFiles {
        encoder: find_model_file(&dir, "encoder", ".onnx")?,
        decoder: find_model_file(&dir, "decoder", ".onnx")?,
        joiner: find_model_file(&dir, "joiner", ".onnx")?,
        tokens: find_model_file(&dir, "tokens", ".txt")?,
    })
}

pub fn kokoro_files(paths: &CodeDwellerPaths) -> Option<KokoroFiles> {
    let dir = bundle_dir(paths, VoiceModelKind::KokoroTts);
    let data_dir = dir.join("espeak-ng-data");
    if !data_dir.is_dir() {
        return None;
    }
    let dict_dir = dir.join("dict");
    let mut lexicons: Vec<String> = fs::read_dir(&dir)
        .ok()?
        .flatten()
        .filter(|entry| {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            name.starts_with("lexicon") && name.ends_with(".txt")
        })
        .map(|entry| entry.path().to_string_lossy().to_string())
        .collect();
    lexicons.sort();
    Some(KokoroFiles {
        model: find_model_file(&dir, "model", ".onnx")?,
        voices: find_model_file(&dir, "voices", ".bin")?,
        tokens: find_model_file(&dir, "tokens", ".txt")?,
        data_dir,
        dict_dir: dict_dir.is_dir().then_some(dict_dir).unwrap_or_default(),
        lexicon: lexicons.join(","),
    })
}

pub fn is_installed(paths: &CodeDwellerPaths, kind: VoiceModelKind) -> bool {
    match kind {
        VoiceModelKind::ParakeetStt => parakeet_files(paths).is_some(),
        VoiceModelKind::KokoroTts => kokoro_files(paths).is_some(),
    }
}

pub fn install_path(paths: &CodeDwellerPaths, kind: VoiceModelKind) -> String {
    bundle_dir(paths, kind).to_string_lossy().to_string()
}

fn emit_progress(app: &AppHandle, progress: &VoiceInstallProgress) {
    let _ = app.emit(VOICE_INSTALL_PROGRESS_EVENT, progress);
}

/// Managed upgrades and explicit reinstalls replace model weights as well as
/// updating the shared sherpa runtime. The old bundle stays in place until a
/// new archive is downloaded, unpacked and checked. Blocking; callers dispatch
/// through `tauri::async_runtime::spawn_blocking`.
pub fn install_bundle(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    kind: VoiceModelKind,
    replace: bool,
) -> CommandResult<()> {
    let result = install_bundle_inner(app, paths, kind, replace);
    if let Err(error) = &result {
        let mut progress = VoiceInstallProgress::new(kind, "failed");
        progress.message = Some(format!("{error:?}"));
        emit_progress(app, &progress);
    }
    result
}

fn install_bundle_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    kind: VoiceModelKind,
    replace: bool,
) -> CommandResult<()> {
    // Parakeet and Kokoro share one native sherpa runtime. Install it only when
    // the user explicitly installs local Voice; it is intentionally absent from
    // the base app and from Cargo's main dependency graph.
    crate::voice_sidecar::install(app, paths, kind)?;

    // Existing Code Dweller installs may already have model weights from the
    // old bundled-sherpa layout. In that case the only missing piece is the new
    // on-demand native runtime; do not make the user re-download 300-640 MB of
    // model data just to migrate to the sidecar boundary.
    if !replace && is_installed(paths, kind) {
        emit_progress(app, &VoiceInstallProgress::new(kind, "ready"));
        return Ok(());
    }

    let root = voice_models_root(paths);
    fs::create_dir_all(&root).map_err(voice_io_error)?;

    emit_progress(app, &VoiceInstallProgress::new(kind, "resolving"));

    let staging = tempfile::Builder::new()
        .prefix("voice-model-staging-")
        .tempdir_in(&root)
        .map_err(voice_io_error)?;
    let archive_path = staging.path().join("download.tar.bz2.partial");
    download_archive(app, kind, &archive_path)?;

    emit_progress(app, &VoiceInstallProgress::new(kind, "unpacking"));
    unpack_tar_bz2(&archive_path, staging.path())?;
    let _ = fs::remove_file(&archive_path);
    let staged_bundle = staging.path().join(kind.bundle_dir_name());
    if !valid_bundle_dir(kind, &staged_bundle) {
        return Err(CommandError::ModelControlFailed(format!(
            "voice bundle for {} unpacked without its required model files",
            kind.engine_id()
        )));
    }
    let target = bundle_dir(paths, kind);
    let backup = root.join(format!(".{}-previous", kind.bundle_dir_name()));
    if backup.exists() {
        return Err(CommandError::ModelControlFailed(format!(
            "old voice model backup still exists at {}; resolve it before upgrading",
            backup.display()
        )));
    }
    let had_previous = target.exists();
    if had_previous {
        fs::rename(&target, &backup).map_err(voice_io_error)?;
    }
    if let Err(error) = fs::rename(&staged_bundle, &target) {
        if had_previous {
            fs::rename(&backup, &target).map_err(voice_io_error)?;
        }
        return Err(voice_io_error(error));
    }

    if !is_installed(paths, kind) {
        let _ = fs::remove_dir_all(&target);
        if had_previous {
            fs::rename(&backup, &target).map_err(voice_io_error)?;
        }
        return Err(CommandError::ModelControlFailed(format!(
            "voice bundle for {} did not verify after replacement in {}",
            kind.engine_id(),
            bundle_dir(paths, kind).display(),
        )));
    }
    if had_previous {
        let _ = fs::remove_dir_all(&backup);
    }

    emit_progress(app, &VoiceInstallProgress::new(kind, "ready"));
    Ok(())
}

fn valid_bundle_dir(kind: VoiceModelKind, dir: &Path) -> bool {
    match kind {
        VoiceModelKind::ParakeetStt => {
            find_model_file(dir, "encoder", ".onnx").is_some()
                && find_model_file(dir, "decoder", ".onnx").is_some()
                && find_model_file(dir, "joiner", ".onnx").is_some()
                && find_model_file(dir, "tokens", ".txt").is_some()
        }
        VoiceModelKind::KokoroTts => {
            find_model_file(dir, "model", ".onnx").is_some()
                && find_model_file(dir, "voices", ".bin").is_some()
                && find_model_file(dir, "tokens", ".txt").is_some()
                && dir.join("espeak-ng-data").is_dir()
        }
    }
}

fn download_archive(
    app: &AppHandle,
    kind: VoiceModelKind,
    destination: &Path,
) -> CommandResult<()> {
    let client = reqwest::blocking::Client::builder()
        .user_agent(DOWNLOAD_USER_AGENT)
        .timeout(Duration::from_secs(60 * 60))
        .build()
        .map_err(|error| {
            CommandError::ModelControlFailed(format!("voice download client: {error}"))
        })?;
    let mut response = client
        .get(kind.archive_url())
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .map_err(|error| {
            CommandError::ModelControlFailed(format!(
                "voice bundle download failed for {}: {error}",
                kind.engine_id()
            ))
        })?;

    let total_bytes = response.content_length();
    let mut file = fs::File::create(destination).map_err(voice_io_error)?;
    let mut progress = VoiceInstallProgress::new(kind, "downloading");
    progress.total_bytes = total_bytes;

    let mut buffer = [0u8; 64 * 1024];
    let mut last_emit = Instant::now();
    loop {
        let read = std::io::Read::read(&mut response, &mut buffer).map_err(voice_io_error)?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read]).map_err(voice_io_error)?;
        progress.downloaded_bytes += read as u64;
        if last_emit.elapsed() >= Duration::from_millis(200) {
            last_emit = Instant::now();
            emit_progress(app, &progress);
        }
    }
    emit_progress(app, &progress);
    Ok(())
}

fn unpack_tar_bz2(archive_path: &Path, destination: &Path) -> CommandResult<()> {
    let file = fs::File::open(archive_path).map_err(voice_io_error)?;
    let decoder = bzip2::read::BzDecoder::new(file);
    let mut archive = tar::Archive::new(decoder);
    archive.unpack(destination).map_err(|error| {
        CommandError::ModelControlFailed(format!("voice bundle unpack failed: {error}"))
    })
}

fn voice_io_error(error: std::io::Error) -> CommandError {
    CommandError::ModelControlFailed(format!("voice model io: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_ids_round_trip() {
        for kind in [VoiceModelKind::ParakeetStt, VoiceModelKind::KokoroTts] {
            assert_eq!(VoiceModelKind::from_engine_id(kind.engine_id()), Some(kind));
        }
        assert_eq!(VoiceModelKind::from_engine_id("omnivoice"), None);
    }

    #[test]
    fn find_model_file_prefers_int8() {
        let dir = std::env::temp_dir().join(format!(
            "cd-voice-models-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("encoder.onnx"), b"a").unwrap();
        fs::write(dir.join("encoder.int8.onnx"), b"b").unwrap();
        let found = find_model_file(&dir, "encoder", ".onnx").unwrap();
        assert!(found.to_string_lossy().contains("int8"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn staged_voice_bundle_must_have_all_required_files_before_replacing_previous_weights() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        assert!(!valid_bundle_dir(VoiceModelKind::ParakeetStt, dir));
        assert!(!valid_bundle_dir(VoiceModelKind::KokoroTts, dir));
        for file in ["encoder.int8.onnx", "decoder.onnx", "joiner.onnx", "tokens.txt"] {
            fs::write(dir.join(file), b"data").unwrap();
        }
        assert!(valid_bundle_dir(VoiceModelKind::ParakeetStt, dir));
        assert!(!valid_bundle_dir(VoiceModelKind::KokoroTts, dir));
        for file in ["model.onnx", "voices.bin"] {
            fs::write(dir.join(file), b"data").unwrap();
        }
        fs::create_dir_all(dir.join("espeak-ng-data")).unwrap();
        assert!(valid_bundle_dir(VoiceModelKind::KokoroTts, dir));
    }
}
