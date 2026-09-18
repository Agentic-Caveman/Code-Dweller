//! Provider-agnostic image generation (docs/specs/image-generation.md).
//!
//! §6.1: the transport internals proven by `chatgpt_image_probe` live here —
//! SSE parsing, image sniffing, error classification, the endpoint guard, and
//! the request-body builder. The probe is now a thin caller over the same code,
//! so it keeps answering "did the provider change, or did we break it?" against
//! the *real* implementation rather than a parallel copy of it.
//!
//! §5: image generation is a capability, not a property of the active chat
//! route. A local model can call `create_image`, which means a local turn can
//! produce a network request to ChatGPT. That is disclosed in the tool
//! description, in the slash command, and in the tool row — never inferable
//! only from the resulting image.

use crate::{
    commands::{CommandError, CommandResult},
    execution_stream::{emit_execution_event, ExecutionEvent, ExecutionEventType},
    frontier_usage::TokenMetric,
    paths::CodeDwellerPaths,
    subscription::{self, SubscriptionState},
    tools::ToolExecutionMetadata,
};
use base64::Engine;
use futures_util::StreamExt;
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::{fs, path::PathBuf};
use tauri::{AppHandle, Manager};
use uuid::Uuid;

pub(crate) const CHATGPT_PROVIDER_ID: &str = "chatgpt";
const REQUIRED_ENDPOINT: &str = "https://chatgpt.com/backend-api/codex/responses";
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// §5 disclosure, carried by the tool description so a model choosing tools
/// reads it and cannot present the capability as local.
pub(crate) const EGRESS_DISCLOSURE: &str = "Sends the prompt to ChatGPT over the network and requires a connected ChatGPT subscription, whatever model is driving this conversation. Subject to that subscription's usage limits. Not a local capability: calling this from a local model still transmits the prompt to OpenAI.";

// ---------------------------------------------------------------------------
// §5 parameter surface. Measured (§2.3), never assumed.
// ---------------------------------------------------------------------------

/// One provider-supported parameter. `values` is the domain the provider
/// enumerated in its own validation errors; empty means free-form.
pub(crate) struct ImageParam {
    pub name: &'static str,
    pub property_type: &'static str,
    pub description: &'static str,
    pub values: &'static [&'static str],
    /// §6.2: `moderation` is real but must not be model-callable — a model must
    /// not be able to lower the provider's content filtering by tool argument.
    /// App-owned parameters are still sent; they just never enter the schema.
    pub model_facing: bool,
}

/// The complete measured surface of the ChatGPT subscription transport (§2.3).
/// `size`, `quality` and every geometry name are deliberately absent: they are
/// either rejected outright or accepted-and-discarded, and §5 forbids offering
/// a parameter that cannot be honoured.
pub(crate) const CHATGPT_IMAGE_PARAMS: &[ImageParam] = &[
    ImageParam {
        name: "output_format",
        property_type: "string",
        description: r#"Encoding for the returned image. One of "png" (lossless, ~9x larger), "webp", or "jpeg" (lossy, much smaller). Defaults to "png"."#,
        values: &["png", "webp", "jpeg"],
        model_facing: true,
    },
    ImageParam {
        name: "background",
        property_type: "string",
        description: r#"One of "transparent", "opaque", or "auto". Use "transparent" for logos, icons, and anything to be composited over another surface."#,
        values: &["transparent", "opaque", "auto"],
        model_facing: true,
    },
    ImageParam {
        name: "input_fidelity",
        property_type: "string",
        description: r#"One of "high" or "low". How closely the result should track the literal wording of the prompt."#,
        values: &["high", "low"],
        model_facing: true,
    },
    ImageParam {
        name: "moderation",
        property_type: "string",
        description: r#"One of "auto" or "low". Application-owned: never exposed to the model."#,
        values: &["auto", "low"],
        model_facing: false,
    },
    ImageParam {
        name: "partial_images",
        property_type: "number",
        description: "Number of progressive frames to stream before the final image. Application-owned: it serves the display, not the model.",
        values: &[],
        model_facing: false,
    },
];

/// §6.4: progressive frames are a display concern, so the count is set by the
/// app rather than by the caller.
const PARTIAL_IMAGE_FRAMES: u64 = 3;

/// Schema properties for `create_image`, generated from the measured surface
/// rather than hand-written (§5). A parameter that cannot be honoured never
/// reaches this list, so the model can never select one and be silently
/// overridden.
pub(crate) fn model_facing_tool_properties() -> Vec<(&'static str, &'static str, &'static str)> {
    CHATGPT_IMAGE_PARAMS
        .iter()
        .filter(|param| param.model_facing)
        .map(|param| (param.name, param.property_type, param.description))
        .collect()
}

/// Validate caller-supplied options against the measured domains before the
/// request leaves. A bad value would be rejected by the provider anyway; doing
/// it here turns a remote round-trip into a local error naming the domain.
fn validated_tool_options(args: &Value) -> Result<Map<String, Value>, String> {
    let mut options = Map::new();
    for param in CHATGPT_IMAGE_PARAMS {
        if !param.model_facing {
            continue;
        }
        let Some(value) = args.get(param.name) else {
            continue;
        };
        if value.is_null() {
            continue;
        }
        let Some(text) = value.as_str() else {
            return Err(format!("{} must be a string", param.name));
        };
        if !param.values.is_empty() && !param.values.contains(&text) {
            return Err(format!(
                "invalid {}: {text:?}. Supported values are: {}",
                param.name,
                param.values.join(", ")
            ));
        }
        options.insert(param.name.to_string(), Value::from(text));
    }
    options.insert(
        "partial_images".to_string(),
        Value::from(PARTIAL_IMAGE_FRAMES),
    );
    Ok(options)
}

// ---------------------------------------------------------------------------
// Transport
// ---------------------------------------------------------------------------

