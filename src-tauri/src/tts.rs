use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
    secure_keyring,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};
use tauri::{AppHandle, State};

const SETTINGS_FILE: &str = "tts-settings.json";
const ELEVENLABS_TARGET: &str = "CodeDweller_TTS_ELEVENLABS";
const OPENAI_TARGET: &str = "CodeDweller_TTS_OPENAI";

// PLACEHOLDER: spawn count retained for when real managed sidecar lifecycle is wired.
#[derive(Default)]
pub struct TtsRuntimeState {
    managed_spawn_count: AtomicU64,
}

impl TtsRuntimeState {
    fn spawn_count(&self) -> u64 {
        self.managed_spawn_count.load(Ordering::Relaxed)
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum TtsEngineId {
    FasterQwen,
    Orpheus,
    Kokoro,
    ElevenLabs,
    OpenAi,
}

impl TtsEngineId {
    #[allow(dead_code)] // PLACEHOLDER: used when engine routing is wired
    fn as_str(self) -> &'static str {
        match self {
            Self::FasterQwen => "faster-qwen",
            Self::Orpheus => "orpheus",
            Self::Kokoro => "kokoro",
            Self::ElevenLabs => "elevenlabs",
            Self::OpenAi => "openai-tts",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::FasterQwen => "FasterQwen3TTS",
            Self::Orpheus => "Orpheus",
            Self::Kokoro => "Kokoro",
            Self::ElevenLabs => "ElevenLabs",
            Self::OpenAi => "OpenAI TTS",
        }
    }

    fn is_cloud(self) -> bool {
        matches!(self, Self::ElevenLabs | Self::OpenAi)
    }

    fn keyring_target(self) -> Option<&'static str> {
        match self {
            Self::ElevenLabs => Some(ELEVENLABS_TARGET),
            Self::OpenAi => Some(OPENAI_TARGET),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsProviderCard {
    pub id: TtsEngineId,
    pub label: String,
    pub kind: String,
    pub connected: bool,
    pub enabled: bool,
    pub selected: bool,
    pub status: String,
    pub account: Option<String>,
    pub voices: Vec<String>,
    pub allows_clone: bool,
    pub requires_api_key: bool,
    pub recommendation: String,
    pub managed_sidecar: bool,
    pub sidecar_lifecycle: String,
    pub install_path: Option<String>,
    pub secrets_returned_to_renderer: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsSettings {
    pub chat_tts_enabled: bool,
    pub system_voice_enabled: bool,
    pub selected_engine: TtsEngineId,
    pub selected_voice: String,
    pub speed: f32,
    pub ref_audio_path: Option<String>,
    pub ref_text: Option<String>,
    pub preview_audio_path: Option<String>,
    pub voice_profile_saved: bool,
    pub last_spoken_text: Option<String>,
    pub last_spoken_channel: Option<String>,
    pub last_audio_path: Option<String>,
    pub last_stt_transcript: Option<String>,
    pub output_stream_opened_before_generation: bool,
    pub tts_route: String,
    pub updated_at: String,
}

impl Default for TtsSettings {
    fn default() -> Self {
        Self {
            chat_tts_enabled: false,
            system_voice_enabled: false,
            selected_engine: TtsEngineId::Kokoro,
            selected_voice: "kokoro-default".to_string(),
            speed: 1.0,
            ref_audio_path: None,
            ref_text: None,
            preview_audio_path: None,
            voice_profile_saved: false,
            last_spoken_text: None,
            last_spoken_channel: None,
            last_audio_path: None,
            last_stt_transcript: None,
            output_stream_opened_before_generation: false,
            tts_route: String::new(),
            updated_at: now(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsState {
    pub chunk: &'static str,
    pub data_root: String,
    pub settings_path: String,
    pub voice_root: String,
    pub ffmpeg_available: bool,
    pub ffmpeg_path: Option<String>,
    pub hardware_recommendation: String,
    pub recommended_engine: TtsEngineId,
    pub inference_slots_saturated: bool,
    pub settings: TtsSettings,
    pub providers: Vec<TtsProviderCard>,
    pub managed_spawn_count: u64,
    pub timestamp: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsToggleRequest {
    pub chat_tts_enabled: Option<bool>,
    pub system_voice_enabled: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsEngineRequest {
    pub engine: TtsEngineId,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsCloudConnectRequest {
    pub provider: TtsEngineId,
    pub api_key: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsVoiceCheckInput {
    pub filename: String,
    pub duration_seconds: f32,
    pub sample_rate_hz: u32,
    pub channels: u16,
    pub bit_depth: u16,
    pub active_speech_ratio: f32,
    pub peak_db: f32,
    pub snr_db: f32,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsVoiceCheckResult {
    pub passed: bool,
    pub message: String,
    pub checks_run: Vec<String>,
    pub stopped_at: Option<String>,
    pub auto_trimmed_to_seconds: Option<f32>,
    pub ref_text: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsSpeakRequest {
    pub text: String,
    pub channel: String,
    #[allow(dead_code)] // PLACEHOLDER: used when cpu/gpu routing is wired
    pub force_cpu: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsSpeakResult {
    pub spoken: bool,
    pub engine: TtsEngineId,
    pub route: String,
    pub audio_path: String,
    pub first_chunk_stream_opened: bool,
    pub ffmpeg_available: bool,
    pub text: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsPreviewRequest {
    #[allow(dead_code)] // PLACEHOLDER: passed to synthesis engine when wired
    pub text: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsPreviewResult {
    pub audio_path: String,
    pub duration_seconds: f32,
    pub played_before_save: bool,
    pub re_record_available: bool,
    pub output_stream_opened_before_generation: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsSaveVoiceRequest {
    pub ref_audio_path: String,
    pub ref_text: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsTranscribeRequest {
    #[allow(dead_code)] // PLACEHOLDER: routed to faster-whisper sidecar when wired
    pub audio_path: Option<String>,
    #[allow(dead_code)] // PLACEHOLDER: dev fixture routing for faster-whisper
    pub fixture: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsTranscribeResult {
    pub text: String,
    pub engine: String,
    pub managed_sidecar: bool,
    pub replaces_web_speech_noop: bool,
}

// PLACEHOLDER: tts_get_state runs on every Integrations-tab visit and Settings open.
// Intended: hardware detection (nvidia-smi, GPU enumeration) and engine availability
// probes before dispatching to the blocking pool.
#[tauri::command]
pub async fn tts_get_state(
    _app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    runtime: State<'_, TtsRuntimeState>,
) -> CommandResult<TtsState> {
    let paths = paths.inner().clone();
    let spawn_count = runtime.spawn_count();
    tauri::async_runtime::spawn_blocking(move || tts_state(&paths, spawn_count))
        .await
        .map_err(|error| {
            CommandError::ModelControlFailed(format!("tts state task failed: {error}"))
        })?
}

#[tauri::command]
pub fn tts_set_toggles(
    request: TtsToggleRequest,
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<TtsSettings> {
    let mut settings = load_settings(paths.inner())?;
    if let Some(value) = request.chat_tts_enabled {
        settings.chat_tts_enabled = value;
    }
    if let Some(value) = request.system_voice_enabled {
        settings.system_voice_enabled = value;
    }
    settings.updated_at = now();
    save_settings(paths.inner(), &settings)?;
    Ok(settings)
}

#[tauri::command]
pub fn tts_select_engine(
    request: TtsEngineRequest,
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<TtsSettings> {
    let mut settings = load_settings(paths.inner())?;
    settings.selected_engine = request.engine;
    settings.selected_voice = default_voice(request.engine).to_string();
    settings.updated_at = now();
    save_settings(paths.inner(), &settings)?;
    Ok(settings)
}

#[tauri::command]
pub fn tts_connect_cloud_provider(
    request: TtsCloudConnectRequest,
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<TtsProviderCard> {
    let target = request.provider.keyring_target().ok_or_else(|| {
        CommandError::ModelControlFailed("selected TTS provider does not use API keys".to_string())
    })?;
    secure_keyring::set(target, &request.api_key).map_err(|error| {
        CommandError::ModelControlFailed(format!("store TTS provider key: {error}"))
    })?;
    let settings = load_settings(paths.inner())?;
    provider_card(
        paths.inner(),
        request.provider,
        &settings,
        TtsEngineId::Kokoro,
    )
}

#[tauri::command]
pub fn tts_disconnect_cloud_provider(
    provider: TtsEngineId,
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<TtsProviderCard> {
    if let Some(target) = provider.keyring_target() {
        secure_keyring::delete(target).map_err(|error| {
            CommandError::ModelControlFailed(format!("delete TTS provider key: {error}"))
        })?;
    }
    let settings = load_settings(paths.inner())?;
    provider_card(paths.inner(), provider, &settings, TtsEngineId::Kokoro)
}

// PLACEHOLDER: validation logic is real — format, duration, quality thresholds.
// Intended: on pass, pipe audio into the FasterQwen3TTS voice-cloning pipeline and
// derive the reference transcript via faster-whisper rather than returning nothing.
#[tauri::command]
pub fn tts_run_voice_clone_check(
    input: TtsVoiceCheckInput,
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<TtsVoiceCheckResult> {
    let result = run_voice_clone_checks(&input);
    if result.passed {
        let mut settings = load_settings(paths.inner())?;
        settings.ref_text = result.ref_text.clone();
        settings.updated_at = now();
        save_settings(paths.inner(), &settings)?;
    }
    Ok(result)
}

#[tauri::command]
pub fn tts_generate_preview(
    request: TtsPreviewRequest,
    _app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    _runtime: State<'_, TtsRuntimeState>,
) -> CommandResult<TtsPreviewResult> {
    tts_generate_preview_inner(paths.inner(), request)
}

// PLACEHOLDER: intended to synthesize a voice preview using the selected engine
// (FasterQwen3TTS clone path or Kokoro preset), write the audio to the voice root,
// and return the path for in-app playback before the user commits to saving the profile.
fn tts_generate_preview_inner(
    paths: &CodeDwellerPaths,
    _request: TtsPreviewRequest,
) -> CommandResult<TtsPreviewResult> {
    let mut settings = load_settings(paths)?;
    settings.updated_at = now();
    save_settings(paths, &settings)?;
    Ok(TtsPreviewResult {
        audio_path: String::new(),
        duration_seconds: 0.0,
        played_before_save: false,
        re_record_available: true,
        output_stream_opened_before_generation: false,
    })
}

#[tauri::command]
pub fn tts_save_voice_profile(
    request: TtsSaveVoiceRequest,
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<TtsSettings> {
    tts_save_voice_profile_inner(paths.inner(), request)
}

// PLACEHOLDER: intended to commit the reference audio and transcript to the
// FasterQwen3TTS voice profile store once real synthesis is wired.
fn tts_save_voice_profile_inner(
    paths: &CodeDwellerPaths,
    request: TtsSaveVoiceRequest,
) -> CommandResult<TtsSettings> {
    let mut settings = load_settings(paths)?;
    settings.ref_audio_path = Some(request.ref_audio_path);
    settings.ref_text = Some(request.ref_text);
    settings.voice_profile_saved = true;
    settings.updated_at = now();
    save_settings(paths, &settings)?;
    Ok(settings)
}

#[tauri::command]
pub fn tts_speak(
    request: TtsSpeakRequest,
    _app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    _runtime: State<'_, TtsRuntimeState>,
) -> CommandResult<TtsSpeakResult> {
    tts_speak_inner(paths.inner(), request)
}

#[tauri::command]
pub fn tts_transcribe(
    request: TtsTranscribeRequest,
    paths: State<'_, CodeDwellerPaths>,
    _runtime: State<'_, TtsRuntimeState>,
) -> CommandResult<TtsTranscribeResult> {
    tts_transcribe_inner(paths.inner(), request)
}

// PLACEHOLDER: intended to route audio through a managed faster-whisper sidecar
// for real speech-to-text transcription. Returns empty until the sidecar is wired.
pub(crate) fn tts_transcribe_inner(
    paths: &CodeDwellerPaths,
    _request: TtsTranscribeRequest,
) -> CommandResult<TtsTranscribeResult> {
    let mut settings = load_settings(paths)?;
    settings.last_stt_transcript = None;
    settings.updated_at = now();
    save_settings(paths, &settings)?;
    Ok(TtsTranscribeResult {
        text: String::new(),
        engine: "faster-whisper".to_string(),
        managed_sidecar: false,
        replaces_web_speech_noop: true,
    })
}

// PLACEHOLDER: intended to probe managed sidecar status, check engine installs,
// detect hardware (nvidia-smi / GPU), and return live provider connection state.
// Currently reflects persisted settings only — no live engine probing.
fn tts_state(paths: &CodeDwellerPaths, spawn_count: u64) -> CommandResult<TtsState> {
    let settings = load_settings(paths)?;
    // PLACEHOLDER: recommended engine should be derived from hardware detection.
    let recommended = TtsEngineId::Kokoro;
    let providers = [
        TtsEngineId::FasterQwen,
        TtsEngineId::Orpheus,
        TtsEngineId::Kokoro,
        TtsEngineId::ElevenLabs,
        TtsEngineId::OpenAi,
    ]
    .into_iter()
    .map(|engine| provider_card(paths, engine, &settings, recommended))
    .collect::<CommandResult<Vec<_>>>()?;
    Ok(TtsState {
        chunk: "T-29",
        data_root: paths.data_root.to_string_lossy().to_string(),
        settings_path: settings_path(paths).to_string_lossy().to_string(),
        voice_root: voice_root(paths).to_string_lossy().to_string(),
        ffmpeg_available: false, // PLACEHOLDER: real ffmpeg probe
        ffmpeg_path: None,       // PLACEHOLDER: real ffmpeg path detection
        hardware_recommendation: "PLACEHOLDER: hardware recommendation pending engine wiring."
            .to_string(),
        recommended_engine: recommended,
        inference_slots_saturated: false,
        settings,
        providers,
        managed_spawn_count: spawn_count,
        timestamp: now(),
    })
}

// PLACEHOLDER: connected state for local engines should reflect a real sidecar/install
// probe. Cloud engines check keyring for an API key (real). Local engines are always
// disconnected until managed sidecar and install detection are wired.
fn provider_card(
    _paths: &CodeDwellerPaths,
    engine: TtsEngineId,
    settings: &TtsSettings,
    recommended: TtsEngineId,
) -> CommandResult<TtsProviderCard> {
    let is_cloud = engine.is_cloud();
    let connected = is_cloud
        && engine
            .keyring_target()
            .and_then(|target| secure_keyring::get(target).ok().flatten())
            .is_some();
    Ok(TtsProviderCard {
        id: engine,
        label: engine.label().to_string(),
        kind: if is_cloud { "cloud" } else { "local" }.to_string(),
        connected,
        enabled: connected,
        selected: settings.selected_engine == engine,
        status: if connected {
            "connected".to_string()
        } else if is_cloud {
            "needs-api-key".to_string()
        } else {
            "not-installed".to_string() // PLACEHOLDER: real install detection
        },
        account: if is_cloud && connected {
            Some("key stored in keyring".to_string())
        } else {
            None
        },
        voices: voices_for_engine(engine),
        allows_clone: engine == TtsEngineId::FasterQwen,
        requires_api_key: is_cloud,
        recommendation: if engine == recommended {
            "recommended for this hardware".to_string()
        } else {
            "available".to_string()
        },
        managed_sidecar: !is_cloud,
        sidecar_lifecycle: if is_cloud {
            "api-key-route".to_string()
        } else {
            "backend-managed-sidecar".to_string() // PLACEHOLDER: sidecar not yet managed
        },
        install_path: None, // PLACEHOLDER: real install path detection
        secrets_returned_to_renderer: false,
    })
}

// PLACEHOLDER: intended to route the text to the selected TTS engine (Kokoro CPU preset
// or FasterQwen3TTS clone), stream audio chunks to the output device, and open the
// audio stream before generation completes.
// Toggle state (chat_tts_enabled / system_voice_enabled) is real and respected.
fn tts_speak_inner(
    paths: &CodeDwellerPaths,
    request: TtsSpeakRequest,
) -> CommandResult<TtsSpeakResult> {
    let mut settings = load_settings(paths)?;
    let channel_enabled = match request.channel.as_str() {
        "system" => settings.system_voice_enabled,
        _ => settings.chat_tts_enabled,
    };
    settings.last_spoken_text = Some(request.text.clone());
    settings.last_spoken_channel = Some(request.channel);
    settings.updated_at = now();
    save_settings(paths, &settings)?;
    Ok(TtsSpeakResult {
        spoken: channel_enabled,
        engine: settings.selected_engine,
        route: String::new(),      // PLACEHOLDER: cpu / gpu routing
        audio_path: String::new(), // PLACEHOLDER: path to synthesized audio file
        first_chunk_stream_opened: false,
        ffmpeg_available: false,
        text: request.text,
    })
}

// PLACEHOLDER: validation checks are real (format, length, quality, SNR, clipping).
// ref_text should come from a faster-whisper transcription of the reference audio,
// not a hardcoded string.
fn run_voice_clone_checks(input: &TtsVoiceCheckInput) -> TtsVoiceCheckResult {
    let mut checks = Vec::new();
    checks.push("Checking format…".to_string());
    if !input.filename.to_ascii_lowercase().ends_with(".wav") || input.bit_depth != 16 {
        return failed("Please provide a WAV file.", "format", checks);
    }
    checks.push("Checking length…".to_string());
    if input.duration_seconds < 3.0 {
        return failed(
            "Recording too short — need at least 3 seconds.",
            "duration",
            checks,
        );
    }
    let auto_trimmed_to_seconds = (input.duration_seconds > 15.0).then_some(15.0);
    checks.push("Checking audio quality…".to_string());
    if input.sample_rate_hz < 24_000 || input.channels != 1 {
        return failed("Audio quality too low.", "quality", checks);
    }
    if input.active_speech_ratio < 0.60 {
        return failed(
            "Recording contains too much silence.",
            "speech-density",
            checks,
        );
    }
    if input.peak_db >= 0.0 {
        return failed(
            "Recording is too loud — move back from the microphone.",
            "clipping",
            checks,
        );
    }
    if input.snr_db < 20.0 {
        return failed(
            "Background noise detected — record in a quiet room.",
            "snr",
            checks,
        );
    }
    TtsVoiceCheckResult {
        passed: true,
        message: "Voice reference ready.".to_string(),
        checks_run: checks,
        stopped_at: None,
        auto_trimmed_to_seconds,
        ref_text: None, // PLACEHOLDER: populate from faster-whisper transcription
    }
}

fn failed(message: &str, stopped_at: &str, checks_run: Vec<String>) -> TtsVoiceCheckResult {
    TtsVoiceCheckResult {
        passed: false,
        message: message.to_string(),
        checks_run,
        stopped_at: Some(stopped_at.to_string()),
        auto_trimmed_to_seconds: None,
        ref_text: None,
    }
}

fn voices_for_engine(engine: TtsEngineId) -> Vec<String> {
    match engine {
        TtsEngineId::FasterQwen => vec!["clone".to_string(), "fasterqwen-preset".to_string()],
        TtsEngineId::Orpheus => vec!["orpheus-neutral".to_string(), "orpheus-warm".to_string()],
        TtsEngineId::Kokoro => vec!["kokoro-default".to_string(), "kokoro-bright".to_string()],
        TtsEngineId::ElevenLabs => vec!["elevenlabs-library".to_string()],
        TtsEngineId::OpenAi => vec!["alloy".to_string(), "verse".to_string()],
    }
}

fn default_voice(engine: TtsEngineId) -> &'static str {
    match engine {
        TtsEngineId::FasterQwen => "clone",
        TtsEngineId::Orpheus => "orpheus-neutral",
        TtsEngineId::Kokoro => "kokoro-default",
        TtsEngineId::ElevenLabs => "elevenlabs-library",
        TtsEngineId::OpenAi => "alloy",
    }
}

fn settings_path(paths: &CodeDwellerPaths) -> PathBuf {
    paths.config.join(SETTINGS_FILE)
}

fn voice_root(paths: &CodeDwellerPaths) -> PathBuf {
    paths.data_root.join("voices")
}

fn load_settings(paths: &CodeDwellerPaths) -> CommandResult<TtsSettings> {
    let path = settings_path(paths);
    if !path.is_file() {
        let settings = TtsSettings::default();
        save_settings(paths, &settings)?;
        return Ok(settings);
    }
    let raw = fs::read_to_string(&path)
        .map_err(|error| CommandError::ModelControlFailed(format!("read TTS settings: {error}")))?;
    serde_json::from_str(&raw)
        .map_err(|error| CommandError::ModelControlFailed(format!("parse TTS settings: {error}")))
}

fn save_settings(paths: &CodeDwellerPaths, settings: &TtsSettings) -> CommandResult<()> {
    write_json(settings_path(paths), settings)
        .map_err(|error| CommandError::ModelControlFailed(format!("write TTS settings: {error}")))
}

fn write_json<T: Serialize, P: AsRef<Path>>(path: P, value: &T) -> std::io::Result<()> {
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let body = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
    fs::write(path, body)
}

fn now() -> String {
    Local::now().to_rfc3339()
}
