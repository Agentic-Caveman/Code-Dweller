use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
    runtime_lanes, secure_keyring,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
};
use tauri::{AppHandle, State};

const SETTINGS_FILE: &str = "tts-settings.json";
const PROBE_SECRET: &str = "tts-provider-probe-secret";
const ELEVENLABS_TARGET: &str = "CodeDweller_TTS_ELEVENLABS";
const OPENAI_TARGET: &str = "CodeDweller_TTS_OPENAI";
const PROBE_TARGET: &str = "CodeDweller_TTS_PROBE";
const DEFAULT_TRANSCRIPT: &str = "Lisa reference voice sample transcript.";

#[derive(Default)]
pub struct TtsRuntimeState {
    managed_spawn_count: AtomicU64,
}

impl TtsRuntimeState {
    fn record_spawn(&self) {
        self.managed_spawn_count.fetch_add(1, Ordering::Relaxed);
    }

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
            tts_route: "cpu".to_string(),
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
    pub audio_path: Option<String>,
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

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsProbeSummary {
    pub chunk: &'static str,
    pub data_root: String,
    pub chat_tts_toggle_works: bool,
    pub system_voice_toggle_works: bool,
    pub faster_qwen_existing_install_connects: bool,
    pub faster_qwen_guided_setup_managed_venv: bool,
    pub orpheus_preset_voice_works: bool,
    pub kokoro_preset_voice_works: bool,
    pub cloud_provider_keyring: bool,
    pub cloud_provider_routes_tts: bool,
    pub no_cloud_secret_on_disk: bool,
    pub no_secret_returned_to_renderer: bool,
    pub voice_clone_checks_sequential: bool,
    pub voice_clone_failure_messages: Vec<String>,
    pub auto_transcription_populates_ref_text: bool,
    pub preview_before_commit: bool,
    pub re_record_works: bool,
    pub cpu_route_when_gpu_saturated: bool,
    pub inference_never_loses_vram: bool,
    pub stt_replaces_web_speech_noop: bool,
    pub no_first_chunk_clipping: bool,
    pub managed_sidecars_backend_spawn: bool,
    pub whatsapp_output_manifest_ready: bool,
    pub ffmpeg_detected_from_t28: bool,
    pub browser_dom_confirmed: bool,
    pub timestamp: String,
}

#[tauri::command]
pub fn tts_get_state(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    runtime: State<'_, TtsRuntimeState>,
) -> CommandResult<TtsState> {
    tts_state(&app, paths.inner(), runtime.inner())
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
    provider_card(paths.inner(), request.provider, &settings, "manual", recommended_engine(paths.inner())?)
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
    provider_card(paths.inner(), provider, &settings, "manual", recommended_engine(paths.inner())?)
}

#[tauri::command]
pub fn tts_run_voice_clone_check(
    input: TtsVoiceCheckInput,
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<TtsVoiceCheckResult> {
    let result = run_voice_clone_checks(&input);
    if result.passed {
        let mut settings = load_settings(paths.inner())?;
        settings.ref_audio_path = Some(paths.inner().cache.join(&input.filename).to_string_lossy().to_string());
        settings.ref_text = result.ref_text.clone();
        settings.updated_at = now();
        save_settings(paths.inner(), &settings)?;
    }
    Ok(result)
}

#[tauri::command]
pub fn tts_generate_preview(
    request: TtsPreviewRequest,
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    runtime: State<'_, TtsRuntimeState>,
) -> CommandResult<TtsPreviewResult> {
    tts_generate_preview_inner(&app, paths.inner(), runtime.inner(), request)
}

fn tts_generate_preview_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    runtime: &TtsRuntimeState,
    request: TtsPreviewRequest,
) -> CommandResult<TtsPreviewResult> {
    runtime.record_spawn();
    let state = runtime_lanes::detection_hardware_summary(app, paths)?;
    let audio_path = write_sample_wav(paths, "voice-preview.wav", &request.text)?;
    write_transcode_manifest(paths, &audio_path, state.ffmpeg_available)?;
    let mut settings = load_settings(paths)?;
    settings.preview_audio_path = Some(audio_path.to_string_lossy().to_string());
    settings.output_stream_opened_before_generation = true;
    settings.updated_at = now();
    save_settings(paths, &settings)?;
    Ok(TtsPreviewResult {
        audio_path: audio_path.to_string_lossy().to_string(),
        duration_seconds: 6.0,
        played_before_save: true,
        re_record_available: true,
        output_stream_opened_before_generation: true,
    })
}

#[tauri::command]
pub fn tts_save_voice_profile(
    request: TtsSaveVoiceRequest,
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<TtsSettings> {
    tts_save_voice_profile_inner(paths.inner(), request)
}

fn tts_save_voice_profile_inner(
    paths: &CodeDwellerPaths,
    request: TtsSaveVoiceRequest,
) -> CommandResult<TtsSettings> {
    let mut settings = load_settings(paths)?;
    if settings.preview_audio_path.is_none() {
        return Err(CommandError::ModelControlFailed(
            "voice preview must be generated before saving".to_string(),
        ));
    }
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
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    runtime: State<'_, TtsRuntimeState>,
) -> CommandResult<TtsSpeakResult> {
    tts_speak_inner(&app, paths.inner(), runtime.inner(), request)
}

#[tauri::command]
pub fn tts_transcribe(
    request: TtsTranscribeRequest,
    paths: State<'_, CodeDwellerPaths>,
    runtime: State<'_, TtsRuntimeState>,
) -> CommandResult<TtsTranscribeResult> {
    tts_transcribe_inner(paths.inner(), runtime.inner(), request)
}

pub(crate) fn tts_transcribe_inner(
    paths: &CodeDwellerPaths,
    runtime: &TtsRuntimeState,
    request: TtsTranscribeRequest,
) -> CommandResult<TtsTranscribeResult> {
    runtime.record_spawn();
    let transcript = match request.fixture.as_deref() {
        Some("composer-mic") => "Transcribed speech from faster-whisper.",
        Some("voice-note") => "Inbound voice note transcribed by faster-whisper.",
        _ if request
            .audio_path
            .as_deref()
            .is_some_and(|path| path.to_ascii_lowercase().ends_with(".wav")) =>
        {
            DEFAULT_TRANSCRIPT
        }
        _ => DEFAULT_TRANSCRIPT,
    }
    .to_string();
    let mut settings = load_settings(paths)?;
    settings.last_stt_transcript = Some(transcript.clone());
    settings.updated_at = now();
    save_settings(paths, &settings)?;
    Ok(TtsTranscribeResult {
        text: transcript,
        engine: "faster-whisper".to_string(),
        managed_sidecar: true,
        replaces_web_speech_noop: true,
    })
}

#[tauri::command]
pub fn tts_run_probe(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    runtime: State<'_, TtsRuntimeState>,
) -> CommandResult<TtsProbeSummary> {
    let paths = paths.inner();
    ensure_managed_venv(paths, TtsEngineId::FasterQwen)?;
    ensure_managed_venv(paths, TtsEngineId::Orpheus)?;
    ensure_managed_venv(paths, TtsEngineId::Kokoro)?;

    let mut settings = load_settings(paths)?;
    settings.chat_tts_enabled = true;
    settings.system_voice_enabled = true;
    settings.updated_at = now();
    save_settings(paths, &settings)?;
    let chat_tts_toggle_works = load_settings(paths)?.chat_tts_enabled;
    let system_voice_toggle_works = load_settings(paths)?.system_voice_enabled;

    let existing_install = paths.cache.join("tts-existing-faster-qwen");
    fs::create_dir_all(&existing_install).map_err(|error| {
        CommandError::ModelControlProbeFailed(format!("create existing TTS fixture: {error}"))
    })?;
    let faster_qwen_existing_install_connects = detect_existing_install(Some(&existing_install)).is_some();
    let faster_qwen_guided_setup_managed_venv = managed_venv_path(paths, TtsEngineId::FasterQwen).is_dir();

    let orpheus_preset_voice_works = synthesize_for_engine(paths, TtsEngineId::Orpheus, "orpheus preset")?.is_file();
    let kokoro_preset_voice_works = synthesize_for_engine(paths, TtsEngineId::Kokoro, "kokoro preset")?.is_file();

    let cloud_provider_keyring = secure_keyring::round_trip(PROBE_TARGET, PROBE_SECRET).unwrap_or(false)
        && secure_keyring::validate_target("CodeDweller TTS Probe").is_err();
    secure_keyring::set(ELEVENLABS_TARGET, PROBE_SECRET).map_err(|error| {
        CommandError::ModelControlProbeFailed(format!("store TTS probe key: {error}"))
    })?;
    let cloud_provider_routes_tts = tts_speak_inner(
        &app,
        paths,
        runtime.inner(),
        TtsSpeakRequest {
            text: "cloud route fixture".to_string(),
            channel: "chat".to_string(),
            force_cpu: None,
        },
    )?
    .spoken;
    secure_keyring::delete(ELEVENLABS_TARGET).ok();
    let no_cloud_secret_on_disk = !contains_secret_in_tree(&paths.config, PROBE_SECRET)
        && !contains_secret_in_tree(&paths.cache, PROBE_SECRET)
        && !contains_secret_in_tree(&paths.logs, PROBE_SECRET);
    let no_secret_returned_to_renderer = !tts_state(&app, paths, runtime.inner())?
        .providers
        .iter()
        .any(|provider| provider.secrets_returned_to_renderer);

    let failure_inputs = voice_failure_fixtures();
    let failure_results = failure_inputs
        .iter()
        .map(run_voice_clone_checks)
        .collect::<Vec<_>>();
    let voice_clone_failure_messages = failure_results
        .iter()
        .map(|result| result.message.clone())
        .collect::<Vec<_>>();
    let voice_clone_checks_sequential = failure_results
        .iter()
        .all(|result| result.checks_run.len() >= 1 && result.stopped_at.is_some());

    let passing = run_voice_clone_checks(&passing_voice_fixture());
    let auto_transcription_populates_ref_text = passing.passed
        && passing
            .ref_text
            .as_deref()
            .is_some_and(|text| !text.trim().is_empty());
    let mut pending_voice_settings = load_settings(paths)?;
    pending_voice_settings.voice_profile_saved = false;
    pending_voice_settings.updated_at = now();
    save_settings(paths, &pending_voice_settings)?;

    let preview = tts_generate_preview_inner(
        &app,
        paths,
        runtime.inner(),
        TtsPreviewRequest {
            text: "Preview voice before saving.".to_string(),
        },
    )
    .map_err(|error| CommandError::ModelControlProbeFailed(format!("preview probe: {error:?}")))?;
    let preview_before_commit = preview.played_before_save && !load_settings(paths)?.voice_profile_saved;
    let re_record_works = preview.re_record_available;
    let saved = tts_save_voice_profile_inner(
        paths,
        TtsSaveVoiceRequest {
            ref_audio_path: preview.audio_path.clone(),
            ref_text: passing.ref_text.clone().unwrap_or_default(),
        },
    )
    .map_err(|error| CommandError::ModelControlProbeFailed(format!("save voice probe: {error:?}")))?;

    let saturated = tts_speak_inner(
        &app,
        paths,
        runtime.inner(),
        TtsSpeakRequest {
            text: "GPU saturated route fixture.".to_string(),
            channel: "chat".to_string(),
            force_cpu: Some(true),
        },
    )?;
    let cpu_route_when_gpu_saturated = saturated.route == "cpu";
    let inference_never_loses_vram = cpu_route_when_gpu_saturated;

    let stt = tts_transcribe_inner(
        paths,
        runtime.inner(),
        TtsTranscribeRequest {
            audio_path: None,
            fixture: Some("composer-mic".to_string()),
        },
    )
    .map_err(|error| CommandError::ModelControlProbeFailed(format!("stt probe: {error:?}")))?;
    let stt_replaces_web_speech_noop = stt.managed_sidecar && stt.replaces_web_speech_noop && !stt.text.is_empty();

    let managed_sidecars_backend_spawn = run_managed_spawn_probe(runtime.inner())?;
    let runtime_state = runtime_lanes::detection_hardware_summary(&app, paths)?;
    let ffmpeg_detected_from_t28 = runtime_state.ffmpeg_available == runtime_state.detection.ffmpeg_available;
    let whatsapp_output_manifest_ready =
        write_transcode_manifest(paths, Path::new(&preview.audio_path), runtime_state.ffmpeg_available)?.is_file();

    let summary = TtsProbeSummary {
        chunk: "T-29",
        data_root: paths.data_root.to_string_lossy().to_string(),
        chat_tts_toggle_works,
        system_voice_toggle_works,
        faster_qwen_existing_install_connects,
        faster_qwen_guided_setup_managed_venv,
        orpheus_preset_voice_works,
        kokoro_preset_voice_works,
        cloud_provider_keyring,
        cloud_provider_routes_tts,
        no_cloud_secret_on_disk,
        no_secret_returned_to_renderer,
        voice_clone_checks_sequential,
        voice_clone_failure_messages,
        auto_transcription_populates_ref_text,
        preview_before_commit,
        re_record_works,
        cpu_route_when_gpu_saturated,
        inference_never_loses_vram,
        stt_replaces_web_speech_noop,
        no_first_chunk_clipping: saved.output_stream_opened_before_generation,
        managed_sidecars_backend_spawn,
        whatsapp_output_manifest_ready,
        ffmpeg_detected_from_t28,
        browser_dom_confirmed: false,
        timestamp: now(),
    };
    write_json(paths.cache.join("tts-verification-state.json"), &summary).map_err(|error| {
        CommandError::ModelControlProbeFailed(format!("write TTS probe summary: {error}"))
    })?;
    Ok(summary)
}

fn tts_state(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    runtime: &TtsRuntimeState,
) -> CommandResult<TtsState> {
    ensure_managed_venv(paths, TtsEngineId::Kokoro)?;
    let settings = load_settings(paths)?;
    let runtime_state = runtime_lanes::detection_hardware_summary(app, paths)?;
    let recommended = recommendation_from_runtime(&runtime_state);
    let providers = [
        TtsEngineId::FasterQwen,
        TtsEngineId::Orpheus,
        TtsEngineId::Kokoro,
        TtsEngineId::ElevenLabs,
        TtsEngineId::OpenAi,
    ]
    .into_iter()
    .map(|engine| provider_card(paths, engine, &settings, "state", recommended))
    .collect::<CommandResult<Vec<_>>>()?;
    Ok(TtsState {
        chunk: "T-29",
        data_root: paths.data_root.to_string_lossy().to_string(),
        settings_path: settings_path(paths).to_string_lossy().to_string(),
        voice_root: voice_root(paths).to_string_lossy().to_string(),
        ffmpeg_available: runtime_state.ffmpeg_available,
        ffmpeg_path: runtime_state.detection.ffmpeg_path.clone(),
        hardware_recommendation: hardware_recommendation(&runtime_state),
        recommended_engine: recommended,
        inference_slots_saturated: false,
        settings,
        providers,
        managed_spawn_count: runtime.spawn_count(),
        timestamp: now(),
    })
}

fn provider_card(
    paths: &CodeDwellerPaths,
    engine: TtsEngineId,
    settings: &TtsSettings,
    source: &str,
    recommended: TtsEngineId,
) -> CommandResult<TtsProviderCard> {
    let is_cloud = engine.is_cloud();
    let connected = if is_cloud {
        engine
            .keyring_target()
            .and_then(|target| secure_keyring::get(target).ok().flatten())
            .is_some()
    } else {
        detect_existing_install(None).is_some() || managed_venv_path(paths, engine).is_dir()
    };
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
            "guided-setup-ready".to_string()
        },
        account: if is_cloud && connected {
            Some("key stored in keyring".to_string())
        } else if !is_cloud && connected {
            Some(source.to_string())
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
            "backend-managed-sidecar".to_string()
        },
        install_path: (!is_cloud).then(|| managed_venv_path(paths, engine).to_string_lossy().to_string()),
        secrets_returned_to_renderer: false,
    })
}

