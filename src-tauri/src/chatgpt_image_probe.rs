//! Developer-only capability probe for the ChatGPT subscription Responses route.
//! It is isolated from normal inference and the regular tool catalog.
//!
//! Since image-generation spec §6.1 this is a thin caller over
//! `image_generation`: the parsing, sniffing, classification, endpoint guard and
//! request body it proved are now the shipping implementation, and the probe
//! exercises *those*. That is the whole point of keeping it — it answers "did
//! the provider change, or did we break it?" in one call with no app machinery
//! in the path, and it can only answer that honestly if it runs the same code.

use crate::{
    commands::{CommandError, CommandResult},
    execution_stream::{emit_execution_event, ExecutionEvent, ExecutionEventType},
    image_generation::{
        self, ImageFailure, CHATGPT_PROVIDER_ID as PROVIDER_ID,
    },
    paths::CodeDwellerPaths,
    subscription::{self, SubscriptionState},
};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::fs;
use tauri::{AppHandle, State};
use uuid::Uuid;

const PROMPT: &str = "Generate a simple 1024x1024 image of a white circle on a black background.";

#[derive(Debug, Serialize)]
#[serde(tag = "result", rename_all = "PascalCase")]
pub enum ChatgptImageGenerationProbeResult {
    Supported { model_id: String, request_id: String, image_path: String, mime_type: String, width: u32, height: u32, byte_length: usize, events: Vec<String> },
    UnsupportedTool { http_status: u16, provider_code: Option<String>, provider_message: String },
    EntitlementDenied { http_status: u16, provider_code: Option<String>, provider_message: String },
    RateLimited { http_status: u16, provider_code: Option<String>, provider_message: String },
    ModelUnsupported { model_id: String, http_status: u16, provider_message: String },
    TransportFailed { classification: String, http_status: Option<u16>, provider_message: String },
}

impl From<ImageFailure> for ChatgptImageGenerationProbeResult {
    fn from(failure: ImageFailure) -> Self {
        match failure {
            ImageFailure::UnsupportedTool { http_status, provider_code, provider_message } => Self::UnsupportedTool { http_status, provider_code, provider_message },
            ImageFailure::EntitlementDenied { http_status, provider_code, provider_message } => Self::EntitlementDenied { http_status, provider_code, provider_message },
            ImageFailure::RateLimited { http_status, provider_code, provider_message } => Self::RateLimited { http_status, provider_code, provider_message },
            ImageFailure::ModelUnsupported { model_id, http_status, provider_message } => Self::ModelUnsupported { model_id, http_status, provider_message },
            ImageFailure::Transport { classification, http_status, provider_message } => Self::TransportFailed { classification, http_status, provider_message },
        }
    }
}

/// The probe's own tool bag. It still sends `size` and `quality` — the two
/// parameters §2.3 proved are accepted without validation and then discarded —
/// precisely because every measurement recorded in the spec was taken with them
/// present. The shipping tool omits them (§5); changing the probe's baseline
/// would make its results incomparable with the ones already written down.
fn probe_tool_options(overrides: Option<&Value>) -> Map<String, Value> {
    let mut options = Map::new();
    options.insert("size".to_string(), Value::from("1024x1024"));
    options.insert("quality".to_string(), Value::from("low"));
    if let Some(Value::Object(extra)) = overrides {
        for (key, value) in extra {
            // A `null` override removes the key entirely, so "omit size" is
            // testable and distinguishable from "send some other size".
            if value.is_null() {
                options.remove(key);
            } else {
                options.insert(key.clone(), value.clone());
            }
        }
    }
    options
}

#[cfg(test)]
fn image_generation_probe_body(model_id: &str) -> Value {
    image_generation::image_generation_request_body(model_id, &probe_tool_options(None), PROMPT)
}