pub(crate) fn ensure_chatgpt_subscription_endpoint(endpoint: &str) -> Result<(), String> {
    (endpoint == REQUIRED_ENDPOINT)
        .then_some(())
        .ok_or_else(|| format!("aborted: resolved endpoint is not {REQUIRED_ENDPOINT}"))
}

/// The one request-body shape for this transport. The endpoint guard and this
/// builder travel together so the real path is as unable to silently fall back
/// to the plain OpenAI API as the probe is (§6.1).
pub(crate) fn image_generation_request_body(
    model_id: &str,
    tool_options: &Map<String, Value>,
    prompt: &str,
) -> Value {
    let mut tool = Map::new();
    tool.insert("type".to_string(), Value::from("image_generation"));
    for (key, value) in tool_options {
        if value.is_null() {
            tool.remove(key);
        } else {
            tool.insert(key.clone(), value.clone());
        }
    }
    json!({
        "model": model_id,
        "input": [{"role":"user","content":[{"type":"input_text","text": prompt}]}],
        "tools": [Value::Object(tool)],
        "tool_choice": {"type":"image_generation"},
        "stream": true,
        "store": false
    })
}

#[derive(Default, Debug)]
pub(crate) struct ParsedImageStream {
    pub events: Vec<String>,
    pub output_item_types: Vec<String>,
    pub final_image_base64: Option<String>,
    pub partial_image_base64: Option<String>,
    pub provider_code: Option<String>,
    pub provider_message: Option<String>,
    pub stop_reason: String,
}

/// A provider failure, classified. Rendered by the probe into its own result
/// enum and by the tool into an error string, so both paths agree on what
/// happened.
#[derive(Debug, Clone)]
pub(crate) enum ImageFailure {
    UnsupportedTool {
        http_status: u16,
        provider_code: Option<String>,
        provider_message: String,
    },
    EntitlementDenied {
        http_status: u16,
        provider_code: Option<String>,
        provider_message: String,
    },
    /// §8.3: a throttled request must not read as a bug. It arrives as its own
    /// classification with the provider's own message.
    RateLimited {
        http_status: u16,
        provider_code: Option<String>,
        provider_message: String,
    },
    ModelUnsupported {
        model_id: String,
        http_status: u16,
        provider_message: String,
    },
    Transport {
        classification: String,
        http_status: Option<u16>,
        provider_message: String,
    },
}

impl ImageFailure {
    pub(crate) fn classification(&self) -> &str {
        match self {
            ImageFailure::UnsupportedTool { .. } => "unsupported_tool",
            ImageFailure::EntitlementDenied { .. } => "entitlement_denied",
            ImageFailure::RateLimited { .. } => "rate_limited",
            ImageFailure::ModelUnsupported { .. } => "model_unsupported",
            ImageFailure::Transport { classification, .. } => classification,
        }
    }

    pub(crate) fn message(&self) -> &str {
        match self {
            ImageFailure::UnsupportedTool {
                provider_message, ..
            }
            | ImageFailure::EntitlementDenied {
                provider_message, ..
            }
            | ImageFailure::RateLimited {
                provider_message, ..
            }
            | ImageFailure::ModelUnsupported {
                provider_message, ..
            }
            | ImageFailure::Transport {
                provider_message, ..
            } => provider_message,
        }
    }

    pub(crate) fn http_status(&self) -> Option<u16> {
        match self {
            ImageFailure::UnsupportedTool { http_status, .. }
            | ImageFailure::EntitlementDenied { http_status, .. }
            | ImageFailure::RateLimited { http_status, .. }
            | ImageFailure::ModelUnsupported { http_status, .. } => Some(*http_status),
            ImageFailure::Transport { http_status, .. } => *http_status,
        }
    }
}

pub(crate) fn classify_error(
    status: u16,
    code: Option<&str>,
    message: &str,
    model: &str,
) -> ImageFailure {
    let lower = format!("{} {message}", code.unwrap_or("")).to_ascii_lowercase();
    // §8.3 first: "quota" also appears in entitlement language, so the
    // rate-limit shape has to be tested before the entitlement shape or a
    // throttle would be reported as a plan problem the user cannot fix.
    if status == 429
        || lower.contains("rate limit")
        || lower.contains("rate_limit")
        || lower.contains("too many requests")
        || lower.contains("try again later")
    {
        ImageFailure::RateLimited {
            http_status: status,
            provider_code: code.map(str::to_owned),
            provider_message: message.into(),
        }
    } else if lower.contains("entitlement")
        || lower.contains("plan")
        || lower.contains("permission")
        || lower.contains("quota")
    {
        ImageFailure::EntitlementDenied {
            http_status: status,
            provider_code: code.map(str::to_owned),
            provider_message: message.into(),
        }
    } else if lower.contains("model")
        && (lower.contains("unsupported")
            || lower.contains("not available")
            || lower.contains("incompatible"))
    {
        ImageFailure::ModelUnsupported {
            model_id: model.into(),
            http_status: status,
            provider_message: message.into(),
        }
    } else if lower.contains("image_generation")
        || lower.contains("tool_choice")
        || lower.contains("unsupported_tool")
        || lower.contains("unknown tool")
    {
        ImageFailure::UnsupportedTool {
            http_status: status,
            provider_code: code.map(str::to_owned),
            provider_message: message.into(),
        }
    } else {
        ImageFailure::Transport {
            classification: if status == 401 || status == 403 {
                "authentication_failure"
            } else {
                "provider_error"
            }
            .into(),
            http_status: Some(status),
            provider_message: message.into(),
        }
    }
}

fn transport_failure(classification: &str, status: Option<u16>, message: &str) -> ImageFailure {
    ImageFailure::Transport {
        classification: classification.into(),
        http_status: status,
        provider_message: message.into(),
    }
}

