//! OpenAI gpt-realtime-2 cloud voice client: one stored API key serves both
//! the STT lane (transcription session) and the TTS lane (verbatim speech
//! response) over the Realtime WebSocket API.
//!
//! The callers (synth worker thread, `spawn_blocking` command bodies) are
//! synchronous, so each lane runs a short-lived WS session under
//! `tauri::async_runtime::block_on`. Audio wire format is 16-bit PCM at
//! 24 kHz both directions.

use crate::secure_keyring;
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::time::Duration;
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};

pub const KEYRING_TARGET: &str = "CodeDweller_VOICE_OPENAI_REALTIME";
const REALTIME_MODEL: &str = "gpt-realtime-2";
const REALTIME_URL: &str = "wss://api.openai.com/v1/realtime";
const SAMPLE_RATE: u32 = 24_000;
const SESSION_TIMEOUT: Duration = Duration::from_secs(120);

pub fn key_present() -> bool {
    secure_keyring::get(KEYRING_TARGET).ok().flatten().is_some()
}

fn api_key() -> Result<String, String> {
    secure_keyring::get(KEYRING_TARGET)
        .map_err(|error| format!("read realtime voice key: {error}"))?
        .ok_or_else(|| "OpenAI Realtime API key is not connected.".to_string())
}

/// Cheap REST probe used by the Connect flow before the key is persisted.
pub fn validate_key(key: &str) -> Result<(), String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|error| format!("validation client: {error}"))?;
    let response = client
        .get(format!("https://api.openai.com/v1/models/{REALTIME_MODEL}"))
        .bearer_auth(key)
        .send()
        .map_err(|error| format!("reach OpenAI API: {error}"))?;
    match response.status().as_u16() {
        200 => Ok(()),
        401 | 403 => Err("OpenAI rejected this API key.".to_string()),
        404 => Err(format!(
            "This key works but has no access to {REALTIME_MODEL}."
        )),
        status => Err(format!("OpenAI key validation returned HTTP {status}")),
    }
}

/// TTS lane: speak `text` verbatim, returning mono f32 samples at 24 kHz.
pub fn synthesize(text: &str, voice: &str) -> Result<(u32, Vec<f32>), String> {
    let key = api_key()?;
    let text = text.to_string();
    let voice = normalize_voice(voice);
    tauri::async_runtime::block_on(async move {
        tokio::time::timeout(SESSION_TIMEOUT, synthesize_session(&key, &text, &voice))
            .await
            .map_err(|_| "realtime TTS session timed out".to_string())?
    })
    .map(|samples| (SAMPLE_RATE, samples))
}

/// STT lane: transcribe mono f32 samples (any of 16/24 kHz — pass the rate).
pub fn transcribe(sample_rate: u32, samples: &[f32]) -> Result<String, String> {
    let key = api_key()?;
    let pcm = to_pcm16_24k(sample_rate, samples);
    tauri::async_runtime::block_on(async move {
        tokio::time::timeout(SESSION_TIMEOUT, transcribe_session(&key, &pcm))
            .await
            .map_err(|_| "realtime transcription session timed out".to_string())?
    })
}

type WsStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect(key: &str, intent: Option<&str>) -> Result<WsStream, String> {
    let url = match intent {
        Some(intent) => format!("{REALTIME_URL}?intent={intent}"),
        None => format!("{REALTIME_URL}?model={REALTIME_MODEL}"),
    };
    let mut request = url
        .into_client_request()
        .map_err(|error| format!("realtime url: {error}"))?;
    request.headers_mut().insert(
        "Authorization",
        format!("Bearer {key}")
            .parse()
            .map_err(|_| "authorization header".to_string())?,
    );
    let (stream, _) = tokio_tungstenite::connect_async(request)
        .await
        .map_err(|error| format!("realtime connect: {error}"))?;
    Ok(stream)
}

async fn send_event(ws: &mut WsStream, event: Value) -> Result<(), String> {
    ws.send(Message::Text(event.to_string()))
        .await
        .map_err(|error| format!("realtime send: {error}"))
}

async fn next_event(ws: &mut WsStream) -> Result<Option<Value>, String> {
    loop {
        match ws.next().await {
            Some(Ok(Message::Text(text))) => {
                return serde_json::from_str::<Value>(&text)
                    .map(Some)
                    .map_err(|error| format!("realtime event parse: {error}"));
            }
            Some(Ok(Message::Close(_))) | None => return Ok(None),
            Some(Ok(_)) => continue, // ping/pong/binary — ignore
            Some(Err(error)) => return Err(format!("realtime receive: {error}")),
        }
    }
}

fn event_error(event: &Value) -> Option<String> {
    if event.get("type").and_then(Value::as_str) == Some("error") {
        Some(
            event
                .pointer("/error/message")
                .and_then(Value::as_str)
                .unwrap_or("unknown realtime error")
                .to_string(),
        )
    } else {
        None
    }
}