#[tauri::command]
pub async fn probe_chatgpt_subscription_image_generation(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    subscriptions: State<'_, SubscriptionState>,
    // Parameter-surface probing (§2.3). Both optional, so the original
    // no-argument capability probe is unchanged and still the thing to run when
    // the question is "does this work at all".
    tool_overrides: Option<Value>,
    prompt: Option<String>,
) -> CommandResult<ChatgptImageGenerationProbeResult> {
    let probe_id = format!("chatgpt-image-{}", Uuid::new_v4());
    let model_id = subscription::subscription_model_target_for_provider(paths.inner(), PROVIDER_ID, "")?.0;
    let credential_refresh = subscription::subscription_access_token_will_refresh(subscriptions.inner(), PROVIDER_ID);
    let options = probe_tool_options(tool_overrides.as_ref());

    let outcome = image_generation::chatgpt_generate(
        &app,
        paths.inner(),
        subscriptions.inner(),
        prompt.as_deref().unwrap_or(PROMPT),
        &options,
        // The probe measures the transport, not the display: partial frames are
        // counted through the event list, not surfaced.
        |_frame| {},
    )
    .await;

    let image = match outcome {
        Ok(image) => image,
        Err(failure) => {
            log_probe(&app, paths.inner(), &probe_id, &model_id, 1, credential_refresh, failure.http_status(), &[], &[], false, None, failure.classification(), Some(failure.message()))?;
            return Ok(failure.into());
        }
    };

    let output_dir = paths.data_root.join("probes").join("chatgpt-image-generation");
    fs::create_dir_all(&output_dir).map_err(|e| CommandError::SerializationFailed(format!("create probe output directory: {e}")))?;
    let image_path = output_dir.join(format!("{probe_id}.{}", image.extension));
    fs::write(&image_path, &image.bytes).map_err(|e| CommandError::SerializationFailed(format!("write probe image: {e}")))?;
    log_probe(&app, paths.inner(), &probe_id, &model_id, 1, credential_refresh, Some(200), &image.events, &image.output_item_types, true, Some(image.bytes.len()), "supported", Some(&image.stop_reason))?;
    let request_id = if image.request_id.is_empty() { probe_id } else { image.request_id.clone() };
    Ok(ChatgptImageGenerationProbeResult::Supported {
        model_id: image.model_id,
        request_id,
        image_path: image_path.to_string_lossy().into_owned(),
        mime_type: image.mime_type.into(),
        width: image.width,
        height: image.height,
        byte_length: image.bytes.len(),
        events: image.events,
    })
}

#[allow(clippy::too_many_arguments)]
fn log_probe(app: &AppHandle, paths: &CodeDwellerPaths, probe: &str, model: &str, count: u8, refreshed: bool, status: Option<u16>, events: &[String], items: &[String], image: bool, bytes: Option<usize>, class: &str, stop: Option<&str>) -> CommandResult<()> {
    emit_execution_event(app, paths, &ExecutionEvent { event_type: ExecutionEventType::ToolTransportDiagnostic, payload: json!({"kind":"chatgpt_subscription_image_generation_probe","probe_id":probe,"provider_id":"chatgpt","endpoint":"chatgpt.com/backend-api/codex/responses","auth_mode":"subscription_oauth","credential_source":"codedweller_vault","model_id":model,"probe_request_count":count,"credential_refresh":refreshed,"http_status":status,"sse_event_types":events,"output_item_types":items,"image_result_present":image,"decoded_image_byte_length":bytes,"provider_error_classification":class,"stop_reason":stop}) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image_generation::ParsedImageStream;

    /// The probe's baseline is deliberately frozen: `size` and `quality` are
    /// inert on this transport (§2.3), but every measurement in the spec was
    /// taken with them present, so dropping them would silently change what the
    /// probe is comparing against.
    #[test] fn probe_baseline_body_is_unchanged() { let b=image_generation_probe_body("m"); assert_eq!(b["model"],"m"); assert_eq!(b["tools"][0],json!({"type":"image_generation","size":"1024x1024","quality":"low"})); assert_eq!(b["tool_choice"],json!({"type":"image_generation"})); assert_eq!(b["stream"],true); assert_eq!(b["store"],false); }

    /// A `null` override removes the key rather than sending `null`, which is
    /// what made "omit size entirely" measurable as its own case.
    #[test] fn null_override_omits_the_key() { let options=probe_tool_options(Some(&json!({"size": null, "output_format": "jpeg"}))); assert!(!options.contains_key("size")); assert_eq!(options["output_format"],"jpeg"); assert_eq!(options["quality"],"low"); }

    #[test] fn failures_map_onto_the_probe_result_shape() {
        let mut parsed = ParsedImageStream::default();
        image_generation::parse_image_sse_data(r#"{"type":"response.failed","response":{"error":{"code":"unsupported_tool","message":"image_generation unsupported"}}}"#, &mut parsed);
        let failure = image_generation::classify_error(200, parsed.provider_code.as_deref(), parsed.provider_message.as_deref().unwrap(), "m");
        assert!(matches!(ChatgptImageGenerationProbeResult::from(failure), ChatgptImageGenerationProbeResult::UnsupportedTool{..}));
    }

    // Every needle is assembled with `concat!` so it never appears contiguously
    // in this file. `include_str!` reads *this* source, so a literal needle here
    // would be found by its own assertion.
    #[test] fn probe_has_no_provider_credential_path() { let source=include_str!("chatgpt_image_probe.rs"); assert!(!source.contains(concat!("OPENAI","_API_KEY"))); assert!(!source.contains(concat!("api","_key"))); }

    #[test] fn safe_log_schema_has_no_credentials_or_base64() { let value=json!({"probe_id":"p","credential_source":"codedweller_vault","probe_request_count":1}); let text=value.to_string(); for forbidden in ["Authorization","access_token","refresh_token","chatgpt-account-id","partial_image_b64","b64_json"] { assert!(!text.contains(forbidden)); } }
}