pub(crate) fn drain_complete_sse_lines(pending: &mut String, state: &mut ParsedImageStream) {
    while let Some(index) = pending.find('\n') {
        let line = pending[..index].trim_end_matches('\r').to_owned();
        pending.drain(..=index);
        parse_sse_line(&line, state);
    }
}

pub(crate) fn parse_pending_sse(pending: &str, state: &mut ParsedImageStream) {
    if !pending.is_empty() {
        parse_sse_line(pending.trim_end_matches('\r'), state);
    }
}

fn parse_sse_line(line: &str, state: &mut ParsedImageStream) {
    if let Some(data) = line.strip_prefix("data:") {
        parse_image_sse_data(data.trim(), state);
    }
}

pub(crate) fn parse_image_sse_data(data: &str, state: &mut ParsedImageStream) {
    if data == "[DONE]" {
        state.stop_reason = "done".into();
        return;
    }
    let Ok(value) = serde_json::from_str::<Value>(data) else {
        return;
    };
    let event = value.get("type").and_then(Value::as_str).unwrap_or("");
    if !event.is_empty() {
        state.events.push(event.into());
    }
    if let Some(item) = value.get("item") {
        collect_output_item(item, state);
    }
    if let Some(response) = value.get("response") {
        if let Some(output) = response.get("output").and_then(Value::as_array) {
            for item in output {
                collect_output_item(item, state);
            }
        }
    }
    collect_image_payload(&value, event.contains("partial_image"), state);
    if matches!(
        event,
        "response.failed" | "response.incomplete" | "response.error"
    ) {
        let source = value
            .get("error")
            .or_else(|| value.get("response").and_then(|r| r.get("error")))
            .unwrap_or(&value);
        state.provider_code = source
            .get("code")
            .and_then(Value::as_str)
            .map(str::to_owned);
        state.provider_message = source
            .get("message")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| {
                value
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            });
        if state.provider_message.is_none() {
            state.provider_message = Some(format!("provider emitted {event}"));
        }
        state.stop_reason = event.into();
    } else if event == "response.completed" {
        state.stop_reason = "completed".into();
    }
}

fn collect_output_item(item: &Value, state: &mut ParsedImageStream) {
    if let Some(kind) = item.get("type").and_then(Value::as_str) {
        state.output_item_types.push(kind.into());
    }
    collect_image_payload(item, false, state);
}

fn collect_image_payload(value: &Value, partial_event: bool, state: &mut ParsedImageStream) {
    if let Some(encoded) = value
        .get("partial_image_b64")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        state.partial_image_base64 = Some(encoded.into());
    }
    if !partial_event {
        for key in ["result", "b64_json", "image_base64"] {
            if let Some(encoded) = value
                .get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                state.final_image_base64 = Some(encoded.into());
            }
        }
    }
}

pub(crate) fn provider_error(body: &str) -> (Option<String>, String) {
    let parsed: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let error = parsed.get("error").unwrap_or(&parsed);
    (
        error.get("code").and_then(Value::as_str).map(str::to_owned),
        error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or(body)
            .chars()
            .take(400)
            .collect(),
    )
}

pub(crate) fn chatgpt_account_id_from_access_token(token: &str) -> Option<String> {
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(token.split('.').nth(1)?)
        .ok()?;
    serde_json::from_slice::<Value>(&bytes)
        .ok()?
        .get("https://api.openai.com/auth")?
        .get("chatgpt_account_id")?
        .as_str()
        .map(str::to_owned)
}

// ---------------------------------------------------------------------------
// Image sniffing
// ---------------------------------------------------------------------------

/// JPEG dimensions: walk the segment chain to the first Start-Of-Frame, whose
/// payload begins `[precision][height u16][width u16]`. Needed because
/// `output_format: "jpeg"` is honoured by the ChatGPT transport (§2.2) — before
/// this, a JPEG response was reported as `invalid_image` and the sniffer, not
/// the provider, was the thing that failed.
fn sniff_jpeg(bytes: &[u8]) -> Option<(&'static str, &'static str, u32, u32)> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut cursor = 2usize;
    while cursor + 3 < bytes.len() {
        if bytes[cursor] != 0xFF {
            cursor += 1;
            continue;
        }
        let marker = bytes[cursor + 1];
        // Padding fill bytes, and standalone markers that carry no length field.
        if marker == 0xFF || (0xD0..=0xD9).contains(&marker) || marker == 0x01 {
            cursor += 2;
            continue;
        }
        let length = u16::from_be_bytes([bytes[cursor + 2], bytes[cursor + 3]]) as usize;
        // SOF0-3, SOF5-7, SOF9-11, SOF13-15 carry the frame geometry. C4/C8/CC
        // share the range but are Huffman/arithmetic tables, not frames.
        let is_sof = matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
        if is_sof {
            // Reads through `cursor + 8`, so that index must exist.
            if cursor + 9 > bytes.len() {
                return None;
            }
            let height = u16::from_be_bytes([bytes[cursor + 5], bytes[cursor + 6]]) as u32;
            let width = u16::from_be_bytes([bytes[cursor + 7], bytes[cursor + 8]]) as u32;
            return (width > 0 && height > 0).then_some(("image/jpeg", "jpg", width, height));
        }
        if length < 2 {
            return None;
        }
        cursor += 2 + length;
    }
    None
}