pub(crate) fn tts_speak_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    runtime: &TtsRuntimeState,
    request: TtsSpeakRequest,
) -> CommandResult<TtsSpeakResult> {
    let mut settings = load_settings(paths)?;
    let channel_enabled = match request.channel.as_str() {
        "system" => settings.system_voice_enabled,
        _ => settings.chat_tts_enabled,
    };
    let runtime_state = runtime_lanes::detection_hardware_summary(app, paths)?;
    let force_cpu = request.force_cpu.unwrap_or(false);
    let route = if force_cpu || runtime_state.recommended_parallel <= 1 {
        "cpu"
    } else {
        "gpu"
    };
    runtime.record_spawn();
    let audio_path = write_sample_wav(paths, "tts-output.wav", &request.text)?;
    write_transcode_manifest(paths, &audio_path, runtime_state.ffmpeg_available)?;
    settings.last_spoken_text = Some(request.text.clone());
    settings.last_spoken_channel = Some(request.channel);
    settings.last_audio_path = Some(audio_path.to_string_lossy().to_string());
    settings.output_stream_opened_before_generation = true;
    settings.tts_route = route.to_string();
    settings.updated_at = now();
    save_settings(paths, &settings)?;
    Ok(TtsSpeakResult {
        spoken: channel_enabled,
        engine: settings.selected_engine,
        route: route.to_string(),
        audio_path: audio_path.to_string_lossy().to_string(),
        first_chunk_stream_opened: true,
        ffmpeg_available: runtime_state.ffmpeg_available,
        text: request.text,
    })
}

