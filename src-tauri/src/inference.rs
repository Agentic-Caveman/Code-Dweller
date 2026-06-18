use crate::{
    assistant_output_markup::AssistantOutputMarkupParser,
    autonomous::{AutonomousMode, AutonomousState},
    browser_controller::BrowserControllerState,
    commands::{CommandError, CommandResult},
    execution_stream::{emit_execution_event, ExecutionEvent, ExecutionEventType},
    paths::CodeDwellerPaths,
    sidecar::{self, LlamaSidecarState},
    subscription::{self, SubscriptionState},
    task_board::TaskBoardState,
    tools::{
        self, CollectToolCallsInput, NativeFunctionCall, NativeToolCallInput, NormalizedToolCall,
        ToolExecuteRequest, ToolExecutionMetadata, ToolExecutionResult, ToolTransportDiagnostics,
        ToolTransportPolicy,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};
use tauri::{AppHandle, Emitter, Manager, State};
use tokio::sync::Notify;
use uuid::Uuid;

pub const INFERENCE_TOKEN_EVENT: &str = "inference-token";
pub const INFERENCE_DONE_EVENT: &str = "inference-done";
pub const INFERENCE_ERROR_EVENT: &str = "inference-error";
pub const TOKEN_COUNT_EVENT: &str = "tokenCount";
const AUTO_COMPACT_THRESHOLD_PERCENT: u32 = 75;
const IMAGE_TOKEN_ESTIMATE: u32 = 768;
const SUBSCRIPTION_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const TOOL_LOOP_NO_PROGRESS_LIMIT: u32 = 4;

#[derive(Default)]
pub struct InferenceState {
    inner: Mutex<InferenceInner>,
}

/// A stored non-local route assigned to a model role.
#[derive(Debug, Clone)]
enum ActiveRoute {
    Frontier(FrontierRoute),
    Subscription(SubscriptionRoute),
}

impl ActiveRoute {
    fn model_id(&self) -> &str {
        match self {
            Self::Frontier(f) => &f.model_id,
            Self::Subscription(s) => &s.model_id,
        }
    }
    fn route_name(&self) -> &'static str {
        match self {
            Self::Frontier(_) => "frontier",
            Self::Subscription(_) => "subscription",
        }
    }
    fn provider_id(&self) -> Option<&str> {
        match self {
            Self::Frontier(f) => Some(f.provider_id.as_str()),
            Self::Subscription(_) => Some("chatgpt"),
        }
    }
    fn context_max(&self) -> u32 {
        match self {
            Self::Frontier(f) => f.context_max,
            Self::Subscription(s) => s.context_max,
        }
    }
    fn to_generation_route(&self) -> GenerationRoute {
        match self {
            Self::Frontier(f) => GenerationRoute::Frontier {
                model_id: f.model_id.clone(),
                provider_id: f.provider_id.clone(),
                endpoint: f.endpoint.clone(),
                context_max: f.context_max,
            },
            Self::Subscription(s) => GenerationRoute::Subscription {
                model_id: s.model_id.clone(),
                endpoint: s.endpoint.clone(),
                context_max: s.context_max,
                probe: s.probe,
            },
        }
    }
}

#[derive(Default)]
struct InferenceInner {
    authoritative_context_used: u32,
    cumulative_inferred_tokens: u32,
    frontier_cost_usd: f64,
    auto_compact_emitted: bool,
    active_requests: HashMap<String, Arc<ActiveRequest>>,
    /// Route for the main chat agent (caveman / both).
    caveman_route: Option<ActiveRoute>,
    /// Route for sub-agents. When None and caveman_route is Some, sub-agents
    /// fall through to the caveman route (matching "both" semantics).
    subagent_route: Option<ActiveRoute>,
    transport_state: ToolTransportState,
}

#[derive(Debug, Default, Clone)]
struct ToolTransportState {
    current_tool_nonce: Option<String>,
    active_request_id: Option<String>,
    last_diagnostics: Option<ToolTransportDiagnostics>,
}

#[derive(Debug, Clone)]
pub(crate) struct InferenceToolConfig {
    pub enabled: bool,
    pub model_tool_transport_policy: Option<ToolTransportPolicy>,
    pub metadata: Option<ToolExecutionMetadata>,
    pub allowed_tools: Vec<String>,
}

impl InferenceToolConfig {
    fn subscription_default() -> Self {
        Self {
            enabled: true,
            model_tool_transport_policy: Some(ToolTransportPolicy::Native),
            metadata: None,
            allowed_tools: Vec::new(),
        }
    }
}

fn normal_chat_tool_config() -> InferenceToolConfig {
    InferenceToolConfig {
        enabled: true,
        model_tool_transport_policy: Some(ToolTransportPolicy::NativeOrEnvelope),
        metadata: None,
        allowed_tools: Vec::new(),
    }
}