/// WebP dimensions (§8.2). `webp` is an officially supported `output_format`,
/// so the sniffer has to know it before the option can be exposed — otherwise
/// the app reports `invalid_image` for a perfectly good provider response, the
/// exact failure JPEG produced before §2.2.
///
/// Three chunk layouts share the RIFF/WEBP container:
///   VP8  (lossy)    — 14-bit width/height after the 3-byte start code
///   VP8L (lossless) — 14-bit each, bit-packed into a little-endian u32
///   VP8X (extended) — 24-bit canvas size minus one
fn sniff_webp(bytes: &[u8]) -> Option<(&'static str, &'static str, u32, u32)> {
    if bytes.len() < 30 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return None;
    }
    let (width, height) = match &bytes[12..16] {
        b"VP8 " => {
            // 3-byte frame tag, then the 0x9D012A sync code, then the sizes.
            if &bytes[23..26] != &[0x9D, 0x01, 0x2A] {
                return None;
            }
            (
                (u16::from_le_bytes([bytes[26], bytes[27]]) & 0x3FFF) as u32,
                (u16::from_le_bytes([bytes[28], bytes[29]]) & 0x3FFF) as u32,
            )
        }
        b"VP8L" => {
            if bytes[20] != 0x2F {
                return None;
            }
            let packed = u32::from_le_bytes([bytes[21], bytes[22], bytes[23], bytes[24]]);
            ((packed & 0x3FFF) + 1, ((packed >> 14) & 0x3FFF) + 1)
        }
        b"VP8X" => (
            u32::from_le_bytes([bytes[24], bytes[25], bytes[26], 0]) + 1,
            u32::from_le_bytes([bytes[27], bytes[28], bytes[29], 0]) + 1,
        ),
        _ => return None,
    };
    (width > 0 && height > 0).then_some(("image/webp", "webp", width, height))
}

pub(crate) fn sniff_image(bytes: &[u8]) -> Option<(&'static str, &'static str, u32, u32)> {
    if let Some(jpeg) = sniff_jpeg(bytes) {
        return Some(jpeg);
    }
    if let Some(webp) = sniff_webp(bytes) {
        return Some(webp);
    }
    if bytes.len() >= 24 && &bytes[..8] == b"\x89PNG\r\n\x1a\n" {
        return Some((
            "image/png",
            "png",
            u32::from_be_bytes(bytes[16..20].try_into().ok()?),
            u32::from_be_bytes(bytes[20..24].try_into().ok()?),
        ));
    }
    if bytes.len() >= 10 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
        return Some((
            "image/gif",
            "gif",
            u16::from_le_bytes(bytes[6..8].try_into().ok()?) as u32,
            u16::from_le_bytes(bytes[8..10].try_into().ok()?) as u32,
        ));
    }
    None
}

/// The formats the sniffer can read. Named so the `invalid_image` message tells
/// the truth about our own limits instead of implying a provider fault.
const SNIFFABLE_FORMATS: &str = "PNG, JPEG, WebP or GIF";

// ---------------------------------------------------------------------------
// The provider seam (§5)
// ---------------------------------------------------------------------------

/// A generated image and everything measured about the request that produced
/// it. Provider-neutral: a second provider fills the same struct.
pub(crate) struct GeneratedImage {
    pub provider_id: &'static str,
    pub model_id: String,
    pub request_id: String,
    pub mime_type: &'static str,
    pub extension: &'static str,
    pub width: u32,
    pub height: u32,
    pub bytes: Vec<u8>,
    pub events: Vec<String>,
    pub output_item_types: Vec<String>,
    pub stop_reason: String,
}

/// §6.5 — what one generation contributed to usage. Provider-defined, never
/// synthesised here: a fabricated dollar figure is worse than an honest
/// "not applicable".
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UsageContribution {
    pub provider_id: String,
    pub model_id: String,
    pub image_count: u32,
    pub cost_usd: TokenMetric,
    pub tokens: TokenMetric,
}

fn chatgpt_accounting(model_id: &str) -> UsageContribution {
    UsageContribution {
        provider_id: CHATGPT_PROVIDER_ID.to_string(),
        model_id: model_id.to_string(),
        image_count: 1,
        // The ChatGPT subscription is not token-metered and publishes no
        // per-image price. `not_applicable` is the measured truth.
        cost_usd: TokenMetric::not_applicable()
            .with_note("covered by the connected ChatGPT subscription; not token-metered"),
        tokens: TokenMetric::not_applicable()
            .with_note("image generation on this transport reports no token usage"),
    }
}