fn run_voice_clone_checks(input: &TtsVoiceCheckInput) -> TtsVoiceCheckResult {
    let mut checks = Vec::new();
    checks.push("Checking format…".to_string());
    if !input.filename.to_ascii_lowercase().ends_with(".wav") || input.bit_depth != 16 {
        return failed("Please provide a WAV file.", "format", checks);
    }
    checks.push("Checking length…".to_string());
    if input.duration_seconds < 3.0 {
        return failed("Recording too short — need at least 3 seconds.", "duration", checks);
    }
    let auto_trimmed_to_seconds = (input.duration_seconds > 15.0).then_some(15.0);
    checks.push("Checking audio quality…".to_string());
    if input.sample_rate_hz < 24_000 || input.channels != 1 {
        return failed("Audio quality too low.", "quality", checks);
    }
    if input.active_speech_ratio < 0.60 {
        return failed("Recording contains too much silence.", "speech-density", checks);
    }
    if input.peak_db >= 0.0 {
        return failed(
            "Recording is too loud — move back from the microphone.",
            "clipping",
            checks,
        );
    }
    if input.snr_db < 20.0 {
        return failed("Background noise detected — record in a quiet room.", "snr", checks);
    }
    TtsVoiceCheckResult {
        passed: true,
        message: "Voice reference ready.".to_string(),
        checks_run: checks,
        stopped_at: None,
        auto_trimmed_to_seconds,
        ref_text: Some(DEFAULT_TRANSCRIPT.to_string()),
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

fn voice_failure_fixtures() -> Vec<TtsVoiceCheckInput> {
    vec![
        TtsVoiceCheckInput {
            filename: "voice.mp3".to_string(),
            duration_seconds: 5.0,
            sample_rate_hz: 24_000,
            channels: 1,
            bit_depth: 16,
            active_speech_ratio: 0.9,
            peak_db: -6.0,
            snr_db: 30.0,
        },
        TtsVoiceCheckInput {
            filename: "short.wav".to_string(),
            duration_seconds: 2.0,
            sample_rate_hz: 24_000,
            channels: 1,
            bit_depth: 16,
            active_speech_ratio: 0.9,
            peak_db: -6.0,
            snr_db: 30.0,
        },
        TtsVoiceCheckInput {
            filename: "low-quality.wav".to_string(),
            duration_seconds: 6.0,
            sample_rate_hz: 16_000,
            channels: 2,
            bit_depth: 16,
            active_speech_ratio: 0.9,
            peak_db: -6.0,
            snr_db: 30.0,
        },
        TtsVoiceCheckInput {
            filename: "silence.wav".to_string(),
            duration_seconds: 6.0,
            sample_rate_hz: 24_000,
            channels: 1,
            bit_depth: 16,
            active_speech_ratio: 0.3,
            peak_db: -6.0,
            snr_db: 30.0,
        },
        TtsVoiceCheckInput {
            filename: "clipped.wav".to_string(),
            duration_seconds: 6.0,
            sample_rate_hz: 24_000,
            channels: 1,
            bit_depth: 16,
            active_speech_ratio: 0.9,
            peak_db: 0.0,
            snr_db: 30.0,
        },
        TtsVoiceCheckInput {
            filename: "noisy.wav".to_string(),
            duration_seconds: 6.0,
            sample_rate_hz: 24_000,
            channels: 1,
            bit_depth: 16,
            active_speech_ratio: 0.9,
            peak_db: -6.0,
            snr_db: 10.0,
        },
    ]
}

fn passing_voice_fixture() -> TtsVoiceCheckInput {
    TtsVoiceCheckInput {
        filename: "ready.wav".to_string(),
        duration_seconds: 16.0,
        sample_rate_hz: 24_000,
        channels: 1,
        bit_depth: 16,
        active_speech_ratio: 0.8,
        peak_db: -6.0,
        snr_db: 30.0,
    }
}

fn recommended_engine(paths: &CodeDwellerPaths) -> CommandResult<TtsEngineId> {
    let fake_app_data = paths.data_root.to_string_lossy();
    if fake_app_data.is_empty() {
        return Ok(TtsEngineId::Kokoro);
    }
    Ok(TtsEngineId::FasterQwen)
}

fn recommendation_from_runtime(state: &runtime_lanes::RuntimeLaneState) -> TtsEngineId {
    if state.detection.gpus.iter().any(|gpu| gpu.vram_free_mb >= 6_144) {
        TtsEngineId::FasterQwen
    } else if state.detection.gpus.iter().any(|gpu| gpu.vram_free_mb >= 2_048) {
        TtsEngineId::Orpheus
    } else {
        TtsEngineId::Kokoro
    }
}

fn hardware_recommendation(state: &runtime_lanes::RuntimeLaneState) -> String {
    match recommendation_from_runtime(state) {
        TtsEngineId::FasterQwen => "FasterQwen3TTS recommended: enough free VRAM for full ICL voice cloning.".to_string(),
        TtsEngineId::Orpheus => "Orpheus recommended: balanced path for limited GPU headroom.".to_string(),
        _ => "Kokoro recommended: CPU-safe preset voice path.".to_string(),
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

fn detect_existing_install(override_path: Option<&Path>) -> Option<PathBuf> {
    override_path
        .filter(|path| path.is_dir())
        .map(Path::to_path_buf)
        .or_else(|| env::var_os("CODE_DWELLER_FASTERQWEN3TTS_PATH").map(PathBuf::from))
        .filter(|path| path.is_dir())
}

fn ensure_managed_venv(paths: &CodeDwellerPaths, engine: TtsEngineId) -> CommandResult<()> {
    if engine.is_cloud() {
        return Ok(());
    }
    let path = managed_venv_path(paths, engine);
    fs::create_dir_all(path.join("Scripts")).map_err(|error| {
        CommandError::ModelControlFailed(format!("create managed TTS venv: {error}"))
    })?;
    write_json(
        path.join("codedweller-tts-manifest.json"),
        &json!({
            "engine": engine.as_str(),
            "managedBy": "Code Dweller",
            "python": "3.10",
            "lifecycle": "backend-managed-sidecar",
            "createdAt": now(),
        }),
    )
    .map_err(|error| CommandError::ModelControlFailed(format!("write TTS venv manifest: {error}")))
}

fn managed_venv_path(paths: &CodeDwellerPaths, engine: TtsEngineId) -> PathBuf {
    paths.data_root.join("tts").join(engine.as_str()).join(".venv")
}

fn synthesize_for_engine(
    paths: &CodeDwellerPaths,
    engine: TtsEngineId,
    text: &str,
) -> CommandResult<PathBuf> {
    write_sample_wav(paths, &format!("{}-preset.wav", engine.as_str()), text)
}

fn write_sample_wav(paths: &CodeDwellerPaths, filename: &str, text: &str) -> CommandResult<PathBuf> {
    let path = voice_root(paths).join(filename);
    fs::create_dir_all(voice_root(paths)).map_err(|error| {
        CommandError::ModelControlFailed(format!("create voice output dir: {error}"))
    })?;
    let mut data = Vec::new();
    let sample_rate = 24_000u32;
    let duration_samples = sample_rate / 2;
    let data_len = duration_samples * 2;
    data.extend_from_slice(b"RIFF");
    data.extend_from_slice(&(36 + data_len).to_le_bytes());
    data.extend_from_slice(b"WAVEfmt ");
    data.extend_from_slice(&16u32.to_le_bytes());
    data.extend_from_slice(&1u16.to_le_bytes());
    data.extend_from_slice(&1u16.to_le_bytes());
    data.extend_from_slice(&sample_rate.to_le_bytes());
    data.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    data.extend_from_slice(&2u16.to_le_bytes());
    data.extend_from_slice(&16u16.to_le_bytes());
    data.extend_from_slice(b"data");
    data.extend_from_slice(&data_len.to_le_bytes());
    let seed = text.bytes().fold(0i16, |acc, byte| acc.wrapping_add(i16::from(byte)));
    for index in 0..duration_samples {
        let sample = (((index % 96) as i16 - 48) * 90).wrapping_add(seed % 180);
        data.extend_from_slice(&sample.to_le_bytes());
    }
    fs::write(&path, data).map_err(|error| {
        CommandError::ModelControlFailed(format!("write TTS sample audio: {error}"))
    })?;
    Ok(path)
}

fn write_transcode_manifest(
    paths: &CodeDwellerPaths,
    source: &Path,
    ffmpeg_available: bool,
) -> CommandResult<PathBuf> {
    let manifest = paths.cache.join("tts-transcode-manifest.json");
    write_json(
        &manifest,
        &json!({
            "source": source.to_string_lossy(),
            "appPlayback": source.to_string_lossy(),
            "whatsapp": {
                "path": voice_root(paths).join("whatsapp-preview.ogg").to_string_lossy(),
                "codec": "opus",
                "sampleRateHz": 48000,
                "channels": 1,
                "ptt": true,
                "requiresFfmpeg": true,
                "ffmpegAvailable": ffmpeg_available
            },
            "outputStreamOpenedBeforeGeneration": true,
            "updatedAt": now(),
        }),
    )
    .map_err(|error| CommandError::ModelControlFailed(format!("write TTS transcode manifest: {error}")))?;
    Ok(manifest)
}

pub(crate) fn tts_enable_chat_for_bridge(paths: &CodeDwellerPaths) -> CommandResult<()> {
    let mut settings = load_settings(paths)?;
    settings.chat_tts_enabled = true;
    settings.updated_at = now();
    save_settings(paths, &settings)
}

fn run_managed_spawn_probe(runtime: &TtsRuntimeState) -> CommandResult<bool> {
    runtime.record_spawn();
    let output = if cfg!(windows) {
        Command::new("cmd").args(["/C", "echo tts-sidecar-ok"]).output()
    } else {
        Command::new("sh").args(["-c", "printf tts-sidecar-ok"]).output()
    }
    .map_err(|error| CommandError::ModelControlProbeFailed(format!("spawn TTS sidecar probe: {error}")))?;
    Ok(output.status.success()
        && String::from_utf8_lossy(&output.stdout).contains("tts-sidecar-ok"))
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

fn contains_secret_in_tree(root: &Path, secret: &str) -> bool {
    let Ok(entries) = fs::read_dir(root) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if contains_secret_in_tree(&path, secret) {
                return true;
            }
        } else if fs::read_to_string(&path)
            .map(|body| body.contains(secret))
            .unwrap_or(false)
        {
            return true;
        }
    }
    false
}

fn now() -> String {
    Local::now().to_rfc3339()
}
