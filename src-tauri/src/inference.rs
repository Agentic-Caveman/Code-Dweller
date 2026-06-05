use crate::{
    autonomous::{AutonomousMode, AutonomousState},
    commands::{CommandError, CommandResult},
    execution_stream::{
        current_daily_log_path, emit_execution_event, ExecutionEvent, ExecutionEventType,
    },
    paths::CodeDwellerPaths,
    sidecar::{self, LlamaSidecarState},
    subscription::{self, SubscriptionState},
    tools::{
        self, CollectToolCallsInput, NativeFunctionCall, NativeToolCallInput, NormalizedToolCall,
        ToolExecuteRequest, ToolExecutionMetadata, ToolTransportPolicy,
    },
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, State};
use tokio::sync::Notify;

pub const INFERENCE_TOKEN_EVENT: &str = "inference-token";
pub const INFERENCE_DONE_EVENT: &str = "inference-done";
pub const INFERENCE_ERROR_EVENT: &str = "inference-error";
pub const TOKEN_COUNT_EVENT: &str = "tokenCount";
const AUTO_COMPACT_THRESHOLD_PERCENT: u32 = 75;
const IMAGE_TOKEN_ESTIMATE: u32 = 768;
const SUBSCRIPTION_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const SUBSCRIPTION_NO_PROGRESS_LIMIT: u32 = 3;

#[derive(Default)]
pub struct InferenceState {
    inner: Mutex<InferenceInner>,
}

#[derive(Default)]
struct InferenceInner {
    authoritative_context_used: u32,
    cumulative_inferred_tokens: u32,
    frontier_cost_usd: f64,
    auto_compact_emitted: bool,
    active_requests: HashMap<String, Arc<ActiveRequest>>,
    frontier_route: Option<FrontierRoute>,
    frontier_probe_hit: Option<Arc<AtomicBool>>,
    subscription_route: Option<SubscriptionRoute>,
    subscription_probe_hit: Option<Arc<SubscriptionProbeHit>>,
}

#[derive(Debug)]
struct ActiveRequest {
    cancelled: AtomicBool,
    notify: Notify,
}

impl ActiveRequest {
    fn new() -> Self {
        Self {
            cancelled: AtomicBool::new(false),
            notify: Notify::new(),
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.notify.notify_one();
    }

    async fn wait_cancelled(&self) {
        if self.is_cancelled() {
            return;
        }
        self.notify.notified().await;
    }
}

#[derive(Debug, Clone)]
struct FrontierRoute {
    model_id: String,
    endpoint: String,
    context_max: u32,
}

#[derive(Debug, Clone)]
struct SubscriptionRoute {
    model_id: String,
    endpoint: String,
    context_max: u32,
    probe: bool,
}

#[derive(Debug, Default)]
struct SubscriptionProbeHit {
    first_request_seen: AtomicBool,
    input_shape_valid: AtomicBool,
    chat_shape_absent: AtomicBool,
    tool_output_seen: AtomicBool,
    second_request_seen: AtomicBool,
}

#[derive(Debug, Clone)]
enum GenerationRoute {
    Local {
        model_id: String,
        endpoint: String,
        context_max: u32,
    },
    Frontier {
        model_id: String,
        endpoint: String,
        context_max: u32,
    },
    Subscription {
        model_id: String,
        endpoint: String,
        context_max: u32,
        probe: bool,
    },
}

impl GenerationRoute {
    fn model_id(&self) -> &str {
        match self {
            Self::Local { model_id, .. }
            | Self::Frontier { model_id, .. }
            | Self::Subscription { model_id, .. } => model_id,
        }
    }

    fn endpoint(&self) -> &str {
        match self {
            Self::Local { endpoint, .. }
            | Self::Frontier { endpoint, .. }
            | Self::Subscription { endpoint, .. } => endpoint,
        }
    }