/// Generate one image against the ChatGPT subscription transport.
///
/// `on_partial` receives each progressive frame as base64 as it arrives (§6.4).
/// There is exactly one image-generation POST and no response retry or provider
/// fallback.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn chatgpt_generate(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    subscriptions: &SubscriptionState,
    prompt: &str,
    tool_options: &Map<String, Value>,
    mut on_partial: impl FnMut(&str),
) -> Result<GeneratedImage, ImageFailure> {
    let model_id =
        subscription::subscription_model_target_for_provider(paths, CHATGPT_PROVIDER_ID, "")
            .map_err(|error| {
                transport_failure("configuration", None, &format!("{error:?}"))
            })?
            .0;
    let endpoint = subscription::subscription_responses_endpoint_for_provider(
        paths,
        CHATGPT_PROVIDER_ID,
    )
    .map_err(|error| transport_failure("configuration", None, &format!("{error:?}")))?;
    ensure_chatgpt_subscription_endpoint(&endpoint)
        .map_err(|message| transport_failure("endpoint_guard", None, &message))?;

    let token = subscription::subscription_access_token(
        app,
        paths,
        subscriptions,
        CHATGPT_PROVIDER_ID,
        false,
    )
    .await
    .map_err(|error| transport_failure("authentication_failure", None, &format!("{error:?}")))?;
    let account_id = chatgpt_account_id_from_access_token(&token);
    let mut request = crate::http_client::shared_client()
        .post(&endpoint)
        .header("content-type", "application/json")
        .header("accept", "text/event-stream")
        .header("user-agent", USER_AGENT)
        .header("origin", "https://chatgpt.com")
        .header("referer", "https://chatgpt.com/")
        .header("openai-beta", "responses=experimental")
        .header("originator", "codex_cli_rs")
        .header("session_id", Uuid::new_v4().to_string())
        .bearer_auth(token)
        .json(&image_generation_request_body(
            &model_id,
            tool_options,
            prompt,
        ));
    if let Some(id) = account_id {
        request = request.header("chatgpt-account-id", id);
    }
    let response = request
        .send()
        .await
        .map_err(|error| transport_failure("transport", None, &format!("send image generation request: {error}")))?;
    let status = response.status().as_u16();
    let request_id = response
        .headers()
        .get("x-request-id")
        .or_else(|| response.headers().get("request-id"))
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_owned();
    if !response.status().is_success() {
        let (code, message) = provider_error(&response.text().await.unwrap_or_default());
        return Err(classify_error(status, code.as_deref(), &message, &model_id));
    }

    let mut parsed = ParsedImageStream::default();
    let mut stream = response.bytes_stream();
    let mut pending = String::new();
    let mut emitted_partial: Option<String> = None;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| {
            transport_failure("stream_read", Some(status), &format!("{error:?}"))
        })?;
        pending.push_str(&String::from_utf8_lossy(&chunk));
        drain_complete_sse_lines(&mut pending, &mut parsed);
        // Emit each distinct partial once, as it arrives. §6.4 renders whatever
        // frames turn up rather than expecting a fixed count (§8.6).
        if let Some(frame) = parsed.partial_image_base64.as_deref() {
            if emitted_partial.as_deref() != Some(frame) {
                on_partial(frame);
                emitted_partial = Some(frame.to_string());
            }
        }
    }
    parse_pending_sse(&pending, &mut parsed);

    if let Some(message) = parsed.provider_message.as_deref() {
        return Err(classify_error(
            status,
            parsed.provider_code.as_deref(),
            message,
            &model_id,
        ));
    }
    // `ParsedImageStream` enforces final-over-partial precedence, so a late
    // partial can never be mistaken for the completed image.
    let Some(encoded) = parsed.final_image_base64.as_deref() else {
        let (class, message) = if parsed.partial_image_base64.is_some() {
            (
                "partial_image_only",
                "only partial_image_b64 arrived; no final image result was returned",
            )
        } else {
            (
                "unsupported_response",
                "response did not include a final image_generation_call result",
            )
        };
        return Err(transport_failure(class, Some(status), message));
    };
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| {
            transport_failure(
                "invalid_base64",
                Some(status),
                "final image result was not valid base64",
            )
        })?;
    let Some((mime_type, extension, width, height)) = sniff_image(&bytes) else {
        return Err(transport_failure(
            "invalid_image",
            Some(status),
            &format!("decoded result was not readable as {SNIFFABLE_FORMATS}"),
        ));
    };
    Ok(GeneratedImage {
        provider_id: CHATGPT_PROVIDER_ID,
        model_id,
        request_id,
        mime_type,
        extension,
        width,
        height,
        bytes,
        events: parsed.events,
        output_item_types: parsed.output_item_types,
        stop_reason: parsed.stop_reason,
    })
}

// ---------------------------------------------------------------------------
// §7 Storage
// ---------------------------------------------------------------------------