#[derive(Debug, Default)]
struct ToolLoopSafetyState {
    pass_count: u32,
    consecutive_no_progress_loops: u32,
    seen_tool_requests: HashSet<String>,
    seen_tool_results: HashSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CommandFailureContext {
    failed_executable: Option<String>,
    exit_code: Option<i32>,
    stderr: Option<String>,
    runtime: Option<String>,
    recoverable: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct InternalInferenceOutcome {
    pub done: InferenceDonePayload,
    pub generated_content: String,
}

#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ToolTransportStateSnapshot {
    pub current_tool_nonce: Option<String>,
    pub active_request_id: Option<String>,
    pub last_arbitration_result: Option<String>,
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
    provider_id: String,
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

#[derive(Debug, Clone)]
enum GenerationRoute {
    Local {
        model_id: String,
        endpoint: String,
        context_max: u32,
    },
    Frontier {
        model_id: String,
        provider_id: String,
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

    // Frontier provider id ("openai" | "anthropic" | "google" | "openrouter")
    // for routes that target an API-key provider; None for local/subscription.
    fn frontier_provider(&self) -> Option<&str> {
        match self {
            Self::Frontier { provider_id, .. } => Some(provider_id.as_str()),
            _ => None,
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
    #[serde(default)]
    pub suppress_thinking: bool,
    /// True when this generation originates from a sub-agent rather than the
    /// main chat. Routes to subagent_route when one is configured.
    #[serde(default)]
    pub is_subagent: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum NoThinkMechanism {
    #[serde(rename = "template_kwarg")]
    TemplateKwarg { name: String },
    #[serde(rename = "control_token")]
    ControlToken { token: String },
    #[serde(rename = "none")]
    None,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InferenceStatus {
    pub model_id: String,
    pub loaded: bool,
    pub route: String,
    pub provider_id: Option<String>,
    pub context_used: u32,
    pub context_max: u32,
    pub cumulative_inferred_tokens: u32,
    pub frontier_cost_usd: f64,
    pub no_think: NoThinkMechanism,
    /// Model id active for sub-agents, if different from the caveman route.
    pub subagent_model_id: Option<String>,
    /// Route name for sub-agents ("local" | "frontier" | "subscription"),
    /// if different from the caveman route.
    pub subagent_route: Option<String>,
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
    // Backend-owned host correlation: the assistant chat message this run's tool
    // timeline renders inside. Optional for backward compatibility; when absent,
    // tool/permission events still correlate via request_id.
    host_message_id: Option<String>,
    // F3: the chat session this request belongs to. Optional — when absent (or for
    // internal/agentic calls) no Tier-3 plaintext grant can apply and secrets are
    // always vaulted before the model sees them.
    session_id: Option<String>,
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
        host_message_id,
        session_id,
    )
    .await
}

#[tauri::command]
pub fn inference_cancel(
    inference: State<'_, InferenceState>,
    pending_tools: State<'_, crate::tool_permission_gate::PendingToolPermissions>,
    host_persistence: State<'_, crate::host_persistence::HostPersistenceState>,
    request_id: String,
) -> bool {
    // PERM-AWAIT-001: a stopped generation must release any tool call parked at
    // the permission boundary so the backend never hangs awaiting a decision.
    pending_tools.inner().cancel_request(&request_id);
    // Likewise release any interception parked on a persistence review, so a
    // cancelled-without-resolve review cannot orphan a waiter.
    host_persistence.inner().cancel_request(&request_id);
    cancel_request(inference.inner(), &request_id)
}

#[tauri::command]
pub fn inference_get_status(
    sidecar: State<'_, LlamaSidecarState>,
    inference: State<'_, InferenceState>,
) -> InferenceStatus {
    inference_status(sidecar.inner(), inference.inner())
}

/// Make a connected ChatGPT Subscription model the active chat route so the
/// composer reports a loaded model and generation streams via the Responses
/// API. Mirrors the Electron `loadSubscriptionModel` selection path. An empty
/// `model_id` selects the subscription's configured default model.
#[tauri::command]
pub fn inference_activate_subscription_model(
    paths: State<'_, CodeDwellerPaths>,
    sidecar: State<'_, LlamaSidecarState>,
    inference: State<'_, InferenceState>,
    subscription_state: State<'_, SubscriptionState>,
    model_id: String,
    role: Option<String>, // "caveman" | "subagent" | "both" (default "both")
) -> CommandResult<InferenceStatus> {
    let paths = paths.inner();
    if !subscription_state.inner().is_connected(paths) {
        return Err(CommandError::SubscriptionFailed(
            "ChatGPT Subscription is not connected. Sign in from the Frontier Models panel before selecting it.".to_string(),
        ));
    }
    let endpoint = subscription::subscription_responses_endpoint(paths)?;
    let (resolved_model, context_window) = subscription::subscription_model_target(paths, &model_id)?;
    let route = ActiveRoute::Subscription(SubscriptionRoute {
        model_id: resolved_model,
        endpoint,
        context_max: if context_window > 0 { context_window } else { 128_000 },
        probe: false,
    });
    assign_role_routes(inference.inner(), role.as_deref(), route);
    Ok(inference_status(sidecar.inner(), inference.inner()))
}

/// Activate a connected API-key frontier provider model (OpenAI, Google, OpenRouter)
/// as the active chat route. The API key is read from the OS keyring.
/// Pass `context_max = 0` to fall back to the model's declared context window.
#[tauri::command]
pub fn inference_activate_frontier_model(
    paths: State<'_, CodeDwellerPaths>,
    sidecar: State<'_, LlamaSidecarState>,
    inference: State<'_, InferenceState>,
    provider_id: String,
    model_id: String,
    context_max: u32,
    role: Option<String>, // "caveman" | "subagent" | "both" (default "both")
) -> CommandResult<InferenceStatus> {
    let endpoint = frontier_chat_endpoint(&provider_id, &model_id);
    let target = format!("CodeDweller_Frontier_{provider_id}");
    let has_key = crate::secure_keyring::get(&target)
        .map(|opt| opt.is_some())
        .unwrap_or(false);
    if !has_key {
        return Err(CommandError::InferenceFailed(format!(
            "Frontier provider '{provider_id}' is not connected. Add an API key in the Frontier panel.",
        )));
    }
    let route = ActiveRoute::Frontier(FrontierRoute {
        model_id: model_id.clone(),
        provider_id: provider_id.clone(),
        endpoint,
        context_max: if context_max > 0 { context_max } else { 128_000 },
    });
    assign_role_routes(inference.inner(), role.as_deref(), route);
    let _ = paths;
    Ok(inference_status(sidecar.inner(), inference.inner()))
}

fn frontier_chat_endpoint(provider_id: &str, model_id: &str) -> String {
    match provider_id {
        "openai" => "https://api.openai.com/v1/chat/completions".to_string(),
        "anthropic" => "https://api.anthropic.com/v1/messages".to_string(),
        // Native Gemini streaming endpoint (matches the Electron reference). The
        // OpenAI-compat shim drops usage metadata and tool calls, so we use the
        // native :streamGenerateContent SSE endpoint instead.
        "google" => format!(
            "https://generativelanguage.googleapis.com/v1beta/models/{model_id}:streamGenerateContent?alt=sse"
        ),
        "openrouter" => "https://openrouter.ai/api/v1/chat/completions".to_string(),
        _ => format!("https://api.{provider_id}.com/v1/chat/completions"),
    }
}

/// Assign an ActiveRoute to the appropriate role slots.
/// "caveman" → caveman_route only. "subagent" → subagent_route only.
/// Everything else (None / "both") → both slots (clears the other).
fn assign_role_routes(inference: &InferenceState, role: Option<&str>, route: ActiveRoute) {
    let mut inner = inference.inner.lock().unwrap();
    match role {
        Some("caveman") => {
            inner.caveman_route = Some(route);
            // leave subagent_route untouched
        }
        Some("subagent") => {
            inner.subagent_route = Some(route);
            // leave caveman_route untouched
        }
        _ => {
            // "both" or unspecified: serve as the shared route for both roles.
            inner.caveman_route = Some(route);
            inner.subagent_route = None;
        }
    }
}

/// Drop any active frontier/subscription route so inference resolves against the
/// local llama sidecar again. Invoked when a local model is selected.
#[tauri::command]
pub fn inference_clear_route(
    sidecar: State<'_, LlamaSidecarState>,
    inference: State<'_, InferenceState>,
) -> InferenceStatus {
    clear_generation_routes(inference.inner());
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

pub(crate) fn reset_tool_transport_state(inference: &InferenceState) {
    let mut inner = inference.inner.lock().unwrap();
    inner.transport_state = ToolTransportState::default();
}

pub(crate) fn reset_tool_transport_state_for_app(app: &AppHandle) {
    if let Some(inference) = app.try_state::<InferenceState>() {
        reset_tool_transport_state(inference.inner());
    }
}

pub(crate) fn clear_generation_routes(inference: &InferenceState) {
    let mut inner = inference.inner.lock().unwrap();
    inner.caveman_route = None;
    inner.subagent_route = None;
}

/// Clear any active frontier/subscription route. Called when a local model is
/// (un)loaded so a stale subscription route can never shadow the local sidecar
/// in `resolve_route`.
pub(crate) fn clear_generation_routes_for_app(app: &AppHandle) {
    if let Some(inference) = app.try_state::<InferenceState>() {
        clear_generation_routes(inference.inner());
    }
}

#[cfg(test)]
pub(crate) fn tool_transport_state_snapshot(
    inference: &InferenceState,
) -> ToolTransportStateSnapshot {
    let inner = inference.inner.lock().unwrap();
    ToolTransportStateSnapshot {
        current_tool_nonce: inner.transport_state.current_tool_nonce.clone(),
        active_request_id: inner.transport_state.active_request_id.clone(),
        last_arbitration_result: inner
            .transport_state
            .last_diagnostics
            .as_ref()
            .map(|diagnostics| diagnostics.arbitration_result.clone()),
    }
}

fn set_transport_turn_state(inference: &InferenceState, request_id: &str, nonce: Option<String>) {
    let mut inner = inference.inner.lock().unwrap();
    inner.transport_state.current_tool_nonce = nonce;
    inner.transport_state.active_request_id = Some(request_id.to_string());
}

fn record_transport_diagnostics(inference: &InferenceState, diagnostics: ToolTransportDiagnostics) {
    let mut inner = inference.inner.lock().unwrap();
    inner.transport_state.last_diagnostics = Some(diagnostics);
}

fn clear_active_transport_state(inference: &InferenceState, request_id: &str) {
    // The run is terminating on every caller of this function, so drop its
    // per-run timeline sequence counter (TIMELINE-ORDER-001) to bound the table.
    crate::execution_stream::clear_run_seq(request_id);
    let mut inner = inference.inner.lock().unwrap();
    if inner.transport_state.active_request_id.as_deref() == Some(request_id) {
        inner.transport_state.current_tool_nonce = None;
        inner.transport_state.active_request_id = None;
    }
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
    host_message_id: Option<String>,
    session_id: Option<String>,
) -> CommandResult<InferenceDonePayload> {
    let mut tool_config = normal_chat_tool_config();
    if host_message_id.is_some() {
        let mut metadata = tool_config.metadata.take().unwrap_or_default();
        metadata.host_message_id = host_message_id;
        tool_config.metadata = Some(metadata);
    }
    Ok(generate_inner_with_options(
        app,
        paths,
        sidecar,
        inference,
        autonomous,
        subscription_state,
        None,
        None,
        tool_config,
        messages,
        params,
        request_id,
        session_id,
    )
    .await?
    .done)
}

pub(crate) async fn generate_internal(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    sidecar: &LlamaSidecarState,
    inference: &InferenceState,
    autonomous: &AutonomousState,
    subscription_state: &SubscriptionState,
    browser: Option<&BrowserControllerState>,
    board_state: Option<&TaskBoardState>,
    tool_config: InferenceToolConfig,
    messages: Vec<Value>,
    params: GenerateParams,
    request_id: String,
) -> CommandResult<InternalInferenceOutcome> {
    let _guard = sidecar::acquire_lifecycle_lock(sidecar).await;
    generate_inner_with_options(
        app,
        paths,
        sidecar,
        inference,
        autonomous,
        subscription_state,
        browser,
        board_state,
        tool_config,
        messages,
        params,
        request_id,
        // Internal/agentic generations are never user-chat sends; no Tier-3
        // plaintext grant can apply, so secrets are always vaulted.
        None,
    )
    .await
}

#[allow(dead_code)]
async fn probe_tool_transport_for_profile(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    sidecar: &LlamaSidecarState,
    inference: &InferenceState,
    autonomous: &AutonomousState,
    subscription_state: &SubscriptionState,
    route: GenerationRoute,
) -> CommandResult<String> {
    let _ = route;
    let request_id = format!("tool-probe-{}", Uuid::new_v4());
    let nonce = format!("tool-nonce-{}", Uuid::new_v4());
    let allowed_tools = vec!["echo_test".to_string()];
    let messages = vec![
        json!({
            "role": "system",
            "content": tools::build_tool_transport_instructions(
                &nonce,
                &ToolTransportPolicy::NativeOrEnvelope,
                &allowed_tools,
            )
        }),
        json!({
            "role": "user",
            "content": "Call echo_test with {\"value\":\"ok\"}. Use a tool only."
        }),
    ];
    let config = InferenceToolConfig {
        enabled: true,
        model_tool_transport_policy: Some(ToolTransportPolicy::NativeOrEnvelope),
        metadata: None,
        allowed_tools,
    };
    let outcome = generate_internal(
        app,
        paths,
        sidecar,
        inference,
        autonomous,
        subscription_state,
        None,
        None,
        config,
        messages,
        GenerateParams {
            max_tokens: Some(256),
            ..GenerateParams::default()
        },
        request_id,
    )
    .await?;
    Ok(if outcome.done.tool_call_length > 0 {
        "native".to_string()
    } else {
        "unknown".to_string()
    })
}

/// Map a resolved generation route onto an F3 destination for grant matching.
/// Provider ids are lowercased so they compare with the renderer-supplied value.
fn destination_for_route(route: &GenerationRoute) -> crate::secret_session::Destination {
    use crate::secret_session::Destination;
    if matches!(route, GenerationRoute::Subscription { .. }) {
        Destination::Subscription("chatgpt".to_string())
    } else if let Some(provider) = route.frontier_provider() {
        Destination::Frontier(provider.to_ascii_lowercase())
    } else {
        Destination::Local
    }
}

fn rehydrate_value(value: &mut Value, vault: &crate::secret_vault::SecretVault) {
    match value {
        Value::String(text) => {
            let (rehydrated, _) = vault.rehydrate(text);
            *text = rehydrated;
        }
        Value::Array(items) => items.iter_mut().for_each(|item| rehydrate_value(item, vault)),
        Value::Object(map) => map.values_mut().for_each(|item| rehydrate_value(item, vault)),
        _ => {}
    }
}

/// Apply the F3 secret policy to the model-facing message array. Default: vault
/// every detected secret so the model only ever sees handles (Tier 1). Exception:
/// when an exactly-approved Tier-3 plaintext grant covers this request, rehydrate
/// the approved handles so the model sees the raw value for this request only.
fn apply_secret_policy(
    app: &AppHandle,
    mut messages: Vec<Value>,
    route: &GenerationRoute,
    session_id: Option<&str>,
    request_id: &str,
) -> CommandResult<Vec<Value>> {
    let vault = app.state::<Arc<crate::secret_vault::SecretVault>>();
    let vault: &crate::secret_vault::SecretVault = &vault;
    let session_state = app.state::<crate::secret_session::SecretSessionState>();
    let destination = destination_for_route(route);
    let authorized = session_id
        .map(|session| session_state.is_plaintext_authorized(session, request_id, &destination))
        .unwrap_or(false);
    if authorized {
        for message in messages.iter_mut() {
            rehydrate_value(message, vault);
        }
    } else {
        for message in messages.iter_mut() {
            crate::secret_sanitizer::commit_json_value(message, vault)
                .map_err(CommandError::SecretVaultFailed)?;
            // Tier-1 invariant: the model-facing payload must never carry a raw
            // secret. Re-check the committed structure read-only; if a detector
            // edge case left one un-vaulted, fail closed and redact rather than
            // revealing the raw value to the model/provider.
            if crate::secret_sanitizer::detect_json_value(message) {
                crate::secret_sanitizer::redact_detected_json_value(message);
            }
        }
    }
    Ok(messages)
}

async fn generate_inner_with_options(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    sidecar: &LlamaSidecarState,
    inference: &InferenceState,
    autonomous: &AutonomousState,
    subscription_state: &SubscriptionState,
    browser: Option<&BrowserControllerState>,
    board_state: Option<&TaskBoardState>,
    tool_config: InferenceToolConfig,
    messages: Vec<Value>,
    params: GenerateParams,
    request_id: String,
    session_id: Option<String>,
) -> CommandResult<InternalInferenceOutcome> {
    if request_id.trim().is_empty() {
        return Err(CommandError::InferenceFailed(
            "requestId is required before inference_generate".to_string(),
        ));
    }
    let route = resolve_route(sidecar, inference, params.is_subagent)?;
    // F3 model-facing gate: by default every secret is vaulted before the model
    // sees it (Tier 1). Only an exactly-approved Tier-3 plaintext grant for this
    // (session, request, destination) reveals the raw value, for this request only.
    let messages = apply_secret_policy(app, messages, &route, session_id.as_deref(), &request_id)?;
    let submitted_messages = messages.clone();
    // Anthropic/Google expose authoritative count endpoints; use them for the
    // pre-generation context meter, falling back to the estimate on any failure.
    // OpenAI/OpenRouter/local have no count endpoint, so the estimate stands.
    let payload_tokens = match route.frontier_provider() {
        Some(provider @ ("anthropic" | "google")) => {
            count_frontier_input_tokens(provider, route.model_id(), &messages)
                .await
                .unwrap_or_else(|| estimate_payload_tokens(&messages))
        }
        _ => estimate_payload_tokens(&messages),
    };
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
        let subscription_tool_config = if tool_config.enabled {
            tool_config.clone()
        } else {
            InferenceToolConfig::subscription_default()
        };
        stream_subscription_responses(
            app,
            paths,
            inference,
            autonomous,
            subscription_state,
            browser,
            board_state,
            subscription_tool_config,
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
            autonomous,
            browser,
            board_state,
            tool_config.clone(),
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
        Ok(outcome) => {
            if let Some(completed_size) =
                estimate_completed_generation_tokens(&submitted_messages, &outcome.generated_content)
            {
                let mut inner = inference.inner.lock().unwrap();
                set_authoritative_context_used(&mut inner, completed_size, route.context_max());
                emit_token_count_for_inner(app, paths, &inner, route.context_max())?;
            }
            emit_done(app, &outcome.done)?;
            Ok(outcome)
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
            Ok(InternalInferenceOutcome {
                done,
                generated_content: String::new(),
            })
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

fn update_tool_loop_safety_state(
    safety: &mut ToolLoopSafetyState,
    assistant_content: &str,
    tool_calls: &[NormalizedToolCall],
    tool_messages: &[Value],
    compact_or_checkpoint_progress: bool,
) -> bool {
    safety.pass_count = safety.pass_count.saturating_add(1);
    let request_fingerprint = fingerprint_tool_requests(tool_calls);
    let result_fingerprint = fingerprint_tool_results(tool_messages);
    let request_progress =
        !tool_calls.is_empty() && safety.seen_tool_requests.insert(request_fingerprint);
    let result_progress =
        !tool_messages.is_empty() && safety.seen_tool_results.insert(result_fingerprint);
    let assistant_progress = !assistant_content.trim().is_empty();
    let made_progress =
        request_progress || result_progress || assistant_progress || compact_or_checkpoint_progress;
    if made_progress {
        safety.consecutive_no_progress_loops = 0;
    } else {
        safety.consecutive_no_progress_loops =
            safety.consecutive_no_progress_loops.saturating_add(1);
    }
    made_progress
}

fn tool_loop_no_progress_exhausted(safety: &ToolLoopSafetyState) -> bool {
    safety.consecutive_no_progress_loops >= TOOL_LOOP_NO_PROGRESS_LIMIT
}

fn fingerprint_tool_requests(tool_calls: &[NormalizedToolCall]) -> String {
    let stable = tool_calls
        .iter()
        .map(|call| {
            json!({
                "name": call.name,
                "arguments": call.arguments,
                "source": call.source,
            })
        })
        .collect::<Vec<_>>();
    serde_json::to_string(&stable).unwrap_or_default()
}

fn fingerprint_tool_results(tool_messages: &[Value]) -> String {
    let stable = tool_messages
        .iter()
        .map(stable_tool_message_fingerprint_value)
        .collect::<Vec<_>>();
    serde_json::to_string(&stable).unwrap_or_default()
}

fn stable_tool_message_fingerprint_value(message: &Value) -> Value {
    let mut stable = message.clone();
    if let Value::Object(object) = &mut stable {
        object.remove("tool_call_id");
        if let Some(content) = object.get_mut("content") {
            if let Some(content_str) = content.as_str() {
                if let Ok(mut parsed) = serde_json::from_str::<Value>(content_str) {
                    strip_volatile_tool_result_fields(&mut parsed);
                    *content = parsed;
                }
            }
        }
    }
    stable
}

fn strip_volatile_tool_result_fields(value: &mut Value) {
    match value {
        Value::Object(object) => {
            object.remove("timestamp");
            object.remove("toolCallId");
            object.remove("tool_call_id");
            for child in object.values_mut() {
                strip_volatile_tool_result_fields(child);
            }
        }
        Value::Array(items) => {
            for item in items {
                strip_volatile_tool_result_fields(item);
            }
        }
        _ => {}
    }
}

fn latest_failed_run_command(tool_messages: &[Value]) -> Option<CommandFailureContext> {
    tool_messages
        .iter()
        .filter_map(parse_tool_execution_result)
        .filter(|result| {
            result.tool_name == "run_command" && !result.ok && result.permission == "allowed"
        })
        .filter_map(|result| {
            let output = result.output.as_ref();
            let runtime = output
                .and_then(|value| value.get("runtime"))
                .and_then(Value::as_str)
                .map(str::to_string);
            Some(CommandFailureContext {
                failed_executable: result.failed_executable,
                exit_code: result.exit_code.or_else(|| {
                    output
                        .and_then(|value| value.get("exitCode").or_else(|| value.get("status")))
                        .and_then(Value::as_i64)
                        .and_then(|code| i32::try_from(code).ok())
                }),
                stderr: result.stderr.or_else(|| {
                    output
                        .and_then(|value| value.get("stderr"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                }),
                runtime,
                recoverable: result.recoverable.unwrap_or(true),
            })
        })
        .last()
}

fn parse_tool_execution_result(message: &Value) -> Option<ToolExecutionResult> {
    let content = message.get("content").and_then(Value::as_str)?;
    serde_json::from_str::<ToolExecutionResult>(content).ok()
}

fn should_recover_after_empty_stop(
    prior_failure: Option<&CommandFailureContext>,
    generated_content: &str,
    finish_reason: Option<&str>,
    no_new_tool_calls: bool,
) -> bool {
    prior_failure.is_some()
        && no_new_tool_calls
        && generated_content.trim().is_empty()
        && is_normal_stop_finish_reason(finish_reason)
}

fn is_normal_stop_finish_reason(finish_reason: Option<&str>) -> bool {
    // Equivalent "natural end of turn" reasons across providers: OpenAI/OpenRouter
    // "stop", Anthropic "end_turn", Google "STOP".
    matches!(
        finish_reason.map(str::to_ascii_lowercase).as_deref(),
        Some("stop") | Some("end_turn")
    )
}

fn command_failure_recovery_directive(failure: &CommandFailureContext) -> String {
    let runtime = failure.runtime.as_deref().unwrap_or("unknown");
    if let Some(executable) = failure.failed_executable.as_deref() {
        return format!(
            "The prior command failed because {executable} is unavailable in the active {runtime} runtime. Choose a different command or strategy compatible with this runtime. Do not repeat the same failed command."
        );
    }
    let exit_code = failure
        .exit_code
        .map(|code| code.to_string())
        .unwrap_or_else(|| "unknown".to_string());
    let stderr = stderr_summary(failure.stderr.as_deref().unwrap_or_default());
    format!(
        "The prior command failed in the active {runtime} runtime with exit code {exit_code}. Stderr: {stderr}. Choose a different command or strategy compatible with this runtime. Do not repeat the same failed command."
    )
}

fn stderr_summary(stderr: &str) -> String {
    let compact = stderr.split_whitespace().collect::<Vec<_>>().join(" ");
    if compact.is_empty() {
        return "none".to_string();
    }
    const LIMIT: usize = 240;
    if compact.len() <= LIMIT {
        compact
    } else {
        let prefix = compact.chars().take(LIMIT).collect::<String>();
        format!("{prefix}...[truncated]")
    }
}

fn recovery_directive_message(failure: &CommandFailureContext) -> Value {
    json!({
        "role": "system",
        "content": command_failure_recovery_directive(failure),
    })
}

fn tool_format_correction_message(error: &tools::ToolFormatError) -> Value {
    json!({
        "role": "user",
        "content": tools::build_tool_format_correction(error),
    })
}

fn command_failure_no_recovery_error(failure: &CommandFailureContext) -> String {
    if let Some(executable) = failure.failed_executable.as_deref() {
        return format!(
            "Command execution failed and recovery made no progress: {executable} is unavailable."
        );
    }
    let exit_code = failure
        .exit_code
        .map(|code| code.to_string())
        .unwrap_or_else(|| "unknown".to_string());
    format!(
        "Command execution failed and recovery made no progress. Last exit code: {exit_code}. Stderr: {}",
        stderr_summary(failure.stderr.as_deref().unwrap_or_default())
    )
}

fn emit_command_failure_no_recovery(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    request_id: &str,
    failure: &CommandFailureContext,
) -> CommandResult<()> {
    let message = command_failure_no_recovery_error(failure);
    emit_inference_error(
        app,
        paths,
        request_id,
        "COMMAND_EXECUTION_FAILED_NO_RECOVERY",
        message.clone(),
        message,
    )
}

async fn stream_chat_completion(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    inference: &InferenceState,
    autonomous: &AutonomousState,
    browser: Option<&BrowserControllerState>,
    board_state: Option<&TaskBoardState>,
    tool_config: InferenceToolConfig,
    route: GenerationRoute,
    messages: Vec<Value>,
    params: GenerateParams,
    request_id: String,
    cancel: Arc<ActiveRequest>,
    _payload_tokens: u32,
) -> CommandResult<InternalInferenceOutcome> {
    let mut working_messages = messages;
    let mut tool_loop_safety = ToolLoopSafetyState::default();
    let mut last_command_failure: Option<CommandFailureContext> = None;
    let mut accumulated_tool_call_length = 0_usize;
    let mut accumulated_reasoning_length = 0_usize;

    loop {
        let prepared = prepare_chat_tool_transport(&route, &working_messages, &tool_config);
        if tool_loop_safety.pass_count > 0 {
            let payload_tokens = estimate_payload_tokens(&prepared.messages);
            charge_tool_workspace_pass(inference, payload_tokens);
            let inner = inference.inner.lock().unwrap();
            emit_token_count_for_inner(app, paths, &inner, route.context_max())?;
        }
        set_transport_turn_state(inference, &request_id, prepared.nonce.clone());
        let pass = stream_chat_completion_once(
            app,
            paths,
            inference,
            &route,
            prepared.messages.clone(),
            params.clone(),
            request_id.clone(),
            cancel.clone(),
            prepared.native_tools_enabled,
            prepared.buffer_visible_content,
            tool_config.allowed_tools.clone(),
        )
        .await?;
        accumulated_tool_call_length =
            accumulated_tool_call_length.saturating_add(pass.done.tool_call_length);
        accumulated_reasoning_length =
            accumulated_reasoning_length.saturating_add(pass.done.reasoning_length);

        let arbitration = tools::collect_tool_calls(CollectToolCallsInput {
            native_tool_calls: pass.native_tool_calls.clone(),
            assistant_content_this_turn: pass.generated_content.clone(),
            tools_enabled: prepared.tools_enabled,
            current_tool_nonce: prepared.nonce.clone(),
            model_tool_transport_policy: prepared.policy.clone(),
            repair_failed_tool_intent: true,
            responses_path: false,
        })?;
        tools::emit_tool_transport_diagnostic(app, paths, &arbitration)?;
        record_transport_diagnostics(inference, arbitration.diagnostics.clone());

        if prepared.buffer_visible_content
            && !arbitration.diagnostics.envelope_suppressed_from_display
        {
            emit_buffered_content(app, &request_id, &pass.generated_content)?;
        }

        if !prepared.tools_enabled || arbitration.tool_calls.is_empty() {
            if should_recover_after_empty_stop(
                last_command_failure.as_ref(),
                &pass.generated_content,
                pass.done.finish_reason.as_deref(),
                arbitration.tool_calls.is_empty(),
            ) {
                update_tool_loop_safety_state(&mut tool_loop_safety, "", &[], &[], false);
                if let Some(failure) = last_command_failure.as_ref() {
                    if !failure.recoverable || tool_loop_no_progress_exhausted(&tool_loop_safety) {
                        emit_command_failure_no_recovery(app, paths, &request_id, failure)?;
                        clear_active_transport_state(inference, &request_id);
                        return Err(CommandError::InferenceFailed(
                            command_failure_no_recovery_error(failure),
                        ));
                    }
                    working_messages.push(recovery_directive_message(failure));
                    continue;
                }
            }
            clear_active_transport_state(inference, &request_id);
            let mut done = pass.done;
            done.tool_call_length = accumulated_tool_call_length;
            done.reasoning_length = accumulated_reasoning_length;
            return Ok(InternalInferenceOutcome {
                done,
                generated_content: pass.generated_content,
            });
        }

        if let Some(error) = arbitration.format_error.as_ref() {
            update_tool_loop_safety_state(&mut tool_loop_safety, "", &[], &[], false);
            if tool_loop_no_progress_exhausted(&tool_loop_safety) {
                clear_active_transport_state(inference, &request_id);
                let mut done = pass.done;
                done.finish_reason = Some("tool_loop_tool_format_error".to_string());
                done.tool_call_length = accumulated_tool_call_length;
                done.reasoning_length = accumulated_reasoning_length;
                return Ok(InternalInferenceOutcome {
                    done,
                    generated_content: "Tool loop stopped because repeated malformed tool calls were not producing executable progress.".to_string(),
                });
            }
            working_messages.push(tool_format_correction_message(error));
            continue;
        }

        let tool_messages = execute_normalized_tool_calls(
            app,
            paths,
            autonomous,
            browser,
            board_state,
            &arbitration.tool_calls,
            &request_id,
            &tool_config,
            false,
        )
        .await?;
        let assistant_content = if arbitration.diagnostics.envelope_suppressed_from_display {
            prepared
                .nonce
                .as_deref()
                .map(|nonce| tools::suppress_tool_envelope_text(&pass.generated_content, nonce))
                .unwrap_or_default()
        } else {
            pass.generated_content.clone()
        };
        let command_failure = latest_failed_run_command(&tool_messages);
        if let Some(failure) = command_failure.as_ref() {
            if !failure.recoverable {
                emit_command_failure_no_recovery(app, paths, &request_id, failure)?;
                clear_active_transport_state(inference, &request_id);
                return Err(CommandError::InferenceFailed(
                    command_failure_no_recovery_error(failure),
                ));
            }
        }
        update_tool_loop_safety_state(
            &mut tool_loop_safety,
            &assistant_content,
            &arbitration.tool_calls,
            &tool_messages,
            false,
        );
        last_command_failure = command_failure;
        working_messages.push(json!({
            "role": "assistant",
            "content": assistant_content,
            "tool_calls": openai_tool_calls_from_normalized(&arbitration.tool_calls),
        }));
        working_messages.extend(tool_messages);

        if tool_loop_no_progress_exhausted(&tool_loop_safety) {
            if let Some(failure) = last_command_failure.as_ref() {
                emit_command_failure_no_recovery(app, paths, &request_id, failure)?;
                clear_active_transport_state(inference, &request_id);
                return Err(CommandError::InferenceFailed(
                    command_failure_no_recovery_error(failure),
                ));
            }
            clear_active_transport_state(inference, &request_id);
            return Ok(InternalInferenceOutcome {
                done: InferenceDonePayload {
                    request_id,
                    finish_reason: Some("tool_loop_no_progress".to_string()),
                    content_length: 0,
                    reasoning_length: accumulated_reasoning_length,
                    tool_call_length: accumulated_tool_call_length,
                    max_tokens: params.max_tokens,
                    route: route.name().to_string(),
                },
                generated_content: String::new(),
            });
        }
    }
}

struct PreparedChatTransport {
    messages: Vec<Value>,
    nonce: Option<String>,
    policy: ToolTransportPolicy,
    tools_enabled: bool,
    native_tools_enabled: bool,
    buffer_visible_content: bool,
}

fn prepare_chat_tool_transport(
    route: &GenerationRoute,
    messages: &[Value],
    tool_config: &InferenceToolConfig,
) -> PreparedChatTransport {
    let policy = tool_config
        .model_tool_transport_policy
        .clone()
        .unwrap_or_else(|| default_chat_tool_transport_policy(route));
    let tools_enabled = tool_config.enabled && !matches!(policy, ToolTransportPolicy::Unsupported);
    let envelope_allowed = tools_enabled && tools::transport_policy_allows_envelope(&policy);
    let native_tools_enabled = tools_enabled && tools::transport_policy_allows_native(&policy);
    let nonce = envelope_allowed.then(|| format!("tool-nonce-{}", Uuid::new_v4()));
    let mut prepared_messages = messages.to_vec();
    if let Some(nonce) = nonce.as_deref() {
        let instruction =
            tools::build_tool_transport_instructions(nonce, &policy, &tool_config.allowed_tools);
        merge_tool_transport_instruction(&mut prepared_messages, instruction);
    }
    PreparedChatTransport {
        messages: prepared_messages,
        nonce,
        policy,
        tools_enabled,
        native_tools_enabled,
        buffer_visible_content: envelope_allowed,
    }
}

fn merge_tool_transport_instruction(messages: &mut Vec<Value>, instruction: String) {
    const TRANSPORT_MARKER: &str = "Tool transport for this assistant turn:";

    let has_initial_system =
        messages.first().and_then(|message| message.get("role")).and_then(Value::as_str)
            == Some("system");

    let content = if has_initial_system {
        messages[0]
            .get("content")
            .and_then(Value::as_str)
            .map(|content| {
                content
                    .find(TRANSPORT_MARKER)
                    .map(|index| content[..index].trim_end().to_string())
                    .unwrap_or_else(|| content.to_string())
            })
            .unwrap_or_default()
    } else {
        String::new()
    };

    let merged_content = if content.trim().is_empty() {
        instruction
    } else {
        format!("{content}\n\n{instruction}")
    };

    if has_initial_system {
        messages[0]["content"] = json!(merged_content);
    } else {
        messages.insert(
            0,
            json!({
                "role": "system",
                "content": merged_content,
            }),
        );
    }
}

fn default_chat_tool_transport_policy(route: &GenerationRoute) -> ToolTransportPolicy {
    match route {
        GenerationRoute::Local { .. } | GenerationRoute::Frontier { .. } => {
            ToolTransportPolicy::NativeOrEnvelope
        }
        GenerationRoute::Subscription { .. } => ToolTransportPolicy::Native,
    }
}

struct ChatCompletionPassResult {
    done: InferenceDonePayload,
    generated_content: String,
    native_tool_calls: Vec<NativeToolCallInput>,
}

async fn stream_chat_completion_once(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    inference: &InferenceState,
    route: &GenerationRoute,
    messages: Vec<Value>,
    params: GenerateParams,
    request_id: String,
    cancel: Arc<ActiveRequest>,
    native_tools_enabled: bool,
    buffer_visible_content: bool,
    allowed_tools: Vec<String>,
) -> CommandResult<ChatCompletionPassResult> {
    let client = reqwest::Client::new();
    let body = chat_completion_request_body(
        route,
        &messages,
        &params,
        native_tools_enabled,
        &allowed_tools,
    );

    let mut request = client
        .post(route.endpoint())
        .header("content-type", "application/json")
        .header("accept", "text/event-stream")
        .json(&body);
    if let GenerationRoute::Frontier { provider_id, .. } = route {
        let target = format!("CodeDweller_Frontier_{provider_id}");
        let api_key = crate::secure_keyring::get(&target)
            .ok()
            .flatten()
            .unwrap_or_default();
        if !api_key.is_empty() {
            request = match provider_id.as_str() {
                "anthropic" => request
                    .header("x-api-key", &api_key)
                    .header("anthropic-version", "2023-06-01"),
                "google" => request.header("x-goog-api-key", &api_key),
                "openrouter" => request
                    .bearer_auth(&api_key)
                    .header("HTTP-Referer", "https://codedweller.local")
                    .header("X-Title", "Code Dweller"),
                _ => request.bearer_auth(&api_key),
            };
        }
    }
    let mut response = request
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
    let mut native_tool_calls = ChatToolCallAccumulator::default();
    let mut assistant_output_markup = AssistantOutputMarkupParser::default();
    let mut finish_reason = None;
    let mut usage = FrontierUsage::default();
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
                &mut native_tool_calls,
                &mut assistant_output_markup,
                &mut finish_reason,
                &mut usage,
                !buffer_visible_content,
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
    let parsed_remainder = assistant_output_markup.finish();
    if !parsed_remainder.visible.is_empty() {
        generated_content.push_str(&parsed_remainder.visible);
        apply_stream_token_accounting(
            app,
            paths,
            inference,
            estimate_text_tokens(&parsed_remainder.visible),
            0,
            route.context_max(),
        )?;
        if !buffer_visible_content {
            emit_token(
                app,
                &InferenceTokenPayload {
                    request_id: request_id.clone(),
                    token: parsed_remainder.visible,
                    kind: "content".to_string(),
                },
            )?;
        }
    }
    emit_reasoning_delta(
        app,
        paths,
        inference,
        &request_id,
        route,
        &mut generated_reasoning,
        &parsed_remainder.reasoning,
    )?;

    // Apply frontier cost from the provider-reported usage, if any.
    if let Some(provider_id) = route.frontier_provider() {
        apply_frontier_cost(app, paths, inference, provider_id, route.model_id(), &usage)?;
    }

    Ok(ChatCompletionPassResult {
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
        native_tool_calls: native_tool_calls.complete(),
    })
}

fn chat_completion_request_body(
    route: &GenerationRoute,
    messages: &[Value],
    params: &GenerateParams,
    native_tools_enabled: bool,
    allowed_tools: &[String],
) -> Value {
    // Frontier providers that diverge from the OpenAI chat-completions schema
    // get their own request shape, mirroring the Electron reference.
    match route.frontier_provider() {
        Some("anthropic") => return anthropic_request_body(route, messages, params, native_tools_enabled, allowed_tools),
        Some("google") => return google_request_body(messages, params, native_tools_enabled, allowed_tools),
        _ => {}
    }
    let no_think = no_think_mechanism_for_route(route);
    let suppress_thinking = params.suppress_thinking && !matches!(&no_think, NoThinkMechanism::None);
    let request_messages = if suppress_thinking {
        match &no_think {
            NoThinkMechanism::ControlToken { token } => prepend_control_token_to_latest_user(messages, token),
            _ => messages.to_vec(),
        }
    } else {
        messages.to_vec()
    };
    let mut body = json!({
        "model": route.model_id(),
        "messages": request_messages,
        "stream": true,
        "temperature": params.temperature.unwrap_or(0.7),
        "top_p": params.top_p.unwrap_or(1.0),
    });
    if matches!(route, GenerationRoute::Local { .. }) {
        body["add_generation_prompt"] = json!(true);
    } else {
        // Ask OpenAI/OpenRouter to include token usage in the final stream chunk
        // so cost tracking has authoritative input/output counts.
        body["stream_options"] = json!({ "include_usage": true });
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
    if let Some(stop) = params.stop.as_ref() {
        body["stop"] = json!(stop);
    }
    if native_tools_enabled {
        body["tools"] = json!(chat_completion_tools(allowed_tools));
        body["tool_choice"] = json!("auto");
    }
    if suppress_thinking {
        if let NoThinkMechanism::TemplateKwarg { name } = no_think {
            let mut kwargs = Map::new();
            kwargs.insert(name, json!(false));
            body["chat_template_kwargs"] = Value::Object(kwargs);
        }
    }
    body
}

fn no_think_mechanism_for_route(route: &GenerationRoute) -> NoThinkMechanism {
    no_think_mechanism_for_model(route.model_id(), matches!(route, GenerationRoute::Local { .. }))
}

fn no_think_mechanism_for_model(model_id: &str, local: bool) -> NoThinkMechanism {
    if !local {
        return NoThinkMechanism::None;
    }
    let model = model_id.to_ascii_lowercase();
    if model.contains("qwen3") || model.contains("qwen-3") || model.contains("qwq") {
        return NoThinkMechanism::TemplateKwarg {
            name: "enable_thinking".to_string(),
        };
    }
    if model.contains("no_think") || model.contains("nothink") {
        return NoThinkMechanism::ControlToken {
            token: "/no_think".to_string(),
        };
    }
    NoThinkMechanism::None
}

fn prepend_control_token_to_latest_user(messages: &[Value], token: &str) -> Vec<Value> {
    let mut next = messages.to_vec();
    for message in next.iter_mut().rev() {
        if message.get("role").and_then(Value::as_str) != Some("user") {
            continue;
        }
        let Some(content) = message.get_mut("content") else {
            continue;
        };
        if let Some(text) = content.as_str() {
            *content = json!(format!("{token}\n\n{text}"));
            return next;
        }
        if let Some(parts) = content.as_array_mut() {
            parts.insert(0, json!({ "type": "text", "text": token }));
            return next;
        }
    }
    next
}

// Split messages into an Anthropic-style system string + role-filtered messages.
fn split_system_messages(messages: &[Value]) -> (String, Vec<Value>) {
    let system = messages
        .iter()
        .filter(|m| m.get("role").and_then(Value::as_str) == Some("system"))
        .map(message_text_content)
        .filter(|c| !c.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let rest = messages
        .iter()
        .filter(|m| m.get("role").and_then(Value::as_str) != Some("system"))
        .map(|m| {
            let role = match m.get("role").and_then(Value::as_str) {
                Some("assistant") => "assistant",
                _ => "user",
            };
            json!({ "role": role, "content": message_text_content(m) })
        })
        .collect::<Vec<_>>();
    (system, rest)
}

fn anthropic_request_body(
    route: &GenerationRoute,
    messages: &[Value],
    params: &GenerateParams,
    native_tools_enabled: bool,
    allowed_tools: &[String],
) -> Value {
    let (system, rest) = split_system_messages(messages);
    let mut body = json!({
        "model": route.model_id(),
        "messages": rest,
        "stream": true,
        "max_tokens": params.max_tokens.unwrap_or(4096),
        "temperature": params.temperature.unwrap_or(0.7),
    });
    if !system.trim().is_empty() {
        body["system"] = json!(system);
    }
    if native_tools_enabled {
        body["tools"] = json!(anthropic_tools(allowed_tools));
    }
    body
}

fn anthropic_tools(allowed_tools: &[String]) -> Vec<Value> {
    filtered_registry(allowed_tools)
        .into_iter()
        .map(|tool| {
            json!({
                "name": tool.name,
                "description": tool.description,
                "input_schema": tool_parameters(&tool),
            })
        })
        .collect()
}

fn google_request_body(
    messages: &[Value],
    params: &GenerateParams,
    native_tools_enabled: bool,
    allowed_tools: &[String],
) -> Value {
    let (system, _) = split_system_messages(messages);
    let contents = messages
        .iter()
        .filter(|m| m.get("role").and_then(Value::as_str) != Some("system"))
        .map(|m| {
            let role = match m.get("role").and_then(Value::as_str) {
                Some("assistant") => "model",
                _ => "user",
            };
            json!({ "role": role, "parts": [{ "text": message_text_content(m) }] })
        })
        .collect::<Vec<_>>();
    let mut body = json!({
        "contents": contents,
        "generationConfig": {
            "maxOutputTokens": params.max_tokens.unwrap_or(4096),
            "temperature": params.temperature.unwrap_or(0.7),
            "topP": params.top_p.unwrap_or(1.0),
        },
    });
    if !system.trim().is_empty() {
        body["systemInstruction"] = json!({ "parts": [{ "text": system }] });
    }
    if native_tools_enabled {
        body["tools"] = json!([{ "functionDeclarations": google_tools(allowed_tools) }]);
    }
    body
}

fn google_tools(allowed_tools: &[String]) -> Vec<Value> {
    filtered_registry(allowed_tools)
        .into_iter()
        .map(|tool| {
            json!({
                "name": tool.name,
                "description": tool.description,
                "parameters": tool_parameters(&tool),
            })
        })
        .collect()
}

#[derive(Default)]
struct ChatToolCallAccumulator {
    calls: BTreeMap<usize, AccumulatedChatToolCall>,
}

#[derive(Default)]
struct AccumulatedChatToolCall {
    id: Option<String>,
    call_type: Option<String>,
    name: String,
    arguments: String,
}

impl ChatToolCallAccumulator {
    fn push_delta(&mut self, value: &Value) {
        let Some(items) = value.as_array() else {
            return;
        };
        for (fallback_index, item) in items.iter().enumerate() {
            let index = item
                .get("index")
                .and_then(Value::as_u64)
                .map(|index| index as usize)
                .unwrap_or(fallback_index);
            let entry = self.calls.entry(index).or_default();
            if let Some(id) = item.get("id").and_then(Value::as_str) {
                if !id.trim().is_empty() {
                    entry.id = Some(id.to_string());
                }
            }
            if let Some(call_type) = item.get("type").and_then(Value::as_str) {
                if !call_type.trim().is_empty() {
                    entry.call_type = Some(call_type.to_string());
                }
            }
            if let Some(function) = item.get("function") {
                if let Some(name) = function.get("name").and_then(Value::as_str) {
                    entry.name.push_str(name);
                }
                if let Some(arguments) = function.get("arguments").and_then(Value::as_str) {
                    entry.arguments.push_str(arguments);
                }
            }
        }
    }

    fn complete(self) -> Vec<NativeToolCallInput> {
        self.calls
            .into_values()
            .map(|call| NativeToolCallInput {
                id: call.id,
                call_type: call.call_type.or_else(|| Some("function".to_string())),
                function: Some(NativeFunctionCall {
                    name: Some(call.name),
                    arguments: Some(if call.arguments.trim().is_empty() {
                        "{}".to_string()
                    } else {
                        call.arguments
                    }),
                }),
            })
            .collect()
    }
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
    browser: Option<&BrowserControllerState>,
    board_state: Option<&TaskBoardState>,
    tool_config: InferenceToolConfig,
    route: GenerationRoute,
    messages: Vec<Value>,
    params: GenerateParams,
    request_id: String,
    cancel: Arc<ActiveRequest>,
) -> CommandResult<InternalInferenceOutcome> {
    let mut working_messages = messages;
    let mut tool_loop_safety = ToolLoopSafetyState::default();
    let mut last_command_failure: Option<CommandFailureContext> = None;
    let mut accumulated_tool_call_length = 0_usize;
    let mut accumulated_reasoning_length = 0_usize;

    loop {
        if tool_loop_safety.pass_count > 0 {
            let payload_tokens = estimate_payload_tokens(&working_messages);
            charge_tool_workspace_pass(inference, payload_tokens);
            let inner = inference.inner.lock().unwrap();
            emit_token_count_for_inner(app, paths, &inner, route.context_max())?;
        }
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
            &tool_config.allowed_tools,
        )
        .await?;
        accumulated_tool_call_length =
            accumulated_tool_call_length.saturating_add(pass.done.tool_call_length);
        accumulated_reasoning_length =
            accumulated_reasoning_length.saturating_add(pass.done.reasoning_length);
        if pass.tool_calls.is_empty() {
            if should_recover_after_empty_stop(
                last_command_failure.as_ref(),
                &pass.generated_content,
                pass.done.finish_reason.as_deref(),
                true,
            ) {
                update_tool_loop_safety_state(&mut tool_loop_safety, "", &[], &[], false);
                if let Some(failure) = last_command_failure.as_ref() {
                    if !failure.recoverable || tool_loop_no_progress_exhausted(&tool_loop_safety) {
                        emit_command_failure_no_recovery(app, paths, &request_id, failure)?;
                        return Err(CommandError::InferenceFailed(
                            command_failure_no_recovery_error(failure),
                        ));
                    }
                    working_messages.push(recovery_directive_message(failure));
                    continue;
                }
            }
            let mut done = pass.done;
            done.tool_call_length = accumulated_tool_call_length;
            done.reasoning_length = accumulated_reasoning_length;
            return Ok(InternalInferenceOutcome {
                done,
                generated_content: pass.generated_content,
            });
        }

        let tool_messages = execute_normalized_tool_calls(
            app,
            paths,
            autonomous,
            browser,
            board_state,
            &pass.tool_calls,
            &request_id,
            &tool_config,
            matches!(route, GenerationRoute::Subscription { probe: true, .. }),
        )
        .await?;
        let command_failure = latest_failed_run_command(&tool_messages);
        if let Some(failure) = command_failure.as_ref() {
            if !failure.recoverable {
                emit_command_failure_no_recovery(app, paths, &request_id, failure)?;
                return Err(CommandError::InferenceFailed(
                    command_failure_no_recovery_error(failure),
                ));
            }
        }
        update_tool_loop_safety_state(
            &mut tool_loop_safety,
            &pass.generated_content,
            &pass.tool_calls,
            &tool_messages,
            false,
        );
        last_command_failure = command_failure;
        working_messages.push(json!({
            "role": "assistant",
            "content": pass.generated_content,
            "tool_calls": openai_tool_calls_from_normalized(&pass.tool_calls),
        }));
        working_messages.extend(tool_messages);
        if tool_loop_no_progress_exhausted(&tool_loop_safety) {
            if let Some(failure) = last_command_failure.as_ref() {
                emit_command_failure_no_recovery(app, paths, &request_id, failure)?;
                return Err(CommandError::InferenceFailed(
                    command_failure_no_recovery_error(failure),
                ));
            }
            return Ok(InternalInferenceOutcome {
                done: InferenceDonePayload {
                    request_id,
                    finish_reason: Some("tool_loop_no_progress".to_string()),
                    content_length: 0,
                    reasoning_length: accumulated_reasoning_length,
                    tool_call_length: accumulated_tool_call_length,
                    max_tokens: params.max_tokens,
                    route: route.name().to_string(),
                },
                generated_content: String::new(),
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
    allowed_tools: &[String],
) -> CommandResult<SubscriptionPassResult> {
    let client = reqwest::Client::new();
    let reasoning_effort = crate::boot::subscription_reasoning_effort(paths);
    let body = subscription_responses_body(&route, &messages, allowed_tools, &reasoning_effort);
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
        repair_failed_tool_intent: false,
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
                        0,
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
                        0,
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

/// Broker dispositions where the host action was captured for user review or
/// denied. The full `ToolExecutionResult` carries internal routing fields
/// (requestId, persistenceType, contentRole, instructionBoundary, timestamp,
/// …) that belong in the tool timeline and logs — not in the model's context,
/// where the model tends to parrot the whole JSON blob into chat prose. For
/// these results we hand the model a compact projection: just enough to know it
/// was blocked, why, and that it must not retry. The full payload is unchanged
/// on the timeline/diagnostics path.
fn is_broker_review_disposition(permission: &str) -> bool {
    matches!(
        permission,
        "persistence-review"
            | "persistence-blocked"
            | "persistence-denied"
            | "containment-denied"
    )
}

fn model_facing_tool_result(result: &crate::tools::ToolExecutionResult) -> Value {
    if is_broker_review_disposition(&result.permission) {
        let output = result.output.as_ref();
        let pick = |key: &str| output.and_then(|o| o.get(key)).cloned();
        let mut compact = json!({
            "ok": result.ok,
            "permission": result.permission,
            "contentRole": result.content_role,
            "instructionBoundary": result.instruction_boundary,
        });
        if let Some(error) = &result.error {
            compact["error"] = json!(error);
        }
        if let Some(reason) = pick("reason") {
            compact["reason"] = reason;
        }
        if let Some(instruction) = pick("instruction") {
            compact["instruction"] = instruction;
        }
        if let Some(decision) = pick("decision") {
            compact["decision"] = decision;
        }
        return compact;
    }
    serde_json::to_value(result).unwrap_or_else(|_| json!({ "ok": result.ok }))
}

async fn execute_normalized_tool_calls(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    autonomous: &AutonomousState,
    browser: Option<&BrowserControllerState>,
    board_state: Option<&TaskBoardState>,
    tool_calls: &[NormalizedToolCall],
    request_id: &str,
    tool_config: &InferenceToolConfig,
    probe: bool,
) -> CommandResult<Vec<Value>> {
    let mut tool_messages = Vec::new();
    for call in tool_calls {
        let mut metadata = tool_config.metadata.clone().unwrap_or_default();
        if probe && metadata.task_id.is_none() {
            metadata.task_id = Some("t19b-subscription-responses-probe".to_string());
        }
        metadata.request_id = Some(request_id.to_string());
        metadata.tool_call_id = Some(call.id.clone());
        if probe && metadata.autonomous_mode.is_none() {
            metadata.autonomous_mode = Some(AutonomousMode::Fafo);
        }
        if tool_config.enabled
            && !tool_config.allowed_tools.is_empty()
            && metadata.allowed_tools.is_none()
        {
            metadata.allowed_tools = Some(tool_config.allowed_tools.clone());
        }
        let result: crate::tools::ToolExecutionResult = match tools::execute_call(
            app,
            paths,
            autonomous,
            browser,
            board_state,
            ToolExecuteRequest {
                call: call.clone(),
                metadata: Some(metadata),
            },
        )
        .await
        {
            Ok(result) => result,
            Err(error) => ToolExecutionResult {
                ok: false,
                tool_name: call.name.clone(),
                tool_call_id: call.id.clone(),
                permission: "blocked".to_string(),
                output: Some(json!({ "reason": "execution-error" })),
                error: Some(error_message(&error)),
                content_role: "tool".to_string(),
                instruction_boundary: "tool-output-not-user-instruction".to_string(),
                error_kind: Some("execution-error".to_string()),
                failed_executable: None,
                exit_code: None,
                stderr: None,
                recoverable: Some(false),
                timestamp: chrono::Local::now().to_rfc3339(),
            },
        };
        let content = serde_json::to_string(&model_facing_tool_result(&result)).map_err(|error| {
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

fn filtered_registry(allowed_tools: &[String]) -> Vec<tools::ToolDefinition> {
    let mut definitions = tools::registry();
    if allowed_tools.is_empty() {
        return definitions;
    }
    let allowed = allowed_tools
        .iter()
        .map(String::as_str)
        .collect::<HashSet<_>>();
    definitions.retain(|tool| allowed.contains(tool.name.as_str()));
    definitions
}

fn tool_parameters(tool: &tools::ToolDefinition) -> Value {
    let properties = tool
        .input_schema
        .properties
        .iter()
        .map(|(name, property)| {
            (
                name.clone(),
                json!({
                    "type": property.property_type,
                    "description": property.description,
                }),
            )
        })
        .collect::<serde_json::Map<_, _>>();
    json!({
        "type": tool.input_schema.schema_type,
        "properties": properties,
        "required": tool.input_schema.required,
    })
}

fn chat_completion_tools(allowed_tools: &[String]) -> Vec<Value> {
    filtered_registry(allowed_tools)
        .into_iter()
        .map(|tool| {
            let parameters = tool_parameters(&tool);
            json!({
                "type": "function",
                "function": {
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": parameters,
                }
            })
        })
        .collect()
}

fn supports_subscription_reasoning(model_id: &str) -> bool {
    // Mirrors the Electron build: reasoning effort applies to gpt-5* and o-series
    // subscription models (Responses API). Other models reject the field.
    model_id.starts_with("gpt-5") || model_id.starts_with('o')
}

fn subscription_responses_body(
    route: &GenerationRoute,
    messages: &[Value],
    allowed_tools: &[String],
    reasoning_effort: &str,
) -> Value {
    let instructions = messages
        .iter()
        .filter(|message| message.get("role").and_then(Value::as_str) == Some("system"))
        .map(message_text_content)
        .filter(|content| !content.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let input = subscription_input_items(messages);
    let mut body = json!({
        "model": route.model_id(),
        "instructions": if instructions.trim().is_empty() { "You are a helpful assistant." } else { instructions.as_str() },
        "input": input,
        "stream": true,
        "store": false,
        "tools": subscription_response_tools(allowed_tools),
    });
    if supports_subscription_reasoning(route.model_id()) && reasoning_effort != "none" {
        body["reasoning"] = json!({ "effort": reasoning_effort });
    }
    body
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

fn subscription_response_tools(allowed_tools: &[String]) -> Vec<Value> {
    filtered_registry(allowed_tools)
        .into_iter()
        .map(|tool| {
            let parameters = tool_parameters(&tool);
            json!({
                "type": "function",
                "name": tool.name,
                "description": tool.description,
                "parameters": parameters,
            })
        })
        .collect()
}

fn message_text_content(message: &Value) -> String {
    serialize_message_content(message.get("content")).0
}

fn emit_reasoning_delta(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    inference: &InferenceState,
    request_id: &str,
    route: &GenerationRoute,
    generated_reasoning: &mut String,
    reasoning: &str,
) -> CommandResult<()> {
    if reasoning.is_empty() {
        return Ok(());
    }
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
    Ok(())
}

// Authoritative input/output token counts reported by a frontier provider's
// stream, used for cost accounting once the pass completes.
#[derive(Debug, Default, Clone, Copy)]
struct FrontierUsage {
    input_tokens: Option<u32>,
    output_tokens: Option<u32>,
}

#[allow(clippy::too_many_arguments)]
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
    native_tool_calls: &mut ChatToolCallAccumulator,
    assistant_output_markup: &mut AssistantOutputMarkupParser,
    finish_reason: &mut Option<String>,
    usage: &mut FrontierUsage,
    emit_content_immediately: bool,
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
    match route.frontier_provider() {
        Some("anthropic") => process_anthropic_sse(
            app, paths, inference, request_id, route, cancel, &parsed,
            generated_content, generated_reasoning, generated_tool_calls,
            native_tool_calls, assistant_output_markup, finish_reason, usage,
            emit_content_immediately,
        ),
        Some("google") => process_google_sse(
            app, paths, inference, request_id, route, cancel, &parsed,
            generated_content, generated_reasoning, generated_tool_calls,
            native_tool_calls, assistant_output_markup, finish_reason, usage,
            emit_content_immediately,
        ),
        _ => process_openai_sse(
            app, paths, inference, request_id, route, cancel, &parsed,
            generated_content, generated_reasoning, generated_tool_calls,
            native_tool_calls, assistant_output_markup, finish_reason, usage,
            emit_content_immediately,
        ),
    }
}

// Shared: stream a visible content delta (markup-parsed), account tokens, emit,
// and stop on live context overflow. Returns Ok(true) when the pass must stop.
fn emit_content_chunk(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    inference: &InferenceState,
    request_id: &str,
    route: &GenerationRoute,
    assistant_output_markup: &mut AssistantOutputMarkupParser,
    generated_content: &mut String,
    generated_reasoning: &mut String,
    token: &str,
    emit_content_immediately: bool,
) -> CommandResult<bool> {
    if token.is_empty() {
        return Ok(false);
    }
    let parsed = assistant_output_markup.consume(token);
    if !parsed.visible.is_empty() {
        generated_content.push_str(&parsed.visible);
        apply_stream_token_accounting(
            app,
            paths,
            inference,
            estimate_text_tokens(&parsed.visible),
            0,
            route.context_max(),
        )?;
        if emit_content_immediately {
            emit_token(
                app,
                &InferenceTokenPayload {
                    request_id: request_id.to_string(),
                    token: parsed.visible,
                    kind: "content".to_string(),
                },
            )?;
        }
    }
    emit_reasoning_delta(
        app,
        paths,
        inference,
        request_id,
        route,
        generated_reasoning,
        &parsed.reasoning,
    )?;
    if route.context_max() > 0
        && inference.inner.lock().unwrap().authoritative_context_used >= route.context_max()
    {
        return Ok(true);
    }
    Ok(false)
}

// Shared: record an OpenAI-format tool_calls delta (also used by adapters that
// synthesize that shape from Anthropic/Google streams).
fn record_tool_call_delta(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    inference: &InferenceState,
    request_id: &str,
    route: &GenerationRoute,
    native_tool_calls: &mut ChatToolCallAccumulator,
    generated_tool_calls: &mut String,
    tool_calls: &Value,
) -> CommandResult<()> {
    native_tool_calls.push_delta(tool_calls);
    let serialized = serde_json::to_string(tool_calls).map_err(|error| {
        CommandError::InferenceFailed(format!("serialize tool call delta: {error}"))
    })?;
    generated_tool_calls.push_str(&serialized);
    apply_stream_token_accounting(
        app,
        paths,
        inference,
        estimate_text_tokens(&serialized),
        0,
        route.context_max(),
    )?;
    emit_token(
        app,
        &InferenceTokenPayload {
            request_id: request_id.to_string(),
            token: serialized,
            kind: "toolCall".to_string(),
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn process_openai_sse(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    inference: &InferenceState,
    request_id: &str,
    route: &GenerationRoute,
    cancel: &Arc<ActiveRequest>,
    parsed: &Value,
    generated_content: &mut String,
    generated_reasoning: &mut String,
    generated_tool_calls: &mut String,
    native_tool_calls: &mut ChatToolCallAccumulator,
    assistant_output_markup: &mut AssistantOutputMarkupParser,
    finish_reason: &mut Option<String>,
    usage: &mut FrontierUsage,
    emit_content_immediately: bool,
) -> CommandResult<bool> {
    if let Some(u) = parsed.get("usage") {
        if let Some(v) = u.get("prompt_tokens").and_then(Value::as_u64) {
            usage.input_tokens = Some(v as u32);
        }
        if let Some(v) = u.get("completion_tokens").and_then(Value::as_u64) {
            usage.output_tokens = Some(v as u32);
        }
    }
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
        record_tool_call_delta(
            app, paths, inference, request_id, route,
            native_tool_calls, generated_tool_calls, tool_calls,
        )?;
    }
    if let Some(reasoning) = delta
        .get("reasoning_content")
        .or_else(|| delta.get("reasoning"))
        .and_then(Value::as_str)
    {
        emit_reasoning_delta(
            app, paths, inference, request_id, route, generated_reasoning, reasoning,
        )?;
    }
    if let Some(token) = delta.get("content").and_then(Value::as_str) {
        if emit_content_chunk(
            app, paths, inference, request_id, route,
            assistant_output_markup, generated_content, generated_reasoning,
            token, emit_content_immediately,
        )? {
            *finish_reason = Some("live_context_overflow".to_string());
            cancel.cancel();
            return Ok(true);
        }
    }
    Ok(cancel.is_cancelled())
}

#[allow(clippy::too_many_arguments)]
fn process_anthropic_sse(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    inference: &InferenceState,
    request_id: &str,
    route: &GenerationRoute,
    cancel: &Arc<ActiveRequest>,
    parsed: &Value,
    generated_content: &mut String,
    generated_reasoning: &mut String,
    generated_tool_calls: &mut String,
    native_tool_calls: &mut ChatToolCallAccumulator,
    assistant_output_markup: &mut AssistantOutputMarkupParser,
    finish_reason: &mut Option<String>,
    usage: &mut FrontierUsage,
    emit_content_immediately: bool,
) -> CommandResult<bool> {
    let event_type = parsed.get("type").and_then(Value::as_str).unwrap_or("");
    match event_type {
        "message_start" => {
            if let Some(v) = parsed
                .get("message")
                .and_then(|m| m.get("usage"))
                .and_then(|u| u.get("input_tokens"))
                .and_then(Value::as_u64)
            {
                usage.input_tokens = Some(v as u32);
            }
        }
        "content_block_start" => {
            // A tool_use block opens with its id + name; seed a synthetic
            // OpenAI-format tool_call delta so the shared accumulator collects it.
            if let Some(block) = parsed.get("content_block") {
                if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                    let index = parsed.get("index").and_then(Value::as_u64).unwrap_or(0);
                    let id = block.get("id").and_then(Value::as_str).unwrap_or("");
                    let name = block.get("name").and_then(Value::as_str).unwrap_or("");
                    let delta = json!([{
                        "index": index,
                        "id": id,
                        "type": "function",
                        "function": { "name": name, "arguments": "" }
                    }]);
                    record_tool_call_delta(
                        app, paths, inference, request_id, route,
                        native_tool_calls, generated_tool_calls, &delta,
                    )?;
                }
            }
        }
        "content_block_delta" => {
            let delta = parsed.get("delta");
            let delta_type = delta
                .and_then(|d| d.get("type"))
                .and_then(Value::as_str)
                .unwrap_or("");
            match delta_type {
                "text_delta" => {
                    if let Some(text) = delta.and_then(|d| d.get("text")).and_then(Value::as_str) {
                        if emit_content_chunk(
                            app, paths, inference, request_id, route,
                            assistant_output_markup, generated_content, generated_reasoning,
                            text, emit_content_immediately,
                        )? {
                            *finish_reason = Some("live_context_overflow".to_string());
                            cancel.cancel();
                            return Ok(true);
                        }
                    }
                }
                "input_json_delta" => {
                    if let Some(partial) =
                        delta.and_then(|d| d.get("partial_json")).and_then(Value::as_str)
                    {
                        let index = parsed.get("index").and_then(Value::as_u64).unwrap_or(0);
                        let tc = json!([{
                            "index": index,
                            "function": { "arguments": partial }
                        }]);
                        record_tool_call_delta(
                            app, paths, inference, request_id, route,
                            native_tool_calls, generated_tool_calls, &tc,
                        )?;
                    }
                }
                _ => {}
            }
        }
        "message_delta" => {
            if let Some(reason) = parsed
                .get("delta")
                .and_then(|d| d.get("stop_reason"))
                .and_then(Value::as_str)
            {
                *finish_reason = Some(reason.to_string());
            }
            if let Some(v) = parsed
                .get("usage")
                .and_then(|u| u.get("output_tokens"))
                .and_then(Value::as_u64)
            {
                usage.output_tokens = Some(v as u32);
            }
        }
        "message_stop" => return Ok(true),
        _ => {}
    }
    Ok(cancel.is_cancelled())
}

#[allow(clippy::too_many_arguments)]
fn process_google_sse(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    inference: &InferenceState,
    request_id: &str,
    route: &GenerationRoute,
    cancel: &Arc<ActiveRequest>,
    parsed: &Value,
    generated_content: &mut String,
    generated_reasoning: &mut String,
    generated_tool_calls: &mut String,
    native_tool_calls: &mut ChatToolCallAccumulator,
    assistant_output_markup: &mut AssistantOutputMarkupParser,
    finish_reason: &mut Option<String>,
    usage: &mut FrontierUsage,
    emit_content_immediately: bool,
) -> CommandResult<bool> {
    if let Some(meta) = parsed.get("usageMetadata") {
        if let Some(v) = meta.get("promptTokenCount").and_then(Value::as_u64) {
            usage.input_tokens = Some(v as u32);
        }
        if let Some(v) = meta.get("candidatesTokenCount").and_then(Value::as_u64) {
            usage.output_tokens = Some(v as u32);
        }
    }
    let Some(candidate) = parsed
        .get("candidates")
        .and_then(Value::as_array)
        .and_then(|c| c.first())
    else {
        return Ok(cancel.is_cancelled());
    };
    if let Some(reason) = candidate.get("finishReason").and_then(Value::as_str) {
        *finish_reason = Some(reason.to_string());
    }
    if let Some(parts) = candidate
        .get("content")
        .and_then(|c| c.get("parts"))
        .and_then(Value::as_array)
    {
        for part in parts {
            if let Some(text) = part.get("text").and_then(Value::as_str) {
                if emit_content_chunk(
                    app, paths, inference, request_id, route,
                    assistant_output_markup, generated_content, generated_reasoning,
                    text, emit_content_immediately,
                )? {
                    *finish_reason = Some("live_context_overflow".to_string());
                    cancel.cancel();
                    return Ok(true);
                }
            }
            if let Some(call) = part.get("functionCall") {
                let name = call.get("name").and_then(Value::as_str).unwrap_or("");
                let args = call.get("args").cloned().unwrap_or_else(|| json!({}));
                let arguments = serde_json::to_string(&args).unwrap_or_else(|_| "{}".to_string());
                let tc = json!([{
                    "index": 0,
                    "id": format!("google-{}", Uuid::new_v4()),
                    "type": "function",
                    "function": { "name": name, "arguments": arguments }
                }]);
                record_tool_call_delta(
                    app, paths, inference, request_id, route,
                    native_tool_calls, generated_tool_calls, &tc,
                )?;
            }
        }
    }
    Ok(cancel.is_cancelled())
}

fn emit_buffered_content(app: &AppHandle, request_id: &str, content: &str) -> CommandResult<()> {
    if content.is_empty() {
        return Ok(());
    }
    emit_token(
        app,
        &InferenceTokenPayload {
            request_id: request_id.to_string(),
            token: content.to_string(),
            kind: "content".to_string(),
        },
    )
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
    is_subagent: bool,
) -> CommandResult<GenerationRoute> {
    let inner = inference.inner.lock().unwrap();
    // Pick the per-role route, falling back: subagent → caveman → local.
    let active = if is_subagent {
        inner.subagent_route.as_ref().or(inner.caveman_route.as_ref())
    } else {
        inner.caveman_route.as_ref()
    };
    if let Some(route) = active {
        return Ok(route.to_generation_route());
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
    // Subagent supplemental info: only populated when the subagent route differs
    // from the caveman route (i.e. an explicit subagent assignment was made).
    let (subagent_model_id, subagent_route_name) = match &inner.subagent_route {
        Some(sub) => (Some(sub.model_id().to_string()), Some(sub.route_name().to_string())),
        None => (None, None),
    };
    if let Some(caveman) = &inner.caveman_route {
        return InferenceStatus {
            model_id: caveman.model_id().to_string(),
            loaded: true,
            route: caveman.route_name().to_string(),
            provider_id: caveman.provider_id().map(str::to_string),
            context_used: inner.authoritative_context_used,
            context_max: context_max_override.unwrap_or(caveman.context_max()),
            cumulative_inferred_tokens: inner.cumulative_inferred_tokens,
            frontier_cost_usd: inner.frontier_cost_usd,
            no_think: no_think_mechanism_for_model(caveman.model_id(), caveman.route_name() == "local"),
            subagent_model_id,
            subagent_route: subagent_route_name,
        };
    }
    // No caveman override — report local sidecar, but subagent may still have a
    // frontier override.
    let sidecar_status = sidecar::sidecar_status_snapshot(sidecar);
    InferenceStatus {
        model_id: sidecar_status.model_id.clone(),
        loaded: sidecar_status.loaded || subagent_route_name.is_some(),
        route: "local".to_string(),
        provider_id: None,
        context_used: inner.authoritative_context_used,
        context_max: context_max_override.unwrap_or(sidecar_status.context_max),
        cumulative_inferred_tokens: inner.cumulative_inferred_tokens,
        frontier_cost_usd: inner.frontier_cost_usd,
        no_think: no_think_mechanism_for_model(&sidecar_status.model_id, true),
        subagent_model_id,
        subagent_route: subagent_route_name,
    }
}

fn emit_token(app: &AppHandle, payload: &InferenceTokenPayload) -> CommandResult<()> {
    // TIMELINE-ORDER-001: stamp the per-run sequence so the frontend orders
    // assistant text against tool lifecycle events from the same run.
    let seq = crate::execution_stream::next_run_seq(&payload.request_id);
    let mut value = serde_json::to_value(payload)
        .map_err(|error| CommandError::SerializationFailed(error.to_string()))?;
    if let Some(object) = value.as_object_mut() {
        object.insert("seq".to_string(), serde_json::Value::from(seq));
    }
    app.emit(INFERENCE_TOKEN_EVENT, &value)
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

// Accumulate frontier spend from a provider-reported usage block using the
// pricing recorded in the frontier model cache, then push a token-count update
// so the UI reflects the new cumulative cost. No-op when usage or pricing is
// unavailable (the cost meter then stays at its last value).
fn apply_frontier_cost(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    inference: &InferenceState,
    provider_id: &str,
    model_id: &str,
    usage: &FrontierUsage,
) -> CommandResult<()> {
    let input = usage.input_tokens.unwrap_or(0);
    let output = usage.output_tokens.unwrap_or(0);
    if input == 0 && output == 0 {
        return Ok(());
    }
    let Some((input_per_million, output_per_million)) =
        crate::frontier::lookup_model_pricing(paths, provider_id, model_id)
    else {
        return Ok(());
    };
    let cost = (input as f64 / 1_000_000.0) * input_per_million
        + (output as f64 / 1_000_000.0) * output_per_million;
    if cost <= 0.0 {
        return Ok(());
    }
    let context_max = {
        let mut inner = inference.inner.lock().unwrap();
        inner.frontier_cost_usd += cost;
        inner.caveman_route.as_ref().map(|r| r.context_max()).unwrap_or(0)
    };
    let inner = inference.inner.lock().unwrap();
    emit_token_count_for_inner(app, paths, &inner, context_max)
}

// Authoritative input-token count via the provider's count endpoint
// (Anthropic /v1/messages/count_tokens, Google :countTokens). Returns None on
// any failure so the caller can fall back to the local estimate.
async fn count_frontier_input_tokens(
    provider_id: &str,
    model_id: &str,
    messages: &[Value],
) -> Option<u32> {
    let target = format!("CodeDweller_Frontier_{provider_id}");
    let api_key = crate::secure_keyring::get(&target).ok().flatten()?;
    if api_key.is_empty() {
        return None;
    }
    let client = reqwest::Client::new();
    match provider_id {
        "anthropic" => {
            let (system, rest) = split_system_messages(messages);
            let mut body = json!({ "model": model_id, "messages": rest });
            if !system.trim().is_empty() {
                body["system"] = json!(system);
            }
            let response = client
                .post("https://api.anthropic.com/v1/messages/count_tokens")
                .header("content-type", "application/json")
                .header("x-api-key", &api_key)
                .header("anthropic-version", "2023-06-01")
                .json(&body)
                .timeout(std::time::Duration::from_secs(10))
                .send()
                .await
                .ok()?;
            if !response.status().is_success() {
                return None;
            }
            let value: Value = response.json().await.ok()?;
            value
                .get("input_tokens")
                .and_then(Value::as_u64)
                .map(|v| v as u32)
        }
        "google" => {
            let (system, _) = split_system_messages(messages);
            let contents = messages
                .iter()
                .filter(|m| m.get("role").and_then(Value::as_str) != Some("system"))
                .map(|m| {
                    let role = match m.get("role").and_then(Value::as_str) {
                        Some("assistant") => "model",
                        _ => "user",
                    };
                    json!({ "role": role, "parts": [{ "text": message_text_content(m) }] })
                })
                .collect::<Vec<_>>();
            let mut body = json!({ "contents": contents });
            if !system.trim().is_empty() {
                body["systemInstruction"] = json!({ "parts": [{ "text": system }] });
            }
            let url = format!(
                "https://generativelanguage.googleapis.com/v1beta/models/{model_id}:countTokens"
            );
            let response = client
                .post(url)
                .header("content-type", "application/json")
                .header("x-goog-api-key", &api_key)
                .json(&body)
                .timeout(std::time::Duration::from_secs(10))
                .send()
                .await
                .ok()?;
            if !response.status().is_success() {
                return None;
            }
            let value: Value = response.json().await.ok()?;
            value
                .get("totalTokens")
                .and_then(Value::as_u64)
                .map(|v| v as u32)
        }
        _ => None,
    }
}

fn current_context_max(sidecar: &LlamaSidecarState, inner: &InferenceInner) -> u32 {
    if let Some(caveman) = &inner.caveman_route {
        return caveman.context_max();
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

fn charge_tool_workspace_pass(inference: &InferenceState, payload_tokens: u32) {
    let mut inner = inference.inner.lock().unwrap();
    add_cumulative_inferred_tokens(&mut inner, payload_tokens);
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

fn estimate_completed_generation_tokens(
    messages: &[Value],
    final_visible_content: &str,
) -> Option<u32> {
    let mut completed_payload = messages.to_vec();
    if !final_visible_content.trim().is_empty() {
        completed_payload.push(json!({
            "role": "assistant",
            "content": final_visible_content,
        }));
    }
    Some(estimate_payload_tokens(&completed_payload))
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

fn error_message(error: &CommandError) -> String {
    match error {
        CommandError::VerificationWriteFailed(message)
        | CommandError::EventEmitFailed(message)
        | CommandError::ExecutionLogWriteFailed(message)
        | CommandError::SerializationFailed(message)
        | CommandError::SnapshotFailed(message)
        | CommandError::ModelLoadFailed(message)
        | CommandError::ModelControlFailed(message)
        | CommandError::FrontierProviderFailed(message)
        | CommandError::SubscriptionFailed(message)
        | CommandError::PermissionFailed(message)
        | CommandError::AutonomousFailed(message)
        | CommandError::ToolFailed(message)
        | CommandError::GitFailed(message)
        | CommandError::InferenceFailed(message)
        | CommandError::ModelProfileFailed(message)
        | CommandError::EmbeddingFailed(message)
        | CommandError::ChatFailed(message)
        | CommandError::TaskBoardFailed(message)
        | CommandError::CompactFailed(message)
        | CommandError::SessionFailed(message)
        | CommandError::SlashCommandFailed(message)
        | CommandError::BootFailed(message)
        | CommandError::BootstrapFailed(message)
        | CommandError::KnowledgeFailed(message)
        | CommandError::PulseFailed(message)
        | CommandError::SubAgentFailed(message)
        | CommandError::BrowserFailed(message)
        | CommandError::ConsoleFailed(message)
        | CommandError::MessagingFailed(message)
        | CommandError::DataPortabilityFailed(message)
        | CommandError::PreferencesFailed(message)
        | CommandError::SecretVaultFailed(message)
        | CommandError::SecretSessionFailed(message) => message.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_only_first_message_is_system(messages: &[Value]) {
        assert_eq!(
            messages[0].get("role").and_then(Value::as_str),
            Some("system")
        );
        assert!(messages
            .iter()
            .skip(1)
            .all(|message| message.get("role").and_then(Value::as_str) != Some("system")));
    }

    #[test]
    fn prepare_chat_transport_mints_nonce_and_injects_instruction() {
        let route = GenerationRoute::Local {
            model_id: "local-model".to_string(),
            endpoint: "http://127.0.0.1:1234/v1/chat/completions".to_string(),
            context_max: 4096,
        };
        let config = InferenceToolConfig {
            enabled: true,
            model_tool_transport_policy: Some(ToolTransportPolicy::NativeOrEnvelope),
            metadata: None,
            allowed_tools: vec!["echo_test".to_string()],
        };
        let messages = vec![json!({ "role": "user", "content": "Use a tool if needed." })];

        let prepared = prepare_chat_tool_transport(&route, &messages, &config);

        let nonce = prepared.nonce.expect("nonce should be minted");
        assert!(prepared.native_tools_enabled);
        assert!(prepared.buffer_visible_content);
        assert_eq!(prepared.messages.len(), 2);
        assert_only_first_message_is_system(&prepared.messages);
        let instruction = prepared.messages[0]
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(instruction.contains(&nonce));
        assert!(instruction.contains("echo_test"));
        assert!(instruction.contains("CODE_DWELLER_TOOL_CALLS"));
    }

    #[test]
    fn normal_chat_tool_config_enables_transport() {
        let config = normal_chat_tool_config();
        assert!(config.enabled);
        assert!(matches!(
            config.model_tool_transport_policy,
            Some(ToolTransportPolicy::NativeOrEnvelope)
        ));

        let route = GenerationRoute::Local {
            model_id: "local-model".to_string(),
            endpoint: "http://127.0.0.1:1234/v1/chat/completions".to_string(),
            context_max: 4096,
        };
        let messages = vec![json!({ "role": "user", "content": "Use a tool if needed." })];
        let prepared = prepare_chat_tool_transport(&route, &messages, &config);

        assert!(prepared.tools_enabled);
        assert!(prepared.native_tools_enabled);
        assert!(prepared.buffer_visible_content);
        assert!(prepared.nonce.is_some());
        assert_eq!(prepared.messages.len(), 2);
        assert_only_first_message_is_system(&prepared.messages);
        assert!(prepared.messages[0]
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .contains("CODE_DWELLER_TOOL_CALLS"));
    }

    #[test]
    fn prepare_chat_transport_merges_into_initial_system_message() {
        let route = GenerationRoute::Local {
            model_id: "local-model".to_string(),
            endpoint: "http://127.0.0.1:1234/v1/chat/completions".to_string(),
            context_max: 4096,
        };
        let config = normal_chat_tool_config();
        let messages = vec![
            json!({ "role": "system", "content": "Existing system prompt." }),
            json!({ "role": "user", "content": "List files." }),
        ];

        let prepared = prepare_chat_tool_transport(&route, &messages, &config);

        assert_eq!(prepared.messages.len(), 2);
        assert_only_first_message_is_system(&prepared.messages);
        assert_eq!(
            prepared.messages[1].get("role").and_then(Value::as_str),
            Some("user")
        );
        let content = prepared.messages[0]
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(content.starts_with("Existing system prompt."));
        assert!(content.contains("CODE_DWELLER_TOOL_CALLS"));
    }

    #[test]
    fn prepare_chat_transport_replaces_existing_transport_instruction() {
        let route = GenerationRoute::Local {
            model_id: "local-model".to_string(),
            endpoint: "http://127.0.0.1:1234/v1/chat/completions".to_string(),
            context_max: 4096,
        };
        let config = normal_chat_tool_config();
        let messages = vec![json!({ "role": "user", "content": "Use a tool if needed." })];
        let first = prepare_chat_tool_transport(&route, &messages, &config);

        let second = prepare_chat_tool_transport(&route, &first.messages, &config);

        assert_eq!(second.messages.len(), 2);
        assert_only_first_message_is_system(&second.messages);
        let content = second.messages[0]
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert_eq!(
            content.matches("Tool transport for this assistant turn:").count(),
            1
        );
        assert!(content.contains("CODE_DWELLER_TOOL_CALLS"));
    }

    #[test]
    fn normal_chat_prepared_request_sends_tools_array() {
        let route = GenerationRoute::Local {
            model_id: "local-model".to_string(),
            endpoint: "http://127.0.0.1:1234/v1/chat/completions".to_string(),
            context_max: 4096,
        };
        let config = normal_chat_tool_config();
        let messages = vec![json!({ "role": "user", "content": "List files." })];
        let prepared = prepare_chat_tool_transport(&route, &messages, &config);
        let body = chat_completion_request_body(
            &route,
            &prepared.messages,
            &GenerateParams::default(),
            prepared.native_tools_enabled,
            &config.allowed_tools,
        );

        assert!(body
            .get("tools")
            .and_then(Value::as_array)
            .is_some_and(|tools| !tools.is_empty()));
        assert_eq!(
            body.get("tool_choice").and_then(Value::as_str),
            Some("auto")
        );
        assert_eq!(
            body.get("add_generation_prompt").and_then(Value::as_bool),
            Some(true)
        );
    }

    #[test]
    fn tool_format_feedback_message_is_internal_user_turn() {
        let error = tools::ToolFormatError {
            reason: "pseudo_tool_call_prose".to_string(),
            message: "Prose function-call text for 'list_directory' is not executable."
                .to_string(),
            expected_envelope: "<<<CODE_DWELLER_TOOL_CALLS:nonce-1>>>\n[]\n<<<END_CODE_DWELLER_TOOL_CALLS:nonce-1>>>".to_string(),
            tool_name: Some("list_directory".to_string()),
            expected_schema: None,
            retry_instruction: "If tool use is still needed, retry using native tool_calls or the corrected nonce envelope only.".to_string(),
        };
        let message = tool_format_correction_message(&error);

        assert_eq!(message.get("role").and_then(Value::as_str), Some("user"));
        assert!(message_text_content(&message).contains("Prose function-call text"));
        assert!(message_text_content(&message).contains("CODE_DWELLER_TOOL_CALLS:nonce-1"));
    }

    #[test]
    fn subscription_input_items_include_output_for_blocked_function_call() {
        let messages = vec![
            json!({
                "role": "assistant",
                "content": "",
                "tool_calls": [{
                    "id": "call_blocked",
                    "type": "function",
                    "function": {
                        "name": "run_command",
                        "arguments": "{\"command\":\"echo should-not-run\"}"
                    }
                }]
            }),
            json!({
                "role": "tool",
                "tool_call_id": "call_blocked",
                "content": "{\"ok\":false,\"toolName\":\"run_command\",\"toolCallId\":\"call_blocked\",\"permission\":\"blocked\",\"output\":{\"blocked\":true,\"reason\":\"runtime-bypass\"},\"error\":\"Blocked runtime-bypass\"}"
            }),
        ];

        let items = subscription_input_items(&messages);
        let calls = items
            .iter()
            .filter(|item| item.get("type").and_then(Value::as_str) == Some("function_call"))
            .collect::<Vec<_>>();
        let outputs = items
            .iter()
            .filter(|item| item.get("type").and_then(Value::as_str) == Some("function_call_output"))
            .collect::<Vec<_>>();
        assert_eq!(calls.len(), 1);
        assert_eq!(outputs.len(), 1);
        assert_eq!(
            outputs[0].get("call_id").and_then(Value::as_str),
            Some("call_blocked")
        );
    }

    #[test]
    fn subscription_input_items_include_output_for_thrown_function_call() {
        let messages = vec![
            json!({
                "role": "assistant",
                "content": "",
                "tool_calls": [{
                    "id": "call_thrown",
                    "type": "function",
                    "function": {
                        "name": "run_command",
                        "arguments": "{\"command\":\"echo boom\"}"
                    }
                }]
            }),
            json!({
                "role": "tool",
                "tool_call_id": "call_thrown",
                "content": "{\"ok\":false,\"toolName\":\"run_command\",\"toolCallId\":\"call_thrown\",\"permission\":\"blocked\",\"output\":{\"reason\":\"execution-error\"},\"error\":\"simulated tool explosion\"}"
            }),
        ];

        let items = subscription_input_items(&messages);
        let matching = items
            .iter()
            .filter(|item| item.get("type").and_then(Value::as_str) == Some("function_call_output"))
            .filter(|item| item.get("call_id").and_then(Value::as_str) == Some("call_thrown"))
            .count();
        assert_eq!(matching, 1);
    }

    #[test]
    fn reset_tool_transport_state_clears_active_nonce_and_request() {
        let inference = InferenceState::default();
        set_transport_turn_state(&inference, "request-1", Some("nonce-1".to_string()));

        let before = tool_transport_state_snapshot(&inference);
        assert_eq!(before.current_tool_nonce.as_deref(), Some("nonce-1"));
        assert_eq!(before.active_request_id.as_deref(), Some("request-1"));

        reset_tool_transport_state(&inference);
        let after = tool_transport_state_snapshot(&inference);
        assert!(after.current_tool_nonce.is_none());
        assert!(after.active_request_id.is_none());
        assert!(after.last_arbitration_result.is_none());
    }

    fn run_command_call(call_id: &str, command: &str) -> NormalizedToolCall {
        let mut arguments = BTreeMap::new();
        arguments.insert("command".to_string(), json!(command));
        NormalizedToolCall {
            id: call_id.to_string(),
            name: "run_command".to_string(),
            arguments,
            source: tools::ToolTransportSource::Native,
            raw: None,
        }
    }

    fn failed_run_command_tool_message(call_id: &str, timestamp: &str) -> Value {
        let content = json!({
            "ok": false,
            "toolName": "run_command",
            "toolCallId": call_id,
            "permission": "allowed",
            "output": {
                "exitCode": 1,
                "status": 1,
                "stdout": "",
                "stderr": "definitely_not_a_real_command_12345 : The term 'definitely_not_a_real_command_12345' is not recognized.",
                "cwd": "E:\\code_dweller",
                "runtime": "powershell.exe",
                "command": "powershell.exe -NoProfile -Command definitely_not_a_real_command_12345"
            },
            "error": "definitely_not_a_real_command_12345 : The term 'definitely_not_a_real_command_12345' is not recognized.",
            "contentRole": "tool",
            "instructionBoundary": "tool-output-not-user-instruction",
            "errorKind": "command_not_found",
            "failedExecutable": "definitely_not_a_real_command_12345",
            "exitCode": 1,
            "stderr": "definitely_not_a_real_command_12345 : The term 'definitely_not_a_real_command_12345' is not recognized.",
            "recoverable": true,
            "timestamp": timestamp
        });
        json!({
            "role": "tool",
            "tool_call_id": call_id,
            "content": serde_json::to_string(&content).unwrap(),
        })
    }

    #[test]
    fn first_failed_command_result_is_observable_progress() {
        let mut safety = ToolLoopSafetyState::default();
        let tool_calls = vec![run_command_call(
            "call-1",
            "powershell.exe -NoProfile -Command definitely_not_a_real_command_12345",
        )];
        let tool_messages = vec![failed_run_command_tool_message(
            "call-1",
            "2026-06-06T00:00:00Z",
        )];

        let made_progress =
            update_tool_loop_safety_state(&mut safety, "", &tool_calls, &tool_messages, false);

        assert!(made_progress);
        assert_eq!(safety.pass_count, 1);
        assert_eq!(safety.consecutive_no_progress_loops, 0);
    }

    #[test]
    fn repeated_identical_failed_command_result_increments_no_progress() {
        let mut safety = ToolLoopSafetyState::default();
        let first_calls = vec![run_command_call(
            "call-1",
            "powershell.exe -NoProfile -Command definitely_not_a_real_command_12345",
        )];
        let second_calls = vec![run_command_call(
            "call-2",
            "powershell.exe -NoProfile -Command definitely_not_a_real_command_12345",
        )];
        let first_messages = vec![failed_run_command_tool_message(
            "call-1",
            "2026-06-06T00:00:00Z",
        )];
        let second_messages = vec![failed_run_command_tool_message(
            "call-2",
            "2026-06-06T00:00:01Z",
        )];

        assert!(update_tool_loop_safety_state(
            &mut safety,
            "",
            &first_calls,
            &first_messages,
            false,
        ));
        assert!(!update_tool_loop_safety_state(
            &mut safety,
            "",
            &second_calls,
            &second_messages,
            false,
        ));

        assert_eq!(safety.pass_count, 2);
        assert_eq!(safety.consecutive_no_progress_loops, 1);
    }

    #[test]
    fn empty_assistant_stop_after_failed_command_requires_recovery() {
        let tool_messages = vec![failed_run_command_tool_message(
            "call-1",
            "2026-06-06T00:00:00Z",
        )];
        let failure =
            latest_failed_run_command(&tool_messages).expect("failed command should parse");

        assert!(should_recover_after_empty_stop(
            Some(&failure),
            "",
            Some("stop"),
            true,
        ));
        assert!(!should_recover_after_empty_stop(
            Some(&failure),
            "The command failed; I will try another approach.",
            Some("stop"),
            true,
        ));
        assert!(!should_recover_after_empty_stop(
            None,
            "",
            Some("stop"),
            true,
        ));
        assert!(!should_recover_after_empty_stop(
            Some(&failure),
            "",
            None,
            true,
        ));
    }

    #[test]
    fn no_progress_exhaustion_uses_tool_loop_limit() {
        let mut safety = ToolLoopSafetyState {
            consecutive_no_progress_loops: TOOL_LOOP_NO_PROGRESS_LIMIT - 1,
            ..ToolLoopSafetyState::default()
        };

        update_tool_loop_safety_state(&mut safety, "", &[], &[], false);

        assert_eq!(
            safety.consecutive_no_progress_loops,
            TOOL_LOOP_NO_PROGRESS_LIMIT
        );
        assert!(tool_loop_no_progress_exhausted(&safety));
    }

    #[test]
    fn completed_generation_tokens_count_only_final_visible_assistant_content() {
        let messages = vec![
            json!({ "role": "system", "content": "System prompt." }),
            json!({ "role": "user", "content": "Use tools, then answer." }),
        ];
        let final_visible = "Final answer only.";

        let counted = estimate_completed_generation_tokens(&messages, final_visible);
        let expected = estimate_payload_tokens(&[
            messages[0].clone(),
            messages[1].clone(),
            json!({ "role": "assistant", "content": final_visible }),
        ]);

        assert_eq!(counted, Some(expected));
    }

    #[test]
    fn tool_workspace_pass_charges_payload_without_rebasing_context() {
        let inference = InferenceState::default();
        {
            let mut inner = inference.inner.lock().unwrap();
            set_authoritative_context_used(&mut inner, 100, 4096);
            add_cumulative_inferred_tokens(&mut inner, 100);
        }
        let working_messages = vec![
            json!({ "role": "user", "content": "Need tools." }),
            json!({
                "role": "assistant",
                "content": "I will inspect that.",
                "tool_calls": [{
                    "id": "call-1",
                    "type": "function",
                    "function": { "name": "run_command", "arguments": "{\"command\":\"pwd\"}" }
                }]
            }),
            json!({ "role": "tool", "tool_call_id": "call-1", "content": "{\"ok\":true}" }),
        ];
        let payload_tokens = estimate_payload_tokens(&working_messages);

        charge_tool_workspace_pass(&inference, payload_tokens);

        let inner = inference.inner.lock().unwrap();
        assert_eq!(inner.authoritative_context_used, 100);
        assert_eq!(inner.cumulative_inferred_tokens, 100 + payload_tokens);
    }
}