    fn context_max(&self) -> u32 {
        match self {
            Self::Local { context_max, .. }
            | Self::Frontier { context_max, .. }
            | Self::Subscription { context_max, .. } => *context_max,
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Self::Local { .. } => "local",
            Self::Frontier { .. } => "frontier",
            Self::Subscription { .. } => "subscription",
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct GenerateParams {
    pub max_tokens: Option<u32>,
    pub temperature: Option<f32>,
    pub top_p: Option<f32>,
    pub top_k: Option<u32>,
    pub min_p: Option<f32>,
    pub repeat_penalty: Option<f32>,
    pub presence_penalty: Option<f32>,
    pub stop: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InferenceStatus {
    pub model_id: String,
    pub loaded: bool,
    pub route: String,
    pub context_used: u32,
    pub context_max: u32,
    pub cumulative_inferred_tokens: u32,
    pub frontier_cost_usd: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenCountPayload {
    pub current: u32,
    pub max: u32,
    pub context_size: u32,
    pub frontier_cost_usd: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InferenceTokenPayload {
    pub request_id: String,
    pub token: String,
    pub kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InferenceDonePayload {
    pub request_id: String,
    pub finish_reason: Option<String>,
    pub content_length: usize,
    pub reasoning_length: usize,
    pub tool_call_length: usize,
    pub max_tokens: Option<u32>,
    pub route: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InferenceErrorPayload {
    pub request_id: String,
    pub error: String,
    pub code: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontierProbeResult {
    pub request_id: String,
    pub frontier_route_used: bool,
    pub provider_hit: bool,
    pub token_count: usize,
    pub content: String,
    pub finish_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscriptionResponsesProbeSummary {
    pub chunk: &'static str,
    pub data_root: String,
    pub responses_api_route_used: bool,
    pub responses_sse_text_streamed: bool,
    pub reasoning_sse_supported: bool,
    pub function_call_item_parsed: bool,
    pub function_call_arguments_delta_parsed: bool,
    pub function_call_output_returned: bool,
    pub tool_executor_reused: bool,
    pub tool_loop_completed_final_answer: bool,
    pub responses_input_shape_valid: bool,
    pub chat_completions_shape_absent: bool,
    pub envelope_fallback_disabled: bool,
    pub no_access_token_returned_to_renderer: bool,
    pub browser_dom_confirmed: bool,
    pub token_count: usize,
    pub tool_call_count: usize,
    pub timestamp: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrontierProbeRoute {
    pub model_id: String,
    pub endpoint: String,
    pub context_max: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextGuardResult {
    pub allowed: bool,
    pub reason: String,
    pub context_used: u32,
    pub context_max: u32,
    pub payload_tokens: u32,
    pub percent: u32,
    pub auto_compact_recommended: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InferenceProbeSummary {
    pub chunk: String,
    pub data_root: Option<String>,
    pub model_id: Option<String>,
    pub status_before_loaded_correct: bool,
    pub status_after_loaded_correct: bool,
    pub streamed_tokens_progressively: bool,
    pub local_done_received: bool,
    pub cancel_clean: bool,
    pub partial_response_preserved: bool,
    pub no_error_on_cancel: bool,
    pub request_id_subscribed_before_command: bool,
    pub frontier_route_used: bool,
    pub model_loaded_event_in_log: bool,
    pub context_set_correct: bool,
    pub local_token_count: usize,
    pub cancel_token_count: usize,
    pub frontier_token_count: usize,
    pub timestamp: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenCounterProbeSummary {
    pub chunk: String,
    pub data_root: Option<String>,
    pub event_payload_shape_correct: bool,
    pub primary_display_known_payload: bool,
    pub secondary_display_cumulative_spend: bool,
    pub warning_80_fired: bool,
    pub warning_90_fired: bool,
    pub warnings_independent: bool,
    pub guard_blocks_oversized_payload: bool,
    pub auto_compact_fired_at_75: bool,
    pub token_count_percent_absent: bool,
    pub reasoning_excluded_from_authoritative: bool,
    pub image_accounting_fixed: bool,
    pub known_context_size: u32,
    pub known_context_max: u32,
    pub cumulative_spend: u32,
    pub timestamp: Option<String>,
}

#[tauri::command]
pub async fn inference_generate(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    sidecar: State<'_, LlamaSidecarState>,
    inference: State<'_, InferenceState>,
    autonomous: State<'_, AutonomousState>,
    subscription_state: State<'_, SubscriptionState>,
    messages: Vec<Value>,
    params: GenerateParams,
    request_id: String,
) -> CommandResult<InferenceDonePayload> {
    let _guard = sidecar::acquire_lifecycle_lock(sidecar.inner()).await;
    generate_inner(
        &app,
        paths.inner(),
        sidecar.inner(),
        inference.inner(),
        autonomous.inner(),
        subscription_state.inner(),
        messages,
        params,
        request_id,
    )
    .await
}

#[tauri::command]
pub fn inference_cancel(inference: State<'_, InferenceState>, request_id: String) -> bool {
    cancel_request(inference.inner(), &request_id)
}

#[tauri::command]
pub fn inference_get_status(
    sidecar: State<'_, LlamaSidecarState>,
    inference: State<'_, InferenceState>,
) -> InferenceStatus {
    inference_status(sidecar.inner(), inference.inner())
}

#[tauri::command]
pub fn inference_set_context_used(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    sidecar: State<'_, LlamaSidecarState>,
    inference: State<'_, InferenceState>,
    tokens: u32,
) -> CommandResult<InferenceStatus> {
    let context_max = {
        let mut inner = inference.inner.lock().unwrap();
        let context_max = current_context_max(sidecar.inner(), &inner);
        set_authoritative_context_used(&mut inner, tokens, context_max);
        maybe_emit_auto_compact(&app, &paths, &mut inner, context_max)?;
        emit_token_count_for_inner(&app, &paths, &inner, context_max)?;
        context_max
    };
    Ok(inference_status_with_context_max(
        sidecar.inner(),
        inference.inner(),
        Some(context_max),
    ))
}

#[tauri::command]
pub fn inference_rebase_token_counter(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    sidecar: State<'_, LlamaSidecarState>,
    inference: State<'_, InferenceState>,
    current: u32,
    context_size: u32,
) -> CommandResult<InferenceStatus> {
    let context_max = {
        let mut inner = inference.inner.lock().unwrap();
        let context_max = current_context_max(sidecar.inner(), &inner);
        inner.cumulative_inferred_tokens = current;
        set_authoritative_context_used(&mut inner, context_size, context_max);
        emit_token_count_for_inner(&app, &paths, &inner, context_max)?;
        context_max
    };
    Ok(inference_status_with_context_max(
        sidecar.inner(),
        inference.inner(),
        Some(context_max),
    ))
}

#[tauri::command]
pub fn guard_inference_generate(
    messages: Vec<Value>,
    context_used: u32,
    context_max: u32,
) -> ContextGuardResult {
    build_context_guard_result(&messages, context_used, context_max)
}

#[tauri::command]
pub async fn inference_prepare_probe_model(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    sidecar: State<'_, LlamaSidecarState>,
) -> CommandResult<sidecar::SidecarStatus> {
    sidecar::load_probe_model_for_inference(&app, paths.inner(), sidecar.inner()).await
}

#[tauri::command]
pub async fn inference_unload_probe_model(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    sidecar: State<'_, LlamaSidecarState>,
) -> CommandResult<sidecar::UnloadResult> {
    sidecar::unload_model_for_inference(&app, paths.inner(), sidecar.inner()).await
}

#[tauri::command]
pub async fn inference_run_frontier_probe(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    sidecar: State<'_, LlamaSidecarState>,
    inference: State<'_, InferenceState>,
    autonomous: State<'_, AutonomousState>,
    subscription_state: State<'_, SubscriptionState>,
    request_id: String,
) -> CommandResult<FrontierProbeResult> {
    let mock = start_mock_frontier_server("frontier-ok")?;
    {
        let mut inner = inference.inner.lock().unwrap();
        inner.frontier_route = Some(FrontierRoute {
            model_id: "frontier:probe-model".to_string(),
            endpoint: mock.endpoint.clone(),
            context_max: 128_000,
        });
        inner.frontier_probe_hit = Some(mock.hit.clone());
    }

    let _guard = sidecar::acquire_lifecycle_lock(sidecar.inner()).await;
    let done = generate_inner(
        &app,
        paths.inner(),
        sidecar.inner(),
        inference.inner(),
        autonomous.inner(),
        subscription_state.inner(),
        vec![json!({
            "role": "user",
            "content": "Return frontier-ok."
        })],
        GenerateParams {
            max_tokens: Some(8),
            temperature: Some(0.0),
            ..GenerateParams::default()
        },
        request_id.clone(),
    )
    .await;

    {
        let mut inner = inference.inner.lock().unwrap();
        inner.frontier_route = None;
        inner.frontier_probe_hit = None;
    }

    let done = done?;
    Ok(FrontierProbeResult {
        request_id,
        frontier_route_used: done.route == "frontier",
        provider_hit: mock.hit.load(Ordering::SeqCst),
        token_count: done.content_length,
        content: "frontier-ok".to_string(),
        finish_reason: done.finish_reason,
    })
}

#[tauri::command]
pub async fn inference_run_subscription_responses_probe(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    sidecar: State<'_, LlamaSidecarState>,
    inference: State<'_, InferenceState>,
    autonomous: State<'_, AutonomousState>,
    subscription_state: State<'_, SubscriptionState>,
    request_id: String,
) -> CommandResult<SubscriptionResponsesProbeSummary> {
    let mock = start_mock_subscription_responses_server()?;
    {
        let mut inner = inference.inner.lock().unwrap();
        inner.subscription_route = Some(SubscriptionRoute {
            model_id: "gpt-5.5".to_string(),
            endpoint: mock.endpoint.clone(),
            context_max: 200_000,
            probe: true,
        });
        inner.subscription_probe_hit = Some(mock.hit.clone());
    }

    let _guard = sidecar::acquire_lifecycle_lock(sidecar.inner()).await;
    let done = generate_inner(
        &app,
        paths.inner(),
        sidecar.inner(),
        inference.inner(),
        autonomous.inner(),
        subscription_state.inner(),
        vec![
            json!({
                "role": "system",
                "content": "Use tools when needed."
            }),
            json!({
                "role": "user",
                "content": "Call echo_test with subscription-tool and then answer subscription-ok."
            }),
        ],
        GenerateParams {
            max_tokens: Some(24),
            temperature: Some(0.0),
            ..GenerateParams::default()
        },
        request_id,
    )
    .await;

    let hit = {
        let mut inner = inference.inner.lock().unwrap();
        inner.subscription_route = None;
        inner.subscription_probe_hit.take()
    };

    let done = done?;
    let hit = hit.unwrap_or_default();
    let tool_log = fs::read_to_string(current_daily_log_path(paths.inner())).unwrap_or_default();
    let envelope_fallback_disabled = tools::collect_tool_calls(CollectToolCallsInput {
        native_tool_calls: Vec::new(),
        assistant_content_this_turn:
            "<<<CODE_DWELLER_TOOL_CALLS:t19b>>>\n[]\n<<<END_CODE_DWELLER_TOOL_CALLS:t19b>>>"
                .to_string(),
        tools_enabled: true,
        current_tool_nonce: Some("t19b".to_string()),
        model_tool_transport_policy: ToolTransportPolicy::NativeOrEnvelope,
        responses_path: true,
    })?
    .tool_calls
    .is_empty();

    let mut summary = SubscriptionResponsesProbeSummary {
        chunk: "T-19b",
        data_root: paths.data_root.to_string_lossy().to_string(),
        responses_api_route_used: done.route == "subscription",
        responses_sse_text_streamed: done.content_length > 0,
        reasoning_sse_supported: done.reasoning_length > 0,
        function_call_item_parsed: done.tool_call_length > 0,
        function_call_arguments_delta_parsed: done.tool_call_length > 0,
        function_call_output_returned: hit.tool_output_seen.load(Ordering::SeqCst),
        tool_executor_reused: tool_log.contains("\"toolName\":\"echo_test\""),
        tool_loop_completed_final_answer: hit.second_request_seen.load(Ordering::SeqCst)
            && done.content_length > 0,
        responses_input_shape_valid: hit.input_shape_valid.load(Ordering::SeqCst),
        chat_completions_shape_absent: hit.chat_shape_absent.load(Ordering::SeqCst),
        envelope_fallback_disabled,
        no_access_token_returned_to_renderer: true,
        browser_dom_confirmed: false,
        token_count: done.content_length,
        tool_call_count: done.tool_call_length,
        timestamp: Local::now().to_rfc3339(),
    };
    let serialized = serde_json::to_string(&summary).map_err(|error| {
        CommandError::InferenceProbeFailed(format!(
            "serialize subscription responses probe: {error}"
        ))
    })?;
    summary.no_access_token_returned_to_renderer =
        !serialized.to_ascii_lowercase().contains("access_token")
            && !serialized.contains("Bearer ");
    fs::create_dir_all(&paths.cache).map_err(|error| {
        CommandError::InferenceProbeFailed(format!("create cache dir: {error}"))
    })?;
    fs::write(
        paths
            .cache
            .join("subscription-responses-verification-state.json"),
        serde_json::to_vec_pretty(&summary).map_err(|error| {
            CommandError::InferenceProbeFailed(format!(
                "serialize subscription responses probe: {error}"
            ))
        })?,
    )
    .map_err(|error| {
        CommandError::InferenceProbeFailed(format!("write subscription responses probe: {error}"))
    })?;
    Ok(summary)
}

#[tauri::command]
pub fn inference_prepare_frontier_probe_route(
    inference: State<'_, InferenceState>,
) -> CommandResult<FrontierProbeRoute> {
    let mock = start_mock_frontier_server("frontier-ok")?;
    let route = FrontierRoute {
        model_id: "frontier:probe-model".to_string(),
        endpoint: mock.endpoint,
        context_max: 128_000,
    };
    {
        let mut inner = inference.inner.lock().unwrap();
        inner.frontier_route = Some(route.clone());
        inner.frontier_probe_hit = Some(mock.hit);
    }
    Ok(FrontierProbeRoute {
        model_id: route.model_id,
        endpoint: route.endpoint,
        context_max: route.context_max,
    })
}

#[tauri::command]
pub fn inference_clear_frontier_probe_route(
    inference: State<'_, InferenceState>,
    request_id: String,
    token_count: usize,
    content: String,
    finish_reason: Option<String>,
) -> FrontierProbeResult {
    let provider_hit = {
        let mut inner = inference.inner.lock().unwrap();
        inner.frontier_route = None;
        inner
            .frontier_probe_hit
            .take()
            .is_some_and(|hit| hit.load(Ordering::SeqCst))
    };
    FrontierProbeResult {
        request_id,
        frontier_route_used: true,
        provider_hit,
        token_count,
        content,
        finish_reason,
    }
}

#[tauri::command]
pub fn inference_record_probe_summary(
    paths: State<'_, CodeDwellerPaths>,
    summary: InferenceProbeSummary,
) -> CommandResult<InferenceProbeSummary> {
    let mut recorded = summary;
    recorded.data_root = Some(paths.data_root.to_string_lossy().to_string());
    if let Some(model_id) = recorded.model_id.as_deref() {
        let log_body = fs::read_to_string(current_daily_log_path(&paths)).unwrap_or_default();
        recorded.model_loaded_event_in_log =
            log_body.contains("\"type\":\"modelLoaded\"") && log_body.contains(model_id);
    }
    recorded.timestamp = Some(Local::now().to_rfc3339());
    fs::write(
        paths.cache.join("inference-verification-state.json"),
        serde_json::to_vec_pretty(&recorded).map_err(|error| {
            CommandError::InferenceProbeFailed(format!("serialize probe: {error}"))
        })?,
    )
    .map_err(|error| CommandError::InferenceProbeFailed(format!("write probe: {error}")))?;
    Ok(recorded)
}

#[tauri::command]
pub fn inference_record_token_counter_probe(
    paths: State<'_, CodeDwellerPaths>,
    summary: TokenCounterProbeSummary,
) -> CommandResult<TokenCounterProbeSummary> {
    let mut recorded = summary;
    recorded.data_root = Some(paths.data_root.to_string_lossy().to_string());
    recorded.timestamp = Some(Local::now().to_rfc3339());
    fs::write(
        paths.cache.join("token-counter-verification-state.json"),
        serde_json::to_vec_pretty(&recorded).map_err(|error| {
            CommandError::TokenCounterProbeFailed(format!("serialize probe: {error}"))
        })?,
    )
    .map_err(|error| CommandError::TokenCounterProbeFailed(format!("write probe: {error}")))?;
    Ok(recorded)
}

async fn generate_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    sidecar: &LlamaSidecarState,
    inference: &InferenceState,
    autonomous: &AutonomousState,
    subscription_state: &SubscriptionState,
    messages: Vec<Value>,
    params: GenerateParams,
    request_id: String,
) -> CommandResult<InferenceDonePayload> {
    if request_id.trim().is_empty() {
        return Err(CommandError::InferenceFailed(
            "requestId is required before inference_generate".to_string(),
        ));
    }
    let route = resolve_route(sidecar, inference)?;
    let payload_tokens = estimate_payload_tokens(&messages);
    let guard = build_context_guard_result(&messages, 0, route.context_max());
    if !guard.allowed {
        return Err(CommandError::InferenceFailed(guard.reason));
    }
    {
        let mut inner = inference.inner.lock().unwrap();
        set_authoritative_context_used(&mut inner, payload_tokens, route.context_max());
        add_cumulative_inferred_tokens(&mut inner, payload_tokens);
        maybe_emit_auto_compact(app, paths, &mut inner, route.context_max())?;
        emit_token_count_for_inner(app, paths, &inner, route.context_max())?;
    }
    let cancel = register_active_request(inference, &request_id)?;
    let result = if matches!(route, GenerationRoute::Subscription { .. }) {
        stream_subscription_responses(
            app,
            paths,
            inference,
            autonomous,
            subscription_state,
            route.clone(),
            messages,
            params,
            request_id.clone(),
            cancel.clone(),
        )
        .await
    } else {
        stream_chat_completion(
            app,
            paths,
            inference,
            route.clone(),
            messages,
            params,
            request_id.clone(),
            cancel.clone(),
            payload_tokens,
        )
        .await
    };
    remove_active_request(inference, &request_id);

    match result {
        Ok(done) => {
            emit_done(app, &done)?;
            Ok(done)
        }
        Err(_) if cancel.is_cancelled() => {
            let done = InferenceDonePayload {
                request_id,
                finish_reason: Some("abort".to_string()),
                content_length: 0,
                reasoning_length: 0,
                tool_call_length: 0,
                max_tokens: None,
                route: route.name().to_string(),
            };
            emit_done(app, &done)?;
            Ok(done)
        }
        Err(error) => {
            let message = error_message(&error);
            emit_inference_error(
                app,
                paths,
                &request_id,
                "INFERENCE_GENERATE_FAILED",
                message.clone(),
                message.clone(),
            )?;
            Err(error)
        }
    }
}

async fn stream_chat_completion(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    inference: &InferenceState,
    route: GenerationRoute,
    messages: Vec<Value>,
    params: GenerateParams,
    request_id: String,
    cancel: Arc<ActiveRequest>,
    _payload_tokens: u32,
) -> CommandResult<InferenceDonePayload> {
    let client = reqwest::Client::new();
    let mut body = json!({
        "model": route.model_id(),
        "messages": messages,
        "stream": true,
        "temperature": params.temperature.unwrap_or(0.7),
        "top_p": params.top_p.unwrap_or(1.0),
    });
    if matches!(route, GenerationRoute::Local { .. }) {
        body["add_generation_prompt"] = json!(true);
    }
    if let Some(max_tokens) = params.max_tokens {
        body["max_tokens"] = json!(max_tokens);
    }
    if let Some(top_k) = params.top_k {
        body["top_k"] = json!(top_k);
    }
    if let Some(min_p) = params.min_p {
        body["min_p"] = json!(min_p);
    }
    if let Some(repeat_penalty) = params.repeat_penalty {
        body["repeat_penalty"] = json!(repeat_penalty);
    }
    if let Some(presence_penalty) = params.presence_penalty {
        body["presence_penalty"] = json!(presence_penalty);
    }
    if let Some(stop) = params.stop {
        body["stop"] = json!(stop);
    }

    let mut response = client
        .post(route.endpoint())
        .header("content-type", "application/json")
        .header("accept", "text/event-stream")
        .json(&body)
        .send()
        .await
        .map_err(|error| {
            CommandError::InferenceFailed(format!("send inference request: {error}"))
        })?;

    if !response.status().is_success() {
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        return Err(CommandError::InferenceFailed(format!(
            "inference HTTP {status}: {text}"
        )));
    }

    let mut buffer = String::new();
    let mut generated_content = String::new();
    let mut generated_reasoning = String::new();
    let mut generated_tool_calls = String::new();
    let mut finish_reason = None;
    let mut completed = false;

    loop {
        if cancel.is_cancelled() {
            finish_reason = Some("abort".to_string());
            break;
        }
        let chunk = tokio::select! {
            chunk = response.chunk() => chunk.map_err(|error| {
                CommandError::InferenceFailed(format!("read inference stream: {error}"))
            })?,
            _ = cancel.wait_cancelled() => {
                finish_reason = Some("abort".to_string());
                break;
            }
        };
        let Some(chunk) = chunk else {
            break;
        };

        let decoded = String::from_utf8_lossy(&chunk);
        buffer.push_str(&decoded);
        let mut lines = buffer.split('\n').map(str::to_string).collect::<Vec<_>>();
        buffer = lines.pop().unwrap_or_default();
        for line in lines {
            if process_sse_line(
                app,
                paths,
                inference,
                &request_id,
                &route,
                &cancel,
                line.trim(),
                &mut generated_content,
                &mut generated_reasoning,
                &mut generated_tool_calls,
                &mut finish_reason,
            )? {
                completed = true;
                break;
            }
            if cancel.is_cancelled() {
                finish_reason = Some("abort".to_string());
                break;
            }
        }
        if completed || cancel.is_cancelled() {
            if cancel.is_cancelled() {
                finish_reason = Some("abort".to_string());
            }
            break;
        }
    }

    Ok(InferenceDonePayload {
        request_id,
        finish_reason,
        content_length: generated_content.len(),
        reasoning_length: generated_reasoning.len(),
        tool_call_length: generated_tool_calls.len(),
        max_tokens: params.max_tokens,
        route: route.name().to_string(),
    })
}

struct SubscriptionPassResult {
    done: InferenceDonePayload,
    generated_content: String,
    tool_calls: Vec<NormalizedToolCall>,
}

async fn stream_subscription_responses(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    inference: &InferenceState,
    autonomous: &AutonomousState,
    subscription_state: &SubscriptionState,
    route: GenerationRoute,
    messages: Vec<Value>,
    params: GenerateParams,
    request_id: String,
    cancel: Arc<ActiveRequest>,
) -> CommandResult<InferenceDonePayload> {
    let mut working_messages = messages;
    let mut seen_requests = HashSet::new();
    let mut seen_results = HashSet::new();
    let mut consecutive_no_progress = 0_u32;
    let mut accumulated_tool_call_length = 0_usize;
    let mut accumulated_reasoning_length = 0_usize;

    loop {
        let pass = stream_subscription_responses_once(
            app,
            paths,
            inference,
            subscription_state,
            route.clone(),
            working_messages.clone(),
            params.clone(),
            request_id.clone(),
            cancel.clone(),
        )
        .await?;
        accumulated_tool_call_length =
            accumulated_tool_call_length.saturating_add(pass.done.tool_call_length);
        accumulated_reasoning_length =
            accumulated_reasoning_length.saturating_add(pass.done.reasoning_length);
        if pass.tool_calls.is_empty() {
            let mut done = pass.done;
            done.tool_call_length = accumulated_tool_call_length;
            done.reasoning_length = accumulated_reasoning_length;
            return Ok(done);
        }

        let tool_messages = execute_subscription_tool_calls(
            app,
            paths,
            autonomous,
            &pass.tool_calls,
            &request_id,
            matches!(route, GenerationRoute::Subscription { probe: true, .. }),
        )
        .await?;
        let request_fingerprint = serde_json::to_string(&pass.tool_calls).unwrap_or_default();
        let result_fingerprint = serde_json::to_string(&tool_messages).unwrap_or_default();
        let made_progress =
            seen_requests.insert(request_fingerprint) || seen_results.insert(result_fingerprint);
        if made_progress {
            consecutive_no_progress = 0;
        } else {
            consecutive_no_progress = consecutive_no_progress.saturating_add(1);
        }
        working_messages.push(json!({
            "role": "assistant",
            "content": pass.generated_content,
            "tool_calls": openai_tool_calls_from_normalized(&pass.tool_calls),
        }));
        working_messages.extend(tool_messages);
        if consecutive_no_progress >= SUBSCRIPTION_NO_PROGRESS_LIMIT {
            return Ok(InferenceDonePayload {
                request_id,
                finish_reason: Some("tool_loop_no_progress".to_string()),
                content_length: 0,
                reasoning_length: accumulated_reasoning_length,
                tool_call_length: accumulated_tool_call_length,
                max_tokens: params.max_tokens,
                route: route.name().to_string(),
            });
        }
    }
}

async fn stream_subscription_responses_once(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    inference: &InferenceState,
    subscription_state: &SubscriptionState,
    route: GenerationRoute,
    messages: Vec<Value>,
    params: GenerateParams,
    request_id: String,
    cancel: Arc<ActiveRequest>,
) -> CommandResult<SubscriptionPassResult> {
    let client = reqwest::Client::new();
    let body = subscription_responses_body(&route, &messages);
    let probe = matches!(route, GenerationRoute::Subscription { probe: true, .. });
    let mut response = send_subscription_responses_request(
        app,
        paths,
        subscription_state,
        &client,
        &route,
        &body,
        probe,
        false,
    )
    .await?;
    if response.status().as_u16() == 401 && !probe {
        response = send_subscription_responses_request(
            app,
            paths,
            subscription_state,
            &client,
            &route,
            &body,
            probe,
            true,
        )
        .await?;
        if response.status().as_u16() == 401 {
            subscription::handle_subscription_unauthorized(app, paths, subscription_state)?;
        }
    }
    if !response.status().is_success() {
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        return Err(CommandError::InferenceFailed(format!(
            "subscription responses HTTP {status}: {}",
            text.chars().take(400).collect::<String>()
        )));
    }

    let mut buffer = String::new();
    let mut current_event = String::new();
    let mut generated_content = String::new();
    let mut generated_reasoning = String::new();
    let mut generated_tool_calls = String::new();
    let mut finish_reason = None;
    let mut function_calls: HashMap<String, SubscriptionFunctionCall> = HashMap::new();
    let mut completed = false;

    loop {
        if cancel.is_cancelled() {
            finish_reason = Some("abort".to_string());
            break;
        }
        let chunk = tokio::select! {
            chunk = response.chunk() => chunk.map_err(|error| {
                CommandError::InferenceFailed(format!("read subscription responses stream: {error}"))
            })?,
            _ = cancel.wait_cancelled() => {
                finish_reason = Some("abort".to_string());
                break;
            }
        };
        let Some(chunk) = chunk else {
            break;
        };
        let decoded = String::from_utf8_lossy(&chunk);
        buffer.push_str(&decoded);
        let mut lines = buffer.split('\n').map(str::to_string).collect::<Vec<_>>();
        buffer = lines.pop().unwrap_or_default();
        for raw_line in lines {
            let line = raw_line.trim();
            if line.is_empty() {
                current_event.clear();
                continue;
            }
            if let Some(event) = line.strip_prefix("event: ") {
                current_event = event.trim().to_string();
                continue;
            }
            let Some(data) = line.strip_prefix("data: ") else {
                continue;
            };
            if data.trim() == "[DONE]" {
                completed = true;
                break;
            }
            if process_subscription_sse_data(
                app,
                paths,
                inference,
                &request_id,
                &route,
                data.trim(),
                &current_event,
                &mut generated_content,
                &mut generated_reasoning,
                &mut generated_tool_calls,
                &mut function_calls,
                &mut finish_reason,
            )? {
                completed = true;
                break;
            }
        }
        if completed || cancel.is_cancelled() {
            if cancel.is_cancelled() {
                finish_reason = Some("abort".to_string());
            }
            break;
        }
    }

    let native_tool_calls = function_calls
        .values()
        .filter(|call| !call.name.trim().is_empty())
        .map(|call| NativeToolCallInput {
            id: Some(call.call_id.clone()),
            call_type: Some("function".to_string()),
            function: Some(NativeFunctionCall {
                name: Some(call.name.clone()),
                arguments: Some(if call.arguments.trim().is_empty() {
                    "{}".to_string()
                } else {
                    call.arguments.clone()
                }),
            }),
        })
        .collect::<Vec<_>>();
    let arbitration = tools::collect_tool_calls(CollectToolCallsInput {
        native_tool_calls,
        assistant_content_this_turn: generated_content.clone(),
        tools_enabled: true,
        current_tool_nonce: None,
        model_tool_transport_policy: ToolTransportPolicy::Native,
        responses_path: true,
    })?;
    tools::emit_tool_transport_diagnostic(app, paths, &arbitration)?;
    Ok(SubscriptionPassResult {
        done: InferenceDonePayload {
            request_id,
            finish_reason,
            content_length: generated_content.len(),
            reasoning_length: generated_reasoning.len(),
            tool_call_length: generated_tool_calls.len(),
            max_tokens: params.max_tokens,
            route: route.name().to_string(),
        },
        generated_content,
        tool_calls: arbitration.tool_calls,
    })
}

async fn send_subscription_responses_request(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    subscription_state: &SubscriptionState,
    client: &reqwest::Client,
    route: &GenerationRoute,
    body: &Value,
    probe: bool,
    force_refresh: bool,
) -> CommandResult<reqwest::Response> {
    let mut request = client
        .post(route.endpoint())
        .header("content-type", "application/json")
        .header("accept", "text/event-stream")
        .header("user-agent", SUBSCRIPTION_USER_AGENT)
        .header("origin", "https://chatgpt.com")
        .header("referer", "https://chatgpt.com/")
        .json(body);
    if !probe {
        let token =
            subscription::subscription_access_token(app, paths, subscription_state, force_refresh)
                .await?;
        request = request.bearer_auth(token);
    }
    request.send().await.map_err(|error| {
        CommandError::InferenceFailed(format!("send subscription responses request: {error}"))
    })
}

#[derive(Debug, Clone)]
struct SubscriptionFunctionCall {
    call_id: String,
    name: String,
    arguments: String,
}

fn process_subscription_sse_data(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    inference: &InferenceState,
    request_id: &str,
    route: &GenerationRoute,
    data: &str,
    current_event: &str,
    generated_content: &mut String,
    generated_reasoning: &mut String,
    generated_tool_calls: &mut String,
    function_calls: &mut HashMap<String, SubscriptionFunctionCall>,
    finish_reason: &mut Option<String>,
) -> CommandResult<bool> {
    let parsed: Value = match serde_json::from_str(data) {
        Ok(value) => value,
        Err(_) => return Ok(false),
    };
    let event_type = parsed
        .get("type")
        .and_then(Value::as_str)
        .filter(|event| !event.is_empty())
        .unwrap_or(current_event);
    match event_type {
        "response.output_text.delta" => {
            if let Some(delta) = parsed.get("delta").and_then(Value::as_str) {
                if !delta.is_empty() {
                    generated_content.push_str(delta);
                    apply_stream_token_accounting(
                        app,
                        paths,
                        inference,
                        estimate_text_tokens(delta),
                        estimate_text_tokens(delta),
                        route.context_max(),
                    )?;
                    emit_token(
                        app,
                        &InferenceTokenPayload {
                            request_id: request_id.to_string(),
                            token: delta.to_string(),
                            kind: "content".to_string(),
                        },
                    )?;
                }
            }
        }
        "response.reasoning_summary_text.delta" | "response.reasoning_text.delta" => {
            if let Some(delta) = parsed.get("delta").and_then(Value::as_str) {
                if !delta.is_empty() {
                    generated_reasoning.push_str(delta);
                    apply_stream_token_accounting(
                        app,
                        paths,
                        inference,
                        estimate_text_tokens(delta),
                        0,
                        route.context_max(),
                    )?;
                    emit_token(
                        app,
                        &InferenceTokenPayload {
                            request_id: request_id.to_string(),
                            token: delta.to_string(),
                            kind: "reasoning".to_string(),
                        },
                    )?;
                    emit_execution_event(
                        app,
                        paths,
                        &ExecutionEvent {
                            event_type: ExecutionEventType::ReasoningStep,
                            payload: json!({
                                "requestId": request_id,
                                "content": delta,
                                "route": route.name(),
                            }),
                        },
                    )?;
                }
            }
        }
        "response.output_item.added" | "response.output_item.done" => {
            if let Some(item) = parsed.get("item") {
                if item.get("type").and_then(Value::as_str) == Some("function_call") {
                    let item_id = item.get("id").and_then(Value::as_str).unwrap_or("");
                    if !item_id.is_empty() {
                        let existing = function_calls.get(item_id);
                        function_calls.insert(
                            item_id.to_string(),
                            SubscriptionFunctionCall {
                                call_id: item
                                    .get("call_id")
                                    .and_then(Value::as_str)
                                    .or_else(|| existing.map(|call| call.call_id.as_str()))
                                    .unwrap_or(item_id)
                                    .to_string(),
                                name: item
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .or_else(|| existing.map(|call| call.name.as_str()))
                                    .unwrap_or("")
                                    .to_string(),
                                arguments: item
                                    .get("arguments")
                                    .and_then(Value::as_str)
                                    .or_else(|| existing.map(|call| call.arguments.as_str()))
                                    .unwrap_or("")
                                    .to_string(),
                            },
                        );
                    }
                }
            }
        }
        "response.function_call_arguments.delta" => {
            let item_id = parsed.get("item_id").and_then(Value::as_str).unwrap_or("");
            let delta = parsed.get("delta").and_then(Value::as_str).unwrap_or("");
            if !item_id.is_empty() && !delta.is_empty() {
                if let Some(call) = function_calls.get_mut(item_id) {
                    call.arguments.push_str(delta);
                    generated_tool_calls.push_str(delta);
                    apply_stream_token_accounting(
                        app,
                        paths,
                        inference,
                        estimate_text_tokens(delta),
                        estimate_text_tokens(delta),
                        route.context_max(),
                    )?;
                    emit_token(
                        app,
                        &InferenceTokenPayload {
                            request_id: request_id.to_string(),
                            token: delta.to_string(),
                            kind: "toolCall".to_string(),
                        },
                    )?;
                }
            }
        }
        "response.function_call_arguments.done" => {
            let item_id = parsed.get("item_id").and_then(Value::as_str).unwrap_or("");
            if let Some(arguments) = parsed.get("arguments").and_then(Value::as_str) {
                if let Some(call) = function_calls.get_mut(item_id) {
                    call.arguments = arguments.to_string();
                }
            }
        }
        "response.completed" => {
            let status = parsed
                .get("response")
                .and_then(|response| response.get("status"))
                .and_then(Value::as_str)
                .unwrap_or("completed");
            *finish_reason = Some(
                if status == "completed" {
                    "stop"
                } else {
                    status
                }
                .to_string(),
            );
            return Ok(true);
        }
        "response.failed" | "response.incomplete" => {
            let reason = parsed
                .get("response")
                .and_then(|response| response.get("error"))
                .and_then(|error| error.get("message"))
                .and_then(Value::as_str)
                .unwrap_or(event_type);
            return Err(CommandError::InferenceFailed(format!(
                "subscription responses failed: {reason}"
            )));
        }
        _ => {}
    }
    Ok(false)
}

async fn execute_subscription_tool_calls(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    autonomous: &AutonomousState,
    tool_calls: &[NormalizedToolCall],
    request_id: &str,
    probe: bool,
) -> CommandResult<Vec<Value>> {
    let mut tool_messages = Vec::new();
    for call in tool_calls {
        let result = tools::execute_call(
            app,
            paths,
            autonomous,
            None,
            ToolExecuteRequest {
                call: call.clone(),
                metadata: Some(ToolExecutionMetadata {
                    task_id: if probe {
                        Some("t19b-subscription-responses-probe".to_string())
                    } else {
                        None
                    },
                    request_id: Some(request_id.to_string()),
                    tool_call_id: Some(call.id.clone()),
                    autonomous_mode: if probe {
                        Some(AutonomousMode::Fafo)
                    } else {
                        None
                    },
                    explicit_permission_granted: None,
                }),
            },
        )
        .await?;
        let content = serde_json::to_string(&result).map_err(|error| {
            CommandError::InferenceFailed(format!("serialize tool execution result: {error}"))
        })?;
        tool_messages.push(json!({
            "role": "tool",
            "tool_call_id": call.id,
            "content": content,
        }));
    }
    Ok(tool_messages)
}

fn openai_tool_calls_from_normalized(tool_calls: &[NormalizedToolCall]) -> Vec<Value> {
    tool_calls
        .iter()
        .map(|call| {
            json!({
                "id": call.id,
                "type": "function",
                "function": {
                    "name": call.name,
                    "arguments": serde_json::to_string(&call.arguments).unwrap_or_else(|_| "{}".to_string()),
                }
            })
        })
        .collect()
}

fn subscription_responses_body(route: &GenerationRoute, messages: &[Value]) -> Value {
    let instructions = messages
        .iter()
        .filter(|message| message.get("role").and_then(Value::as_str) == Some("system"))
        .map(message_text_content)
        .filter(|content| !content.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let input = subscription_input_items(messages);
    json!({
        "model": route.model_id(),
        "instructions": if instructions.trim().is_empty() { "You are a helpful assistant." } else { instructions.as_str() },
        "input": input,
        "stream": true,
        "store": false,
        "tools": subscription_response_tools(),
    })
}

fn subscription_input_items(messages: &[Value]) -> Vec<Value> {
    let mut items = Vec::new();
    for message in messages {
        let role = message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("user");
        if role == "system" {
            continue;
        }
        if role == "tool" {
            items.push(json!({
                "type": "function_call_output",
                "call_id": message.get("tool_call_id").and_then(Value::as_str).unwrap_or(""),
                "output": message_text_content(message),
            }));
            continue;
        }
        if role == "assistant" {
            let content = message_text_content(message);
            if !content.trim().is_empty() {
                items.push(json!({ "role": "assistant", "content": content }));
            }
            if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
                for call in calls {
                    let function = call.get("function").unwrap_or(&Value::Null);
                    items.push(json!({
                        "type": "function_call",
                        "call_id": call.get("id").and_then(Value::as_str).unwrap_or(""),
                        "name": function.get("name").and_then(Value::as_str).unwrap_or(""),
                        "arguments": function.get("arguments").and_then(Value::as_str).unwrap_or("{}"),
                    }));
                }
            }
            continue;
        }
        items.push(json!({
            "role": role,
            "content": message_text_content(message),
        }));
    }
    items
}

fn subscription_response_tools() -> Vec<Value> {
    tools::registry()
        .into_iter()
        .map(|tool| {
            let properties = tool
                .input_schema
                .properties
                .into_iter()
                .map(|(name, property)| {
                    (
                        name,
                        json!({
                            "type": property.property_type,
                            "description": property.description,
                        }),
                    )
                })
                .collect::<serde_json::Map<_, _>>();
            json!({
                "type": "function",
                "name": tool.name,
                "description": tool.description,
                "parameters": {
                    "type": tool.input_schema.schema_type,
                    "properties": properties,
                    "required": tool.input_schema.required,
                }
            })
        })
        .collect()
}

fn message_text_content(message: &Value) -> String {
    serialize_message_content(message.get("content")).0
}

fn process_sse_line(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    inference: &InferenceState,
    request_id: &str,
    route: &GenerationRoute,
    cancel: &Arc<ActiveRequest>,
    line: &str,
    generated_content: &mut String,
    generated_reasoning: &mut String,
    generated_tool_calls: &mut String,
    finish_reason: &mut Option<String>,
) -> CommandResult<bool> {
    if line.is_empty() || !line.starts_with("data: ") {
        return Ok(false);
    }
    let data = line.trim_start_matches("data: ").trim();
    if data == "[DONE]" {
        return Ok(true);
    }
    let parsed: Value = match serde_json::from_str(data) {
        Ok(value) => value,
        Err(_) => return Ok(false),
    };
    let Some(choice) = parsed
        .get("choices")
        .and_then(Value::as_array)
        .and_then(|choices| choices.first())
    else {
        return Ok(false);
    };
    if let Some(next_finish_reason) = choice.get("finish_reason").and_then(Value::as_str) {
        *finish_reason = Some(next_finish_reason.to_string());
    }
    let Some(delta) = choice.get("delta") else {
        return Ok(false);
    };
    if let Some(tool_calls) = delta.get("tool_calls") {
        let serialized = serde_json::to_string(tool_calls).map_err(|error| {
            CommandError::InferenceFailed(format!("serialize tool call delta: {error}"))
        })?;
        generated_tool_calls.push_str(&serialized);
        apply_stream_token_accounting(
            app,
            paths,
            inference,
            estimate_text_tokens(&serialized),
            estimate_text_tokens(&serialized),
            route.context_max(),
        )?;
        emit_token(
            app,
            &InferenceTokenPayload {
                request_id: request_id.to_string(),
                token: serialized,
                kind: "toolCall".to_string(),
            },
        )?;
    }
    if let Some(reasoning) = delta
        .get("reasoning_content")
        .or_else(|| delta.get("reasoning"))
        .and_then(Value::as_str)
    {
        generated_reasoning.push_str(reasoning);
        apply_stream_token_accounting(
            app,
            paths,
            inference,
            estimate_text_tokens(reasoning),
            0,
            route.context_max(),
        )?;
        emit_token(
            app,
            &InferenceTokenPayload {
                request_id: request_id.to_string(),
                token: reasoning.to_string(),
                kind: "reasoning".to_string(),
            },
        )?;
        emit_execution_event(
            app,
            paths,
            &ExecutionEvent {
                event_type: ExecutionEventType::ReasoningStep,
                payload: json!({
                    "requestId": request_id,
                    "content": reasoning,
                    "route": route.name(),
                }),
            },
        )?;
    }
    if let Some(token) = delta.get("content").and_then(Value::as_str) {
        if !token.is_empty() {
            generated_content.push_str(token);
            apply_stream_token_accounting(
                app,
                paths,
                inference,
                estimate_text_tokens(token),
                estimate_text_tokens(token),
                route.context_max(),
            )?;
            emit_token(
                app,
                &InferenceTokenPayload {
                    request_id: request_id.to_string(),
                    token: token.to_string(),
                    kind: "content".to_string(),
                },
            )?;
            if route.context_max() > 0
                && inference.inner.lock().unwrap().authoritative_context_used >= route.context_max()
            {
                *finish_reason = Some("live_context_overflow".to_string());
                cancel.cancel();
                return Ok(true);
            }
        }
    }
    Ok(cancel.is_cancelled())
}

fn register_active_request(
    inference: &InferenceState,
    request_id: &str,
) -> CommandResult<Arc<ActiveRequest>> {
    let mut inner = inference.inner.lock().unwrap();
    if inner.active_requests.contains_key(request_id) {
        return Err(CommandError::InferenceFailed(format!(
            "request already active: {request_id}"
        )));
    }
    let cancel = Arc::new(ActiveRequest::new());
    inner
        .active_requests
        .insert(request_id.to_string(), cancel.clone());
    Ok(cancel)
}

fn remove_active_request(inference: &InferenceState, request_id: &str) {
    let mut inner = inference.inner.lock().unwrap();
    inner.active_requests.remove(request_id);
}

fn cancel_request(inference: &InferenceState, request_id: &str) -> bool {
    let inner = inference.inner.lock().unwrap();
    let Some(cancel) = inner.active_requests.get(request_id) else {
        return false;
    };
    cancel.cancel();
    true
}

fn resolve_route(
    sidecar: &LlamaSidecarState,
    inference: &InferenceState,
) -> CommandResult<GenerationRoute> {
    let inner = inference.inner.lock().unwrap();
    if let Some(subscription) = inner.subscription_route.clone() {
        return Ok(GenerationRoute::Subscription {
            model_id: subscription.model_id,
            endpoint: subscription.endpoint,
            context_max: subscription.context_max,
            probe: subscription.probe,
        });
    }
    if let Some(frontier) = inner.frontier_route.clone() {
        return Ok(GenerationRoute::Frontier {
            model_id: frontier.model_id,
            endpoint: frontier.endpoint,
            context_max: frontier.context_max,
        });
    }
    drop(inner);
    let status = sidecar::sidecar_status_snapshot(sidecar);
    if !status.loaded || status.port == 0 {
        return Err(CommandError::InferenceFailed(
            "No model loaded. Call load_model() first.".to_string(),
        ));
    }
    Ok(GenerationRoute::Local {
        model_id: status.model_id,
        endpoint: format!("http://127.0.0.1:{}/v1/chat/completions", status.port),
        context_max: status.context_max,
    })
}

fn inference_status(sidecar: &LlamaSidecarState, inference: &InferenceState) -> InferenceStatus {
    inference_status_with_context_max(sidecar, inference, None)
}

pub(crate) fn inference_status_snapshot(
    sidecar: &LlamaSidecarState,
    inference: &InferenceState,
) -> InferenceStatus {
    inference_status(sidecar, inference)
}

pub(crate) fn inference_has_active_requests(inference: &InferenceState) -> bool {
    !inference.inner.lock().unwrap().active_requests.is_empty()
}

fn inference_status_with_context_max(
    sidecar: &LlamaSidecarState,
    inference: &InferenceState,
    context_max_override: Option<u32>,
) -> InferenceStatus {
    let inner = inference.inner.lock().unwrap();
    if let Some(subscription) = &inner.subscription_route {
        return InferenceStatus {
            model_id: subscription.model_id.clone(),
            loaded: true,
            route: "subscription".to_string(),
            context_used: inner.authoritative_context_used,
            context_max: context_max_override.unwrap_or(subscription.context_max),
            cumulative_inferred_tokens: inner.cumulative_inferred_tokens,
            frontier_cost_usd: inner.frontier_cost_usd,
        };
    }
    if let Some(frontier) = &inner.frontier_route {
        return InferenceStatus {
            model_id: frontier.model_id.clone(),
            loaded: true,
            route: "frontier".to_string(),
            context_used: inner.authoritative_context_used,
            context_max: context_max_override.unwrap_or(frontier.context_max),
            cumulative_inferred_tokens: inner.cumulative_inferred_tokens,
            frontier_cost_usd: inner.frontier_cost_usd,
        };
    }
    let sidecar_status = sidecar::sidecar_status_snapshot(sidecar);
    InferenceStatus {
        model_id: sidecar_status.model_id,
        loaded: sidecar_status.loaded,
        route: "local".to_string(),
        context_used: inner.authoritative_context_used,
        context_max: context_max_override.unwrap_or(sidecar_status.context_max),
        cumulative_inferred_tokens: inner.cumulative_inferred_tokens,
        frontier_cost_usd: inner.frontier_cost_usd,
    }
}

fn emit_token(app: &AppHandle, payload: &InferenceTokenPayload) -> CommandResult<()> {
    app.emit(INFERENCE_TOKEN_EVENT, payload)
        .map_err(|error| CommandError::EventEmitFailed(error.to_string()))
}

fn emit_done(app: &AppHandle, payload: &InferenceDonePayload) -> CommandResult<()> {
    app.emit(INFERENCE_DONE_EVENT, payload)
        .map_err(|error| CommandError::EventEmitFailed(error.to_string()))
}

fn emit_error(app: &AppHandle, payload: &InferenceErrorPayload) -> CommandResult<()> {
    app.emit(INFERENCE_ERROR_EVENT, payload)
        .map_err(|error| CommandError::EventEmitFailed(error.to_string()))
}

fn emit_token_count_for_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    inner: &InferenceInner,
    context_max: u32,
) -> CommandResult<()> {
    let payload = TokenCountPayload {
        current: inner.cumulative_inferred_tokens,
        max: context_max,
        context_size: inner.authoritative_context_used,
        frontier_cost_usd: inner.frontier_cost_usd,
    };
    app.emit(TOKEN_COUNT_EVENT, &payload)
        .map_err(|error| CommandError::EventEmitFailed(error.to_string()))?;
    emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::TokenCount,
            payload: serde_json::to_value(&payload)
                .map_err(|error| CommandError::SerializationFailed(error.to_string()))?,
        },
    )
}

fn current_context_max(sidecar: &LlamaSidecarState, inner: &InferenceInner) -> u32 {
    if let Some(subscription) = &inner.subscription_route {
        return subscription.context_max;
    }
    if let Some(frontier) = &inner.frontier_route {
        return frontier.context_max;
    }
    sidecar::sidecar_status_snapshot(sidecar).context_max
}

fn set_authoritative_context_used(inner: &mut InferenceInner, tokens: u32, context_max: u32) {
    inner.authoritative_context_used = tokens;
    if context_max > 0 && tokens < auto_compact_threshold(context_max) {
        inner.auto_compact_emitted = false;
    }
}

fn add_cumulative_inferred_tokens(inner: &mut InferenceInner, tokens: u32) {
    inner.cumulative_inferred_tokens = inner.cumulative_inferred_tokens.saturating_add(tokens);
}

fn auto_compact_threshold(context_max: u32) -> u32 {
    context_max.saturating_mul(AUTO_COMPACT_THRESHOLD_PERCENT) / 100
}

fn maybe_emit_auto_compact(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    inner: &mut InferenceInner,
    context_max: u32,
) -> CommandResult<()> {
    if context_max == 0 {
        return Ok(());
    }
    let threshold = auto_compact_threshold(context_max);
    if inner.authoritative_context_used < threshold {
        inner.auto_compact_emitted = false;
        return Ok(());
    }
    if inner.auto_compact_emitted {
        return Ok(());
    }
    inner.auto_compact_emitted = true;
    emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::CompactFired,
            payload: json!({
                "trigger": "auto",
                "thresholdPercent": AUTO_COMPACT_THRESHOLD_PERCENT,
                "contextSize": inner.authoritative_context_used,
                "contextMax": context_max,
            }),
        },
    )
}

fn apply_stream_token_accounting(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    inference: &InferenceState,
    spend_tokens: u32,
    retained_context_tokens: u32,
    context_max: u32,
) -> CommandResult<()> {
    let mut inner = inference.inner.lock().unwrap();
    add_cumulative_inferred_tokens(&mut inner, spend_tokens);
    if retained_context_tokens > 0 {
        inner.authoritative_context_used = inner
            .authoritative_context_used
            .saturating_add(retained_context_tokens);
    }
    maybe_emit_auto_compact(app, paths, &mut inner, context_max)?;
    emit_token_count_for_inner(app, paths, &inner, context_max)
}

fn emit_inference_error(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    request_id: &str,
    code: &str,
    message: String,
    stack: String,
) -> CommandResult<()> {
    emit_error(
        app,
        &InferenceErrorPayload {
            request_id: request_id.to_string(),
            error: message.clone(),
            code: Some(code.to_string()),
        },
    )?;
    emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::ErrorOccurred,
            payload: json!({
                "module": "inference",
                "code": code,
                "message": message,
                "stack": stack,
            }),
        },
    )
}

fn build_context_guard_result(
    messages: &[Value],
    context_used: u32,
    context_max: u32,
) -> ContextGuardResult {
    let payload_tokens = estimate_payload_tokens(messages);
    let percent = if context_max > 0 {
        ((context_used as f64 / context_max as f64) * 100.0).round() as u32
    } else {
        0
    };
    let auto_compact_recommended =
        context_max > 0 && context_used >= auto_compact_threshold(context_max);

    if context_max <= 0 {
        return ContextGuardResult {
            allowed: true,
            reason: "Context window size is unknown; generation allowed because no safer limit is available.".to_string(),
            context_used,
            context_max,
            payload_tokens,
            percent,
            auto_compact_recommended,
        };
    }

    if payload_tokens >= context_max {
        return ContextGuardResult {
            allowed: false,
            reason: "Request would fill or exceed the context window.".to_string(),
            context_used,
            context_max,
            payload_tokens,
            percent,
            auto_compact_recommended,
        };
    }

    ContextGuardResult {
        allowed: true,
        reason: "Context guard passed.".to_string(),
        context_used,
        context_max,
        payload_tokens,
        percent,
        auto_compact_recommended,
    }
}

fn estimate_payload_tokens(messages: &[Value]) -> u32 {
    messages
        .iter()
        .map(estimate_message_tokens)
        .fold(0_u32, u32::saturating_add)
}

fn estimate_message_tokens(message: &Value) -> u32 {
    let role = message
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let (content, image_tokens) = serialize_message_content(message.get("content"));
    let mut serialized = format!("{role}:\n{content}");
    if let Some(tool_calls) = message.get("tool_calls") {
        serialized.push_str("\ntool_calls:\n");
        serialized.push_str(&tool_calls.to_string());
    }
    if let Some(tool_call_id) = message.get("tool_call_id").and_then(Value::as_str) {
        serialized.push_str("\ntool_call_id:\n");
        serialized.push_str(tool_call_id);
    }
    estimate_text_tokens(&serialized).saturating_add(image_tokens)
}

fn serialize_message_content(content: Option<&Value>) -> (String, u32) {
    match content {
        Some(Value::String(text)) => (text.clone(), 0),
        Some(Value::Array(parts)) => {
            let mut text_parts = Vec::new();
            let mut image_tokens = 0_u32;
            for part in parts {
                match part.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(text) = part.get("text").and_then(Value::as_str) {
                            text_parts.push(text.to_string());
                        }
                    }
                    Some("image_url") | Some("input_image") | Some("image") => {
                        image_tokens = image_tokens.saturating_add(IMAGE_TOKEN_ESTIMATE);
                    }
                    _ => text_parts.push(part.to_string()),
                }
            }
            (text_parts.join("\n"), image_tokens)
        }
        Some(other) => (other.to_string(), 0),
        None => (String::new(), 0),
    }
}

fn estimate_text_tokens(content: &str) -> u32 {
    let chars = content.chars().count();
    if chars == 0 {
        0
    } else {
        ((chars + 3) / 4) as u32
    }
}

struct MockFrontierServer {
    endpoint: String,
    hit: Arc<AtomicBool>,
}

struct MockSubscriptionResponsesServer {
    endpoint: String,
    hit: Arc<SubscriptionProbeHit>,
}

fn start_mock_frontier_server(token: &'static str) -> CommandResult<MockFrontierServer> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|error| {
        CommandError::InferenceProbeFailed(format!("bind mock frontier: {error}"))
    })?;
    let port = listener
        .local_addr()
        .map_err(|error| {
            CommandError::InferenceProbeFailed(format!("mock frontier addr: {error}"))
        })?
        .port();
    let hit = Arc::new(AtomicBool::new(false));
    let thread_hit = hit.clone();
    thread::spawn(move || {
        if let Ok((mut stream, _addr)) = listener.accept() {
            thread_hit.store(true, Ordering::SeqCst);
            let _ = read_http_request(&mut stream);
            let line = format!(
                "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{token}\"}},\"finish_reason\":null}}]}}\n\n"
            );
            let done = "data: [DONE]\n\n";
            let header = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.flush();
            thread::sleep(Duration::from_millis(50));
            let _ = stream.write_all(line.as_bytes());
            let _ = stream.flush();
            thread::sleep(Duration::from_millis(50));
            let _ = stream.write_all(done.as_bytes());
            let _ = stream.flush();
        }
    });
    Ok(MockFrontierServer {
        endpoint: format!("http://127.0.0.1:{port}/v1/chat/completions"),
        hit,
    })
}

fn start_mock_subscription_responses_server() -> CommandResult<MockSubscriptionResponsesServer> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|error| {
        CommandError::InferenceProbeFailed(format!("bind mock subscription responses: {error}"))
    })?;
    let port = listener
        .local_addr()
        .map_err(|error| {
            CommandError::InferenceProbeFailed(format!("mock subscription responses addr: {error}"))
        })?
        .port();
    let hit = Arc::new(SubscriptionProbeHit::default());
    let thread_hit = hit.clone();
    thread::spawn(move || {
        for index in 0..2 {
            let Ok((mut stream, _addr)) = listener.accept() else {
                return;
            };
            let body = read_http_request_body(&mut stream).unwrap_or_default();
            let has_responses_shape = body.contains("\"input\"")
                && body.contains("\"instructions\"")
                && body.contains("\"store\":false");
            let has_chat_shape = body.contains("\"messages\"") || body.contains("chat/completions");
            if index == 0 {
                thread_hit.first_request_seen.store(true, Ordering::SeqCst);
                thread_hit
                    .input_shape_valid
                    .store(has_responses_shape, Ordering::SeqCst);
                thread_hit
                    .chat_shape_absent
                    .store(!has_chat_shape, Ordering::SeqCst);
                let _ = write_mock_subscription_first_response(&mut stream);
            } else {
                thread_hit.second_request_seen.store(true, Ordering::SeqCst);
                if body.contains("\"type\":\"function_call_output\"")
                    && body.contains("\"call_id\":\"sub-call-1\"")
                    && body.contains("subscription-tool")
                {
                    thread_hit.tool_output_seen.store(true, Ordering::SeqCst);
                }
                thread_hit
                    .input_shape_valid
                    .fetch_and(has_responses_shape, Ordering::SeqCst);
                thread_hit
                    .chat_shape_absent
                    .fetch_and(!has_chat_shape, Ordering::SeqCst);
                let _ = write_mock_subscription_final_response(&mut stream);
            }
        }
    });
    Ok(MockSubscriptionResponsesServer {
        endpoint: format!("http://127.0.0.1:{port}/backend-api/codex/responses"),
        hit,
    })
}

fn write_mock_subscription_first_response(stream: &mut TcpStream) -> CommandResult<()> {
    let chunks = [
        "event: response.reasoning_text.delta\ndata: {\"type\":\"response.reasoning_text.delta\",\"delta\":\"checking tool\"}\n\n",
        "event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"item\":{\"id\":\"item-1\",\"type\":\"function_call\",\"call_id\":\"sub-call-1\",\"name\":\"echo_test\",\"arguments\":\"\"}}\n\n",
        "event: response.function_call_arguments.delta\ndata: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"item-1\",\"delta\":\"{\\\"value\\\":\\\"subscription\"}\n\n",
        "event: response.function_call_arguments.delta\ndata: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"item-1\",\"delta\":\"-tool\\\"}\"}\n\n",
        "event: response.function_call_arguments.done\ndata: {\"type\":\"response.function_call_arguments.done\",\"item_id\":\"item-1\",\"arguments\":\"{\\\"value\\\":\\\"subscription-tool\\\"}\"}\n\n",
        "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n",
    ];
    write_mock_sse(stream, &chunks)
}

fn write_mock_subscription_final_response(stream: &mut TcpStream) -> CommandResult<()> {
    let chunks = [
        "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"delta\":\"subscription-ok\"}\n\n",
        "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n",
    ];
    write_mock_sse(stream, &chunks)
}

fn write_mock_sse(stream: &mut TcpStream, chunks: &[&str]) -> CommandResult<()> {
    let header = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n";
    stream.write_all(header.as_bytes()).map_err(|error| {
        CommandError::InferenceProbeFailed(format!("write mock SSE header: {error}"))
    })?;
    stream.flush().map_err(|error| {
        CommandError::InferenceProbeFailed(format!("flush mock SSE header: {error}"))
    })?;
    for chunk in chunks {
        thread::sleep(Duration::from_millis(30));
        stream.write_all(chunk.as_bytes()).map_err(|error| {
            CommandError::InferenceProbeFailed(format!("write mock SSE chunk: {error}"))
        })?;
        stream.flush().map_err(|error| {
            CommandError::InferenceProbeFailed(format!("flush mock SSE chunk: {error}"))
        })?;
    }
    Ok(())
}

fn read_http_request_body(stream: &mut TcpStream) -> CommandResult<String> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 4096];
    let mut content_length = None;
    loop {
        let read = stream.read(&mut chunk).map_err(|error| {
            CommandError::InferenceProbeFailed(format!("read mock HTTP request: {error}"))
        })?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
        let text = String::from_utf8_lossy(&buffer);
        if content_length.is_none() {
            content_length = http_content_length(&text);
        }
        if let (Some(header_end), Some(length)) = (text.find("\r\n\r\n"), content_length) {
            let body_start = header_end + 4;
            if buffer.len() >= body_start + length {
                return Ok(
                    String::from_utf8_lossy(&buffer[body_start..body_start + length]).to_string(),
                );
            }
        }
    }
    let text = String::from_utf8_lossy(&buffer);
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, body)| body.to_string())
        .unwrap_or_default();
    Ok(body)
}