async fn synthesize_session(key: &str, text: &str, voice: &str) -> Result<Vec<f32>, String> {
    let mut ws = connect(key, None).await?;

    send_event(
        &mut ws,
        json!({
            "type": "session.update",
            "session": {
                "type": "realtime",
                "output_modalities": ["audio"],
                "audio": {
                    "output": {
                        "format": { "type": "audio/pcm", "rate": SAMPLE_RATE },
                        "voice": voice,
                    }
                },
                "instructions": "You are a text-to-speech engine. Speak the user's message verbatim, exactly as written, adding nothing and omitting nothing.",
            }
        }),
    )
    .await?;
    send_event(
        &mut ws,
        json!({
            "type": "conversation.item.create",
            "item": {
                "type": "message",
                "role": "user",
                "content": [{ "type": "input_text", "text": text }],
            }
        }),
    )
    .await?;
    send_event(&mut ws, json!({ "type": "response.create" })).await?;

    let mut samples = Vec::new();
    while let Some(event) = next_event(&mut ws).await? {
        if let Some(message) = event_error(&event) {
            return Err(format!("realtime TTS error: {message}"));
        }
        match event.get("type").and_then(Value::as_str) {
            // GA event name, with the beta name accepted for compatibility.
            Some("response.output_audio.delta") | Some("response.audio.delta") => {
                if let Some(delta) = event.get("delta").and_then(Value::as_str) {
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(delta)
                        .map_err(|error| format!("realtime audio decode: {error}"))?;
                    samples.extend(
                        bytes
                            .chunks_exact(2)
                            .map(|pair| i16::from_le_bytes([pair[0], pair[1]]) as f32 / 32768.0),
                    );
                }
            }
            Some("response.done") => break,
            _ => {}
        }
    }
    let _ = ws.close(None).await;
    if samples.is_empty() {
        return Err("realtime TTS returned no audio".to_string());
    }
    Ok(samples)
}

async fn transcribe_session(key: &str, pcm16: &[u8]) -> Result<String, String> {
    let mut ws = connect(key, Some("transcription")).await?;

    send_event(
        &mut ws,
        json!({
            "type": "session.update",
            "session": {
                "type": "transcription",
                "audio": {
                    "input": {
                        "format": { "type": "audio/pcm", "rate": SAMPLE_RATE },
                        "turn_detection": null,
                        "transcription": { "model": REALTIME_MODEL },
                    }
                }
            }
        }),
    )
    .await?;

    // ~1s of audio per append keeps individual frames well under limits.
    const CHUNK_BYTES: usize = (SAMPLE_RATE as usize) * 2;
    for chunk in pcm16.chunks(CHUNK_BYTES) {
        send_event(
            &mut ws,
            json!({
                "type": "input_audio_buffer.append",
                "audio": base64::engine::general_purpose::STANDARD.encode(chunk),
            }),
        )
        .await?;
    }
    send_event(&mut ws, json!({ "type": "input_audio_buffer.commit" })).await?;

    while let Some(event) = next_event(&mut ws).await? {
        if let Some(message) = event_error(&event) {
            return Err(format!("realtime transcription error: {message}"));
        }
        if let Some(kind) = event.get("type").and_then(Value::as_str) {
            if kind.ends_with("input_audio_transcription.completed") {
                let transcript = event
                    .get("transcript")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                let _ = ws.close(None).await;
                return Ok(transcript);
            }
            if kind.ends_with("input_audio_transcription.failed") {
                return Err("realtime transcription failed".to_string());
            }
        }
    }
    Err("realtime transcription session closed before a transcript arrived".to_string())
}

/// Voice strings arrive as e.g. "realtime-marin"; strip the prefix and fall
/// back to a safe default the model always supports.
fn normalize_voice(voice: &str) -> String {
    let bare = voice.strip_prefix("realtime-").unwrap_or(voice);
    if bare.is_empty() || bare == "default" {
        "marin".to_string()
    } else {
        bare.to_string()
    }
}

/// Convert arbitrary-rate mono f32 to 24 kHz PCM16 LE (linear resample; mic
/// capture arrives at 16 kHz).
fn to_pcm16_24k(sample_rate: u32, samples: &[f32]) -> Vec<u8> {
    let resampled: Vec<f32> = if sample_rate == SAMPLE_RATE || samples.is_empty() {
        samples.to_vec()
    } else {
        let ratio = sample_rate as f64 / SAMPLE_RATE as f64;
        let out_len = ((samples.len() as f64) / ratio).floor() as usize;
        (0..out_len)
            .map(|i| {
                let pos = i as f64 * ratio;
                let base = pos.floor() as usize;
                let frac = (pos - pos.floor()) as f32;
                let a = samples[base.min(samples.len() - 1)];
                let b = samples[(base + 1).min(samples.len() - 1)];
                a + (b - a) * frac
            })
            .collect()
    };
    let mut bytes = Vec::with_capacity(resampled.len() * 2);
    for sample in resampled {
        let clamped = (sample.clamp(-1.0, 1.0) * 32767.0) as i16;
        bytes.extend_from_slice(&clamped.to_le_bytes());
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resample_16k_to_24k_scales_length() {
        let samples = vec![0.0f32; 16_000];
        let pcm = to_pcm16_24k(16_000, &samples);
        // 1 second of 16 kHz becomes ~1 second of 24 kHz PCM16 (2 bytes/sample).
        assert!((pcm.len() as i64 - 48_000).abs() < 8);
    }

    #[test]
    fn voice_names_normalize() {
        assert_eq!(normalize_voice("realtime-marin"), "marin");
        assert_eq!(normalize_voice("cedar"), "cedar");
        assert_eq!(normalize_voice("realtime-default"), "marin");
    }
}