/// Generated images live beside the session that produced them and last exactly
/// as long as it does (§8.4): permanently deleting a session removes its images
/// with it. Calls with no session (agent/autonomous execution) land in
/// `unbound`, which nothing prunes automatically — those are not reachable from
/// a transcript, so silently expiring them would lose them with no trace.
pub(crate) fn session_image_dir(paths: &CodeDwellerPaths, session_id: Option<&str>) -> PathBuf {
    let scope = session_id
        .map(str::trim)
        .filter(|id| !id.is_empty() && id.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_'))
        .unwrap_or("unbound");
    paths.sessions.join("images").join(scope)
}

/// Remove a session's generated images. Called when the session is permanently
/// deleted, so the retention rule is enforced rather than merely documented.
pub(crate) fn remove_session_images(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<()> {
    let session_id = session_id.trim();
    if session_id.is_empty()
        || !session_id
            .chars()
            .all(|character| character.is_alphanumeric() || character == '-' || character == '_')
    {
        return Err(CommandError::SessionFailed(
            "invalid session image scope".to_string(),
        ));
    }
    let dir = paths.sessions.join("images").join(session_id);
    match fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(CommandError::SessionFailed(format!(
            "remove session images: {error}"
        ))),
    }
}

/// Read a stored generated image back as base64. Chat history keeps the path,
/// not the bytes, so reopening a session rehydrates the image from disk instead
/// of carrying megabytes of base64 through session storage.
#[tauri::command]
pub fn generated_image_data(
    paths: tauri::State<'_, CodeDwellerPaths>,
    path: String,
) -> CommandResult<Option<Value>> {
    let candidate = PathBuf::from(&path);
    let root = paths.sessions.join("images");
    // Only ever serve files this module wrote. Canonicalizing both sides keeps
    // a `..` segment from walking out of the image root.
    let (Ok(canonical), Ok(root)) = (candidate.canonicalize(), root.canonicalize()) else {
        return Ok(None);
    };
    if !canonical.starts_with(&root) {
        return Err(CommandError::SerializationFailed(
            "path is outside the generated-image directory".to_string(),
        ));
    }
    let Ok(bytes) = fs::read(&canonical) else {
        return Ok(None);
    };
    let Some((mime_type, _, width, height)) = sniff_image(&bytes) else {
        return Ok(None);
    };
    Ok(Some(json!({
        "path": canonical.to_string_lossy(),
        "mimeType": mime_type,
        "width": width,
        "height": height,
        "byteLength": bytes.len(),
        "imageBase64": base64::engine::general_purpose::STANDARD.encode(&bytes),
    })))
}

/// §5 — whether the capability is available at all, and why not when it is not.
/// The slash command reads this so an unavailable command says so up front
/// rather than failing after the user has committed to the request.
#[tauri::command]
pub fn image_generation_availability(
    paths: tauri::State<'_, CodeDwellerPaths>,
    subscriptions: tauri::State<'_, SubscriptionState>,
) -> CommandResult<Value> {
    let connected = subscriptions.is_provider_connected(paths.inner(), CHATGPT_PROVIDER_ID);
    Ok(json!({
        "available": connected,
        "providerId": CHATGPT_PROVIDER_ID,
        "disclosure": EGRESS_DISCLOSURE,
        "reason": if connected {
            Value::Null
        } else {
            Value::from("No ChatGPT subscription is connected. Image generation runs through ChatGPT regardless of the model driving this conversation; connect one in Model Control Center to enable it.")
        },
    }))
}

// ---------------------------------------------------------------------------
// §6.2 The tool
// ---------------------------------------------------------------------------

pub(crate) async fn execute_create_image(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    args: &Value,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    let prompt = args
        .get("prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| "prompt is required".to_string())?;
    let options = validated_tool_options(args)?;

    let subscriptions = app
        .try_state::<SubscriptionState>()
        .ok_or_else(|| "subscription state is unavailable".to_string())?;
    if !subscriptions.is_provider_connected(paths, CHATGPT_PROVIDER_ID) {
        return Err(
            "No ChatGPT subscription is connected. create_image generates through ChatGPT whatever model is driving this conversation, so it cannot run without one."
                .to_string(),
        );
    }

    // §8.5 — the prompt leaves the machine, and this path does not go through
    // the chat request builder, so it does not inherit that builder's secret
    // policy. Apply it here: vault every detected secret to an opaque handle,
    // then fail closed by redacting anything the commit pass left behind.
    let vault = app.state::<std::sync::Arc<crate::secret_vault::SecretVault>>();
    let committed = crate::secret_sanitizer::commit(prompt, &vault)
        .map_err(|error| format!("secret policy failed on the image prompt: {error}"))?;
    let outbound = if crate::secret_sanitizer::detect(&committed.text).matches.is_empty() {
        committed.text.clone()
    } else {
        crate::secret_sanitizer::redact_detected(&committed.text)
    };

    let tool_call_id = metadata.tool_call_id.clone().unwrap_or_default();
    let host_message_id = metadata.host_message_id.clone();
    let request_id = metadata.request_id.clone();
    let session_id = metadata.session_id.clone();
    let image_id = format!("image-{}", Uuid::new_v4());

    let emit_frame = |kind: ExecutionEventType, payload: Value| {
        let _ = emit_execution_event(
            app,
            paths,
            &ExecutionEvent {
                event_type: kind,
                payload,
            },
        );
    };
    let frame_base = json!({
        "imageId": &image_id,
        "toolCallId": &tool_call_id,
        "hostMessageId": &host_message_id,
        "requestId": &request_id,
        "providerId": CHATGPT_PROVIDER_ID,
    });
    let with_base = |extra: Value| {
        let mut merged = frame_base.clone();
        if let (Some(target), Some(source)) = (merged.as_object_mut(), extra.as_object()) {
            for (key, value) in source {
                target.insert(key.clone(), value.clone());
            }
        }
        merged
    };

    // Placeholder first, at the final footprint, so the card never jumps when
    // the image resolves (§6.3).
    emit_frame(
        ExecutionEventType::ImageGenerationStarted,
        with_base(json!({ "prompt": &outbound })),
    );

    let result = chatgpt_generate(app, paths, &subscriptions, &outbound, &options, |frame| {
        let _ = emit_execution_event(
            app,
            paths,
            &ExecutionEvent {
                event_type: ExecutionEventType::ImageGenerationProgressed,
                payload: with_base(json!({ "imageBase64": frame })),
            },
        );
    })
    .await;

    let image = match result {
        Ok(image) => image,
        Err(failure) => {
            emit_frame(
                ExecutionEventType::ImageGenerationFailed,
                with_base(json!({
                    "classification": failure.classification(),
                    "httpStatus": failure.http_status(),
                    "providerMessage": failure.message(),
                })),
            );
            return Err(format!(
                "image generation failed ({}): {}",
                failure.classification(),
                failure.message()
            ));
        }
    };

    let dir = session_image_dir(paths, session_id.as_deref());
    fs::create_dir_all(&dir).map_err(|error| format!("create image directory: {error}"))?;
    let image_path = dir.join(format!("{image_id}.{}", image.extension));
    fs::write(&image_path, &image.bytes).map_err(|error| format!("write image: {error}"))?;

    let accounting = chatgpt_accounting(&image.model_id);
    let stored_path = image_path.to_string_lossy().into_owned();
    emit_frame(
        ExecutionEventType::ImageGenerationCompleted,
        with_base(json!({
            "path": &stored_path,
            "mimeType": image.mime_type,
            "width": image.width,
            "height": image.height,
            "byteLength": image.bytes.len(),
            "modelId": &image.model_id,
            "prompt": &outbound,
            "imageBase64": base64::engine::general_purpose::STANDARD.encode(&image.bytes),
            "accounting": &accounting,
        })),
    );
    // Transport diagnostics carry no image bytes — the shape of the exchange,
    // not its payload.
    emit_frame(
        ExecutionEventType::ToolTransportDiagnostic,
        json!({
            "kind": "image_generation",
            "imageId": &image_id,
            "providerId": CHATGPT_PROVIDER_ID,
            "endpoint": "chatgpt.com/backend-api/codex/responses",
            "authMode": "subscription_oauth",
            "modelId": &image.model_id,
            "requestId": &image.request_id,
            "sseEventTypes": &image.events,
            "outputItemTypes": &image.output_item_types,
            "stopReason": &image.stop_reason,
            "toolOptions": Value::Object(options.clone()),
            "byteLength": image.bytes.len(),
        }),
    );

    // The model gets the facts, not the bytes: a base64 image in the tool
    // result would blow the context window it is about to reason in.
    Ok(json!({
        "ok": true,
        "imageId": image_id,
        "path": stored_path,
        "providerId": image.provider_id,
        "modelId": image.model_id,
        "mimeType": image.mime_type,
        "width": image.width,
        "height": image.height,
        "byteLength": image.bytes.len(),
        "networkEgress": {
            "provider": "ChatGPT",
            "endpoint": "chatgpt.com/backend-api/codex/responses",
            "promptTransmitted": true,
        },
        "accounting": accounting,
        "displayedInChat": true,
        "note": "The image is already shown to the user in this conversation. Describe what was generated; do not restate the prompt as if it were the result.",
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_guard_rejects_api_openai() {
        assert!(ensure_chatgpt_subscription_endpoint("https://api.openai.com/v1/responses").is_err());
    }

    #[test]
    fn request_body_is_an_exact_image_request() {
        let mut options = Map::new();
        options.insert("output_format".into(), Value::from("jpeg"));
        let body = image_generation_request_body("m", &options, "a cat");
        assert_eq!(body["model"], "m");
        assert_eq!(
            body["tools"][0],
            json!({"type": "image_generation", "output_format": "jpeg"})
        );
        assert_eq!(body["tool_choice"], json!({"type": "image_generation"}));
        assert_eq!(body["stream"], true);
        assert_eq!(body["store"], false);
    }

    /// §5's load-bearing invariant. A schema offering `size` would look
    /// reasonable, match the public Images API, and be a fabrication: the
    /// provider accepts the key without validating it and then discards it
    /// (§2.3), so the model would select a size, be told nothing, and describe
    /// the image it asked for rather than the one it got.
    #[test]
    fn schema_never_offers_a_parameter_the_provider_discards() {
        let names: Vec<&str> = model_facing_tool_properties()
            .into_iter()
            .map(|(name, _, _)| name)
            .collect();
        for discarded in ["size", "quality", "aspect_ratio", "width", "height", "n"] {
            assert!(!names.contains(&discarded), "{discarded} must not be offered");
        }
        assert!(names.contains(&"output_format"));
        assert!(names.contains(&"background"));
    }

    /// §6.2 — `moderation` is a real provider parameter, which is exactly why
    /// it must not be model-callable.
    #[test]
    fn moderation_is_supported_but_never_model_facing() {
        let moderation = CHATGPT_IMAGE_PARAMS
            .iter()
            .find(|param| param.name == "moderation")
            .expect("moderation is part of the measured surface");
        assert!(!moderation.model_facing);
        assert!(!model_facing_tool_properties()
            .iter()
            .any(|(name, _, _)| *name == "moderation"));
    }

    #[test]
    fn model_supplied_options_are_validated_against_the_measured_domain() {
        let error = validated_tool_options(&json!({"output_format": "tiff"})).unwrap_err();
        assert!(error.contains("png"), "the domain must be named: {error}");
        let ok = validated_tool_options(&json!({"output_format": "jpeg"})).unwrap();
        assert_eq!(ok["output_format"], "jpeg");
        // Progressive frames are app-owned, so they are always requested.
        assert_eq!(ok["partial_images"], json!(PARTIAL_IMAGE_FRAMES));
    }

    #[test]
    fn model_cannot_lower_moderation_by_argument() {
        let options = validated_tool_options(&json!({"moderation": "low"})).unwrap();
        assert!(!options.contains_key("moderation"));
    }

    #[test]
    fn partial_image_b64_is_parsed_but_not_final() {
        let mut parsed = ParsedImageStream::default();
        parse_image_sse_data(
            r#"{"type":"response.image_generation_call.partial_image","partial_image_b64":"cA=="}"#,
            &mut parsed,
        );
        assert_eq!(parsed.partial_image_base64.as_deref(), Some("cA=="));
        assert!(parsed.final_image_base64.is_none());
    }

    #[test]
    fn final_replaces_partial_for_selection() {
        let mut parsed = ParsedImageStream::default();
        parse_image_sse_data(
            r#"{"type":"response.image_generation_call.partial_image","partial_image_b64":"cA=="}"#,
            &mut parsed,
        );
        parse_image_sse_data(
            r#"{"type":"response.output_item.done","item":{"type":"image_generation_call","result":"Zg=="}}"#,
            &mut parsed,
        );
        assert_eq!(parsed.final_image_base64.as_deref(), Some("Zg=="));
    }

    #[test]
    fn final_record_without_newline_is_parsed() {
        let mut parsed = ParsedImageStream::default();
        parse_pending_sse(
            "data: {\"type\":\"response.completed\",\"response\":{\"output\":[{\"type\":\"image_generation_call\",\"result\":\"Zg==\"}]}}",
            &mut parsed,
        );
        assert_eq!(parsed.final_image_base64.as_deref(), Some("Zg=="));
    }

    #[test]
    fn failed_and_incomplete_http_200_are_preserved() {
        for event in ["response.failed", "response.incomplete"] {
            let mut parsed = ParsedImageStream::default();
            parse_image_sse_data(
                &format!(
                    r#"{{"type":"{event}","response":{{"error":{{"code":"unsupported_tool","message":"image_generation unsupported"}}}}}}"#
                ),
                &mut parsed,
            );
            assert_eq!(parsed.provider_code.as_deref(), Some("unsupported_tool"));
            assert!(matches!(
                classify_error(
                    200,
                    parsed.provider_code.as_deref(),
                    parsed.provider_message.as_deref().unwrap(),
                    "m"
                ),
                ImageFailure::UnsupportedTool { .. }
            ));
        }
    }

    #[test]
    fn classifications_are_specific() {
        assert!(matches!(
            classify_error(400, Some("unsupported_tool"), "image_generation unsupported", "m"),
            ImageFailure::UnsupportedTool { .. }
        ));
        assert!(matches!(
            classify_error(403, Some("entitlement"), "plan required", "m"),
            ImageFailure::EntitlementDenied { .. }
        ));
    }

    /// §8.3 — a throttle must not read as a bug, and must not be mistaken for
    /// an entitlement problem the user could only "fix" by buying something.
    #[test]
    fn throttling_is_its_own_classification() {
        assert!(matches!(
            classify_error(429, Some("rate_limit_exceeded"), "Too many requests", "m"),
            ImageFailure::RateLimited { .. }
        ));
        assert!(matches!(
            classify_error(200, None, "You have hit the rate limit; try again later", "m"),
            ImageFailure::RateLimited { .. }
        ));
    }

    #[test]
    fn jpeg_dimensions_are_read_from_the_frame_header() {
        // FF D8, an APP0 segment that must be skipped by its length, then SOF0
        // carrying 3x5. Skipping by length is the part worth pinning: a naive
        // scan for 0xFFC0 finds false positives inside segment payloads.
        let mut jpeg = vec![0xFF, 0xD8];
        jpeg.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x06, 0xC0, 0xC0, 0xC0, 0xC0]);
        jpeg.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 0x08, 0x00, 0x05, 0x00, 0x03]);
        assert_eq!(sniff_image(&jpeg), Some(("image/jpeg", "jpg", 3, 5)));
    }

    #[test]
    fn truncated_or_frameless_jpeg_is_rejected_not_guessed() {
        assert_eq!(sniff_image(&[0xFF, 0xD8]), None);
        assert_eq!(sniff_image(&[0xFF, 0xD8, 0xFF, 0xC0, 0x00]), None);
    }

    /// §8.2 — `webp` is an officially supported `output_format`, so the sniffer
    /// has to read it. Without this, a valid provider response is reported as
    /// `invalid_image` and our limitation is recorded as their failure.
    #[test]
    fn webp_dimensions_are_read_for_all_three_chunk_layouts() {
        let mut lossy = b"RIFF\x00\x00\x00\x00WEBPVP8 ".to_vec();
        lossy.extend_from_slice(&[0; 7]); // chunk size + frame tag
        lossy.extend_from_slice(&[0x9D, 0x01, 0x2A]);
        lossy.extend_from_slice(&64u16.to_le_bytes());
        lossy.extend_from_slice(&32u16.to_le_bytes());
        assert_eq!(sniff_image(&lossy), Some(("image/webp", "webp", 64, 32)));

        let mut lossless = b"RIFF\x00\x00\x00\x00WEBPVP8L".to_vec();
        lossless.extend_from_slice(&[0, 0, 0, 0, 0x2F]);
        // 14 bits width-1, then 14 bits height-1.
        lossless.extend_from_slice(&(63u32 | (31u32 << 14)).to_le_bytes());
        lossless.extend_from_slice(&[0; 8]);
        assert_eq!(sniff_image(&lossless), Some(("image/webp", "webp", 64, 32)));

        let mut extended = b"RIFF\x00\x00\x00\x00WEBPVP8X".to_vec();
        extended.extend_from_slice(&[0; 8]); // chunk size + flags + reserved
        extended.extend_from_slice(&[63, 0, 0, 31, 0, 0]);
        assert_eq!(sniff_image(&extended), Some(("image/webp", "webp", 64, 32)));
    }

    #[test]
    fn non_image_bytes_are_rejected() {
        assert_eq!(sniff_image(b"RIFF____WEBPNOPE"), None);
        assert_eq!(sniff_image(b"not an image at all"), None);
    }

    #[test]
    fn mime_matches_extension() {
        let mut png = vec![0; 24];
        png[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        png[16..20].copy_from_slice(&1u32.to_be_bytes());
        png[20..24].copy_from_slice(&2u32.to_be_bytes());
        assert_eq!(sniff_image(&png), Some(("image/png", "png", 1, 2)));
        let gif = b"GIF89a\x01\x00\x02\x00";
        assert_eq!(sniff_image(gif), Some(("image/gif", "gif", 1, 2)));
    }

    /// §6.5 — the ChatGPT subscription is not token-metered. A synthesised
    /// dollar figure would be worse than an honest "not applicable".
    #[test]
    fn subscription_accounting_never_invents_a_cost() {
        let usage = chatgpt_accounting("gpt-5.6-sol");
        assert_eq!(usage.image_count, 1);
        assert!(usage.cost_usd.value.is_none());
        assert!(usage.cost_usd.note.as_deref().unwrap().contains("subscription"));
    }

    /// §7/§8.4 — images belong to their session, and an unbound call must not
    /// be able to steer writes out of the image root via its session id.
    #[test]
    fn image_storage_is_scoped_to_the_session() {
        let root = std::env::temp_dir().join("cd-image-test");
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root);
        let scoped = session_image_dir(&paths, Some("session-1"));
        assert!(scoped.ends_with("images/session-1") || scoped.ends_with("images\\session-1"));
        for hostile in ["../../etc", "a/b", ""] {
            let dir = session_image_dir(&paths, Some(hostile));
            assert!(
                dir.ends_with("unbound"),
                "{hostile:?} must not escape the image root"
            );
        }
        assert!(session_image_dir(&paths, None).ends_with("unbound"));
    }

    // Every needle is assembled with `concat!` so it never appears contiguously
    // in this file. `include_str!` reads *this* source, so a literal needle here
    // would be found by its own assertion.
    #[test]
    fn implementation_has_no_provider_credential_or_retry_path() {
        let source = include_str!("image_generation.rs");
        assert!(!source.contains(concat!("OPENAI", "_API_KEY")));
        assert!(!source.contains(concat!("api", "_key")));
        // One dispatch, so there is no retry loop and no provider fallback: a
        // second image-generation POST would be a second charge against the
        // user's subscription for a request they made once. Matched on the call
        // alone rather than on surrounding whitespace — the previous form keyed
        // on a newline plus exact indentation and therefore passed or failed
        // according to how git checked the file out, which is not the invariant.
        assert_eq!(source.matches(concat!(".send", "()")).count(), 1);
    }
}
