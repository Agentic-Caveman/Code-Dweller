//! Voice Engines: real STT/TTS behind the MCC Integrations tab.
//!
//! Engine registry is split into two groups:
//! - STT: Parakeet TDT (local, CPU via sherpa-onnx) and gpt-realtime-2 (cloud).
//! - TTS: Kokoro (local, CPU), OmniVoice (managed Python sidecar, GPU-gated),
//!   and gpt-realtime-2 (cloud).
//!
//! Command names are kept from the placeholder era so the IPC surface stays
//! stable; the bodies are real. Synthesis is streamed: `tts_stream_begin` /
//! `tts_stream_feed` / `tts_stream_end` run LLM deltas through the sentence
//! chunker so audio starts after the first sentence.

use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
    secure_keyring,
    voice_runtime::{chunk_text, SentenceChunker, SynthEngine, SynthJob, VoiceRuntime},
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
};
use tauri::{AppHandle, State};

const SETTINGS_FILE: &str = "tts-settings.json";

/// Per-conversation streaming TTS session (chunker + the settings snapshot
/// taken at begin so mid-stream settings edits don't switch engines).
pub struct StreamSession {
    chunker: SentenceChunker,
    generation: u64,
    engine: SynthEngine,
    voice: String,
    speed: f32,
}

#[derive(Default)]
pub struct TtsRuntimeState {
    stream: Mutex<Option<StreamSession>>,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum SttEngineId {
    #[default]
    Parakeet,
    #[serde(rename = "gpt-realtime-2")]
    GptRealtime2,
    /// Legacy/unknown ids from older settings files fall back to the default.
    #[serde(other, skip_serializing)]
    Unknown,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum TtsEngineId {
    #[default]
    Kokoro,
    Omnivoice,
    #[serde(rename = "gpt-realtime-2")]
    GptRealtime2,
    #[serde(other, skip_serializing)]
    Unknown,
}

impl TtsEngineId {
    fn synth_engine(self) -> SynthEngine {
        match self {
            Self::Kokoro | Self::Unknown => SynthEngine::Kokoro,
            Self::Omnivoice => SynthEngine::Omnivoice,
            Self::GptRealtime2 => SynthEngine::GptRealtime,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsProviderCard {
    /// parakeet | kokoro | omnivoice | gpt-realtime-2
    pub id: String,
    /// stt | tts
    pub group: String,
    pub label: String,
    /// local | cloud
    pub kind: String,
    pub connected: bool,
    pub selected: bool,
    /// ready | not-installed | needs-api-key | weights-pending
    pub status: String,
    pub account: Option<String>,
    pub voices: Vec<String>,
    pub allows_clone: bool,
    pub requires_api_key: bool,
    pub recommendation: String,
    pub install_path: Option<String>,
    pub download_label: Option<String>,
}

fn default_speed() -> f32 {
    1.0
}
fn default_true() -> bool {
    true
}
fn default_voice() -> String {
    "kokoro-0".to_string()
}
fn default_now() -> String {
    now()
}

/// Every field defaults so old placeholder-era settings files (different
/// engine ids, missing fields) load cleanly instead of erroring.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TtsSettings {
    pub chat_tts_enabled: bool,
    pub system_voice_enabled: bool,
    pub selected_stt_engine: SttEngineId,
    pub selected_tts_engine: TtsEngineId,
    #[serde(default = "default_voice")]
    pub selected_voice: String,
    #[serde(default = "default_speed")]
    pub speed: f32,
    #[serde(default = "default_true")]
    pub stt_auto_send: bool,
    pub ref_audio_path: Option<String>,
    pub ref_text: Option<String>,
    pub voice_profile_saved: bool,
    pub last_spoken_text: Option<String>,
    pub last_stt_transcript: Option<String>,
    #[serde(default = "default_now")]
    pub updated_at: String,
}

impl Default for TtsSettings {
    fn default() -> Self {
        Self {
            chat_tts_enabled: false,
            system_voice_enabled: false,
            selected_stt_engine: SttEngineId::default(),
            selected_tts_engine: TtsEngineId::default(),
            selected_voice: default_voice(),
            speed: 1.0,
            // Default to dropping transcripts into the composer for review rather
            // than firing them straight at the agent, so the user always sees what
            // was captured. Opt into immediate send via the settings toggle.
            stt_auto_send: false,
            ref_audio_path: None,
            ref_text: None,
            voice_profile_saved: false,
            last_spoken_text: None,
            last_stt_transcript: None,
            updated_at: now(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsState {
    pub data_root: String,
    pub settings_path: String,
    pub voice_root: String,
    pub ffmpeg_available: bool,
    pub hardware_recommendation: String,
    pub settings: TtsSettings,
    pub providers: Vec<TtsProviderCard>,
    pub last_synth_error: Option<String>,
    pub synth_status: Option<String>,
    pub timestamp: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsToggleRequest {
    pub chat_tts_enabled: Option<bool>,
    pub system_voice_enabled: Option<bool>,
    pub stt_auto_send: Option<bool>,
    pub speed: Option<f32>,
    pub selected_voice: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsEngineRequest {
    /// Engine id string; routed to the STT or TTS selection by `group`.
    pub engine: String,
    pub group: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsCloudConnectRequest {
    pub provider: String,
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
    /// Raw PCM16 mono of the reference recording; when present the reference
    /// transcript is derived by running Parakeet over it.
    pub audio_base64: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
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
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsSpeakResult {
    pub spoken: bool,
    pub engine: TtsEngineId,
    pub chunks: usize,
    pub text: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsSaveVoiceRequest {
    pub ref_audio_path: String,
    pub ref_text: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsImportVoiceReferenceRequest {
    pub path: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsTranscribeRequest {
    /// Base64 PCM16 mono little-endian from the composer mic capture.
    pub audio_base64: String,
    /// Capture sample rate; the AudioWorklet downsamples to 16 kHz.
    pub sample_rate: Option<u32>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsTranscribeResult {
    pub text: String,
    pub engine: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsInstallRequest {
    pub engine: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsStreamFeedRequest {
    pub delta: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TtsStreamStatus {
    pub active: bool,
    pub chunks_enqueued: usize,
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn tts_get_state(
    paths: State<'_, CodeDwellerPaths>,
    voice: State<'_, VoiceRuntime>,
) -> CommandResult<TtsState> {
    let paths = paths.inner().clone();
    let last_synth_error = voice.take_synth_error();
    let synth_status = voice.synth_status();
    tauri::async_runtime::spawn_blocking(move || tts_state(&paths, last_synth_error, synth_status))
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
    if let Some(value) = request.stt_auto_send {
        settings.stt_auto_send = value;
    }
    if let Some(value) = request.speed {
        settings.speed = value.clamp(0.5, 2.0);
    }
    if let Some(value) = request.selected_voice {
        settings.selected_voice = value;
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
    match request.group.as_str() {
        "stt" => {
            settings.selected_stt_engine = match request.engine.as_str() {
                "parakeet" => SttEngineId::Parakeet,
                "gpt-realtime-2" => SttEngineId::GptRealtime2,
                other => {
                    return Err(CommandError::ModelControlFailed(format!(
                        "unknown STT engine: {other}"
                    )))
                }
            };
        }
        "tts" => {
            let engine = match request.engine.as_str() {
                "kokoro" => TtsEngineId::Kokoro,
                "omnivoice" => TtsEngineId::Omnivoice,
                "gpt-realtime-2" => TtsEngineId::GptRealtime2,
                other => {
                    return Err(CommandError::ModelControlFailed(format!(
                        "unknown TTS engine: {other}"
                    )))
                }
            };
            settings.selected_tts_engine = engine;
            settings.selected_voice = default_voice_for(engine).to_string();
        }
        other => {
            return Err(CommandError::ModelControlFailed(format!(
                "unknown engine group: {other}"
            )))
        }
    }
    settings.updated_at = now();
    save_settings(paths.inner(), &settings)?;
    Ok(settings)
}

#[tauri::command]
pub async fn tts_connect_cloud_provider(
    request: TtsCloudConnectRequest,
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<TtsProviderCard> {
    if request.provider != "gpt-realtime-2" {
        return Err(CommandError::ModelControlFailed(
            "only gpt-realtime-2 uses an API key".to_string(),
        ));
    }
    let key = request.api_key.trim().to_string();
    tauri::async_runtime::spawn_blocking(move || crate::realtime_voice::validate_key(&key))
        .await
        .map_err(|error| CommandError::ModelControlFailed(format!("key validation: {error}")))?
        .map_err(CommandError::ModelControlFailed)?;
    secure_keyring::set(
        crate::realtime_voice::KEYRING_TARGET,
        request.api_key.trim(),
    )
    .map_err(|error| {
        CommandError::ModelControlFailed(format!("store realtime voice key: {error}"))
    })?;
    let settings = load_settings(paths.inner())?;
    Ok(realtime_card(paths.inner(), &settings, "tts"))
}

#[tauri::command]
pub fn tts_disconnect_cloud_provider(
    provider: String,
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<TtsProviderCard> {
    if provider == "gpt-realtime-2" {
        secure_keyring::delete(crate::realtime_voice::KEYRING_TARGET).map_err(|error| {
            CommandError::ModelControlFailed(format!("delete realtime voice key: {error}"))
        })?;
    }
    let settings = load_settings(paths.inner())?;
    Ok(realtime_card(paths.inner(), &settings, "tts"))
}

#[tauri::command]
pub fn tts_run_voice_clone_check(
    input: TtsVoiceCheckInput,
    paths: State<'_, CodeDwellerPaths>,
    voice: State<'_, VoiceRuntime>,
) -> CommandResult<TtsVoiceCheckResult> {
    let mut result = run_voice_clone_checks(&input);
    if result.passed {
        // Derive the reference transcript with Parakeet so OmniVoice cloning
        // gets accurate ref_text instead of a placeholder.
        if let Some(audio) = input.audio_base64.as_deref() {
            let samples = crate::voice_runtime::decode_pcm16_base64(audio)
                .map_err(CommandError::ModelControlFailed)?;
            let rate = input.sample_rate_hz.min(48_000).max(8_000);
            match parakeet_transcribe(voice.inner(), paths.inner(), rate, &samples) {
                Ok(text) if !text.trim().is_empty() => result.ref_text = Some(text),
                _ => {}
            }
        }
        let mut settings = load_settings(paths.inner())?;
        settings.ref_text = result.ref_text.clone();
        settings.updated_at = now();
        save_settings(paths.inner(), &settings)?;
    }
    Ok(result)
}

#[tauri::command]
pub fn tts_generate_preview(
    request: TtsSpeakRequest,
    paths: State<'_, CodeDwellerPaths>,
    voice: State<'_, VoiceRuntime>,
) -> CommandResult<TtsSpeakResult> {
    // Preview bypasses the chat/system toggles — the user explicitly asked.
    let settings = load_settings(paths.inner())?;
    let chunks = enqueue_text(voice.inner(), paths.inner(), &settings, &request.text)?;
    Ok(TtsSpeakResult {
        spoken: chunks > 0,
        engine: settings.selected_tts_engine,
        chunks,
        text: request.text,
    })
}

#[tauri::command]
pub fn tts_save_voice_profile(
    request: TtsSaveVoiceRequest,
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<TtsSettings> {
    let mut settings = load_settings(paths.inner())?;
    settings.ref_audio_path = Some(request.ref_audio_path);
    settings.ref_text = Some(request.ref_text);
    settings.voice_profile_saved = true;
    settings.updated_at = now();
    save_settings(paths.inner(), &settings)?;
    Ok(settings)
}

#[tauri::command]
pub async fn tts_import_voice_reference(
    request: TtsImportVoiceReferenceRequest,
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<TtsVoiceCheckResult> {
    use tauri::Manager;
    let paths = paths.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let runtime = app.state::<VoiceRuntime>();
        import_voice_reference(runtime.inner(), &paths, &request.path)
    })
    .await
    .map_err(|error| CommandError::ModelControlFailed(format!("voice reference task: {error}")))?
}

#[tauri::command]
pub fn tts_speak(
    request: TtsSpeakRequest,
    paths: State<'_, CodeDwellerPaths>,
    voice: State<'_, VoiceRuntime>,
) -> CommandResult<TtsSpeakResult> {
    let mut settings = load_settings(paths.inner())?;
    let channel_enabled = match request.channel.as_str() {
        "system" => settings.system_voice_enabled,
        _ => settings.chat_tts_enabled,
    };
    settings.last_spoken_text = Some(request.text.clone());
    settings.updated_at = now();
    save_settings(paths.inner(), &settings)?;
    let chunks = if channel_enabled {
        enqueue_text(voice.inner(), paths.inner(), &settings, &request.text)?
    } else {
        0
    };
    Ok(TtsSpeakResult {
        spoken: channel_enabled && chunks > 0,
        engine: settings.selected_tts_engine,
        chunks,
        text: request.text,
    })
}

#[tauri::command]
pub async fn tts_transcribe(
    request: TtsTranscribeRequest,
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<TtsTranscribeResult> {
    use tauri::Manager;
    let paths = paths.inner().clone();
    let settings = load_settings(&paths)?;
    let sample_rate = request.sample_rate.unwrap_or(16_000);
    let samples = crate::voice_runtime::decode_pcm16_base64(&request.audio_base64)
        .map_err(CommandError::ModelControlFailed)?;
    if samples.is_empty() {
        return Err(CommandError::ModelControlFailed(
            "no audio captured".to_string(),
        ));
    }

    let engine = settings.selected_stt_engine;
    let (text, engine_name) = tauri::async_runtime::spawn_blocking(move || match engine {
        SttEngineId::GptRealtime2 => crate::realtime_voice::transcribe(sample_rate, &samples)
            .map(|text| (text, "gpt-realtime-2".to_string())),
        _ => {
            let runtime = app.state::<VoiceRuntime>();
            parakeet_transcribe(runtime.inner(), &paths, sample_rate, &samples)
                .map(|text| (text, "parakeet".to_string()))
        }
    })
    .await
    .map_err(|error| CommandError::ModelControlFailed(format!("transcribe task: {error}")))?
    .map_err(CommandError::ModelControlFailed)?;

    Ok(TtsTranscribeResult {
        text: text.trim().to_string(),
        engine: engine_name,
    })
}

const MCP_STT_MAX_SECONDS: usize = 180;
const MCP_STT_SAMPLE_RATE: u32 = 16_000;

fn resample_mcp_audio(mono: &[f32], from_rate: u32) -> Result<Vec<f32>, String> {
    if from_rate == 0 || from_rate > 192_000 {
        return Err("MCP audio has an invalid sample rate".into());
    }
    if mono.is_empty() {
        return Err("MCP audio contains no samples".into());
    }
    if mono.len() > from_rate as usize * MCP_STT_MAX_SECONDS {
        return Err("MCP audio exceeds the three-minute transcription limit".into());
    }
    if from_rate == MCP_STT_SAMPLE_RATE {
        return Ok(mono.to_vec());
    }
    let length = mono.len() as u64 * MCP_STT_SAMPLE_RATE as u64 / from_rate as u64;
    let mut output = Vec::with_capacity(length as usize);
    for i in 0..length as usize {
        let pos = i as f64 * from_rate as f64 / MCP_STT_SAMPLE_RATE as f64;
        let index = (pos as usize).min(mono.len() - 1);
        let next = (index + 1).min(mono.len() - 1);
        let fraction = (pos - index as f64) as f32;
        output.push(mono[index] * (1.0 - fraction) + mono[next] * fraction);
    }
    Ok(output)
}

fn decode_mcp_wav(audio: &[u8]) -> Result<Vec<f32>, String> {
    use rodio::Source;
    let decoder = rodio::Decoder::new(std::io::Cursor::new(audio.to_vec()))
        .map_err(|error| format!("WAV decoder rejected audio: {error}"))?;
    let rate = decoder.sample_rate();
    let channels = decoder.channels() as usize;
    if channels == 0 || channels > 8 || rate == 0 || rate > 192_000 {
        return Err("MCP WAV has unsupported audio channel count or rate".into());
    }
    let limit = rate as usize * MCP_STT_MAX_SECONDS * channels;
    let samples: Vec<f32> = decoder.take(limit + 1)
        .map(|sample| sample as f32 / 32768.0).collect();
    if samples.len() > limit {
        return Err("MCP audio exceeds the three-minute transcription limit".into());
    }
    let mono: Vec<f32> = samples.chunks_exact(channels)
        .map(|frame| frame.iter().sum::<f32>() / channels as f32)
        .collect();
    resample_mcp_audio(&mono, rate)
}

fn decode_mcp_compressed_audio(mime: &str, audio: &[u8]) -> Result<Vec<f32>, String> {
    use std::time::{Duration, Instant};
    if !ffmpeg_available() {
        return Err(format!("ffmpeg is required to decode MCP {mime} audio"));
    }
    let suffix = match mime {
        "audio/mpeg" | "audio/mp3" => ".mp3",
        "audio/ogg" => ".ogg",
        "audio/webm" => ".webm",
        "audio/flac" => ".flac",
        "audio/mp4" | "audio/x-m4a" => ".m4a",
        "audio/aac" => ".aac",
        _ => ".wav",
    };
    let temp = tempfile::tempdir().map_err(|error| format!("audio conversion workspace: {error}"))?;
    let input = temp.path().join(format!("input{suffix}"));
    let output = temp.path().join("mono-16k.f32le");
    std::fs::write(&input, audio).map_err(|error| format!("write temporary audio: {error}"))?;
    let mut command = Command::new("ffmpeg");
    crate::windows_spawn::mark_no_window(&mut command);
    let mut child = command.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-i"])
        .arg(&input)
        .args(["-t", "181", "-ac", "1", "-ar", "16000", "-f", "f32le"])
        .arg(&output)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn().map_err(|error| format!("launch ffmpeg decoder: {error}"))?;
    let started = Instant::now();
    // Decode one second beyond the max to reject long recordings rather than
    // silently transcribing a clipped recording as if it were complete.
    let max_bytes = (MCP_STT_MAX_SECONDS + 1) * MCP_STT_SAMPLE_RATE as usize * 4;
    loop {
        if let Some(status) = child.try_wait().map_err(|error| format!("ffmpeg status: {error}"))? {
            if !status.success() {
                return Err(format!("ffmpeg could not decode MCP {mime} audio"));
            }
            break;
        }
        if started.elapsed() > Duration::from_secs(45)
            || std::fs::metadata(&output).is_ok_and(|metadata| metadata.len() > max_bytes as u64)
        {
            let _ = child.kill();
            let _ = child.wait();
            return Err("MCP audio decoding exceeded the duration, size, or execution limit".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let pcm = std::fs::read(&output).map_err(|error| format!("read decoded MCP audio: {error}"))?;
    if pcm.len() > max_bytes || pcm.len() % 4 != 0 {
        return Err("MCP audio decoded to an invalid or oversized sample stream".into());
    }
    let samples: Vec<f32> = pcm.chunks_exact(4)
        .map(|bytes| f32::from_le_bytes(bytes.try_into().unwrap())).collect();
    if samples.len() > MCP_STT_MAX_SECONDS * MCP_STT_SAMPLE_RATE as usize {
        return Err("MCP audio exceeds the three-minute transcription limit".into());
    }
    if samples.is_empty() {
        return Err("MCP audio contains no speech samples".into());
    }
    Ok(samples)
}

/// Decode standard MCP audio containers and use the STT provider selected in
/// Integrations. The model only receives text, never audio bytes or secrets.
pub(crate) async fn transcribe_mcp_audio(
    app: AppHandle, mime: String, bytes: Vec<u8>,
) -> Result<(String, String), String> {
    use tauri::Manager;
    let paths = app.state::<CodeDwellerPaths>().inner().clone();
    let settings = load_settings(&paths).map_err(|error| format!("{error:?}"))?;
    match settings.selected_stt_engine {
        SttEngineId::GptRealtime2 if !crate::realtime_voice::key_present() =>
            return Err("selected cloud STT provider is not connected".into()),
        SttEngineId::Parakeet if crate::voice_models::parakeet_files(&paths).is_none()
            || !crate::voice_sidecar::is_installed(&paths) =>
            return Err("selected local STT provider is not installed".into()),
        _ => {}
    }
    let samples = tauri::async_runtime::spawn_blocking(move || {
        if matches!(mime.as_str(), "audio/wav" | "audio/wave" | "audio/x-wav") {
            decode_mcp_wav(&bytes).or_else(|error| {
                if error.contains("three-minute") {
                    Err(error)
                } else {
                    decode_mcp_compressed_audio(&mime, &bytes)
                }
            })
        } else {
            decode_mcp_compressed_audio(&mime, &bytes)
        }
    }).await.map_err(|error| format!("MCP audio decode task: {error}"))??;
    let engine = settings.selected_stt_engine;
    tauri::async_runtime::spawn_blocking(move || {
        match engine {
            SttEngineId::GptRealtime2 =>
                crate::realtime_voice::transcribe(MCP_STT_SAMPLE_RATE, &samples)
                    .map(|text| ("gpt-realtime-2".to_string(), text.trim().to_string())),
            _ => {
                let runtime = app.state::<VoiceRuntime>();
                parakeet_transcribe(runtime.inner(), &paths, MCP_STT_SAMPLE_RATE, &samples)
                    .map(|text| ("parakeet".to_string(), text.trim().to_string()))
            }
        }
    }).await.map_err(|error| format!("MCP transcription task: {error}"))?
}

/// Fire-and-forget install; progress streams over `voice-install:progress`.
#[tauri::command]
pub fn tts_install_engine(
    request: TtsInstallRequest,
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<()> {
    let paths = paths.inner().clone();
    match request.engine.as_str() {
        "parakeet" | "kokoro" => {
            let kind = crate::voice_models::VoiceModelKind::from_engine_id(&request.engine)
                .expect("validated engine id");
            tauri::async_runtime::spawn_blocking(move || {
                let _ = crate::voice_models::install_bundle(&app, &paths, kind);
            });
            Ok(())
        }
        "omnivoice" => {
            tauri::async_runtime::spawn_blocking(move || {
                let _ = crate::omnivoice_sidecar::install(&app, &paths);
            });
            Ok(())
        }
        other => Err(CommandError::ModelControlFailed(format!(
            "engine {other} has no install flow"
        ))),
    }
}

#[tauri::command]
pub fn tts_stream_begin(
    paths: State<'_, CodeDwellerPaths>,
    voice: State<'_, VoiceRuntime>,
    runtime: State<'_, TtsRuntimeState>,
) -> CommandResult<TtsStreamStatus> {
    let settings = load_settings(paths.inner())?;
    let mut guard = stream_guard(&runtime)?;
    if !settings.chat_tts_enabled {
        *guard = None;
        voice.set_stream_active(false);
        return Ok(TtsStreamStatus {
            active: false,
            chunks_enqueued: 0,
        });
    }
    // Cancel whatever is still speaking from the previous reply.
    voice.stop_speech();
    *guard = Some(StreamSession {
        chunker: SentenceChunker::new(),
        generation: voice.current_generation(),
        engine: settings.selected_tts_engine.synth_engine(),
        voice: settings.selected_voice.clone(),
        speed: settings.speed,
    });
    // Hold the "playback finished" watcher open across sentence-chunk gaps until
    // tts_stream_end; without this the pause between chunks would read as silence.
    voice.set_stream_active(true);
    Ok(TtsStreamStatus {
        active: true,
        chunks_enqueued: 0,
    })
}

#[tauri::command]
pub fn tts_stream_feed(
    request: TtsStreamFeedRequest,
    paths: State<'_, CodeDwellerPaths>,
    voice: State<'_, VoiceRuntime>,
    runtime: State<'_, TtsRuntimeState>,
) -> CommandResult<TtsStreamStatus> {
    let mut guard = stream_guard(&runtime)?;
    let Some(session) = guard.as_mut() else {
        return Ok(TtsStreamStatus {
            active: false,
            chunks_enqueued: 0,
        });
    };
    // A stop() after begin invalidates the session.
    if session.generation != voice.current_generation() {
        *guard = None;
        return Ok(TtsStreamStatus {
            active: false,
            chunks_enqueued: 0,
        });
    }
    let chunks = session.chunker.push(&request.delta);
    let count = chunks.len();
    enqueue_session_chunks(voice.inner(), paths.inner(), session, chunks)?;
    Ok(TtsStreamStatus {
        active: true,
        chunks_enqueued: count,
    })
}

#[tauri::command]
pub fn tts_stream_end(
    paths: State<'_, CodeDwellerPaths>,
    voice: State<'_, VoiceRuntime>,
    runtime: State<'_, TtsRuntimeState>,
) -> CommandResult<TtsStreamStatus> {
    // The LLM stream is done feeding text; from here only already-queued audio
    // remains, so let the watcher emit "finished" once the sink drains.
    voice.set_stream_active(false);
    let mut guard = stream_guard(&runtime)?;
    let Some(mut session) = guard.take() else {
        return Ok(TtsStreamStatus {
            active: false,
            chunks_enqueued: 0,
        });
    };
    if session.generation != voice.current_generation() {
        return Ok(TtsStreamStatus {
            active: false,
            chunks_enqueued: 0,
        });
    }
    let chunks = session.chunker.finish();
    let count = chunks.len();
    enqueue_session_chunks(voice.inner(), paths.inner(), &session, chunks)?;
    Ok(TtsStreamStatus {
        active: false,
        chunks_enqueued: count,
    })
}

#[tauri::command]
pub fn tts_stop(
    voice: State<'_, VoiceRuntime>,
    runtime: State<'_, TtsRuntimeState>,
) -> CommandResult<()> {
    voice.stop_speech();
    if let Ok(mut guard) = runtime.stream.lock() {
        *guard = None;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Internals
// ---------------------------------------------------------------------------

fn stream_guard<'a>(
    runtime: &'a State<'_, TtsRuntimeState>,
) -> CommandResult<std::sync::MutexGuard<'a, Option<StreamSession>>> {
    runtime
        .stream
        .lock()
        .map_err(|_| CommandError::ModelControlFailed("tts stream state poisoned".to_string()))
}

fn enqueue_text(
    voice: &VoiceRuntime,
    paths: &CodeDwellerPaths,
    settings: &TtsSettings,
    text: &str,
) -> CommandResult<usize> {
    let chunks = chunk_text(text);
    let session = StreamSession {
        chunker: SentenceChunker::new(),
        generation: voice.current_generation(),
        engine: settings.selected_tts_engine.synth_engine(),
        voice: settings.selected_voice.clone(),
        speed: settings.speed,
    };
    let count = chunks.len();
    enqueue_session_chunks(voice, paths, &session, chunks)?;
    Ok(count)
}

fn enqueue_session_chunks(
    voice: &VoiceRuntime,
    paths: &CodeDwellerPaths,
    session: &StreamSession,
    chunks: Vec<String>,
) -> CommandResult<()> {
    for chunk in chunks {
        // Strip markdown before synthesis so the engine speaks words, not
        // symbols ("**" → silence, fenced code → "code block").
        let spoken = crate::voice_runtime::sanitize_for_speech(&chunk);
        if spoken.trim().is_empty() {
            continue;
        }
        voice
            .enqueue(SynthJob {
                generation: session.generation,
                engine: session.engine,
                text: spoken,
                paths: paths.clone(),
                speed: session.speed,
                voice: session.voice.clone(),
            })
            .map_err(CommandError::ModelControlFailed)?;
    }
    Ok(())
}

pub(crate) fn parakeet_transcribe(
    _runtime: &VoiceRuntime,
    paths: &CodeDwellerPaths,
    sample_rate: u32,
    samples: &[f32],
) -> Result<String, String> {
    let files = crate::voice_models::parakeet_files(paths)
        .ok_or_else(|| "Parakeet model files are not installed".to_string())?;
    crate::voice_sidecar::transcribe(paths, &files, sample_rate, samples)
}

/// Saved voice-clone reference for the OmniVoice sidecar.
pub(crate) fn voice_clone_profile(paths: &CodeDwellerPaths) -> Option<(String, Option<String>)> {
    let settings = load_settings(paths).ok()?;
    if !settings.voice_profile_saved {
        return None;
    }
    let ref_audio = settings.ref_audio_path?;
    if !Path::new(&ref_audio).is_file() {
        return None;
    }
    Some((ref_audio, settings.ref_text))
}

fn import_voice_reference(
    runtime: &VoiceRuntime,
    paths: &CodeDwellerPaths,
    source_path: &str,
) -> CommandResult<TtsVoiceCheckResult> {
    let source = PathBuf::from(source_path);
    if !source.is_file() {
        return Err(CommandError::ModelControlFailed(
            "Selected voice reference file does not exist.".to_string(),
        ));
    }
    fs::create_dir_all(voice_root(paths)).map_err(|error| {
        CommandError::ModelControlFailed(format!("create voice reference folder: {error}"))
    })?;
    let normalized = voice_root(paths).join("omnivoice-reference.wav");
    normalize_reference_audio(&source, &normalized)?;
    let samples = decode_reference_wav_pcm16(&normalized)?;
    let duration_seconds = samples.len() as f32 / 24_000.0;
    let peak = samples
        .iter()
        .fold(0.0_f32, |peak, sample| peak.max(sample.abs()));
    let peak_db = if peak > 0.0 {
        20.0 * peak.log10()
    } else {
        -120.0
    };
    let active_speech_ratio = if samples.is_empty() {
        0.0
    } else {
        samples.iter().filter(|sample| sample.abs() > 0.015).count() as f32 / samples.len() as f32
    };
    let input = TtsVoiceCheckInput {
        filename: normalized
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "omnivoice-reference.wav".to_string()),
        duration_seconds,
        sample_rate_hz: 24_000,
        channels: 1,
        bit_depth: 16,
        active_speech_ratio,
        peak_db,
        snr_db: 30.0,
        audio_base64: None,
    };
    let mut result = run_voice_clone_checks(&input);
    if !result.passed {
        return Ok(result);
    }
    let ref_text = parakeet_transcribe(runtime, paths, 24_000, &samples)
        .map_err(CommandError::ModelControlFailed)?
        .trim()
        .to_string();
    if ref_text.is_empty() {
        return Ok(failed(
            "Could not derive reference transcript from the selected audio.",
            "transcript",
            result.checks_run,
        ));
    }
    result.ref_text = Some(ref_text.clone());
    result.message = "Voice reference saved.".to_string();

    let mut settings = load_settings(paths)?;
    settings.ref_audio_path = Some(normalized.to_string_lossy().to_string());
    settings.ref_text = Some(ref_text);
    settings.voice_profile_saved = true;
    settings.updated_at = now();
    save_settings(paths, &settings)?;
    Ok(result)
}

fn normalize_reference_audio(source: &Path, dest: &Path) -> CommandResult<()> {
    let mut command = Command::new("ffmpeg");
    crate::windows_spawn::mark_no_window(&mut command);
    let output = command
        .args(["-y", "-i"])
        .arg(source)
        .args(["-t", "15", "-ac", "1", "-ar", "24000", "-sample_fmt", "s16"])
        .arg(dest)
        .output()
        .map_err(|error| CommandError::ModelControlFailed(format!("run ffmpeg: {error}")))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(CommandError::ModelControlFailed(format!(
            "ffmpeg could not convert reference audio: {}",
            String::from_utf8_lossy(&output.stderr)
                .lines()
                .rev()
                .find(|line| !line.trim().is_empty())
                .unwrap_or("unknown error")
        )))
    }
}

fn decode_reference_wav_pcm16(path: &Path) -> CommandResult<Vec<f32>> {
    let bytes = fs::read(path).map_err(|error| {
        CommandError::ModelControlFailed(format!("read normalized voice reference: {error}"))
    })?;
    let data_start = bytes
        .windows(4)
        .position(|window| window == b"data")
        .and_then(|pos| pos.checked_add(8))
        .ok_or_else(|| {
            CommandError::ModelControlFailed("normalized WAV has no data chunk".to_string())
        })?;
    let pcm = &bytes[data_start..];
    if pcm.len() % 2 != 0 {
        return Err(CommandError::ModelControlFailed(
            "normalized WAV is not 16-bit PCM".to_string(),
        ));
    }
    Ok(pcm
        .chunks_exact(2)
        .map(|pair| i16::from_le_bytes([pair[0], pair[1]]) as f32 / 32768.0)
        .collect())
}

fn tts_state(
    paths: &CodeDwellerPaths,
    last_synth_error: Option<String>,
    synth_status: Option<String>,
) -> CommandResult<TtsState> {
    let settings = load_settings(paths)?;
    let providers = vec![
        local_card(paths, &settings, "parakeet", "stt"),
        realtime_card(paths, &settings, "stt"),
        local_card(paths, &settings, "kokoro", "tts"),
        omnivoice_card(paths, &settings),
        realtime_card(paths, &settings, "tts"),
    ];
    Ok(TtsState {
        data_root: paths.data_root.to_string_lossy().to_string(),
        settings_path: settings_path(paths).to_string_lossy().to_string(),
        voice_root: voice_root(paths).to_string_lossy().to_string(),
        ffmpeg_available: ffmpeg_available(),
        hardware_recommendation: crate::omnivoice_sidecar::route_summary(paths),
        settings,
        providers,
        last_synth_error,
        synth_status,
        timestamp: now(),
    })
}

fn local_card(
    paths: &CodeDwellerPaths,
    settings: &TtsSettings,
    id: &str,
    group: &str,
) -> TtsProviderCard {
    let kind = crate::voice_models::VoiceModelKind::from_engine_id(id).expect("known engine id");
    let installed = crate::voice_sidecar::is_installed(paths)
        && crate::voice_models::is_installed(paths, kind);
    let selected = match group {
        "stt" => settings.selected_stt_engine == SttEngineId::Parakeet && id == "parakeet",
        _ => settings.selected_tts_engine == TtsEngineId::Kokoro && id == "kokoro",
    };
    TtsProviderCard {
        id: id.to_string(),
        group: group.to_string(),
        label: match id {
            "parakeet" => "Parakeet TDT 0.6B".to_string(),
            _ => "Kokoro 82M v1.0".to_string(),
        },
        kind: "local".to_string(),
        connected: installed,
        selected,
        status: if installed { "ready" } else { "not-installed" }.to_string(),
        account: None,
        voices: match id {
            "kokoro" => (0..=crate::voice_runtime::KOKORO_MAX_SPEAKER_ID)
                .map(|n| format!("kokoro-{n}"))
                .collect(),
            _ => Vec::new(),
        },
        allows_clone: false,
        requires_api_key: false,
        recommendation: match id {
            "parakeet" => "CPU-only, ~30× realtime — zero VRAM cost.".to_string(),
            _ => "CPU-only, faster than realtime — recommended default.".to_string(),
        },
        install_path: installed.then(|| crate::voice_models::install_path(paths, kind)),
        download_label: (!installed).then(|| kind.approx_download_label().to_string()),
    }
}

fn omnivoice_card(paths: &CodeDwellerPaths, settings: &TtsSettings) -> TtsProviderCard {
    let installed = crate::omnivoice_sidecar::is_installed(paths);
    let weights = installed && crate::omnivoice_sidecar::weights_present(paths);
    TtsProviderCard {
        id: "omnivoice".to_string(),
        group: "tts".to_string(),
        label: "OmniVoice 613M".to_string(),
        kind: "local".to_string(),
        connected: installed,
        selected: settings.selected_tts_engine == TtsEngineId::Omnivoice,
        status: if !installed {
            "not-installed"
        } else if weights {
            "ready"
        } else {
            "weights-pending"
        }
        .to_string(),
        account: None,
        voices: vec!["clone".to_string()],
        allows_clone: true,
        requires_api_key: false,
        recommendation: crate::omnivoice_sidecar::route_summary(paths),
        install_path: installed.then(|| crate::omnivoice_sidecar::install_path(paths)),
        download_label: (!installed)
            .then(|| "~200 MB–2.5 GB deps + ~2 GB weights on first use".to_string()),
    }
}

fn realtime_card(paths: &CodeDwellerPaths, settings: &TtsSettings, group: &str) -> TtsProviderCard {
    let _ = paths;
    let connected = crate::realtime_voice::key_present();
    let selected = match group {
        "stt" => settings.selected_stt_engine == SttEngineId::GptRealtime2,
        _ => settings.selected_tts_engine == TtsEngineId::GptRealtime2,
    };
    TtsProviderCard {
        id: "gpt-realtime-2".to_string(),
        group: group.to_string(),
        label: "OpenAI gpt-realtime-2".to_string(),
        kind: "cloud".to_string(),
        connected,
        selected,
        status: if connected { "ready" } else { "needs-api-key" }.to_string(),
        account: connected.then(|| "key stored in keyring".to_string()),
        voices: if group == "tts" {
            vec![
                "realtime-marin".to_string(),
                "realtime-cedar".to_string(),
                "realtime-alloy".to_string(),
            ]
        } else {
            Vec::new()
        },
        allows_clone: false,
        requires_api_key: true,
        recommendation: "Cloud fallback — one key covers both STT and TTS lanes.".to_string(),
        install_path: None,
        download_label: None,
    }
}

pub(crate) fn ffmpeg_available() -> bool {
    let mut command = Command::new("ffmpeg");
    crate::windows_spawn::mark_no_window(&mut command);
    command
        .arg("-version")
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

// Validation checks: format, duration, quality thresholds. Real logic kept
// from the original implementation.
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
        ref_text: None,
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

fn default_voice_for(engine: TtsEngineId) -> &'static str {
    match engine {
        TtsEngineId::Kokoro | TtsEngineId::Unknown => "kokoro-0",
        TtsEngineId::Omnivoice => "clone",
        TtsEngineId::GptRealtime2 => "realtime-marin",
    }
}

fn settings_path(paths: &CodeDwellerPaths) -> PathBuf {
    paths.config.join(SETTINGS_FILE)
}

fn voice_root(paths: &CodeDwellerPaths) -> PathBuf {
    paths.data_root.join("voices")
}

pub(crate) fn load_settings(paths: &CodeDwellerPaths) -> CommandResult<TtsSettings> {
    let path = settings_path(paths);
    if !path.is_file() {
        let settings = TtsSettings::default();
        save_settings(paths, &settings)?;
        return Ok(settings);
    }
    let raw = fs::read_to_string(&path)
        .map_err(|error| CommandError::ModelControlFailed(format!("read TTS settings: {error}")))?;
    // Old placeholder-era files (different engine enum, missing fields) fall
    // back to defaults rather than erroring the whole Integrations tab.
    let mut settings: TtsSettings = serde_json::from_str(&raw).unwrap_or_default();
    if settings.selected_stt_engine == SttEngineId::Unknown {
        settings.selected_stt_engine = SttEngineId::default();
    }
    if settings.selected_tts_engine == TtsEngineId::Unknown {
        settings.selected_tts_engine = TtsEngineId::default();
    }
    Ok(settings)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_wav_decodes_to_stt_mono_pcm_at_16khz() {
        let frames = 1600u32;
        let mut wav = b"RIFF".to_vec();
        wav.extend_from_slice(&(36 + frames * 2).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&16_000u32.to_le_bytes());
        wav.extend_from_slice(&32_000u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(frames * 2).to_le_bytes());
        for i in 0..frames {
            wav.extend_from_slice(&(if i % 2 == 0 { 16_384i16 } else { -16_384i16 }).to_le_bytes());
        }
        let audio = decode_mcp_wav(&wav).unwrap();
        assert_eq!(audio.len(), frames as usize);
        assert!((audio[0] - 0.5).abs() < 0.01);
        assert!((audio[1] + 0.5).abs() < 0.01);
        assert!(decode_mcp_wav(b"not-a-wav").is_err());
    }

    #[test]
    fn mcp_stt_resampling_limits_duration_and_rejects_invalid_rates() {
        let mono = vec![0.25; 48_000];
        let output = resample_mcp_audio(&mono, 48_000).unwrap();
        assert_eq!(output.len(), 16_000);
        assert!((output[12] - 0.25).abs() < 0.001);
        assert!(resample_mcp_audio(&mono, 0).is_err());
        assert!(resample_mcp_audio(&mono, 200_000).is_err());
        assert!(resample_mcp_audio(&vec![0.0; 16_000 * 181], 16_000).is_err());
    }

    #[test]
    fn legacy_settings_migrate_to_defaults() {
        // Placeholder-era file shape: selectedEngine with a removed id.
        let raw = r#"{
            "chatTtsEnabled": true,
            "systemVoiceEnabled": false,
            "selectedEngine": "faster-qwen",
            "selectedVoice": "clone",
            "speed": 1.0,
            "updatedAt": "2026-01-01T00:00:00Z"
        }"#;
        let settings: TtsSettings = serde_json::from_str(raw).unwrap_or_default();
        assert!(settings.chat_tts_enabled);
        assert_eq!(settings.selected_stt_engine, SttEngineId::Parakeet);
        assert_eq!(settings.selected_tts_engine, TtsEngineId::Kokoro);
    }

    #[test]
    fn unknown_engine_ids_fall_back() {
        let raw = r#"{ "selectedTtsEngine": "orpheus", "selectedSttEngine": "whisper" }"#;
        let settings: TtsSettings = serde_json::from_str(raw).unwrap_or_default();
        assert_eq!(settings.selected_stt_engine, SttEngineId::Unknown);
        assert_eq!(settings.selected_tts_engine, TtsEngineId::Unknown);
        // load_settings normalizes Unknown to defaults; mirror that here.
        let mut settings = settings;
        if settings.selected_stt_engine == SttEngineId::Unknown {
            settings.selected_stt_engine = SttEngineId::default();
        }
        if settings.selected_tts_engine == TtsEngineId::Unknown {
            settings.selected_tts_engine = TtsEngineId::default();
        }
        assert_eq!(settings.selected_tts_engine, TtsEngineId::Kokoro);
    }

    #[test]
    fn clone_checks_reject_bad_audio() {
        let input = TtsVoiceCheckInput {
            filename: "ref.mp3".to_string(),
            duration_seconds: 10.0,
            sample_rate_hz: 44_100,
            channels: 1,
            bit_depth: 16,
            active_speech_ratio: 0.9,
            peak_db: -3.0,
            snr_db: 30.0,
            audio_base64: None,
        };
        assert!(!run_voice_clone_checks(&input).passed);
    }
}