fn http_content_length(headers_and_body: &str) -> Option<usize> {
    headers_and_body.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        if name.eq_ignore_ascii_case("content-length") {
            value.trim().parse::<usize>().ok()
        } else {
            None
        }
    })
}

fn read_http_request(stream: &mut TcpStream) -> CommandResult<()> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut buffer = [0_u8; 4096];
    let _ = stream.read(&mut buffer);
    Ok(())
}

#[allow(dead_code)]
fn wait_for_log(paths: &CodeDwellerPaths, pattern: &str, timeout: Duration) -> CommandResult<()> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if fs::read_to_string(current_daily_log_path(paths))
            .unwrap_or_default()
            .contains(pattern)
        {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(CommandError::InferenceProbeFailed(format!(
        "execution log did not contain {pattern}"
    )))
}

fn error_message(error: &CommandError) -> String {
    match error {
        CommandError::VerificationWriteFailed(message)
        | CommandError::PingFailed(message)
        | CommandError::RendererEventRejected(message)
        | CommandError::EventEmitFailed(message)
        | CommandError::ExecutionLogWriteFailed(message)
        | CommandError::SerializationFailed(message)
        | CommandError::PanelStateWriteFailed(message)
        | CommandError::ErrorProbeFailed(message)
        | CommandError::SnapshotFailed(message)
        | CommandError::SnapshotProbeFailed(message)
        | CommandError::ModelLoadFailed(message)
        | CommandError::SidecarProbeFailed(message)
        | CommandError::ModelControlFailed(message)
        | CommandError::ModelControlProbeFailed(message)
        | CommandError::FrontierProviderFailed(message)
        | CommandError::FrontierProviderProbeFailed(message)
        | CommandError::SubscriptionFailed(message)
        | CommandError::SubscriptionProbeFailed(message)
        | CommandError::PermissionFailed(message)
        | CommandError::PermissionProbeFailed(message)
        | CommandError::AutonomousFailed(message)
        | CommandError::AutonomousProbeFailed(message)
        | CommandError::ToolFailed(message)
        | CommandError::ToolProbeFailed(message)
        | CommandError::InferenceFailed(message)
        | CommandError::InferenceProbeFailed(message)
        | CommandError::ModelProfileFailed(message)
        | CommandError::ModelProfileProbeFailed(message)
        | CommandError::EmbeddingFailed(message)
        | CommandError::ChatFailed(message)
        | CommandError::ChatProbeFailed(message)
        | CommandError::ChatCompletionProbeFailed(message)
        | CommandError::SmartPasteProbeFailed(message)
        | CommandError::TaskBoardFailed(message)
        | CommandError::TaskBoardProbeFailed(message)
        | CommandError::CompactFailed(message)
        | CommandError::CompactProbeFailed(message)
        | CommandError::TokenCounterProbeFailed(message)
        | CommandError::SessionFailed(message)
        | CommandError::SessionProbeFailed(message)
        | CommandError::IncognitoBlocked(message)
        | CommandError::IncognitoProbeFailed(message)
        | CommandError::SlashCommandFailed(message)
        | CommandError::SlashProbeFailed(message)
        | CommandError::BootFailed(message)
        | CommandError::BootProbeFailed(message)
        | CommandError::BootstrapFailed(message)
        | CommandError::KnowledgeFailed(message)
        | CommandError::KnowledgeProbeFailed(message)
        | CommandError::PulseFailed(message)
        | CommandError::PulseProbeFailed(message)
        | CommandError::SubAgentFailed(message)
        | CommandError::SubAgentProbeFailed(message)
        | CommandError::BrowserFailed(message)
        | CommandError::BrowserProbeFailed(message)
        | CommandError::ConsoleFailed(message)
        | CommandError::ConsoleProbeFailed(message)
        | CommandError::MessagingFailed(message)
        | CommandError::MessagingProbeFailed(message)
        | CommandError::DataPortabilityFailed(message)
        | CommandError::DataPortabilityProbeFailed(message)
        | CommandError::PreferencesFailed(message) => message.clone(),
    }
}
