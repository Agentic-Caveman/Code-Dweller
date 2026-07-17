use crate::{
    agentic_evidence::{sanitize_content, sanitize_json_value},
    agentic_types::{ToolCoverageResult, ToolSkip},
    autonomous::{
        broker_integrity_trusted, AutonomousEvaluationInput, AutonomousMode, AutonomousState,
    },
    browser_controller::BrowserControllerState,
    commands::{CommandError, CommandResult},
    execution_stream::{
        emit_execution_event, emit_runtime_event, next_run_seq, ExecutionEvent, ExecutionEventType,
        NotAppInterventionReason, PermissionAttributionPayload, ProvenanceDecision,
        ProvenanceEnvelope, ProvenanceSourceComponent, ProvenanceTrigger, RedactionState,
        RuntimeCorrelation, RuntimeEvent, RuntimeEventProvenance, RuntimeEventSource,
        RuntimeEventType, RuntimeEventVisibility,
    },
    host_persistence::{self, BrokerDisposition, HostPersistenceState, RawPersistenceOutcome},
    paths::CodeDwellerPaths,
    permissions::PermissionBrokerState,
    protected_boundary::{classify_action, ClassifiedAction},
    protected_policy::{self, ActionOrigin, PolicyDecision, PolicyRouting},
    task_board::{held_binding, normalize_agent, task_bound, TaskBoardState},
    tool_permission_gate::{
        await_decision, PendingToolPermissionMeta, PendingToolPermissions, ToolPermissionDecision,
        DEFAULT_TOOL_PERMISSION_TIMEOUT_SECS,
    },
    tool_timeline::{build_target_view, ToolOutputView, ToolTargetView},
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};
use tauri::{AppHandle, Manager, State};
use uuid::Uuid;

const OPEN_PREFIX: &str = "<<<CODE_DWELLER_TOOL_CALLS:";
const CLOSE_PREFIX: &str = "<<<END_CODE_DWELLER_TOOL_CALLS:";

const MAX_READ_BYTES: u64 = 1_000_000;
const MAX_SEARCH_FILES_SCANNED: u32 = 20_000;
const MAX_SEARCH_BYTES_WALKED: u64 = 64 * 1024 * 1024;
const MAX_RANGE_LINES: usize = 250;
const RAW_ARGUMENT_KEY: &str = concat!("_", "raw");
const MAX_TOOL_STRING_CHARS: usize = 8_000;
const IGNORED_DIRECTORY_NAMES: &[&str] = &[
    "node_modules",
    ".git",
    "dist",
    "target",
    ".next",
    "build",
    "binaries",
    ".venv",
    "vendor",
    "__pycache__",
    ".turbo",
    "coverage",
];
const MAX_REDIRECT_CANDIDATE_EVENTS_PER_TASK: usize = 32;
const MAX_REDIRECT_CANDIDATE_SCOPES: usize = 128;
const PERMISSION_RISK_SCOPE_TARGET_CHARS: usize = 160;
const MAX_PENDING_TOOL_REPAIRS: usize = 1024;
const PENDING_TOOL_REPAIR_TTL: Duration = Duration::from_secs(30 * 60);

#[derive(Debug, Clone)]
struct PendingToolRepair {
    original_tool_call_id: String,
    original_tool_name: String,
    original_attempt_id: String,
    root_tool_call_id: String,
    repair_group_id: String,
    native_tool_alternatives: HashSet<String>,
    request_id: Option<String>,
    task_id: Option<String>,
    host_message_id: Option<String>,
    tool_batch_id: Option<String>,
    model_round_id: Option<String>,
    session_id: Option<String>,
    created_at: Instant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ToolRepairResolution {
    original_tool_call_id: String,
    repair_group_id: String,
    repaired_by_tool_call_id: String,
}

static PENDING_TOOL_REPAIRS: OnceLock<Mutex<HashMap<String, PendingToolRepair>>> = OnceLock::new();

fn pending_tool_repairs() -> &'static Mutex<HashMap<String, PendingToolRepair>> {
    PENDING_TOOL_REPAIRS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn prune_pending_tool_repairs(pending: &mut HashMap<String, PendingToolRepair>) {
    pending.retain(|_, repair| repair.created_at.elapsed() <= PENDING_TOOL_REPAIR_TTL);
    if pending.len() <= MAX_PENDING_TOOL_REPAIRS {
        return;
    }
    let mut oldest = pending
        .iter()
        .map(|(id, repair)| (id.clone(), repair.created_at))
        .collect::<Vec<_>>();
    oldest.sort_by_key(|(_, created_at)| *created_at);
    for (id, _) in oldest
        .into_iter()
        .take(pending.len().saturating_sub(MAX_PENDING_TOOL_REPAIRS))
    {
        pending.remove(&id);
    }
}

pub(crate) fn clear_pending_tool_repairs_for_request(request_id: &str) {
    if let Ok(mut pending) = pending_tool_repairs().lock() {
        pending.retain(|_, repair| repair.request_id.as_deref() != Some(request_id));
        prune_pending_tool_repairs(&mut pending);
    }
}

const TOOL_NAMES: &[&str] = &[
    "cave_tools_search",
    "git_status",
    "git_diff",
    "git_branches",
    "read_file",
    "read_file_range",
    "multi_range_read",
    "context_search",
    "read_around_match",
    "write_file",
    "write_file_chunked",
    "edit_file",
    "apply_patch",
    "run_command",
    "validate_project",
    "runtime_doctor_report",
    "list_directory",
    "search_files",
    "watch_file",
    "watch_directory",
    "run_process_check",
    "http_request",
    "brave_search",
    "duckduckgo_search",
    "tavily_search",
    "read_json",
    "task_board_status",
    "plan_transitions_batch",
    "read_task_observations",
    "knowledge_search",
    "knowledge_query",
    "knowledge_write",
    "knowledge_get_registry",
    "browser_navigate",
    "browser_scrape",
    "browser_search",
    "browser_screenshot",
    "browser_snapshot",
    "browser_eval",
    "browser_click",
    "browser_fill",
    "browser_select",
    "browser_scroll",
    "browser_press_key",
    "browser_wait_for",
    "debug_attach",
    "debug_dom",
    "debug_console",
    "debug_network",
    "debug_screenshot",
    "debug_eval",
    "debug_drive",
    "debug_detach",
    "echo_test",
    "plan_task_update",
    "search_large_file",
    "read_large_file_range",
];

const DEFAULT_CHAT_TOOL_NAMES: &[&str] = &[
    "cave_tools_search",
    "git_status",
    "git_diff",
    "git_branches",
    "read_file",
    "read_file_range",
    "multi_range_read",
    "context_search",
    "read_around_match",
    "read_json",
    "write_file",
    "write_file_chunked",
    "edit_file",
    "apply_patch",
    "list_directory",
    "search_files",
    "search_large_file",
    "read_large_file_range",
    "run_command",
    "validate_project",
    "runtime_doctor_report",
    "knowledge_search",
    "knowledge_query",
    "knowledge_write",
    "knowledge_get_registry",
];

const BROWSER_TOOL_NAMES: &[&str] = &[
    "browser_navigate",
    "browser_scrape",
    "browser_search",
    "browser_screenshot",
    "browser_snapshot",
    "browser_eval",
    "browser_click",
    "browser_fill",
    "browser_select",
    "browser_scroll",
    "browser_press_key",
    "browser_wait_for",
];

const DEBUG_TOOL_NAMES: &[&str] = &[
    "debug_attach",
    "debug_dom",
    "debug_console",
    "debug_network",
    "debug_screenshot",
    "debug_eval",
    "debug_drive",
    "debug_detach",
];

const WEB_SEARCH_TOOL_NAMES: &[&str] = &["brave_search", "duckduckgo_search", "tavily_search"];

pub(crate) fn default_chat_tool_names() -> Vec<String> {
    DEFAULT_CHAT_TOOL_NAMES
        .iter()
        .map(|name| name.to_string())
        .collect()
}

pub(crate) fn cave_tool_family_names(family: &str) -> Option<&'static [&'static str]> {
    match family.trim() {
        "browser" => Some(BROWSER_TOOL_NAMES),
        "debug" => Some(DEBUG_TOOL_NAMES),
        "web_search" => Some(WEB_SEARCH_TOOL_NAMES),
        _ => None,
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolProperty {
    pub property_type: String,
    pub description: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolSchema {
    pub schema_type: String,
    pub properties: BTreeMap<String, ToolProperty>,
    pub required: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: ToolSchema,
    pub permission_level: String,
    pub requires_permission: bool,
    pub requires_network_check: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToolTransportPolicy {
    Native,
    TextEnvelope,
    NativeOrEnvelope,
    Unsupported,
    Unknown,
}

/// Outcome of the local tool-transport probe (`echo_test`). Mirrors Electron's
/// `ToolTransportProbeResult` and the four documented values in
/// `CodeDweller_ToolCallTransport.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolTransportProbeResult {
    Native,
    TextEnvelope,
    Unsupported,
    #[default]
    Unknown,
}

impl ToolTransportProbeResult {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            ToolTransportProbeResult::Native => "native",
            ToolTransportProbeResult::TextEnvelope => "text-envelope",
            ToolTransportProbeResult::Unsupported => "unsupported",
            ToolTransportProbeResult::Unknown => "unknown",
        }
    }

    pub(crate) fn from_str(value: &str) -> Self {
        match value {
            "native" => ToolTransportProbeResult::Native,
            "text-envelope" => ToolTransportProbeResult::TextEnvelope,
            "unsupported" => ToolTransportProbeResult::Unsupported,
            _ => ToolTransportProbeResult::Unknown,
        }
    }
}

/// Clamp the request's transport policy to what the probe actually proved the
/// model supports. Direct port of Electron's `toolTransportPromptPolicy`:
/// a native-confirming probe collapses `native-or-envelope`/`unknown` to
/// `native`, which suppresses the text-envelope syntax and the per-turn nonce.
pub(crate) fn tool_transport_prompt_policy(
    policy: &ToolTransportPolicy,
    probe: ToolTransportProbeResult,
) -> ToolTransportPolicy {
    match (policy, probe) {
        (ToolTransportPolicy::NativeOrEnvelope, ToolTransportProbeResult::Native) => {
            ToolTransportPolicy::Native
        }
        (ToolTransportPolicy::Unknown, ToolTransportProbeResult::Native) => {
            ToolTransportPolicy::Native
        }
        (ToolTransportPolicy::Unknown, _) => ToolTransportPolicy::NativeOrEnvelope,
        _ => policy.clone(),
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ToolTransportSource {
    Native,
    TextEnvelope,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NormalizedToolCall {
    pub id: String,
    pub name: String,
    pub arguments: BTreeMap<String, Value>,
    pub source: ToolTransportSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw: Option<Value>,
    /// Transparent record of any schema-guided input repair applied to this
    /// call at collection time. Rides with the call to execution so the result
    /// can surface relational notes and emit bounded repair telemetry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repair: Option<crate::tool_input_repair::ToolInputRepairReport>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeFunctionCall {
    pub name: Option<String>,
    pub arguments: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeToolCallInput {
    pub id: Option<String>,
    pub call_type: Option<String>,
    pub function: Option<NativeFunctionCall>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolFormatError {
    pub reason: String,
    pub message: String,
    pub expected_envelope: String,
    pub tool_name: Option<String>,
    pub expected_schema: Option<ToolSchema>,
    pub retry_instruction: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolTransportDiagnostics {
    pub selected_policy: ToolTransportPolicy,
    pub nonce_present: bool,
    pub nonce_prefix: Option<String>,
    pub native_tool_call_count: usize,
    pub text_envelope_detected: bool,
    pub text_envelope_valid: bool,
    pub envelope_parse_failure_reason: Option<String>,
    pub normalized_tool_names: Vec<String>,
    pub rejected_pseudo_call_text_detected: bool,
    pub rejected_pseudo_call_prefix: Option<String>,
    pub arbitration_result: String,
    pub native_won_over_envelope: bool,
    pub envelope_suppressed_from_display: bool,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectToolCallsInput {
    pub native_tool_calls: Vec<NativeToolCallInput>,
    pub assistant_content_this_turn: String,
    pub tools_enabled: bool,
    pub current_tool_nonce: Option<String>,
    pub model_tool_transport_policy: ToolTransportPolicy,
    #[serde(default)]
    pub repair_failed_tool_intent: bool,
    #[serde(default)]
    pub responses_path: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectToolCallsResult {
    pub tool_calls: Vec<NormalizedToolCall>,
    pub source: String,
    pub diagnostics: ToolTransportDiagnostics,
    pub format_error: Option<ToolFormatError>,
    pub corrective_feedback: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolExecutionMetadata {
    pub task_id: Option<String>,
    pub request_id: Option<String>,
    pub tool_call_id: Option<String>,
    /// Backend-owned id of the exact model payload/stream that proposed this call.
    #[serde(default, skip_serializing_if = "Option::is_none", skip_deserializing)]
    pub model_round_id: Option<String>,
    /// Backend-owned group id for sibling tools approved from one model round.
    #[serde(default, skip_serializing_if = "Option::is_none", skip_deserializing)]
    pub tool_batch_id: Option<String>,
    /// Immutable execution-attempt id. Repaired replacements receive a new id.
    #[serde(default, skip_serializing_if = "Option::is_none", skip_deserializing)]
    pub attempt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", skip_deserializing)]
    pub parent_attempt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", skip_deserializing)]
    pub root_tool_call_id: Option<String>,
    /// Backend-owned id of the assistant chat message this tool call's timeline
    /// renders inside. Carried on every tool/permission event for correlation;
    /// the renderer never infers it client-side.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_message_id: Option<String>,
    /// SEC: the chat session this call belongs to. Scopes "session" permission
    /// grants to the originating conversation so they never carry into another
    /// chat. `None` for non-chat (agent/autonomous) execution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub autonomous_mode: Option<AutonomousMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explicit_permission_granted: Option<bool>,
    /// SEC-ORIGIN-001: the provenance of this call. This is a TRUSTED, backend-only
    /// channel: it is `skip_deserializing`, so a wire/IPC payload (renderer or model)
    /// can never set it — only trusted backend construction can. When absent the
    /// backend derives an agent origin from the mode (see [`ActionOrigin::resolve`]),
    /// so a user origin cannot be forged by untrusted input.
    #[serde(default, skip_serializing_if = "Option::is_none", skip_deserializing)]
    pub origin: Option<ActionOrigin>,
    #[serde(default, skip_serializing_if = "Option::is_none", skip_deserializing)]
    pub user_explicit_verbatim_shell: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_tools: Option<Vec<String>>,
    #[serde(default)]
    pub require_active_binding: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interaction_mode: Option<String>,
    /// Backend-resolved working root for this exact session/request. It is never
    /// accepted from IPC or model output; chat inference derives it from the
    /// persisted session project and falls back to Code Dweller's source root.
    #[serde(default, skip_serializing_if = "Option::is_none", skip_deserializing)]
    pub working_root: Option<String>,
}

impl Default for ToolExecutionMetadata {
    fn default() -> Self {
        Self {
            task_id: None,
            request_id: None,
            tool_call_id: None,
            model_round_id: None,
            tool_batch_id: None,
            attempt_id: None,
            parent_attempt_id: None,
            root_tool_call_id: None,
            host_message_id: None,
            session_id: None,
            autonomous_mode: None,
            explicit_permission_granted: None,
            origin: None,
            user_explicit_verbatim_shell: None,
            agent_id: None,
            binding_id: None,
            allowed_tools: None,
            require_active_binding: false,
            interaction_mode: None,
            working_root: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolExecuteRequest {
    pub call: NormalizedToolCall,
    pub metadata: Option<ToolExecutionMetadata>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolTiming {
    pub proposed_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub normalized_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queued_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_requested_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_resolved_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDurations {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub normalization_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_wait_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution_ms: Option<u64>,
    pub total_ms: u64,
}

impl Default for ToolTiming {
    fn default() -> Self {
        Self {
            proposed_at: String::new(),
            normalized_at: None,
            queued_at: None,
            permission_requested_at: None,
            permission_resolved_at: None,
            started_at: None,
            completed_at: None,
        }
    }
}

impl Default for ToolDurations {
    fn default() -> Self {
        Self {
            normalization_ms: None,
            queue_ms: None,
            permission_wait_ms: None,
            execution_ms: None,
            total_ms: 0,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolExecutionResult {
    pub ok: bool,
    pub tool_name: String,
    pub tool_call_id: String,
    #[serde(default)]
    pub attempt_id: String,
    #[serde(default)]
    pub model_round_id: String,
    #[serde(default)]
    pub tool_batch_id: String,
    #[serde(default)]
    pub execution_status: String,
    #[serde(default)]
    pub repair_state: String,
    #[serde(default)]
    pub timing: ToolTiming,
    #[serde(default)]
    pub durations: ToolDurations,
    pub permission: String,
    pub output: Option<Value>,
    pub error: Option<String>,
    pub content_role: String,
    pub instruction_boundary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failed_executable: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stderr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recoverable: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structured_failure: Option<StructuredFailurePayload>,
    pub timestamp: String,
}

impl Default for ToolExecutionResult {
    fn default() -> Self {
        Self {
            ok: false,
            tool_name: String::new(),
            tool_call_id: String::new(),
            attempt_id: String::new(),
            model_round_id: String::new(),
            tool_batch_id: String::new(),
            execution_status: "not_executed".to_string(),
            repair_state: "none".to_string(),
            timing: ToolTiming::default(),
            durations: ToolDurations::default(),
            permission: String::new(),
            output: None,
            error: None,
            content_role: "tool".to_string(),
            instruction_boundary: "tool-output-not-user-instruction".to_string(),
            error_kind: None,
            failed_executable: None,
            exit_code: None,
            stderr: None,
            recoverable: None,
            structured_failure: None,
            timestamp: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ToolResultPayload {
    pub tool_call_id: String,
    pub tool_name: String,
    pub ok: bool,
    pub permission: String,
    pub output_preview: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structured_failure: Option<StructuredFailurePayload>,
}

#[derive(Debug, Clone)]
struct ToolResultParts {
    ok: bool,
    output: Option<Value>,
    error: Option<String>,
    permission: String,
    error_kind: Option<String>,
    failed_executable: Option<String>,
    exit_code: Option<i32>,
    stderr: Option<String>,
    recoverable: Option<bool>,
}

/// Remove and return the reserved semantics-view key a file-write executor may
/// have embedded in its result. Must run before any consumer reads
/// `parts.output` so the side channel never leaks into model-facing results,
/// task observations, or logs.
fn extract_semantics_view(parts: &mut ToolResultParts) -> Option<Value> {
    parts
        .output
        .as_mut()?
        .as_object_mut()?
        .remove(crate::tool_semantics::SEMANTICS_RESULT_KEY)
}

fn extract_flint_evidence_output(parts: &mut ToolResultParts) -> Option<Value> {
    let (raw_stdout, raw_stderr) = {
        let object = parts.output.as_mut()?.as_object_mut()?;
        (
            object.remove("__flintRawStdout"),
            object.remove("__flintRawStderr"),
        )
    };
    if raw_stdout.is_none() && raw_stderr.is_none() {
        return None;
    }
    let mut evidence = parts.output.clone()?;
    let object = evidence.as_object_mut()?;
    if let Some(stdout) = raw_stdout {
        object.insert("stdout".to_string(), stdout);
    }
    if let Some(stderr) = raw_stderr {
        object.insert("stderr".to_string(), stderr);
    }
    Some(evidence)
}

#[derive(Debug, Clone)]
struct CommandFailureClassification {
    error_kind: String,
    failed_executable: Option<String>,
    exit_code: Option<i32>,
    stderr: Option<String>,
    recoverable: bool,
}

#[derive(Debug, Clone, Default)]
struct FailureCorrelation {
    request_id: Option<String>,
    run_id: Option<String>,
    model_round_id: Option<String>,
    attempt_id: Option<String>,
    candidate_id: Option<String>,
    permission_decision_id: Option<String>,
}

impl FailureCorrelation {
    #[cfg(test)]
    fn new(
        request_id: Option<&str>,
        run_id: Option<&str>,
        candidate_id: Option<&str>,
        permission_decision_id: Option<&str>,
    ) -> Self {
        Self {
            request_id: request_id.map(str::to_string),
            run_id: run_id.map(str::to_string),
            model_round_id: request_id.map(str::to_string),
            attempt_id: None,
            candidate_id: candidate_id.map(str::to_string),
            permission_decision_id: permission_decision_id.map(str::to_string),
        }
    }

    fn from_metadata(metadata: &ToolExecutionMetadata) -> Self {
        Self {
            request_id: metadata.request_id.clone(),
            run_id: metadata.request_id.clone(),
            model_round_id: metadata.model_round_id.clone(),
            attempt_id: metadata.attempt_id.clone(),
            candidate_id: None,
            permission_decision_id: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StructuredFailurePayload {
    pub status: String,
    pub tool: String,
    pub cause: String,
    pub retryable: bool,
    pub attempt_id: String,
    pub model_round_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_error: Option<String>,
    pub app_interpretation: String,
    pub safe_suggested_next_step: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidate_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_decision_id: Option<String>,
    pub correlation_ids: BTreeMap<String, String>,
}

#[derive(Debug, Default)]
pub struct ToolRuntimeState {
    redirect_audit: Mutex<RedirectCandidateAudit>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RedirectCandidateAuditObservation {
    emit: bool,
    repeat_count: u32,
}

#[derive(Debug, Default)]
struct RedirectCandidateAudit {
    scopes: HashMap<String, HashMap<String, u32>>,
    scope_order: VecDeque<String>,
}

impl RedirectCandidateAudit {
    fn observe(&mut self, scope: &str, candidate_key: &str) -> RedirectCandidateAuditObservation {
        if !self.scopes.contains_key(scope) {
            if self.scopes.len() >= MAX_REDIRECT_CANDIDATE_SCOPES {
                if let Some(oldest) = self.scope_order.pop_front() {
                    self.scopes.remove(&oldest);
                }
            }
            self.scopes.insert(scope.to_string(), HashMap::new());
            self.scope_order.push_back(scope.to_string());
        }
        let candidates = self.scopes.get_mut(scope).expect("scope inserted");
        if let Some(repeat_count) = candidates.get_mut(candidate_key) {
            *repeat_count = repeat_count.saturating_add(1);
            return RedirectCandidateAuditObservation {
                emit: false,
                repeat_count: *repeat_count,
            };
        }
        if candidates.len() >= MAX_REDIRECT_CANDIDATE_EVENTS_PER_TASK {
            return RedirectCandidateAuditObservation {
                emit: false,
                repeat_count: 1,
            };
        }
        candidates.insert(candidate_key.to_string(), 1);
        RedirectCandidateAuditObservation {
            emit: true,
            repeat_count: 1,
        }
    }
}

fn redirect_candidate_audit_scope(metadata: &ToolExecutionMetadata) -> String {
    metadata
        .task_id
        .as_ref()
        .map(|task_id| format!("task:{task_id}"))
        .or_else(|| {
            metadata
                .request_id
                .as_ref()
                .map(|request_id| format!("request:{request_id}"))
        })
        .unwrap_or_else(|| "unscoped".to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RedirectOccurrence {
    First,
    Repeated,
}

#[derive(Debug)]
pub(crate) struct RedirectLoopTracker {
    loop_id: String,
    seen: HashSet<(String, String, String, String)>,
}

impl RedirectLoopTracker {
    pub(crate) fn new(loop_id: impl Into<String>) -> Self {
        Self {
            loop_id: loop_id.into(),
            seen: HashSet::new(),
        }
    }

    /// Record one redirect occurrence keyed by (loop_id, agent_id, effective_cwd, normalized_command).
    /// Including the resolved cwd prevents `ls .` in repo-A from colliding with `ls .` in repo-B,
    /// which would cause the second to be wrongly suppressed as a repeat.
    pub(crate) fn observe(
        &mut self,
        agent_id: impl Into<String>,
        effective_cwd: impl Into<String>,
        normalized_command: impl Into<String>,
    ) -> RedirectOccurrence {
        if self.seen.insert((
            self.loop_id.clone(),
            agent_id.into(),
            effective_cwd.into(),
            normalized_command.into(),
        )) {
            RedirectOccurrence::First
        } else {
            RedirectOccurrence::Repeated
        }
    }

    #[cfg(test)]
    fn loop_id(&self) -> &str {
        &self.loop_id
    }
}

#[tauri::command]
pub fn tools_registry_list() -> CommandResult<Vec<ToolDefinition>> {
    Ok(registry())
}

#[tauri::command]
pub fn tools_collect_calls(input: CollectToolCallsInput) -> CommandResult<CollectToolCallsResult> {
    collect_tool_calls(input)
}

#[tauri::command]
pub async fn tools_execute_call(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    autonomous: State<'_, AutonomousState>,
    browser: State<'_, BrowserControllerState>,
    request: ToolExecuteRequest,
) -> CommandResult<ToolExecutionResult> {
    // SEC-ORIGIN-001: we deliberately do NOT stamp `UserUi` here. A Tauri command cannot
    // prove a direct user gesture — any of the capability's webviews can `invoke` this
    // programmatically (timers, events, an agent-driving loop) with no user interaction,
    // and Tauri does not propagate the webview's user-activation to the command. With
    // `origin` skip_deserializing the request carries no origin, so it resolves to an
    // agent origin: the fail-safe when provenance is unprovable. A trusted `UserUi` source
    // requires a real user-activation channel that does not exist yet (later-phase work).
    execute_call(
        &app,
        paths.inner(),
        autonomous.inner(),
        Some(browser.inner()),
        None,
        None,
        request,
    )
    .await
}

fn truncate_tool_output_value(value: Value) -> Value {
    match value {
        Value::String(text) => {
            let len = text.chars().count();
            if len <= MAX_TOOL_STRING_CHARS {
                Value::String(text)
            } else {
                let kept: String = text.chars().take(MAX_TOOL_STRING_CHARS).collect();
                let omitted = len - MAX_TOOL_STRING_CHARS;
                Value::String(format!("{}...[truncated {} chars]", kept, omitted))
            }
        }
        Value::Array(arr) => {
            Value::Array(arr.into_iter().map(truncate_tool_output_value).collect())
        }
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| (k, truncate_tool_output_value(v)))
                .collect(),
        ),
        other => other,
    }
}

pub(crate) async fn execute_call(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    autonomous: &AutonomousState,
    browser: Option<&BrowserControllerState>,
    board_state: Option<&TaskBoardState>,
    mut redirect_tracker: Option<&mut RedirectLoopTracker>,
    request: ToolExecuteRequest,
) -> CommandResult<ToolExecutionResult> {
    use tauri::Manager;
    // F3 Tier 2: the vault used to redact secrets out of tool output at source.
    let vault = app.state::<std::sync::Arc<crate::secret_vault::SecretVault>>();
    let vault: &crate::secret_vault::SecretVault = &vault;
    let proposed_clock = Instant::now();
    let timestamp = Local::now().to_rfc3339();
    let mut call = request.call;
    let requested_repair_tool_call_id = call
        .arguments
        .remove("repairsToolCallId")
        .or_else(|| call.arguments.remove("repairs_tool_call_id"))
        .and_then(|value| value.as_str().map(ToString::to_string));
    let requested_repair_group_id = call
        .arguments
        .remove("repairGroupId")
        .or_else(|| call.arguments.remove("repair_group_id"))
        .and_then(|value| value.as_str().map(ToString::to_string));
    // Defensive validate-then-repair for any call that reaches execution without
    // having been through collection-time repair (e.g. a direct command
    // invocation). Idempotent: a call already repaired at collection carries
    // `call.repair` and is left untouched; a valid call is never mutated.
    if call.repair.is_none() {
        let _ = validate_or_repair_call(&mut call);
    }
    let normalized_at = Local::now().to_rfc3339();
    let normalization_ms = proposed_clock.elapsed().as_millis() as u64;
    let normalized_clock = Instant::now();
    let tool_name = call.name.clone();
    let tool_call_id = call.id.clone();
    let mut metadata = request.metadata.unwrap_or_default();
    let repair_target_tool_call_id = attach_pending_repair_metadata(
        &mut metadata,
        &tool_name,
        requested_repair_tool_call_id.as_deref(),
        requested_repair_group_id.as_deref(),
    );
    let model_round_id = metadata
        .model_round_id
        .clone()
        .or_else(|| metadata.request_id.clone())
        .or_else(|| metadata.host_message_id.clone())
        .unwrap_or_else(|| format!("model-round:{}", Uuid::new_v4()));
    let tool_batch_id = metadata
        .tool_batch_id
        .clone()
        .unwrap_or_else(|| format!("{model_round_id}:batch"));
    let attempt_id = metadata
        .attempt_id
        .clone()
        .unwrap_or_else(|| format!("attempt:{}", Uuid::new_v4()));
    metadata.model_round_id = Some(model_round_id.clone());
    metadata.tool_batch_id = Some(tool_batch_id.clone());
    metadata.attempt_id = Some(attempt_id.clone());
    metadata
        .root_tool_call_id
        .get_or_insert_with(|| tool_call_id.clone());
    apply_working_root_defaults(&tool_name, &mut call.arguments, paths, &metadata);
    let queued_at = Local::now().to_rfc3339();
    let queue_ms = normalized_clock.elapsed().as_millis() as u64;
    let repair_attempt = call.repair.is_some() || repair_target_tool_call_id.is_some();
    let attempt_timer = crate::tool_loop::record_attempt_started(
        paths,
        &tool_loop_session_key(&metadata),
        metadata.model_round_id.as_deref(),
        metadata.tool_batch_id.as_deref(),
        &tool_name,
        &crate::tool_loop::normalized_args_hash(&call.arguments),
        &attempt_id,
        metadata.parent_attempt_id.as_deref(),
    );
    // SEC-ORIGIN-001: resolve the provenance of this call once, up front, so every
    // permission/action record below can prove whether it came from a user gesture
    // or an agent path. One derivation (`metadata_origin`) is reused everywhere.
    let origin = metadata_origin(&metadata);
    let origin_label = origin.as_str();
    // Sanitized, redacted, truncated view of the inputs. This is the ONLY input
    // representation any event forwards to the frontend; raw `call.arguments`
    // never leaves the backend.
    let target_view = build_target_view(&tool_name, &call.arguments);
    // Lifecycle row creation: one row keyed by toolCallId starts as `pending`.
    emit_tool_call_started(
        app,
        paths,
        &tool_name,
        &tool_call_id,
        &metadata,
        &target_view,
        "pending",
    )?;
    let started_at = Local::now().to_rfc3339();
    let mut parts = match validate_call(&call) {
        Ok(()) => {
            if let Err(error) = ensure_scoped_tool_allowed(&call, &metadata) {
                tool_result_parts_from_run_tool_result(&tool_name, Err(error), vault)
            } else if let Err(error) = ensure_active_binding_scope(board_state, &metadata) {
                tool_result_parts_from_run_tool_result(&tool_name, Err(error), vault)
            } else if let Some(rejection) =
                run_command_semantic_rejection(&tool_name, &call.arguments)
            {
                run_command_repair_required_tool_result_parts(&rejection)
            } else if let Some(rejection) =
                native_tool_semantic_rejection(&tool_name, &call.arguments, paths)
            {
                native_repair_required_tool_result_parts(&rejection)
            } else if is_internal_progress_tool(&tool_name) {
                // Permission-free internal progress tools (e.g. plan_task_update)
                // never touch the filesystem/network and carry no completion
                // criteria. Run them directly — no classification, no permission
                // broker round-trip — so no permissionRequested/permissionGranted
                // event is emitted (matching their permission-free contract). The
                // same row still transitions pending -> running, and the outer
                // toolExecuted event below finalizes it.
                emit_tool_call_started(
                    app,
                    paths,
                    &tool_name,
                    &tool_call_id,
                    &metadata,
                    &target_view,
                    "running",
                )?;
                run_allowed_tool_parts(
                    app,
                    paths,
                    browser,
                    &tool_name,
                    &call.arguments,
                    &metadata,
                    vault,
                    redirect_tracker.as_deref_mut(),
                )
                .await
            } else {
                // SEC-CLASSIFY-001A: classify the precise protected-boundary
                // meaning of this call before consulting the autonomous gate.
                let classified = classify_action_for_tool(&tool_name, &call.arguments, paths);
                let action_type = classified.action_class.clone();
                if classified.hard_deny {
                    // One true hard deny: agent-originated mutation of the
                    // permission controls. Not configurable, never reaches the
                    // gate; returns a typed denial distinct from a prompt.
                    emit_hard_deny_event(
                        app,
                        paths,
                        &tool_name,
                        &tool_call_id,
                        &classified,
                        origin_label,
                    )?;
                    hard_denied_tool_result_parts(&classified)
                } else if tool_name == "run_command"
                    && host_persistence::is_host_persistence(&classified)
                {
                    // SEC-PERSIST-001 (Phase 4): a raw shell command that classifies
                    // as host persistence is taken off the ordinary shell path
                    // entirely. It is converted to a typed broker review (when safe
                    // and unambiguous) or blocked — never executed as a side effect
                    // of ordinary shell approval. Approved execution happens later
                    // through the broker-owned executor, not run_command.
                    intercept_host_persistence_command(
                        app,
                        paths,
                        &call.arguments,
                        origin,
                        &tool_name,
                        &tool_call_id,
                        &metadata,
                    )
                    .await
                } else {
                    // SEC: a prompted debug-eval may skip the prompt ONLY when the
                    // TRUSTED backend permission store already holds a standing/session
                    // grant for it. The renderer-supplied `explicit_permission_granted`
                    // flag is never consulted — a wire flag is not proof of a user grant.
                    let debug_eval_pre_approved = debug_eval_preapproved(
                        &action_type,
                        if action_type == "action:debug-eval" {
                            app.try_state::<PermissionBrokerState>().and_then(|broker| {
                                // Debug-eval pre-approval is keyed by action class and is
                                // not chat-scoped (a standing grant, not a per-command one).
                                broker
                                    .check_standing(paths, &action_type, None)
                                    .ok()
                                    .flatten()
                            })
                        } else {
                            None
                        },
                    );
                    let gate = autonomous.evaluate_action(
                        app,
                        paths,
                        AutonomousEvaluationInput {
                            action_type: action_type.clone(),
                            description: format!("Tool call: {tool_name}"),
                            target: tool_target(&tool_name, &call.arguments),
                            mode: metadata.autonomous_mode,
                            snapshot_available: tool_name.starts_with("write_file")
                                || matches!(tool_name.as_str(), "edit_file" | "apply_patch")
                                || tool_name == "knowledge_write",
                            snapshot_id: metadata
                                .task_id
                                .as_ref()
                                .map(|task| format!("tool-snapshot:{task}")),
                        },
                        None,
                        // The resume-capable prompt is emitted from
                        // await_tool_permission_decision once the waiter is
                        // registered, so the gate must not emit its own prompt here.
                        false,
                        true,
                    )?;
                    // SEC-POLICY-001B: the autonomous gate decides ordinary,
                    // non-protected actions (normal pre-approval / FAFO). Protected
                    // boundaries and custom path entries ignore that decision and
                    // route through the user's protected-boundary policy instead.
                    let ordinary_decision = if gate.prompt_required {
                        PolicyDecision::Prompt
                    } else {
                        PolicyDecision::Allow
                    };
                    let policy_config = protected_policy::read_config(paths);
                    let routing = protected_policy::route_action(
                        &classified,
                        &tool_name,
                        &call.arguments,
                        gate.mode,
                        origin,
                        &policy_config,
                        paths,
                        ordinary_decision,
                    );
                    // SEC: command-scoped grant key + chat-session scope for any
                    // session/standing grant consulted or created below.
                    let grant_key =
                        permission_grant_key(&tool_name, &call.arguments, &action_type, paths);
                    let session_id = metadata.session_id.as_deref();
                    let agent_intent = agent_intent_from_tool_arguments(&call.arguments);
                    match routing.policy_decision {
                        PolicyDecision::Allow => {
                            // SEC-BROKER-INTEGRITY-001: auto-allows — whether from the
                            // pre-approval gate or the boundary policy overlay — are
                            // autonomous authority. Downgrade to a live prompt when the
                            // broker is untrusted so the tamper suspension covers every
                            // auto-allow path, not only the pre-approval gate.
                            if !broker_integrity_trusted(app, paths) {
                                match await_tool_permission_decision(
                                    app,
                                    paths,
                                    &classified,
                                    "broker-untrusted",
                                    &tool_name,
                                    &tool_call_id,
                                    metadata.request_id.as_deref(),
                                    metadata.task_id.as_deref(),
                                    metadata.host_message_id.as_deref(),
                                    agent_intent.as_deref(),
                                    &target_view,
                                    &routing,
                                    &grant_key,
                                    &attempt_timer,
                                    session_id,
                                )
                                .await
                                {
                                    ToolPermissionGate::Allowed => {
                                        run_allowed_tool_parts(
                                            app,
                                            paths,
                                            browser,
                                            &tool_name,
                                            &call.arguments,
                                            &metadata,
                                            vault,
                                            redirect_tracker.as_deref_mut(),
                                        )
                                        .await
                                    }
                                    ToolPermissionGate::Denied(parts) => parts,
                                }
                            } else {
                                // Ungated/pre-approved: same row transitions pending → running.
                                emit_tool_call_started(
                                    app,
                                    paths,
                                    &tool_name,
                                    &tool_call_id,
                                    &metadata,
                                    &target_view,
                                    "running",
                                )?;
                                run_allowed_tool_parts(
                                    app,
                                    paths,
                                    browser,
                                    &tool_name,
                                    &call.arguments,
                                    &metadata,
                                    vault,
                                    redirect_tracker.as_deref_mut(),
                                )
                                .await
                            }
                        }
                        // always_deny on a protected boundary: a typed denial that is
                        // never prompted (distinct from the hard deny, which cannot
                        // be configured at all).
                        PolicyDecision::Deny => {
                            emit_policy_denied_event(
                                app,
                                paths,
                                &tool_name,
                                &tool_call_id,
                                &routing,
                            )?;
                            policy_denied_tool_result_parts(&routing)
                        }
                        PolicyDecision::Prompt if debug_eval_pre_approved => {
                            // Pre-approved debug-eval grant: same row pending → running.
                            emit_tool_call_started(
                                app,
                                paths,
                                &tool_name,
                                &tool_call_id,
                                &metadata,
                                &target_view,
                                "running",
                            )?;
                            run_allowed_tool_parts(
                                app,
                                paths,
                                browser,
                                &tool_name,
                                &call.arguments,
                                &metadata,
                                vault,
                                redirect_tracker.as_deref_mut(),
                            )
                            .await
                        }
                        PolicyDecision::Prompt => {
                            // PERM-AWAIT-001: pause this exact tool call at the
                            // permission boundary and only resume once the user
                            // decides (or we time out / the generation is cancelled).
                            match await_tool_permission_decision(
                                app,
                                paths,
                                &classified,
                                gate.reason,
                                &tool_name,
                                &tool_call_id,
                                metadata.request_id.as_deref(),
                                metadata.task_id.as_deref(),
                                metadata.host_message_id.as_deref(),
                                agent_intent.as_deref(),
                                &target_view,
                                &routing,
                                &grant_key,
                                &attempt_timer,
                                session_id,
                            )
                            .await
                            {
                                ToolPermissionGate::Allowed => {
                                    run_allowed_tool_parts(
                                        app,
                                        paths,
                                        browser,
                                        &tool_name,
                                        &call.arguments,
                                        &metadata,
                                        vault,
                                        redirect_tracker.as_deref_mut(),
                                    )
                                    .await
                                }
                                ToolPermissionGate::Denied(parts) => parts,
                            }
                        }
                    }
                }
            }
        }
        Err(error) => tool_result_parts_from_run_tool_result(&tool_name, Err(error.message), vault),
    };

    // Semantic-evidence side channel (Flint Layer-2 seam): file-write executors
    // embed a display-only semantics view in their result under a reserved key.
    // Extract and strip it here — before observations, the model-facing result,
    // or any other consumer sees the output — so it reaches exactly one place:
    // the toolExecuted event's `semanticsView` field.
    let semantics_view = extract_semantics_view(&mut parts);
    // Flint presentation output is shaped, while verification must consume the
    // unshaped semantic stream. Extract the reserved raw pair and strip it from
    // the model-facing result alongside the semantics view.
    let flint_evidence_output = extract_flint_evidence_output(&mut parts);

    // Surface transparent, schema-guided input repair to the model and telemetry.
    // Relational read-range defaults attach a non-error note to a successful
    // result; bounded redacted metrics are emitted regardless of outcome.
    if let Some(report) = &call.repair {
        if parts.ok {
            attach_repair_notes(&mut parts, &report.notes);
        }
        emit_tool_input_repaired_event(
            app,
            paths,
            &tool_call_id,
            report,
            metadata.agent_id.as_deref(),
        )?;
    }

    // Tool failure recovery: a blocked/denied/waiting shell command is not a dead
    // end when native tools can continue. Add model-readable recovery guidance
    // (guidance only — never auto-executes a native replacement).
    //
    // Authority rule: when the user attached context to their denial, they gave
    // an instruction. Appending "continue with other tools / do not stop" next
    // to "do not call any more tools" is a direct authority conflict — the
    // user's words win and no automatic recovery guidance is attached.
    if tool_name == "run_command"
        && shell_was_blocked_by_policy(&parts)
        && !denial_carries_user_context(&parts)
    {
        let command = call.arguments.get("command").and_then(Value::as_str);
        let guidance = crate::tool_input_repair::shell_blocked_recovery_guidance(command);
        attach_shell_recovery_guidance(&mut parts, &guidance);
        emit_execution_event(
            app,
            paths,
            &ExecutionEvent {
                event_type: ExecutionEventType::ToolInputRepaired,
                payload: json!({
                    "event": "tool_recovery_shell_blocked_native_suggested",
                    "toolName": tool_name,
                    "toolCallId": tool_call_id,
                    "permission": parts.permission,
                    "errorKind": parts.error_kind,
                    "timestamp": Local::now().to_rfc3339(),
                }),
            },
        )?;
    }

    if let Some(task_id) = &metadata.task_id {
        if tool_name == "run_command" && parts.permission != "repair-required" {
            if let Some(command_obs) = build_command_observation(
                &tool_call_id,
                &call.arguments,
                flint_evidence_output.as_ref().or(parts.output.as_ref()),
                parts.ok,
                &timestamp,
            ) {
                let _ = crate::task_board::append_observation(paths, task_id, &command_obs);
            }
        }
        let obs = build_tool_observation(
            &tool_name,
            &tool_call_id,
            &call.arguments,
            parts.ok,
            parts.output.clone(),
            parts.error.clone(),
            &timestamp,
        );
        let _ = crate::task_board::append_observation(paths, task_id, &obs);

        if let Some(code_activity) = build_code_activity_observation(
            &tool_name,
            &tool_call_id,
            &call.arguments,
            parts.ok,
            &timestamp,
        ) {
            let _ = crate::task_board::append_observation(paths, task_id, &code_activity);
        }

        let status_update = build_status_update_observation(
            &tool_name,
            parts.ok,
            parts.error.as_deref(),
            &timestamp,
        );
        let _ = crate::task_board::append_observation(paths, task_id, &status_update);
    }

    let mut repair_group_id = None;
    let mut repairs_tool_call_id = None;
    let mut repaired_by_tool_call_id = None;
    let repair_resolution = if parts.permission == "repair-required" {
        repair_group_id =
            record_pending_tool_repair(paths, &metadata, &tool_call_id, &tool_name, &parts);
        None
    } else {
        let resolution =
            resolve_pending_tool_repair(
                paths,
                &metadata,
                &tool_name,
                &tool_call_id,
                &parts,
                repair_target_tool_call_id.as_deref(),
            );
        resolution
    };
    if let Some(resolution) = repair_resolution.as_ref() {
        repair_group_id = Some(resolution.repair_group_id.clone());
        repairs_tool_call_id = Some(resolution.original_tool_call_id.clone());
        repaired_by_tool_call_id = Some(resolution.repaired_by_tool_call_id.clone());
    }
    let structured_failure = structured_failure_payload(
        &parts,
        &tool_name,
        &tool_call_id,
        FailureCorrelation::from_metadata(&metadata),
    );
    let terminal_status = terminal_tool_status(&parts);

    // Bucket-2 projection: display/log/UI copies get the lossy redaction. The
    // model-facing `parts` (and the `structured_failure` returned on the tool
    // result) stay exact so edit round-trips never write `[REDACTED_*]` tokens.
    let display_parts = display_redacted_parts(&parts);
    let display_structured_failure = structured_failure_payload(
        &display_parts,
        &tool_name,
        &tool_call_id,
        FailureCorrelation::from_metadata(&metadata),
    );

    emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::ToolExecuted,
            payload: json!({
                "toolName": tool_name,
                "toolCallId": tool_call_id,
                "ok": parts.ok,
                // SEC-ORIGIN-001: the provenance of this action so the audit/UI can
                // tell a user gesture from an agent path on the terminal record.
                "origin": origin_label,
                // Authoritative terminal lifecycle status for the keyed row. A
                // denial/timeout is surfaced as denied/cancelled even though
                // `ok` is false, so the frontend never has to derive precedence.
                "status": terminal_status,
                "timestamp": timestamp,
                "contentRole": "tool",
                // Correlation: row key + chat/task/host indexes.
                "requestId": metadata.request_id,
                "taskId": metadata.task_id,
                "hostMessageId": metadata.host_message_id,
                "attemptId": metadata.attempt_id,
                "parentAttemptId": metadata.parent_attempt_id,
                "rootToolCallId": metadata.root_tool_call_id,
                "toolBatchId": metadata.tool_batch_id,
                "modelRoundId": metadata.model_round_id,
                // Sanitized input view (never raw call.arguments) + permission.
                "targetView": target_view_json(&target_view),
                "permission": parts.permission,
                "runtime": run_command_runtime(&tool_name, &call.arguments),
                // Typed, sanitized display projection of the output.
                "outputView": tool_output_view_json(&display_parts),
                // Typed per-operation semantic evidence (file-edit diff today;
                // Flint per-command evidence later). Display-only: sanitized and
                // capped at build time, never part of the model-facing result.
                "semanticsView": semantics_view,
                // Existing fields retained for current consumers (task
                // observations, AgentViewportPanel). Display-redacted copies.
                "output": display_parts.output.clone(),
                "error": display_parts.error.clone(),
                "errorKind": parts.error_kind,
                "failedExecutable": parts.failed_executable,
                "exitCode": parts.exit_code,
                "stderr": display_parts.stderr.clone(),
                "recoverable": parts.recoverable,
                "structuredFailure": display_structured_failure.clone(),
                "repairGroupId": repair_group_id,
                "repairsToolCallId": repairs_tool_call_id,
                "repairedByToolCallId": repaired_by_tool_call_id,
            }),
        },
    )?;

    if let Some(resolution) = repair_resolution {
        emit_execution_event(
            app,
            paths,
            &ExecutionEvent {
                event_type: ExecutionEventType::ToolExecuted,
                payload: json!({
                    "toolName": "run_command",
                    "toolCallId": resolution.original_tool_call_id,
                    "ok": true,
                    "origin": origin_label,
                    "status": "repaired",
                    "timestamp": timestamp,
                    "contentRole": "tool",
                    "requestId": metadata.request_id,
                    "taskId": metadata.task_id,
                    "hostMessageId": metadata.host_message_id,
                    "attemptId": metadata.attempt_id,
                    "parentAttemptId": metadata.parent_attempt_id,
                    "rootToolCallId": metadata.root_tool_call_id,
                    "toolBatchId": metadata.tool_batch_id,
                    "modelRoundId": metadata.model_round_id,
                    "repairGroupId": resolution.repair_group_id,
                    "repairedByToolCallId": resolution.repaired_by_tool_call_id,
                }),
            },
        )?;
    }

    if !parts.ok && matches!(terminal_status, "denied" | "blocked" | "failed") {
        emit_tool_run_status(
            app,
            paths,
            metadata.request_id.as_deref(),
            terminal_status,
            parts
                .error_kind
                .as_deref()
                .or(display_parts.error.as_deref()),
            Some(&tool_call_id),
        );
    }
    emit_tool_result_runtime_event(
        app,
        paths,
        metadata.request_id.as_deref(),
        &ToolResultPayload {
            tool_call_id: tool_call_id.clone(),
            tool_name: tool_name.clone(),
            ok: parts.ok,
            permission: parts.permission.clone(),
            output_preview: output_preview_text(
                display_parts.output.as_ref(),
                display_parts.error.as_deref(),
            ),
            structured_failure: display_structured_failure,
        },
    );

    if tool_name == "run_command" && parts.permission != "repair-required" {
        if let Some(command_payload) = build_command_observation(
            &tool_call_id,
            &call.arguments,
            flint_evidence_output.as_ref().or(parts.output.as_ref()),
            parts.ok,
            &timestamp,
        ) {
            let event_payload = observation_event_payload(command_payload);
            emit_execution_event(
                app,
                paths,
                &ExecutionEvent {
                    event_type: ExecutionEventType::CommandRan,
                    payload: event_payload,
                },
            )?;
        }
    }

    let (_attempt_total_ms, permission_wait_ms, execution_ms) =
        crate::tool_loop::attempt_elapsed(&attempt_timer);
    let total_ms = proposed_clock.elapsed().as_millis() as u64;
    let (permission_requested_at, permission_resolved_at) =
        crate::tool_loop::attempt_permission_timing(&attempt_timer);
    let completed_at = Local::now().to_rfc3339();
    let execution_status = immutable_execution_status(&parts).to_string();
    let repair_state = if repair_attempt {
        if parts.ok {
            "repair_succeeded"
        } else {
            "repair_failed"
        }
    } else {
        "none"
    }
    .to_string();
    crate::tool_loop::record_attempt_finished(attempt_timer, parts.ok, repair_attempt);
    Ok(ToolExecutionResult {
        ok: parts.ok,
        tool_name,
        tool_call_id,
        attempt_id,
        model_round_id,
        tool_batch_id,
        execution_status,
        repair_state,
        timing: ToolTiming {
            proposed_at: timestamp.clone(),
            normalized_at: Some(normalized_at),
            queued_at: Some(queued_at),
            permission_requested_at,
            permission_resolved_at,
            started_at: Some(started_at),
            completed_at: Some(completed_at),
        },
        durations: ToolDurations {
            normalization_ms: Some(normalization_ms),
            queue_ms: Some(queue_ms),
            permission_wait_ms: Some(permission_wait_ms),
            execution_ms: Some(execution_ms),
            total_ms,
        },
        permission: parts.permission,
        output: parts.output.map(truncate_tool_output_value),
        error: parts.error,
        content_role: "tool".to_string(),
        instruction_boundary: "tool-output-not-user-instruction".to_string(),
        error_kind: parts.error_kind,
        failed_executable: parts.failed_executable,
        exit_code: parts.exit_code,
        stderr: parts.stderr,
        recoverable: parts.recoverable,
        structured_failure,
        timestamp,
    })
}

/// Serialize the sanitized target view for an event payload. Falls back to
/// `null` on the (practically impossible) serialization failure rather than
/// leaking anything unsanitized.
fn target_view_json(target_view: &ToolTargetView) -> Value {
    serde_json::to_value(target_view).unwrap_or(Value::Null)
}

fn classify_action_for_tool(
    tool_name: &str,
    args: &BTreeMap<String, Value>,
    paths: &CodeDwellerPaths,
) -> ClassifiedAction {
    if matches!(tool_name, "git_status" | "git_diff" | "git_branches") {
        return ClassifiedAction {
            action_class: "action:read-file".to_string(),
            protected_boundary: false,
            hard_deny: false,
            is_read: true,
            user_facing_title: "Git inspect".to_string(),
            user_facing_risk: "Normal read-only access.".to_string(),
            matched_boundary: None,
            reason: "read-only git workspace inspection tool".to_string(),
        };
    }
    if tool_name == "validate_project" {
        return ClassifiedAction {
            action_class: "action:run-command".to_string(),
            protected_boundary: false,
            hard_deny: false,
            is_read: false,
            user_facing_title: "Project validation".to_string(),
            user_facing_risk: "Runs repository-controlled validation programs and scripts with workspace access. Direct argv removes shell indirection but does not make scripts read-only.".to_string(),
            matched_boundary: None,
            reason: "project validation command execution".to_string(),
        };
    }
    if tool_name == "apply_patch" {
        let patches = args
            .get("patches")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut ordinary = None;
        for patch in patches {
            let Some(path) = patch.get("path").and_then(Value::as_str) else {
                continue;
            };
            let classified = classify_action(
                "edit_file",
                &BTreeMap::from([("path".to_string(), Value::String(path.to_string()))]),
                paths,
            );
            if classified.hard_deny || classified.protected_boundary {
                return classified;
            }
            ordinary = Some(classified);
        }
        if let Some(classified) = ordinary {
            return classified;
        }
    }
    classify_action(tool_name, args, paths)
}

/// Emit a `ToolCallStarted` lifecycle event that creates/upserts the single row
/// keyed by `toolCallId`. `status` is "pending" at creation or "running" once an
/// ungated/pre-approved call begins execution. Carries correlation + the
/// sanitized target view only — never raw arguments.
fn emit_tool_call_started(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    tool_name: &str,
    tool_call_id: &str,
    metadata: &ToolExecutionMetadata,
    target_view: &ToolTargetView,
    status: &str,
) -> CommandResult<()> {
    emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::ToolCallStarted,
            payload: tool_call_started_payload(
                tool_name,
                tool_call_id,
                metadata,
                target_view,
                status,
            ),
        },
    )
}

/// Pure payload builder for `ToolCallStarted` so the correlation contract
/// (including the backend-owned `hostMessageId`) is unit-testable without an
/// AppHandle.
fn tool_call_started_payload(
    tool_name: &str,
    tool_call_id: &str,
    metadata: &ToolExecutionMetadata,
    target_view: &ToolTargetView,
    status: &str,
) -> Value {
    json!({
        "toolCallId": tool_call_id,
        "toolName": tool_name,
        "status": status,
        // SEC-ORIGIN-001: provenance derived from the same inputs the routing layer
        // uses, so the lifecycle row carries origin from the first event onward.
        "origin": metadata_origin(metadata).as_str(),
        "requestId": metadata.request_id,
        "modelRoundId": metadata.model_round_id,
        "toolBatchId": metadata.tool_batch_id,
        "attemptId": metadata.attempt_id,
        "parentAttemptId": metadata.parent_attempt_id,
        "rootToolCallId": metadata.root_tool_call_id,
        "taskId": metadata.task_id,
        "hostMessageId": metadata.host_message_id,
        "targetView": target_view_json(target_view),
        "timestamp": Local::now().to_rfc3339(),
    })
}

fn emit_tool_run_status(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    request_id: Option<&str>,
    status: &str,
    reason: Option<&str>,
    tool_call_id: Option<&str>,
) {
    let Some(request_id) = request_id else {
        return;
    };
    let payload = json!({
        "status": status,
        "reason": reason,
        "toolCallId": tool_call_id,
    });
    let event = RuntimeEvent::new(
        format!("event-{}", Uuid::new_v4()),
        RuntimeEventType::RunStatusChanged,
        request_id,
        request_id,
        next_run_seq(request_id),
        RuntimeEventSource::Runtime,
        RuntimeEventVisibility::Timeline,
        payload,
        RuntimeEventProvenance::not_app_intervention(NotAppInterventionReason::RuntimeStatus),
    );
    let _ = emit_runtime_event(app, paths, &event);
}

fn permission_risk_scope(
    tool_name: &str,
    action_class: &str,
    target_view: &ToolTargetView,
    is_read: bool,
) -> String {
    let access = if is_read {
        "read-only"
    } else {
        "mutation-or-execution"
    };
    let target = target_view
        .path
        .as_deref()
        .or(target_view.url.as_deref())
        .or(target_view.query.as_deref())
        .or(target_view.cwd.as_deref())
        .unwrap_or(target_view.summary.as_str());
    format!(
        "tool={tool_name}; actionClass={action_class}; access={access}; target={}",
        cap_permission_scope_target(target)
    )
}

fn cap_permission_scope_target(target: &str) -> String {
    let mut capped = String::new();
    for ch in target.chars().take(PERMISSION_RISK_SCOPE_TARGET_CHARS) {
        capped.push(ch);
    }
    if target.chars().count() > PERMISSION_RISK_SCOPE_TARGET_CHARS {
        capped.push_str("...[truncated]");
    }
    capped
}

fn agent_intent_from_tool_arguments(arguments: &BTreeMap<String, Value>) -> Option<String> {
    for key in [
        "agentIntent",
        "agent_intent",
        "intent",
        "purpose",
        "rationale",
        "reason",
    ] {
        let Some(value) = arguments.get(key).and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        if value.is_empty() {
            continue;
        }
        return Some(value.chars().take(500).collect());
    }
    None
}

fn policy_decision_label(decision: PolicyDecision) -> &'static str {
    match decision {
        PolicyDecision::Prompt => "prompt",
        PolicyDecision::Allow => "allow",
        PolicyDecision::Deny => "deny",
    }
}

fn provenance_envelope(
    request_id: &str,
    run_id: &str,
    sequence: u64,
    trigger: ProvenanceTrigger,
    decision: ProvenanceDecision,
    component: ProvenanceSourceComponent,
    reason: &str,
) -> RuntimeEventProvenance {
    let mut envelope = ProvenanceEnvelope::app_intervention(
        request_id, run_id, sequence, trigger, decision, component,
    );
    envelope.allowed_reason = Some(reason.to_string());
    envelope.redaction_state = RedactionState::Redacted;
    RuntimeEventProvenance::Envelope(envelope)
}

fn emit_permission_attribution_runtime_event(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    request_id: Option<&str>,
    permission_id: &str,
    tool_name: &str,
    tool_call_id: &str,
    classified: &ClassifiedAction,
    routing: &PolicyRouting,
    target_view: &ToolTargetView,
    requested_grant_scope: &str,
) {
    let Some(request_id) = request_id else {
        return;
    };
    let sequence = next_run_seq(request_id);
    let payload = PermissionAttributionPayload::new(
        request_id,
        request_id,
        tool_call_id,
        None,
        None,
        if classified.reason.is_empty() {
            "Code Dweller attached classifier and policy assessment."
        } else {
            classified.reason.as_str()
        },
        policy_decision_label(routing.policy_decision),
        routing.protected_boundary,
        classified.action_class.as_str(),
        permission_risk_scope(
            tool_name,
            classified.action_class.as_str(),
            target_view,
            classified.is_read,
        ),
        requested_grant_scope,
        RuntimeCorrelation {
            request_id: request_id.to_string(),
            run_id: request_id.to_string(),
            tool_call_id: Some(tool_call_id.to_string()),
            permission_id: Some(permission_id.to_string()),
            finalization_id: None,
        },
    );
    let event = RuntimeEvent::new(
        format!("event-{}", Uuid::new_v4()),
        RuntimeEventType::PermissionRequired,
        request_id,
        request_id,
        sequence,
        RuntimeEventSource::PermissionBroker,
        RuntimeEventVisibility::Timeline,
        serde_json::to_value(payload).unwrap_or_else(|_| json!({ "toolCallId": tool_call_id })),
        provenance_envelope(
            request_id,
            request_id,
            sequence,
            ProvenanceTrigger::PermissionPrompt,
            ProvenanceDecision::Escalated,
            ProvenanceSourceComponent::PermissionBroker,
            "permission prompt attribution built; missing agent intent fallback used when no model-stated intent was available",
        ),
    );
    let _ = emit_runtime_event(app, paths, &event);
}

fn output_preview_text(output: Option<&Value>, error: Option<&str>) -> String {
    let preview_source = output
        .map(|value| value.to_string())
        .or_else(|| error.map(str::to_string))
        .unwrap_or_default();
    ProvenanceEnvelope::capped_preview("output", &preview_source)
}

fn emit_tool_result_runtime_event(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    request_id: Option<&str>,
    payload: &ToolResultPayload,
) {
    let Some(request_id) = request_id else {
        return;
    };
    let sequence = next_run_seq(request_id);
    let event = RuntimeEvent::new(
        format!("event-{}", Uuid::new_v4()),
        RuntimeEventType::ToolResult,
        request_id,
        request_id,
        sequence,
        RuntimeEventSource::Tool,
        RuntimeEventVisibility::Timeline,
        serde_json::to_value(payload).unwrap_or_else(|_| json!({})),
        RuntimeEventProvenance::not_app_intervention(NotAppInterventionReason::PassThrough),
    );
    let _ = emit_runtime_event(app, paths, &event);
}

#[allow(clippy::too_many_arguments)]
fn emit_permission_resolved_runtime_event(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    request_id: Option<&str>,
    permission_id: &str,
    tool_name: &str,
    tool_call_id: &str,
    classified: &ClassifiedAction,
    routing: &PolicyRouting,
    target_view: &ToolTargetView,
    requested_grant_scope: &str,
    decision: &ToolPermissionDecision,
) {
    let Some(request_id) = request_id else {
        return;
    };
    let mut payload = PermissionAttributionPayload::new(
        request_id,
        request_id,
        tool_call_id,
        None,
        None,
        if classified.reason.is_empty() {
            "Code Dweller attached classifier and policy assessment."
        } else {
            classified.reason.as_str()
        },
        policy_decision_label(routing.policy_decision),
        routing.protected_boundary,
        classified.action_class.as_str(),
        permission_risk_scope(
            tool_name,
            classified.action_class.as_str(),
            target_view,
            classified.is_read,
        ),
        requested_grant_scope,
        RuntimeCorrelation {
            request_id: request_id.to_string(),
            run_id: request_id.to_string(),
            tool_call_id: Some(tool_call_id.to_string()),
            permission_id: Some(permission_id.to_string()),
            finalization_id: None,
        },
    );
    payload.decision = Some(decision.as_str().to_string());
    let sequence = next_run_seq(request_id);
    let provenance_decision = if decision.is_allow() {
        ProvenanceDecision::PassedThrough
    } else {
        ProvenanceDecision::Suppressed
    };
    let event = RuntimeEvent::new(
        format!("event-{}", Uuid::new_v4()),
        RuntimeEventType::PermissionResolved,
        request_id,
        request_id,
        sequence,
        RuntimeEventSource::PermissionBroker,
        RuntimeEventVisibility::Timeline,
        serde_json::to_value(payload).unwrap_or_else(|_| json!({})),
        provenance_envelope(
            request_id,
            request_id,
            sequence,
            ProvenanceTrigger::PermissionPrompt,
            provenance_decision,
            ProvenanceSourceComponent::PermissionBroker,
            "permission decision recorded for the existing tool permission path",
        ),
    );
    let _ = emit_runtime_event(app, paths, &event);
}

/// SEC-ORIGIN-001: resolve the provenance of a call from its metadata alone. This
/// is the single derivation used by both the lifecycle payload and `execute_call`
/// (which passes the resolved gate mode); there is no second origin system.
///
/// Forgery hardening: a user origin can be established ONLY through `metadata.origin`,
/// which is `skip_deserializing` and thus settable only by trusted backend code — a
/// wire payload cannot declare it. `explicit_permission_granted` arrives over IPC and
/// is not proof of a fresh user grant (the backend permission store is the source of
/// truth), so it must never mint a user origin; we pass `false` here. A genuine broker
/// approval is represented by a backend-set `origin: Some(UserApprovedBroker)`.
fn metadata_origin(metadata: &ToolExecutionMetadata) -> ActionOrigin {
    ActionOrigin::resolve(
        metadata.origin,
        metadata.autonomous_mode.unwrap_or(AutonomousMode::Manual),
        false,
    )
}

/// A prompted `action:debug-eval` may run without a fresh user prompt ONLY when the
/// trusted backend permission store already holds a standing/session grant for it. The
/// renderer-supplied `explicit_permission_granted` flag is intentionally NOT an input —
/// a wire flag is not proof of a user grant and must never authorize this bypass.
fn debug_eval_preapproved(
    action_type: &str,
    trusted_standing: Option<crate::permissions::PermissionStandingScope>,
) -> bool {
    action_type == "action:debug-eval" && trusted_standing.is_some()
}

/// Authoritative terminal lifecycle status for the keyed row, derived from the
/// permission outcome first (so a denial/timeout is never mislabeled as a plain
/// failure) and then the ok flag.
fn terminal_tool_status(parts: &ToolResultParts) -> &'static str {
    match parts.permission.as_str() {
        // Hard boundary / containment refusal: never prompted, never configurable.
        "hard-denied" | "persistence-blocked" | "containment-denied" => "blocked",
        "repair-required" => "repairing",
        // User or configured-policy denial.
        "denied" | "policy-denied" | "persistence-denied" => "denied",
        // Handed to the typed persistence broker for user review.
        "persistence-review" => "review",
        "tool-redirect" => "redirect",
        "permission_timeout" | "permission_cancelled" => "cancelled",
        _ => {
            if parts.ok {
                "success"
            } else {
                // Authorized, but the OS/runtime failed to run it — distinct from a
                // denial (the frontend renders this as "execution failed").
                "failed"
            }
        }
    }
}

fn structured_failure_payload(
    parts: &ToolResultParts,
    tool_name: &str,
    tool_call_id: &str,
    correlation: FailureCorrelation,
) -> Option<StructuredFailurePayload> {
    if parts.ok {
        return None;
    }
    let status = terminal_tool_status(parts);
    let mut correlation_ids = BTreeMap::new();
    if let Some(value) = correlation.request_id.as_ref() {
        correlation_ids.insert("requestId".to_string(), value.clone());
    }
    if let Some(value) = correlation.run_id.as_ref() {
        correlation_ids.insert("runId".to_string(), value.clone());
    }
    if let Some(value) = correlation.model_round_id.as_ref() {
        correlation_ids.insert("modelRoundId".to_string(), value.clone());
    }
    if let Some(value) = correlation.attempt_id.as_ref() {
        correlation_ids.insert("attemptId".to_string(), value.clone());
    }
    correlation_ids.insert("toolCallId".to_string(), tool_call_id.to_string());
    if let Some(value) = correlation.candidate_id.as_ref() {
        correlation_ids.insert("candidateId".to_string(), value.clone());
    }
    if let Some(value) = correlation.permission_decision_id.as_ref() {
        correlation_ids.insert("permissionDecisionId".to_string(), value.clone());
    }

    Some(StructuredFailurePayload {
        status: status.to_string(),
        tool: tool_name.to_string(),
        cause: structured_failure_cause(parts, status),
        retryable: parts.recoverable.unwrap_or(false),
        attempt_id: correlation
            .attempt_id
            .clone()
            .unwrap_or_else(|| tool_call_id.to_string()),
        model_round_id: correlation
            .model_round_id
            .clone()
            .or_else(|| correlation.request_id.clone())
            .unwrap_or_else(|| "unknown".to_string()),
        raw_error: structured_failure_raw_error(parts, status),
        app_interpretation: structured_failure_interpretation(parts, status),
        safe_suggested_next_step: structured_failure_next_step(parts, status),
        request_id: correlation.request_id,
        run_id: correlation.run_id,
        tool_call_id: Some(tool_call_id.to_string()),
        candidate_id: correlation.candidate_id,
        permission_decision_id: correlation.permission_decision_id,
        correlation_ids,
    })
}

fn structured_failure_cause(parts: &ToolResultParts, status: &str) -> String {
    match parts.permission.as_str() {
        "denied" => "user_denied".to_string(),
        "policy-denied" | "persistence-denied" => "policy_denied".to_string(),
        "hard-denied" => "hard_denied".to_string(),
        "persistence-blocked" | "containment-denied" => "blocked".to_string(),
        "permission_timeout" => "permission_timeout".to_string(),
        "permission_cancelled" => "permission_cancelled".to_string(),
        _ => {
            if is_program_not_found(parts) {
                "program_not_found".to_string()
            } else if let Some(kind) = parts.error_kind.as_ref() {
                kind.clone()
            } else if status == "failed" {
                "execution_failed".to_string()
            } else {
                parts
                    .error_kind
                    .clone()
                    .unwrap_or_else(|| status.to_string())
            }
        }
    }
}

fn is_program_not_found(parts: &ToolResultParts) -> bool {
    matches!(
        parts.error_kind.as_deref(),
        Some("program_not_found" | "command_not_found")
    ) || parts
        .error
        .as_deref()
        .map(|error| {
            error.contains("ERROR_FILE_NOT_FOUND")
                || error.contains("program not found")
                || error.contains("file not found")
        })
        .unwrap_or(false)
}

fn structured_failure_raw_error(parts: &ToolResultParts, status: &str) -> Option<String> {
    if status == "denied" || status == "blocked" {
        return None;
    }
    parts
        .stderr
        .clone()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| parts.error.clone())
}

fn structured_failure_interpretation(parts: &ToolResultParts, status: &str) -> String {
    if is_program_not_found(parts) {
        return "The command was treated as a direct executable and was not found.".to_string();
    }
    match status {
        "denied" => "The tool call was denied before execution.".to_string(),
        "blocked" => "The tool call was blocked by a hard boundary or non-promptable policy before execution.".to_string(),
        "failed" => {
            "The tool call passed permission checks but failed after permission checks during execution.".to_string()
        }
        _ => "The tool call did not complete successfully.".to_string(),
    }
}

fn structured_failure_next_step(parts: &ToolResultParts, status: &str) -> String {
    if is_program_not_found(parts) {
        return "Use a supported shell form or an explicit executable path.".to_string();
    }
    match parts.error_kind.as_deref() {
        Some("target_not_found" | "ambiguous_match") => {
            return "Reread the current region, inspect the bounded candidates, and submit a fresh unambiguous patch.".to_string();
        }
        Some("stale_base") => {
            return "Reread the file to obtain its current identity before preparing a new edit.".to_string();
        }
        Some("validation_failed") => {
            return "Inspect the failed mandatory command ids and their structured output; verified completion remains blocked.".to_string();
        }
        Some("validation_manifest_missing") => {
            return "Review the detected manifest proposal and create project-owned .codedweller/project-validation.json only with user authorization.".to_string();
        }
        _ => {}
    }
    match status {
        "denied" => "Do not retry the same tool call unless the user explicitly grants permission.".to_string(),
        "blocked" => "Choose a different action that does not cross the blocked boundary.".to_string(),
        "failed" => "Inspect the structured failure cause and retry with corrected executable, arguments, or environment.".to_string(),
        _ => "Review the structured failure cause before retrying.".to_string(),
    }
}

fn has_repair_scope(metadata: &ToolExecutionMetadata) -> bool {
    metadata.request_id.is_some()
        || metadata.task_id.is_some()
        || metadata.host_message_id.is_some()
        || metadata.tool_batch_id.is_some()
        || metadata.model_round_id.is_some()
        || metadata.session_id.is_some()
}

fn repair_identity(metadata: &ToolExecutionMetadata, tool_call_id: &str) -> String {
    let request = metadata.request_id.as_deref().unwrap_or("");
    let attempt = metadata.attempt_id.as_deref().or(metadata.model_round_id.as_deref()).or(metadata.tool_batch_id.as_deref()).unwrap_or("");
    let session = metadata.session_id.as_deref().unwrap_or("");
    format!("{request}|{attempt}|{tool_call_id}|{session}")
}

fn repair_group_id_for(metadata: &ToolExecutionMetadata, tool_call_id: &str) -> String {
    format!("repair:{}", repair_identity(metadata, tool_call_id))
}

fn native_repair_alternatives(parts: &ToolResultParts) -> HashSet<String> {
    parts
        .output
        .as_ref()
        .and_then(|output| output.get("nativeToolAlternatives"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(ToOwned::to_owned)
        .collect()
}

fn repair_scope_matches(repair: &PendingToolRepair, metadata: &ToolExecutionMetadata) -> bool {
    [
        (repair.request_id.as_ref(), metadata.request_id.as_ref()),
        (repair.task_id.as_ref(), metadata.task_id.as_ref()),
        (repair.host_message_id.as_ref(), metadata.host_message_id.as_ref()),
        (repair.tool_batch_id.as_ref(), metadata.tool_batch_id.as_ref()),
        (repair.model_round_id.as_ref(), metadata.model_round_id.as_ref()),
        (repair.session_id.as_ref(), metadata.session_id.as_ref()),
    ]
    .into_iter()
    .all(|(original, current)| original == current)
}

fn repair_tool_matches(repair: &PendingToolRepair, tool_name: &str) -> bool {
    tool_name == repair.original_tool_name || repair.native_tool_alternatives.contains(tool_name)
}

fn select_pending_repair(
    pending: &HashMap<String, PendingToolRepair>,
    metadata: &ToolExecutionMetadata,
    tool_name: &str,
    requested_tool_call_id: Option<&str>,
    requested_group_id: Option<&str>,
) -> Option<String> {
    if let Some(requested) = requested_tool_call_id {
        let mut matches = pending
            .iter()
            .filter(|(_, repair)| {
                repair.original_tool_call_id == requested
                    && repair_scope_matches(repair, metadata)
                    && repair_tool_matches(repair, tool_name)
                    && requested_group_id.is_none_or(|group| group == repair.repair_group_id)
            })
            .map(|(identity, _)| identity.clone());
        let selected = matches.next()?;
        return matches.next().is_none().then_some(selected);
    }
    let mut matches = pending
        .iter()
        .filter(|(_, repair)| {
            requested_group_id.is_none_or(|group| group == repair.repair_group_id)
                && repair_scope_matches(repair, metadata)
                && repair_tool_matches(repair, tool_name)
        })
        .map(|(id, _)| id.clone());
    let selected = matches.next()?;
    matches.next().is_none().then_some(selected)
}

fn attach_pending_repair_metadata(
    metadata: &mut ToolExecutionMetadata,
    tool_name: &str,
    requested_tool_call_id: Option<&str>,
    requested_group_id: Option<&str>,
) -> Option<String> {
    let mut pending = pending_tool_repairs().lock().ok()?;
    prune_pending_tool_repairs(&mut pending);
    let selected = select_pending_repair(
        &pending,
        metadata,
        tool_name,
        requested_tool_call_id,
        requested_group_id,
    )?;
    let repair = pending.get(&selected)?;
    let original_tool_call_id = repair.original_tool_call_id.clone();
    metadata.parent_attempt_id = Some(repair.original_attempt_id.clone());
    metadata.root_tool_call_id = Some(repair.root_tool_call_id.clone());
    metadata.request_id = repair.request_id.clone().or(metadata.request_id.clone());
    metadata.task_id = repair.task_id.clone().or(metadata.task_id.clone());
    metadata.host_message_id = repair.host_message_id.clone().or(metadata.host_message_id.clone());
    metadata.tool_batch_id = repair.tool_batch_id.clone().or(metadata.tool_batch_id.clone());
    metadata.model_round_id = repair.model_round_id.clone().or(metadata.model_round_id.clone());
    metadata.session_id = repair.session_id.clone().or(metadata.session_id.clone());
    Some(original_tool_call_id)
}

fn record_pending_tool_repair(
    _paths: &CodeDwellerPaths,
    metadata: &ToolExecutionMetadata,
    tool_call_id: &str,
    tool_name: &str,
    parts: &ToolResultParts,
) -> Option<String> {
    if parts.permission != "repair-required" {
        return None;
    }
    if !has_repair_scope(metadata) {
        return None;
    }
    let repair_group_id = repair_group_id_for(metadata, tool_call_id);
    let repair = PendingToolRepair {
        original_tool_call_id: tool_call_id.to_string(),
        original_tool_name: tool_name.to_string(),
        original_attempt_id: metadata.attempt_id.clone().unwrap_or_else(|| tool_call_id.to_string()),
        root_tool_call_id: metadata.root_tool_call_id.clone().unwrap_or_else(|| tool_call_id.to_string()),
        repair_group_id: repair_group_id.clone(),
        native_tool_alternatives: native_repair_alternatives(parts),
        request_id: metadata.request_id.clone(),
        task_id: metadata.task_id.clone(),
        host_message_id: metadata.host_message_id.clone(),
        tool_batch_id: metadata.tool_batch_id.clone(),
        model_round_id: metadata.model_round_id.clone(),
        session_id: metadata.session_id.clone(),
        created_at: Instant::now(),
    };
    if let Ok(mut pending) = pending_tool_repairs().lock() {
        prune_pending_tool_repairs(&mut pending);
        pending.insert(repair_identity(metadata, tool_call_id), repair);
    }
    Some(repair_group_id)
}

fn resolve_pending_tool_repair(
    _paths: &CodeDwellerPaths,
    metadata: &ToolExecutionMetadata,
    tool_name: &str,
    tool_call_id: &str,
    parts: &ToolResultParts,
    requested_tool_call_id: Option<&str>,
) -> Option<ToolRepairResolution> {
    if !parts.ok {
        return None;
    }
    let mut resolved = None;
    if let Ok(mut pending) = pending_tool_repairs().lock() {
        prune_pending_tool_repairs(&mut pending);
        let selected = select_pending_repair(
            &pending,
            metadata,
            tool_name,
            requested_tool_call_id,
            None,
        );
        if let Some(selected) = selected {
            if let Some(repair) = pending.remove(&selected) {
                resolved = Some(ToolRepairResolution {
                    original_tool_call_id: repair.original_tool_call_id,
                    repair_group_id: repair.repair_group_id,
                    repaired_by_tool_call_id: tool_call_id.to_string(),
                });
            }
        }
    }
    resolved
}

fn run_command_semantic_rejection(
    tool_name: &str,
    args: &BTreeMap<String, Value>,
) -> Option<crate::tool_input_repair::RunCommandSemanticRejection> {
    if tool_name != "run_command" {
        return None;
    }
    let command = args.get("command").and_then(Value::as_str)?;
    let runtime = args
        .get("runtime")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .unwrap_or("flint");
    crate::tool_input_repair::validate_run_command_semantics(command, runtime)
}

fn run_command_repair_required_tool_result_parts(
    rejection: &crate::tool_input_repair::RunCommandSemanticRejection,
) -> ToolResultParts {
    ToolResultParts {
        ok: false,
        output: Some(json!({
            "permission": "repair-required",
            "decision": "repair_required",
            "status": "not_executed",
            "originalCommand": rejection.original_command,
            "activeRuntime": rejection.active_runtime,
            "reason": rejection.reason,
            "expectedCorrection": rejection.expected_correction,
            "nativeToolAlternatives": rejection.native_tool_alternatives,
            "instruction": rejection.message(),
        })),
        error: Some(rejection.message()),
        permission: "repair-required".to_string(),
        error_kind: Some("run-command-semantic-repair-required".to_string()),
        failed_executable: None,
        exit_code: None,
        stderr: None,
        recoverable: Some(true),
    }
}

#[derive(Debug, Clone)]
struct NativeSemanticRejection {
    tool_name: String,
    path: String,
    reason: String,
    expected_correction: String,
    native_tool_alternatives: Vec<String>,
}

impl NativeSemanticRejection {
    fn message(&self) -> String {
        format!(
            "The requested {} call was not executed.\n\nReason: {}\n\nPath:\n{}\n\nExpected next step:\n{}\n\nEmit a corrected tool call. Do not resend this call unchanged.",
            self.tool_name, self.reason, self.path, self.expected_correction
        )
    }
}

fn path_arg(args: &BTreeMap<String, Value>) -> Option<String> {
    args.get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn native_tool_semantic_rejection(
    tool_name: &str,
    args: &BTreeMap<String, Value>,
    paths: &CodeDwellerPaths,
) -> Option<NativeSemanticRejection> {
    let path_text = path_arg(args)?;
    let path = resolve_path(&path_text).ok()?;
    let path_display = path.to_string_lossy().to_string();
    if matches!(tool_name, "write_file" | "write_file_chunked" | "edit_file")
        && is_knowledge_node_path(&path, paths)
    {
        let suggested_node_id = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .filter(|stem| !stem.trim().is_empty())
            .map(str::to_string);
        let mut expected_correction =
            "Use knowledge_write for knowledge memory changes; do not write files directly under the knowledge nodes directory.".to_string();
        if let Some(node_id) = suggested_node_id {
            expected_correction
                .push_str(&format!(" Suggested nodeId from this filename: {node_id}."));
        }
        expected_correction.push_str(
            " If knowledge_write reports search_before_write_required, run knowledge_search first, then retry knowledge_write.",
        );
        return Some(NativeSemanticRejection {
            tool_name: tool_name.to_string(),
            path: path_display,
            reason: "raw file writes to knowledge graph node files bypass the knowledge memory tool contract."
                .to_string(),
            expected_correction,
            native_tool_alternatives: vec!["knowledge_search".to_string(), "knowledge_write".to_string()],
        });
    }
    let metadata = fs::metadata(&path).ok()?;
    match tool_name {
        "read_file" if metadata.is_dir() => Some(NativeSemanticRejection {
            tool_name: tool_name.to_string(),
            path: path_display,
            reason: "read_file was given an existing directory path.".to_string(),
            expected_correction: "Use list_directory for directory listing.".to_string(),
            native_tool_alternatives: vec!["list_directory".to_string()],
        }),
        "search_large_file" if metadata.is_dir() => Some(NativeSemanticRejection {
            tool_name: tool_name.to_string(),
            path: path_display,
            reason: "search_large_file was given an existing directory path.".to_string(),
            expected_correction: "Use search_files for directory-wide text search.".to_string(),
            native_tool_alternatives: vec!["search_files".to_string()],
        }),
        "list_directory" if metadata.is_file() => Some(NativeSemanticRejection {
            tool_name: tool_name.to_string(),
            path: path_display,
            reason: "list_directory was given an existing file path.".to_string(),
            expected_correction: "Use read_file for file contents.".to_string(),
            native_tool_alternatives: vec!["read_file".to_string()],
        }),
        "read_json" if metadata.is_file() => {
            let is_json = path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
            if is_json {
                None
            } else {
                Some(NativeSemanticRejection {
                    tool_name: tool_name.to_string(),
                    path: path_display,
                    reason: "read_json was given a file that does not have a .json extension."
                        .to_string(),
                    expected_correction:
                        "Use read_file, or a format-aware reader for this file type.".to_string(),
                    native_tool_alternatives: vec!["read_file".to_string()],
                })
            }
        }
        _ => None,
    }
}

fn normalized_path_text(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase()
}

fn is_path_within_path(child: &Path, parent: &Path) -> bool {
    let child = normalized_path_text(child);
    let parent = normalized_path_text(parent);
    child == parent
        || child
            .strip_prefix(&parent)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn is_knowledge_node_path(path: &Path, paths: &CodeDwellerPaths) -> bool {
    is_path_within_path(path, &paths.knowledge.join("nodes"))
}

fn native_repair_required_tool_result_parts(
    rejection: &NativeSemanticRejection,
) -> ToolResultParts {
    ToolResultParts {
        ok: false,
        output: Some(json!({
            "permission": "repair-required",
            "decision": "repair_required",
            "status": "not_executed",
            "toolName": rejection.tool_name,
            "path": rejection.path,
            "reason": rejection.reason,
            "expectedCorrection": rejection.expected_correction,
            "nativeToolAlternatives": rejection.native_tool_alternatives,
            "instruction": rejection.message(),
        })),
        error: Some(rejection.message()),
        permission: "repair-required".to_string(),
        error_kind: Some("native-tool-semantic-repair-required".to_string()),
        failed_executable: None,
        exit_code: None,
        stderr: None,
        recoverable: Some(true),
    }
}

/// Canonical working directory for a `run_command` call. Resolution order:
///   1. `args["cwd"]` non-empty trimmed → absolute: use as-is; relative: join against source_root.
///   2. No cwd or empty → source_root.
///
/// This single helper drives all four cwd-dependent call sites: execution,
/// redirect path rewriting, permission grant key, and redirect loop key. Using
/// one source of truth prevents the previously separate calculations from drifting.
fn effective_run_command_cwd(args: &BTreeMap<String, Value>, paths: &CodeDwellerPaths) -> PathBuf {
    if let Some(raw) = args.get("cwd").and_then(Value::as_str) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let p = PathBuf::from(trimmed);
            return if p.is_absolute() {
                p
            } else {
                paths.source_root.join(p)
            };
        }
    }
    paths.source_root.clone()
}

fn immutable_execution_status(parts: &ToolResultParts) -> &'static str {
    match parts.permission.as_str() {
        "denied" | "policy-denied" | "persistence-denied" | "hard-denied" => "denied",
        "permission_timeout" | "permission_cancelled" => "cancelled",
        "repair-required" | "persistence-review" | "tool-redirect" => "not_executed",
        _ if parts.ok => "success",
        _ => "failed",
    }
}

fn metadata_working_root(
    paths: &CodeDwellerPaths,
    metadata: &ToolExecutionMetadata,
) -> PathBuf {
    metadata
        .working_root
        .as_deref()
        .map(str::trim)
        .filter(|root| !root.is_empty())
        .map(PathBuf::from)
        .filter(|root| root.is_absolute())
        .unwrap_or_else(|| paths.source_root.clone())
}

fn tool_loop_session_key(metadata: &ToolExecutionMetadata) -> String {
    metadata
        .session_id
        .clone()
        .or_else(|| metadata.request_id.clone())
        .or_else(|| metadata.task_id.clone())
        .unwrap_or_else(|| "unscoped".to_string())
}

fn apply_working_root_defaults(
    tool_name: &str,
    args: &mut BTreeMap<String, Value>,
    paths: &CodeDwellerPaths,
    metadata: &ToolExecutionMetadata,
) {
    let root = metadata_working_root(paths, metadata);
    if tool_name == "validate_project" {
        match crate::tool_loop::validation_permission_preview(&root, args) {
            Ok(preview) => {
                args.insert("validationCommandPreview".to_string(), preview);
            }
            Err(error) => {
                args.insert(
                    "validationConfigurationError".to_string(),
                    serde_json::to_value(error).unwrap_or(Value::Null),
                );
            }
        }
    }
    if tool_name == "run_command" {
        let cwd = args
            .get("cwd")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|cwd| !cwd.is_empty())
            .map(PathBuf::from)
            .map(|cwd| if cwd.is_absolute() { cwd } else { root.join(cwd) })
            .unwrap_or_else(|| root.clone());
        args.insert(
            "cwd".to_string(),
            Value::String(cwd.to_string_lossy().to_string()),
        );
    }
    if matches!(
        tool_name,
        "read_file"
            | "read_file_range"
            | "read_around_match"
            | "write_file"
            | "write_file_chunked"
            | "edit_file"
            | "list_directory"
            | "search_files"
            | "search_large_file"
            | "read_large_file_range"
            | "read_json"
    ) {
        let resolved = args
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .filter(|path| !path.is_absolute())
            .map(|path| root.join(path));
        if let Some(path) = resolved {
            args.insert(
                "path".to_string(),
                Value::String(path.to_string_lossy().to_string()),
            );
        }
    }
}

/// SEC: the key a session/standing grant is stored and matched under for this call.
/// For `run_command` it is command-scoped — the canonical action class plus the
/// exact normalized command and its resolved cwd-root — so approving one shell
/// command (e.g. `git status`) never silently authorizes a different one (`git log`,
/// `date`, or the same command in another cwd). For every other tool it is the
/// canonical action class, matching the historical behaviour.
///
/// `runtime` is display-only metadata; it does not select the shell executor, so it
/// is not part of the grant key.
fn permission_grant_key(
    tool_name: &str,
    args: &BTreeMap<String, Value>,
    action_class: &str,
    paths: &CodeDwellerPaths,
) -> String {
    if tool_name != "run_command" {
        return action_class.to_string();
    }
    let command = args
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or_default();
    // Collapse insignificant whitespace and lowercase so `git status` and
    // `git  status` map to the same grant, matching how the classifier reads it.
    let norm = command
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let cwd =
        crate::path_safety::normalize(&effective_run_command_cwd(args, paths).to_string_lossy());
    format!("{action_class}|cwd:{cwd}|cmd:{norm}")
}

/// Shell runtime for a run_command call (display only); `None` for other tools.
fn run_command_runtime(tool_name: &str, args: &BTreeMap<String, Value>) -> Option<String> {
    if tool_name != "run_command" {
        return None;
    }
    Some(
        args.get("runtime")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .unwrap_or("flint")
            .to_string(),
    )
}

/// Project the (already sanitized) tool output into the typed `ToolOutputView`
/// display schema. Structured fields are preferred; otherwise a truncated text
/// fallback is produced, so the event never carries a raw `Value` for the row.
fn tool_output_view_json(parts: &ToolResultParts) -> Value {
    const MAX_OUTPUT_TEXT_CHARS: usize = 4000;
    let object = parts.output.as_ref().and_then(Value::as_object);
    let object_str = |key: &str| -> Option<String> {
        object
            .and_then(|map| map.get(key))
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let array_len = |key: &str| -> Option<u32> {
        object
            .and_then(|map| map.get(key))
            .and_then(Value::as_array)
            .map(|items| items.len() as u32)
    };

    let stdout = object_str("stdout");
    let stderr = parts.stderr.clone().or_else(|| object_str("stderr"));
    let exit_code = parts.exit_code.or_else(|| {
        object
            .and_then(|map| map.get("exitCode"))
            .and_then(Value::as_i64)
            .map(|value| value as i32)
    });
    let match_count = array_len("matches");
    let entry_count = array_len("entries");
    let use_tool = object_str("useTool");
    let instruction = object_str("instruction");

    let has_structured = stdout.is_some()
        || stderr.is_some()
        || exit_code.is_some()
        || match_count.is_some()
        || entry_count.is_some()
        || use_tool.is_some()
        || instruction.is_some();
    let text = if has_structured {
        None
    } else {
        parts.output.as_ref().map(|output| {
            let raw = output
                .get("content")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| output.to_string());
            let mut chars = raw.chars();
            let head: String = chars.by_ref().take(MAX_OUTPUT_TEXT_CHARS).collect();
            if chars.next().is_some() {
                format!("{head}…")
            } else {
                head
            }
        })
    };

    let view = ToolOutputView {
        stdout,
        stderr,
        exit_code,
        match_count,
        entry_count,
        text,
        use_tool,
        instruction,
    };
    serde_json::to_value(view).unwrap_or(Value::Null)
}

/// Outcome of awaiting the user's permission decision for a paused tool call.
enum ToolPermissionGate {
    /// The user approved the call; execute the same pending tool call.
    Allowed,
    /// The call was denied/timed out/cancelled; return this typed tool result.
    Denied(ToolResultParts),
}

/// PERM-AWAIT-001: register a pending permission request for this tool call,
/// surface the prompt, and block until the user (or a timeout/cancel) resolves
/// it. The model only continues once a terminal decision is produced.
async fn await_tool_permission_decision(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    classified: &ClassifiedAction,
    gate_reason: &str,
    tool_name: &str,
    tool_call_id: &str,
    request_id: Option<&str>,
    task_id: Option<&str>,
    host_message_id: Option<&str>,
    agent_intent: Option<&str>,
    target_view: &ToolTargetView,
    routing: &PolicyRouting,
    // SEC: the key a session/standing grant is stored and matched under (command-
    // scoped for run_command), and the chat session a "session" grant is scoped to.
    grant_key: &str,
    attempt_timer: &crate::tool_loop::AttemptTimer,
    session_id: Option<&str>,
) -> ToolPermissionGate {
    let action_class = classified.action_class.as_str();
    // Prefer the classifier's plain-language reason; fall back to the gate's.
    let reason = if classified.reason.is_empty() {
        gate_reason
    } else {
        classified.reason.as_str()
    };
    let Some(state) = app.try_state::<PendingToolPermissions>() else {
        // Without the registry we cannot await a decision; fail closed.
        return ToolPermissionGate::Denied(denied_tool_result_parts(
            ToolPermissionDecision::Deny,
            action_class,
            "Tool permission registry unavailable; the tool call was not approved.",
            None,
        ));
    };
    let Some(permission_broker) = app.try_state::<PermissionBrokerState>() else {
        return ToolPermissionGate::Denied(denied_tool_result_parts(
            ToolPermissionDecision::Deny,
            action_class,
            "Permission broker unavailable; the tool call was not approved.",
            None,
        ));
    };
    // If session or standing was already granted for this exact grant key (command-
    // scoped for run_command, in this chat session for session grants), skip the
    // prompt entirely — never emit permissionRequested for a pre-cleared action.
    if let Some(scope) = permission_broker
        .inner()
        .check_standing(paths, grant_key, session_id)
        .unwrap_or(None)
    {
        use crate::permissions::PermissionStandingScope;
        let decision = match scope {
            PermissionStandingScope::Session => "session",
            PermissionStandingScope::Persistent => "standing",
        };
        let permission_id = format!("toolperm-{}", Uuid::new_v4());
        let _ = emit_execution_event(
            app,
            paths,
            &ExecutionEvent {
                event_type: ExecutionEventType::PermissionGranted,
                payload: json!({
                    "requestId": permission_id,
                    "permissionId": permission_id,
                    "actionType": action_class,
                    "actionClass": action_class,
                    "origin": routing.origin,
                    "decision": decision,
                    "standing": true,
                    "prompted": false,
                    "toolName": tool_name,
                    "toolCallId": tool_call_id,
                    "hostRequestId": request_id,
                    "taskId": task_id,
                    "hostMessageId": host_message_id,
                    "timestamp": Local::now().to_rfc3339(),
                }),
            },
        );
        return ToolPermissionGate::Allowed;
    }

    let registry = state.inner();

    let permission_id = format!("toolperm-{}", Uuid::new_v4());
    let agent_intent_available = agent_intent.is_some_and(|value| !value.trim().is_empty());
    let agent_intent_text = agent_intent
        .filter(|value| !value.trim().is_empty())
        .unwrap_or("No agent-stated intent available.");
    let agent_intent_source = if agent_intent_available {
        "tool_call_argument"
    } else {
        "missing"
    };
    permission_broker.inner().register_pending(
        permission_id.clone(),
        action_class.to_string(),
        grant_key.to_string(),
        session_id.map(str::to_string),
        format!("Tool call: {tool_name}"),
    );
    let receiver = registry.register(PendingToolPermissionMeta {
        permission_id: permission_id.clone(),
        request_id: request_id.map(str::to_string),
        tool_call_id: tool_call_id.to_string(),
        tool_name: tool_name.to_string(),
        action_class: action_class.to_string(),
        created_at: Local::now().to_rfc3339(),
    });

    // Surface the prompt only after the waiter is registered so a fast response
    // can never race ahead of the pending entry.
    let _permission_timer = crate::tool_loop::record_permission_wait_started(
        session_id.or(request_id).unwrap_or("unscoped"),
        attempt_timer,
    );
    let _ = emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::PermissionRequested,
            payload: json!({
                // `requestId` is the permission-request id and remains the key
                // the permission store/modal uses to clear the prompt on
                // resolution. The inference/chat correlation is carried
                // separately as `hostRequestId` (+ toolCallId/taskId/hostMessageId).
                "requestId": permission_id,
                "permissionId": permission_id,
                "actionType": action_class,
                "actionClass": action_class,
                // SEC-ORIGIN-001: provenance carried on the prompt itself so the
                // permission UI/audit can show who requested this protected action.
                "origin": routing.origin,
                "description": format!("Tool call: {tool_name}"),
                "toolName": tool_name,
                "toolCallId": tool_call_id,
                "source": "tool",
                "reason": reason,
                "agentIntentSource": agent_intent_source,
                "agentIntentText": agent_intent_text,
                "agentIntentAvailable": agent_intent_available,
                "appAssessmentText": reason,
                "policyDecision": routing.policy_decision,
                "riskScope": permission_risk_scope(tool_name, action_class, target_view, classified.is_read),
                "requestedGrantScope": "once",
                "fallbackUsed": !agent_intent_available,
                "fallbackReason": if agent_intent_available { Value::Null } else { json!("missing_agent_stated_intent") },
                "correlationIds": {
                    "requestId": request_id,
                    "toolCallId": tool_call_id,
                    "permissionId": permission_id,
                    "taskId": task_id,
                    "hostMessageId": host_message_id,
                },
                // SEC-CLASSIFY-001A: plain-language metadata for a future
                // permission UI; canonical class stays above for audit.
                "userFacingTitle": classified.user_facing_title,
                "userFacingRisk": classified.user_facing_risk,
                "protectedBoundary": routing.protected_boundary,
                "matchedBoundary": routing.matched_boundary,
                // SEC-POLICY-001B: the policy state that produced this prompt and
                // the effective mode, so the action log / UI can explain it.
                "protectedPolicy": routing.protected_policy,
                "policyDecision": routing.policy_decision,
                "mode": routing.mode,
                "awaitsDecision": true,
                // Timeline correlation so this prompt attaches to the same keyed
                // tool row in chat/agentic/code without client-side inference.
                "hostRequestId": request_id,
                "taskId": task_id,
                "hostMessageId": host_message_id,
                // Sanitized input view (path/cwd/command/url/query) — never raw
                // call.arguments — so the modal can show the actual target.
                "targetView": target_view_json(target_view),
                // Available decision scopes for the modal (UI options only).
                "scopeOptions": ["once", "session", "standing"],
                "suggestionPayload": {
                    "suggest": true,
                    "actionType": action_class,
                },
                "timestamp": Local::now().to_rfc3339(),
            }),
        },
    );
    emit_permission_attribution_runtime_event(
        app,
        paths,
        request_id,
        &permission_id,
        tool_name,
        tool_call_id,
        classified,
        routing,
        target_view,
        "once",
    );
    emit_tool_run_status(
        app,
        paths,
        request_id,
        "awaiting_permission",
        Some("permission_required"),
        Some(tool_call_id),
    );

    let outcome = await_decision(
        registry,
        &permission_id,
        receiver,
        Duration::from_secs(DEFAULT_TOOL_PERMISSION_TIMEOUT_SECS),
    )
    .await;
    let decision = outcome.decision;
    if matches!(
        decision,
        ToolPermissionDecision::Timeout | ToolPermissionDecision::Cancelled
    ) {
        permission_broker.inner().clear_pending(&permission_id);
    }

    // Resolution event (single source of truth for this tool call): clears the
    // prompt on every terminal decision, including timeout and generation-cancel
    // where no explicit user response arrives.
    let _ = emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::PermissionResolved,
            payload: json!({
                "requestId": permission_id,
                "permissionId": permission_id,
                "toolCallId": tool_call_id,
                "actionClass": action_class,
                "origin": routing.origin,
                "decision": decision.as_str(),
                "allowed": decision.is_allow(),
                "source": "tool",
                "timestamp": Local::now().to_rfc3339(),
                "hostRequestId": request_id,
                "taskId": task_id,
                "hostMessageId": host_message_id,
            }),
        },
    );
    emit_permission_resolved_runtime_event(
        app,
        paths,
        request_id,
        &permission_id,
        tool_name,
        tool_call_id,
        classified,
        routing,
        target_view,
        "once",
        &decision,
    );

    if decision == ToolPermissionDecision::Timeout {
        let _ = emit_execution_event(
            app,
            paths,
            &ExecutionEvent {
                event_type: ExecutionEventType::PermissionTimedOut,
                payload: json!({
                    "permissionId": permission_id,
                    "requestId": permission_id,
                    "toolCallId": tool_call_id,
                    "actionClass": action_class,
                    "timestamp": Local::now().to_rfc3339(),
                    "hostRequestId": request_id,
                    "taskId": task_id,
                    "hostMessageId": host_message_id,
                }),
            },
        );
    }

    let event_type = if decision.is_allow() {
        ExecutionEventType::ToolExecutionResumed
    } else {
        ExecutionEventType::ToolExecutionDenied
    };
    let _ = emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type,
            payload: json!({
                "permissionId": permission_id,
                "toolCallId": tool_call_id,
                "toolName": tool_name,
                "actionClass": action_class,
                "origin": routing.origin,
                "decision": decision.as_str(),
                "timestamp": Local::now().to_rfc3339(),
                "hostRequestId": request_id,
                "taskId": task_id,
                "hostMessageId": host_message_id,
            }),
        },
    );

    if decision.is_allow() {
        ToolPermissionGate::Allowed
    } else {
        emit_tool_run_status(
            app,
            paths,
            request_id,
            "denied",
            Some(decision.as_str()),
            Some(tool_call_id),
        );
        ToolPermissionGate::Denied(denied_tool_result_parts(
            decision,
            action_class,
            &denial_reason_message(decision, tool_name),
            outcome.context.as_deref(),
        ))
    }
}

fn denial_reason_message(decision: ToolPermissionDecision, tool_name: &str) -> String {
    match decision {
        ToolPermissionDecision::Timeout => {
            format!("Permission for tool '{tool_name}' timed out before the user responded.")
        }
        ToolPermissionDecision::Cancelled => {
            format!("Permission for tool '{tool_name}' was cancelled before the user responded.")
        }
        _ => format!("The user denied permission to run tool '{tool_name}'."),
    }
}

/// SEC-CLASSIFY-001A: typed denial for the one true hard deny — an
/// agent-originated mutation of the permission controls. Distinct from an
/// ordinary permission denial (which is a user decision); this is never
/// prompted and never configurable.
fn hard_denied_tool_result_parts(classified: &ClassifiedAction) -> ToolResultParts {
    ToolResultParts {
        ok: false,
        output: Some(json!({
            "permission": "hard-denied",
            "decision": "hard-deny",
            "actionClass": classified.action_class,
            "protectedBoundary": classified.protected_boundary,
            "matchedBoundary": classified.matched_boundary,
            "userFacingTitle": classified.user_facing_title,
            "userFacingRisk": classified.user_facing_risk,
            "reason": classified.reason,
            "instruction": "This action is hard-denied and cannot be approved by anyone. Do not retry it.",
        })),
        error: Some(classified.reason.clone()),
        permission: "hard-denied".to_string(),
        error_kind: Some("permission-hard-denied".to_string()),
        failed_executable: None,
        exit_code: None,
        stderr: None,
        recoverable: Some(false),
    }
}

/// SEC-POLICY-001B: typed denial for a protected boundary whose policy is
/// `always_deny`. Unlike the hard deny this is a *configurable* user choice, so
/// it is reported as a policy denial (the user could relax it), but like the
/// hard deny it is never prompted.
fn policy_denied_tool_result_parts(routing: &PolicyRouting) -> ToolResultParts {
    ToolResultParts {
        ok: false,
        output: Some(json!({
            "permission": "policy-denied",
            "decision": "deny",
            "actionClass": routing.action_class,
            "protectedBoundary": routing.protected_boundary,
            "protectedPolicy": routing.protected_policy,
            "matchedBoundary": routing.matched_boundary,
            "userFacingTitle": routing.user_facing_title,
            "userFacingRisk": routing.user_facing_risk,
            "reason": "This action is denied by the protected-boundary policy (always deny).",
            "instruction": "Do not retry this action. The user has set this protected boundary to always deny.",
        })),
        error: Some("Denied by protected-boundary policy (always deny).".to_string()),
        permission: "policy-denied".to_string(),
        error_kind: Some("permission-policy-denied".to_string()),
        failed_executable: None,
        exit_code: None,
        stderr: None,
        recoverable: Some(false),
    }
}

/// Emit a typed audit event for a policy-denied (always_deny) tool call.
fn emit_policy_denied_event(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    tool_name: &str,
    tool_call_id: &str,
    routing: &PolicyRouting,
) -> CommandResult<()> {
    emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::ToolExecutionDenied,
            payload: policy_denied_event_payload(tool_name, tool_call_id, routing),
        },
    )
}

/// Pure payload builder for the policy-denied audit event so the origin contract
/// (SEC-ORIGIN-001) is unit-testable without an AppHandle.
fn policy_denied_event_payload(
    tool_name: &str,
    tool_call_id: &str,
    routing: &PolicyRouting,
) -> Value {
    json!({
        "toolName": tool_name,
        "toolCallId": tool_call_id,
        "decision": "deny",
        "hardDeny": false,
        // SEC-ORIGIN-001: provenance on the denial record so an agent-originated
        // and a user-originated denial are distinguishable in the audit trail.
        "origin": routing.origin,
        "protectedBoundary": routing.protected_boundary,
        "protectedPolicy": routing.protected_policy,
        "policyDecision": routing.policy_decision,
        "mode": routing.mode,
        "actionClass": routing.action_class,
        "matchedBoundary": routing.matched_boundary,
        "timestamp": Local::now().to_rfc3339(),
    })
}

/// Emit a typed audit event for a hard-denied tool call so the action log /
/// permission UI can distinguish it from a user-driven denial.
fn emit_hard_deny_event(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    tool_name: &str,
    tool_call_id: &str,
    classified: &ClassifiedAction,
    origin: &str,
) -> CommandResult<()> {
    emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::ToolExecutionDenied,
            payload: json!({
                "toolName": tool_name,
                "toolCallId": tool_call_id,
                "decision": "hard-deny",
                "hardDeny": true,
                // SEC-ORIGIN-001: provenance even on the absolute hard deny, so the
                // audit shows which path attempted the permission-control mutation.
                "origin": origin,
                "actionClass": classified.action_class,
                "matchedBoundary": classified.matched_boundary,
                "reason": classified.reason,
                "timestamp": Local::now().to_rfc3339(),
            }),
        },
    )
}

/// SEC-PERSIST-001 (Phase 4): intercept a raw `run_command` that the classifier
/// flagged as host persistence. The raw command never executes here; it is
/// converted to a typed persistence-broker review (when safe and unambiguous) or
/// blocked with a message that directs the model to the typed broker. The actual
/// persistence runs only later, through the broker-owned executor, once a user
/// approves the review — never as a side effect of ordinary shell approval.
async fn intercept_host_persistence_command(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    origin: ActionOrigin,
    tool_name: &str,
    tool_call_id: &str,
    metadata: &ToolExecutionMetadata,
) -> ToolResultParts {
    let command = args
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let policy = protected_policy::host_persistence_policy(paths);

    let emit_requested = |request_id: &str,
                          req: &host_persistence::PersistenceRequest,
                          disposition: BrokerDisposition,
                          reason: &str| {
        let mut payload =
            host_persistence::requested_event_payload(request_id, req, origin, disposition, reason);
        if let Some(object) = payload.as_object_mut() {
            object.insert("toolName".to_string(), json!(tool_name));
            object.insert("toolCallId".to_string(), json!(tool_call_id));
            object.insert("source".to_string(), json!("run_command"));
            object.insert("hostRequestId".to_string(), json!(metadata.request_id));
            object.insert("taskId".to_string(), json!(metadata.task_id));
            object.insert("hostMessageId".to_string(), json!(metadata.host_message_id));
        }
        let _ = emit_execution_event(
            app,
            paths,
            &ExecutionEvent {
                event_type: ExecutionEventType::PersistenceRequested,
                payload,
            },
        );
    };

    match host_persistence::convert_raw_command(command) {
        RawPersistenceOutcome::Convert(req) => {
            let disposition = host_persistence::decide(origin, policy);
            // A raw shell attempt is never auto-executed: an `always_deny` policy
            // denies it; anything else routes to explicit review.
            if disposition == BrokerDisposition::Denied {
                let request_id = format!("persist-{}", Uuid::new_v4());
                emit_requested(
                    &request_id,
                    &req,
                    BrokerDisposition::Denied,
                    "Raw persistence denied by the configured host_persistence policy.",
                );
                persistence_denied_tool_result_parts(&req)
            } else {
                let request_id = format!("persist-{}", Uuid::new_v4());
                // Register the pending review and a blocking waiter *before*
                // surfacing the prompt so a fast resolve can never race ahead of
                // the waiter.
                let state = app.try_state::<HostPersistenceState>();
                let receiver = state.as_ref().map(|state| {
                    let state = state.inner();
                    state.register(request_id.clone(), req.clone(), origin);
                    // Tie the waiter to the generation so a stopped generation
                    // releases it (parity with the tool-permission gate).
                    state.register_waiter(request_id.clone(), metadata.request_id.clone())
                });
                emit_requested(
                    &request_id,
                    &req,
                    BrokerDisposition::PendingUserReview,
                    "Raw persistence converted to a typed broker review; awaiting user approval.",
                );
                // Block this tool call until the user resolves the review so the
                // agent reports the real approve/deny outcome rather than a stale
                // "pending" disposition. If the broker state is unavailable, or the
                // review is abandoned past the timeout, fall back to the pending
                // result (unchanged prior behaviour).
                match (state, receiver) {
                    (Some(state), Some(receiver)) => {
                        let outcome = host_persistence::await_persistence_decision(
                            state.inner(),
                            &request_id,
                            receiver,
                            Duration::from_secs(DEFAULT_TOOL_PERMISSION_TIMEOUT_SECS),
                        )
                        .await;
                        match outcome {
                            Some(outcome) => {
                                persistence_resolved_tool_result_parts(&req, &request_id, &outcome)
                            }
                            None => persistence_review_tool_result_parts(&req, &request_id),
                        }
                    }
                    _ => persistence_review_tool_result_parts(&req, &request_id),
                }
            }
        }
        RawPersistenceOutcome::Block(reason) => {
            let request_id = format!("persist-{}", Uuid::new_v4());
            // Carry the unconverted attempt as a blocked record (kind unknown).
            let mut payload = json!({
                "requestId": request_id,
                "persistenceType": "unclassified",
                "origin": origin.as_str(),
                "decision": "blocked",
                "disposition": "blocked",
                "target": command,
                "reason": reason,
                "toolName": tool_name,
                "toolCallId": tool_call_id,
                "source": "run_command",
                "hostRequestId": metadata.request_id,
                "taskId": metadata.task_id,
                "hostMessageId": metadata.host_message_id,
                "timestamp": Local::now().to_rfc3339(),
            });
            if let Some(object) = payload.as_object_mut() {
                object.insert("hardDeny".to_string(), json!(false));
            }
            let _ = emit_execution_event(
                app,
                paths,
                &ExecutionEvent {
                    event_type: ExecutionEventType::PersistenceRequested,
                    payload,
                },
            );
            persistence_blocked_tool_result_parts(&reason)
        }
    }
}

/// Typed result for a raw persistence command that was converted to a broker
/// review. The raw command did not execute; the model is told it is awaiting user
/// approval and must not retry the raw form.
fn persistence_review_tool_result_parts(
    req: &host_persistence::PersistenceRequest,
    request_id: &str,
) -> ToolResultParts {
    ToolResultParts {
        ok: false,
        output: Some(json!({
            "permission": "persistence-review",
            "decision": "pending_user_review",
            "persistenceType": req.kind.as_str(),
            "requestId": request_id,
            "reason": "Host persistence is routed through the typed persistence broker and is awaiting user review.",
            "instruction": "This persistence request was captured for user review by the typed persistence broker. Do not retry it as a raw shell command; it will execute only if the user approves it.",
        })),
        error: Some(
            "Raw host-persistence command routed to the typed persistence broker for user review."
                .to_string(),
        ),
        permission: "persistence-review".to_string(),
        error_kind: Some("persistence-review".to_string()),
        failed_executable: None,
        exit_code: None,
        stderr: None,
        recoverable: Some(false),
    }
}

/// Typed result for a persistence review the user has resolved. The interception
/// blocks on the broker until this is known, so the agent reports the real
/// approve/deny outcome instead of a stale `pending_user_review` disposition.
fn persistence_resolved_tool_result_parts(
    req: &host_persistence::PersistenceRequest,
    request_id: &str,
    outcome: &host_persistence::PersistenceOutcome,
) -> ToolResultParts {
    if outcome.approved {
        ToolResultParts {
            ok: outcome.ok,
            output: Some(json!({
                "permission": "persistence-approved",
                "decision": "approved",
                "persistenceType": req.kind.as_str(),
                "requestId": request_id,
                "reason": "The user approved this persistence request and the broker executed it.",
                "detail": outcome.detail,
            })),
            error: None,
            permission: "persistence-approved".to_string(),
            error_kind: None,
            failed_executable: None,
            exit_code: None,
            stderr: None,
            recoverable: None,
        }
    } else {
        ToolResultParts {
            ok: false,
            output: Some(json!({
                "permission": "persistence-denied",
                "decision": "denied",
                "persistenceType": req.kind.as_str(),
                "requestId": request_id,
                "reason": "The user denied this persistence request.",
                "instruction": "The user denied this persistence change. Do not retry it.",
            })),
            error: Some("The user denied the persistence request.".to_string()),
            permission: "persistence-denied".to_string(),
            error_kind: Some("persistence-denied".to_string()),
            failed_executable: None,
            exit_code: None,
            stderr: None,
            recoverable: Some(false),
        }
    }
}

/// Typed result for a raw persistence command that could not be safely typed and
/// was blocked. The raw command did not execute.
fn persistence_blocked_tool_result_parts(reason: &str) -> ToolResultParts {
    ToolResultParts {
        ok: false,
        output: Some(json!({
            "permission": "persistence-blocked",
            "decision": "blocked",
            "reason": reason,
            "instruction": host_persistence::RAW_BLOCK_INSTRUCTION,
        })),
        error: Some(format!(
            "Raw host-persistence command blocked: {reason}. {}",
            host_persistence::RAW_BLOCK_INSTRUCTION
        )),
        permission: "persistence-blocked".to_string(),
        error_kind: Some("persistence-blocked".to_string()),
        failed_executable: None,
        exit_code: None,
        stderr: None,
        recoverable: Some(false),
    }
}

/// Typed result for a raw persistence command denied by an `always_deny`
/// host_persistence policy. The raw command did not execute.
fn persistence_denied_tool_result_parts(
    req: &host_persistence::PersistenceRequest,
) -> ToolResultParts {
    ToolResultParts {
        ok: false,
        output: Some(json!({
            "permission": "persistence-denied",
            "decision": "deny",
            "persistenceType": req.kind.as_str(),
            "reason": "Host persistence is set to always deny by the configured policy.",
            "instruction": "Do not retry. The user has set host persistence to always deny.",
        })),
        error: Some("Denied by host_persistence policy (always deny).".to_string()),
        permission: "persistence-denied".to_string(),
        error_kind: Some("persistence-denied".to_string()),
        failed_executable: None,
        exit_code: None,
        stderr: None,
        recoverable: Some(false),
    }
}

/// Typed Phase-5 denial for an agent raw-shell subprocess that attempted to
/// bypass the broker or launch elevated. The command did not execute.
fn agent_subprocess_denial_tool_result_parts(
    denial: &crate::agent_subprocess::ContainmentDenial,
) -> ToolResultParts {
    ToolResultParts {
        ok: false,
        output: Some(json!({
            "permission": "containment-denied",
            "decision": "deny",
            "actionClass": denial.action_class,
            "matchedBoundary": denial.matched_boundary,
            "reason": denial.reason,
            "safeAlternative": denial.safe_alternative,
            "brokerPathAvailable": denial.broker_path_available,
            "retryRawPathPointless": denial.retry_raw_path_pointless,
            "surface": denial.surface.map(|surface| surface.as_str()),
            "instruction": "Do not retry the same raw shell path. Use the safe alternative when one is available.",
        })),
        error: Some(denial.reason.clone()),
        permission: "containment-denied".to_string(),
        error_kind: Some("agent-subprocess-containment".to_string()),
        failed_executable: None,
        exit_code: None,
        stderr: None,
        recoverable: Some(false),
    }
}

fn redirect_tool_result_parts(redirect: &crate::router_redirect::ToolRedirect) -> ToolResultParts {
    ToolResultParts {
        ok: false,
        output: Some(json!({
            "permission": "tool-redirect",
            "decision": "redirect",
            "recoverable": true,
            "matchedCommand": redirect.matched_command,
            "useTool": redirect.use_tool,
            "reason": redirect.reason,
            "example": redirect.example,
            "instruction": format!(
                "Call {} instead of run_command for this request. Re-issue the tool call as {}.",
                redirect.use_tool, redirect.use_tool
            ),
        })),
        error: None,
        permission: "tool-redirect".to_string(),
        error_kind: Some("tool-redirect".to_string()),
        failed_executable: None,
        exit_code: None,
        stderr: None,
        recoverable: Some(true),
    }
}

fn redirect_blocked_tool_result_parts(
    redirect: &crate::router_redirect::ToolRedirect,
) -> ToolResultParts {
    ToolResultParts {
        ok: false,
        output: Some(json!({
            "permission": "tool-redirect",
            "decision": "redirect_blocked",
            "recoverable": true,
            "matchedCommand": redirect.matched_command,
            "useTool": redirect.use_tool,
            "reason": "This command was already redirected in the current tool loop and was repeated unchanged.",
            "instruction": format!(
                "Do not call run_command again for this operation. Call {} instead. Shell fallback requires explicit user approval.",
                redirect.use_tool
            ),
        })),
        error: None,
        permission: "tool-redirect".to_string(),
        error_kind: Some("tool-redirect-blocked".to_string()),
        failed_executable: None,
        exit_code: None,
        stderr: None,
        recoverable: Some(true),
    }
}

fn redirect_reason_code(use_tool: &str) -> &'static str {
    match use_tool {
        "list_directory" => "native-directory-listing",
        "read_file" | "read_file_range" => "native-file-reading",
        "search_files" => "native-text-search",
        _ => "native-tool-equivalent",
    }
}

fn redirect_event_payload(
    command: &str,
    redirect: &crate::router_redirect::ToolRedirect,
    decision: &str,
    metadata: &ToolExecutionMetadata,
) -> Value {
    json!({
        "decision": decision,
        "originalCommand": command,
        "matchedCommand": redirect.matched_command,
        "useTool": redirect.use_tool,
        "reason": redirect.reason,
        "reasonCode": redirect_reason_code(redirect.use_tool),
        "provenance": metadata_origin(metadata).as_str(),
        "taskId": metadata.task_id,
        "requestId": metadata.request_id,
        "toolCallId": metadata.tool_call_id,
        "agentId": metadata.agent_id,
        "mappingSource": "static",
        "timestamp": Local::now().to_rfc3339(),
    })
}

fn emit_redirect_event(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    command: &str,
    redirect: &crate::router_redirect::ToolRedirect,
    decision: &str,
    metadata: &ToolExecutionMetadata,
) -> CommandResult<()> {
    emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::ToolRedirected,
            payload: redirect_event_payload(command, redirect, decision, metadata),
        },
    )
}

fn redirect_candidate_event_payload(
    command: &str,
    candidate: &crate::router_redirect::RejectedRedirectCandidate,
    repeat_count: u32,
    metadata: &ToolExecutionMetadata,
) -> Value {
    json!({
        "originalCommand": command,
        "matchedCommand": candidate.matched_command,
        "reasonCode": candidate.reason_code,
        "argumentShape": candidate.argument_shape,
        "repeatCount": repeat_count,
        "provenance": metadata_origin(metadata).as_str(),
        "taskId": metadata.task_id,
        "requestId": metadata.request_id,
        "toolCallId": metadata.tool_call_id,
        "agentId": metadata.agent_id,
        "mappingSource": "static",
        "timestamp": Local::now().to_rfc3339(),
    })
}

fn emit_rejected_redirect_candidate(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    command: &str,
    candidate: &crate::router_redirect::RejectedRedirectCandidate,
    metadata: &ToolExecutionMetadata,
) -> CommandResult<()> {
    let scope = redirect_candidate_audit_scope(metadata);
    let key = format!(
        "{}|{}",
        crate::agent_subprocess::normalize_command(&candidate.matched_command),
        candidate.argument_shape
    );
    let observation = {
        let state = app.state::<ToolRuntimeState>();
        let mut audit = state
            .redirect_audit
            .lock()
            .map_err(|error| CommandError::ToolFailed(error.to_string()))?;
        audit.observe(&scope, &key)
    };
    if !observation.emit {
        return Ok(());
    }
    emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::ToolRedirectCandidateRejected,
            payload: redirect_candidate_event_payload(
                command,
                candidate,
                observation.repeat_count,
                metadata,
            ),
        },
    )
}

fn agent_subprocess_error_tool_result_parts(
    error: crate::agent_subprocess::AgentSubprocessError,
) -> ToolResultParts {
    match error {
        crate::agent_subprocess::AgentSubprocessError::OsSpawn { cause, .. } => ToolResultParts {
            ok: false,
            output: None,
            error: Some(cause),
            permission: "allowed".to_string(),
            error_kind: Some("os-spawn-failure".to_string()),
            failed_executable: None,
            exit_code: None,
            stderr: None,
            recoverable: Some(false),
        },
        crate::agent_subprocess::AgentSubprocessError::Runtime(message) => ToolResultParts {
            ok: false,
            output: None,
            error: Some(message),
            permission: "allowed".to_string(),
            error_kind: Some("os-runtime-failure".to_string()),
            failed_executable: None,
            exit_code: None,
            stderr: None,
            recoverable: Some(false),
        },
    }
}

enum RunCommandError {
    AgentSubprocess(crate::agent_subprocess::AgentSubprocessError),
    Flint(crate::flint::FlintError),
}

impl From<crate::agent_subprocess::AgentSubprocessError> for RunCommandError {
    fn from(error: crate::agent_subprocess::AgentSubprocessError) -> Self {
        Self::AgentSubprocess(error)
    }
}

fn flint_error_tool_result_parts(
    error: crate::flint::FlintError,
    vault: &crate::secret_vault::SecretVault,
) -> ToolResultParts {
    use crate::flint::FlintErrorCode;

    let (permission, decision, error_kind, recoverable) = match error.code {
        FlintErrorCode::ParseFailed | FlintErrorCode::UnsupportedConstruct => (
            "repair-required",
            "repair_required",
            "flint-parse-rejected",
            true,
        ),
        FlintErrorCode::ExpansionFailed => (
            "repair-required",
            "repair_required",
            "flint-expansion-failed",
            true,
        ),
        FlintErrorCode::PolicyDenied => (
            "policy-denied",
            "deny",
            "flint-policy-denied",
            false,
        ),
        FlintErrorCode::IoDenied => (
            "containment-denied",
            "deny",
            "flint-io-denied",
            error.retryable,
        ),
        FlintErrorCode::CapabilityDenied => (
            "capability-denied",
            "deny",
            "flint-capability-denied",
            error.retryable,
        ),
        FlintErrorCode::ExecutionFailed => (
            "allowed",
            "execution_failed",
            "flint-execution-failed",
            error.retryable,
        ),
    };
    let message = error.to_string();
    let safe_message = crate::secret_sanitizer::commit(&message, vault)
        .map(|outcome| outcome.text)
        .unwrap_or_else(|_| crate::secret_sanitizer::redact_detected(&message));
    let safe_message = sanitize_content(&safe_message);
    let mut output = json!({
        "permission": permission,
        "decision": decision,
        "status": "not_completed",
        "runtime": "flint",
        "code": error.code,
        "message": error.message,
        "offset": error.offset,
        "construct": error.construct,
        "retryable": error.retryable,
    });
    if crate::secret_sanitizer::commit_json_value(&mut output, vault).is_err() {
        crate::secret_sanitizer::redact_detected_json_value(&mut output);
    }
    sanitize_json_value(&mut output);
    ToolResultParts {
        ok: false,
        output: Some(output),
        error: Some(safe_message),
        permission: permission.to_string(),
        error_kind: Some(error_kind.to_string()),
        failed_executable: None,
        exit_code: None,
        stderr: None,
        recoverable: Some(recoverable),
    }
}

/// Build the typed tool result returned to the model when a call is not
/// approved. The original `tool_call_id` is preserved by the caller.
fn denied_tool_result_parts(
    decision: ToolPermissionDecision,
    action_class: &str,
    reason: &str,
    context: Option<&str>,
) -> ToolResultParts {
    let permission = match decision {
        ToolPermissionDecision::Timeout => "permission_timeout",
        ToolPermissionDecision::Cancelled => "permission_cancelled",
        _ => "denied",
    };
    let error_string = match context {
        Some(ctx) if !ctx.is_empty() => format!("{reason} User context: {ctx}"),
        _ => reason.to_string(),
    };

    ToolResultParts {
        ok: false,
        output: Some(json!({
            "permission": permission,
            "decision": decision.as_str(),
            "actionClass": action_class,
            "reason": reason,
            "context": context,
            "instruction": match context {
                Some(ctx) if !ctx.trim().is_empty() =>
                    "The user did not approve this action and attached an instruction in the context field. That instruction is authoritative: follow it exactly, even if it says to stop calling tools or to respond in text only.".to_string(),
                _ => "The user did not approve this action. Do not retry the same tool call unless the user explicitly grants permission.".to_string(),
            },
        })),
        error: Some(error_string),
        permission: permission.to_string(),
        error_kind: Some("permission-denied".to_string()),
        failed_executable: None,
        exit_code: None,
        stderr: None,
        recoverable: Some(false),
    }
}

fn tool_result_parts_from_run_tool_result(
    tool_name: &str,
    result: Result<Value, String>,
    vault: &crate::secret_vault::SecretVault,
) -> ToolResultParts {
    match result {
        Ok(output_val) => {
            // F3 Tier-2 source boundary, model-facing bucket: vault-only. Real
            // secrets become opaque, reversible `{{secret:ref-...}}` handles
            // (rehydrated at the authorized write boundary), so the model sees
            // otherwise-exact text it can safely edit and write back. The lossy
            // display redaction (`sanitize_content` keyword/URL pass) is
            // deliberately NOT applied here: `[REDACTED_*]` tokens are not
            // reversible, and a read→edit→write round-trip would persist them to
            // disk. Display/log/evidence sinks apply the lossy pass at projection
            // time instead (observations, execution events, previews, timelines).
            let mut output = output_val;
            if crate::secret_sanitizer::commit_json_value(&mut output, vault).is_err() {
                crate::secret_sanitizer::redact_detected_json_value(&mut output);
            }
            if tool_name == "validate_project"
                && output.get("status").and_then(Value::as_str) != Some("passed")
            {
                let mandatory = output
                    .get("mandatoryFailures")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                return ToolResultParts {
                    ok: false,
                    output: Some(output),
                    error: Some(if mandatory.is_empty() {
                        "Project validation is blocked or has no applicable commands.".to_string()
                    } else {
                        format!(
                            "Mandatory validation failed: {}",
                            serde_json::to_string(&mandatory).unwrap_or_default()
                        )
                    }),
                    permission: "allowed".to_string(),
                    error_kind: Some("validation_failed".to_string()),
                    failed_executable: None,
                    exit_code: None,
                    stderr: None,
                    recoverable: Some(true),
                };
            }
            if tool_name == "run_command" {
                if let Some(classification) = classify_command_failure(&output) {
                    // `classification` fields are extracted from the already
                    // vaulted `output`, so they carry no raw secrets.
                    let error = classification
                        .stderr
                        .clone()
                        .filter(|stderr| !stderr.trim().is_empty())
                        .or_else(|| {
                            Some(match classification.exit_code {
                                Some(code) => format!("Command failed with exit code {code}."),
                                None => "Command failed without an exit code.".to_string(),
                            })
                        });
                    return ToolResultParts {
                        ok: false,
                        output: Some(output),
                        error,
                        permission: "allowed".to_string(),
                        error_kind: Some(classification.error_kind),
                        failed_executable: classification.failed_executable,
                        exit_code: classification.exit_code,
                        stderr: classification.stderr,
                        recoverable: Some(classification.recoverable),
                    };
                }
            }
            ToolResultParts {
                ok: true,
                output: Some(output),
                error: None,
                permission: "allowed".to_string(),
                error_kind: None,
                failed_executable: None,
                exit_code: None,
                stderr: None,
                recoverable: None,
            }
        }
        Err(error_msg) => {
            // Tool error text can echo a secret (e.g. a failing command line).
            // Model-facing bucket: vault-only, same as the Ok branch. Display
            // sinks apply the lossy redaction on their own projections.
            let safe = crate::secret_sanitizer::commit(&error_msg, vault)
                .map(|outcome| outcome.text)
                .unwrap_or_else(|_| crate::secret_sanitizer::redact_detected(&error_msg));
            let typed_payload = crate::tool_loop::typed_error_payload(&safe);
            let error_kind = typed_payload
                .as_ref()
                .and_then(|payload| payload.get("code"))
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let recoverable = typed_payload
                .as_ref()
                .and_then(|payload| payload.get("retryable"))
                .and_then(Value::as_bool);
            ToolResultParts {
                ok: false,
                output: None,
                error: Some(safe),
                permission: "allowed".to_string(),
                error_kind,
                failed_executable: None,
                exit_code: None,
                stderr: None,
                recoverable,
            }
        }
    }
}

async fn run_tool(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    browser: Option<&BrowserControllerState>,
    tool_name: &str,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    // F3 Tier-2 write-back: rehydrate known secret handles to their raw values at
    // the authorized write boundary so the model can edit around a handle and the
    // real value is restored to disk. Unknown/malformed handles are left verbatim.
    let rehydrated_write_args;
    let args = if matches!(tool_name, "write_file" | "write_file_chunked" | "edit_file" | "apply_patch") {
        rehydrated_write_args = rehydrate_write_args(app, args);
        &rehydrated_write_args
    } else {
        args
    };
    if matches!(tool_name, "write_file" | "write_file_chunked" | "edit_file") {
        if let Some(result) = code_mode_file_tool_override(app, paths, tool_name, args, metadata)? {
            return Ok(result);
        }
    }
    if tool_name.starts_with(crate::mcp::MCP_TOOL_PREFIX) {
        return crate::mcp::call_tool(app, tool_name, args).await;
    }
    match tool_name {
        "cave_tools_search" => cave_tools_search(args),
        "git_status" => git_status(app, paths, metadata),
        "git_diff" => git_diff(app, paths, args, metadata),
        "git_branches" => git_branches(app, paths, metadata),
        "read_file" => read_file(app, paths, args, metadata),
        "read_file_range" => read_file_range(app, paths, args, metadata),
        "multi_range_read" => multi_range_read(app, paths, args, metadata),
        "context_search" => context_search(app, paths, args, metadata),
        "read_around_match" => read_around_match(app, paths, args, metadata),
        "write_file" => {
            let result = write_file(paths, args, false, metadata)?;
            reopen_verified_tasks_after_file_mutation(app, paths, args);
            Ok(result)
        }
        "write_file_chunked" => {
            let result = write_file(paths, args, true, metadata)?;
            reopen_verified_tasks_after_file_mutation(app, paths, args);
            Ok(result)
        }
        "edit_file" => {
            let result = edit_file_with_metadata(paths, args, metadata)?;
            reopen_verified_tasks_after_file_mutation(app, paths, args);
            Ok(result)
        }
        "apply_patch" => {
            let result = apply_patch_tool(paths, args, metadata)?;
            reopen_verified_tasks_after_file_mutation(app, paths, args);
            Ok(result)
        }
        "list_directory" => list_directory(args),
        "search_files" => search_files(app, paths, args, metadata),
        "search_large_file" => search_large_file_inner(app, paths, args, metadata).await,
        "read_large_file_range" => read_large_file_range_inner(app, paths, args, metadata).await,
        "read_json" => read_json(args),
        "validate_project" => validate_project_tool(paths, args, metadata).await,
        "runtime_doctor_report" => Ok(crate::tool_loop::runtime_doctor_report(
            paths,
            &tool_loop_session_key(metadata),
        )),
        "task_board_status" => task_board_status(paths, args),
        "plan_transitions_batch" => plan_transitions_batch(app, paths, args),
        "read_task_observations" => read_task_observations(paths, args, metadata),
        "knowledge_search" => {
            crate::knowledge::tool_search(paths, args, tool_session_id(args, metadata))
        }
        "knowledge_query" => {
            crate::knowledge::tool_query(paths, args, tool_session_id(args, metadata))
        }
        "knowledge_write" => {
            crate::knowledge::tool_write(app, paths, args, tool_session_id(args, metadata))
        }
        "knowledge_get_registry" => crate::knowledge::tool_get_registry(paths),
        "browser_navigate" | "browser_scrape" | "browser_search" | "browser_screenshot"
        | "browser_snapshot" | "browser_eval" | "browser_click" | "browser_fill" | "browser_select"
        | "browser_scroll" | "browser_press_key" | "browser_wait_for" => {
            let browser = browser.ok_or_else(|| {
                "Browser Controller state unavailable for browser tool execution".to_string()
            })?;
            crate::browser_controller::execute_browser_tool(
                app, paths, browser, tool_name, args, metadata,
            )
            .await
        }
        "debug_attach" | "debug_dom" | "debug_console" | "debug_network" | "debug_screenshot"
        | "debug_eval" | "debug_drive" | "debug_detach" => {
            let browser = browser.ok_or_else(|| {
                "Browser Controller state unavailable for debug bridge tool execution".to_string()
            })?;
            crate::browser_controller::execute_debug_tool(
                app, paths, browser, tool_name, args, metadata,
            )
            .await
        }
        "echo_test" => Ok(json!({ "echo": args })),
        "plan_task_update" => {
            let completes_task = args.get("status").and_then(Value::as_str) == Some("done")
                || args
                    .get("updates")
                    .and_then(Value::as_array)
                    .is_some_and(|updates| {
                        updates.iter().any(|update| {
                            update.get("status").and_then(Value::as_str) == Some("done")
                        })
                    });
            if completes_task {
                crate::tool_loop::ensure_mandatory_validation_current(
                    paths,
                    &metadata_working_root(paths, metadata),
                )
                .map_err(|error| error.to_string())?;
            }
            plan_task_update(app, paths, args)
        }
        "watch_file" | "watch_directory" | "run_process_check" | "http_request" => Ok(
            json!({ "registered": true, "tool": tool_name, "available": "deferred-to-later-chunk" }),
        ),
        "brave_search" => crate::brave_search::execute_brave_search(args).await,
        "duckduckgo_search" => crate::duckduckgo_search::execute_duckduckgo_search(args),
        "tavily_search" => crate::tavily::execute_tavily_search(args).await,
        _ => Err(format!("No executor implemented for {tool_name}")),
    }
}

fn code_mode_root(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    metadata: &ToolExecutionMetadata,
) -> Result<PathBuf, String> {
    if metadata.working_root.is_some() {
        return Ok(metadata_working_root(paths, metadata));
    }
    let state = app.state::<crate::code_mode::CodeModeState>();
    crate::code_mode::current_root(paths, &state)
        .map_err(|error| {
            format!(
                "resolve code mode workspace root: {}",
                command_error_message(error)
            )
        })?
        .ok_or_else(|| "workspace root not selected".to_string())
}

fn code_mode_file_tool_override(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    tool_name: &str,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Result<Option<Value>, String> {
    let code_mode = metadata.interaction_mode.as_deref() == Some("code");
    let agentic_task_id = (!code_mode)
        .then(|| metadata.task_id.as_deref())
        .flatten()
        .map(str::trim)
        .filter(|task_id| !task_id.is_empty());
    if !code_mode && agentic_task_id.is_none() {
        return Ok(None);
    }
    let state = app.state::<crate::code_mode::CodeModeState>();
    let root = if code_mode {
        if metadata.working_root.is_some() {
            metadata_working_root(paths, metadata)
        } else {
            let Some(root) = crate::code_mode::current_root(paths, &state)
                .map_err(command_error_message)?
            else {
                return Ok(None);
            };
            root
        }
    } else {
        metadata_working_root(paths, metadata)
    };
    let raw_path = string_arg(args, "path")?;
    let target = match crate::code_mode::path_inside_root(&root, &raw_path) {
        Ok(target) => target,
        Err(_) => return Ok(None),
    };
    let old_content = fs::read_to_string(&target).unwrap_or_default();
    let policy = if code_mode {
        crate::code_mode::current_edit_policy(&state)
    } else {
        crate::code_mode::EditPolicy::Ledger
    };
    let proposed = proposed_workspace_content(
        tool_name,
        args,
        &target,
        &old_content,
        &state,
        policy,
    )?;
    match policy {
        crate::code_mode::EditPolicy::Staging => {
            let diff = crate::code_mode::register_pending_diff_for_target(
                app,
                paths,
                &state,
                &root,
                &target,
                proposed,
                metadata
                    .host_message_id
                    .clone()
                    .or_else(|| metadata.request_id.clone()),
            )
            .map_err(command_error_message)?;
            Ok(Some(json!({
                "staged": true,
                "path": diff.path,
                "added": diff.added,
                "removed": diff.removed,
                "note": "Edit staged. It applies only after user acceptance."
            })))
        }
        crate::code_mode::EditPolicy::Ledger => {
            let provenance = agentic_task_id
                .map(str::to_string)
                .or_else(|| metadata.host_message_id.clone())
                .or_else(|| metadata.request_id.clone());
            let applied = crate::code_mode::apply_workspace_edit(
                app,
                paths,
                &state,
                &root,
                &target,
                proposed,
                provenance,
            )
            .map_err(command_error_message)?;
            Ok(Some(json!({
                "path": applied.path,
                "bytesWritten": fs::metadata(&target).map(|metadata| metadata.len()).unwrap_or(0),
                "applied": true,
                "snapshotPath": applied.snapshot_path,
                "added": applied.added,
                "removed": applied.removed,
                "existed": applied.existed,
                "note": "Edit applied with undo tracking."
            })))
        }
    }
}

fn proposed_workspace_content(
    tool_name: &str,
    args: &BTreeMap<String, Value>,
    target: &Path,
    old_content: &str,
    state: &crate::code_mode::CodeModeState,
    policy: crate::code_mode::EditPolicy,
) -> Result<String, String> {
    match tool_name {
        "write_file" => string_arg(args, "content"),
        "write_file_chunked" => {
            let chunk = string_arg(args, "content")?;
            let mode = string_arg(args, "mode")?;
            if policy == crate::code_mode::EditPolicy::Staging {
                let key = target.to_string_lossy().to_string();
                return crate::code_mode::assemble_staged_chunk(
                    state,
                    &key,
                    old_content,
                    &mode,
                    &chunk,
                )
                .map_err(command_error_message);
            }
            match mode.as_str() {
                "start" => Ok(chunk),
                "append" | "finish" => Ok(format!("{old_content}{chunk}")),
                other => Err(format!("write_file_chunked: unsupported mode {other}")),
            }
        }
        "edit_file" => {
            let old_string = string_arg(args, "old_string")?;
            let new_string = string_arg(args, "new_string")?;
            let expected_base = args
                .get("expectedBase")
                .or_else(|| args.get("expected_base"))
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .map_err(|error| format!("invalid expectedBase: {error}"))?;
            let occurrence = args
                .get("occurrence")
                .and_then(Value::as_u64)
                .map(|value| value as usize);
            crate::tool_loop::proposed_patch_text(
                target,
                old_content,
                expected_base,
                vec![crate::tool_loop::PatchHunk {
                    old_text: old_string,
                    new_text: new_string,
                    occurrence,
                }],
            )
            .map_err(|error| error.to_string())
        }
        _ => Ok(old_content.to_string()),
    }
}

fn command_error_message(error: CommandError) -> String {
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
        | CommandError::TaskBoardFailed(message)
        | CommandError::SubagentExecutionUnavailable(message)
        | CommandError::LegacyDelegatedUnsupported(message)
        | CommandError::CompactFailed(message)
        | CommandError::SessionFailed(message)
        | CommandError::SlashCommandFailed(message)
        | CommandError::BootFailed(message)
        | CommandError::BootstrapFailed(message)
        | CommandError::PreferencesFailed(message)
        | CommandError::KnowledgeFailed(message)
        | CommandError::PulseFailed(message)
        | CommandError::SubAgentFailed(message)
        | CommandError::BrowserFailed(message)
        | CommandError::ConsoleFailed(message)
        | CommandError::MessagingFailed(message)
        | CommandError::DataPortabilityFailed(message)
        | CommandError::SecretVaultFailed(message)
        | CommandError::SecretSessionFailed(message)
        | CommandError::LogsFailed(message)
        | CommandError::ParserProfileFailed(message)
        | CommandError::SoulRegistryFailed(message)
        | CommandError::SkillFailed(message)
        | CommandError::McpFailed(message) => message,
    }
}

fn git_status(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    let root = code_mode_root(app, paths, metadata)?;
    let status = crate::code_mode::git_status_for_root(&root).map_err(command_error_message)?;
    crate::code_mode::emit_code_mode_event(
        app,
        paths,
        "codeModeGitStatus",
        json!({ "gitStatus": status }),
    )
    .map_err(|error| {
        format!(
            "emit code mode git status event: {}",
            command_error_message(error)
        )
    })?;
    Ok(json!(status))
}

fn git_diff_scope_from_args(
    args: &BTreeMap<String, Value>,
) -> Result<crate::code_mode::GitDiffScope, String> {
    let scope_object = args.get("scope").and_then(Value::as_object);
    let scope_kind = scope_object
        .and_then(|object| object.get("kind").or_else(|| object.get("scopeKind")))
        .or_else(|| args.get("kind"))
        .or_else(|| args.get("scopeKind"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("all");
    let path = scope_object
        .and_then(|object| object.get("path"))
        .or_else(|| args.get("path"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string);

    match scope_kind {
        "all" => Ok(crate::code_mode::GitDiffScope::All),
        "file" => Ok(crate::code_mode::GitDiffScope::File {
            path: path
                .ok_or_else(|| "git_diff path is required when scopeKind is file".to_string())?,
        }),
        "folder" => Ok(crate::code_mode::GitDiffScope::Folder {
            path: path
                .ok_or_else(|| "git_diff path is required when scopeKind is folder".to_string())?,
        }),
        other => Err(format!(
            "git_diff scopeKind must be one of all, file, or folder; got '{other}'"
        )),
    }
}

fn git_diff(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    let root = code_mode_root(app, paths, metadata)?;
    let scope = git_diff_scope_from_args(args)?;
    let diff =
        crate::code_mode::git_diff_for_scope(&root, &scope).map_err(command_error_message)?;
    crate::code_mode::emit_code_mode_event(
        app,
        paths,
        "codeModeGitDiff",
        json!({ "gitDiff": diff }),
    )
    .map_err(|error| {
        format!(
            "emit code mode git diff event: {}",
            command_error_message(error)
        )
    })?;
    Ok(json!(diff))
}

fn git_branches(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    let root = code_mode_root(app, paths, metadata)?;
    let branches = crate::code_mode::git_branches_for_root(&root).map_err(command_error_message)?;
    crate::code_mode::emit_code_mode_event(
        app,
        paths,
        "codeModeGitBranches",
        json!({ "gitBranches": branches }),
    )
    .map_err(|error| {
        format!(
            "emit code mode git branches event: {}",
            command_error_message(error)
        )
    })?;
    Ok(json!(branches))
}

fn cave_tools_search(args: &BTreeMap<String, Value>) -> Result<Value, String> {
    let family = args
        .get("family")
        .or_else(|| args.get("familyName"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            "family is required and must be one of: browser, debug, web_search".to_string()
        })?;
    let names = cave_tool_family_names(family).ok_or_else(|| {
        format!("unknown tool family '{family}'; expected browser, debug, or web_search")
    })?;
    let tools = names
        .iter()
        .map(|name| tool_definition(name))
        .collect::<Vec<_>>();
    Ok(json!({
        "family": family,
        "toolNames": names,
        "tools": tools,
        "scope": "cave_tools_search exposes schemas only for the current inference run by mutating the in-memory allowed_tools list. It must never write config/*.json and must never touch permissions.rs, autonomous.rs, tool_permission_gate.rs, protected_boundary.rs, or protected_policy.rs.",
    }))
}

fn ensure_scoped_tool_allowed(
    call: &NormalizedToolCall,
    metadata: &ToolExecutionMetadata,
) -> Result<(), String> {
    let Some(allowed_tools) = metadata.allowed_tools.as_ref() else {
        return Ok(());
    };
    if allowed_tools.iter().any(|tool| tool == &call.name) {
        return Ok(());
    }
    Err(format!(
        "Tool '{}' is outside the active worker scope.",
        call.name
    ))
}

fn ensure_active_binding_scope(
    board_state: Option<&TaskBoardState>,
    metadata: &ToolExecutionMetadata,
) -> Result<(), String> {
    if !metadata.require_active_binding {
        return Ok(());
    }
    let board_state = board_state
        .ok_or_else(|| "Worker tool call requires a task binding registry.".to_string())?;
    let task_id = metadata
        .task_id
        .as_deref()
        .map(str::trim)
        .filter(|task_id| !task_id.is_empty())
        .ok_or_else(|| "Worker tool call requires task_id metadata.".to_string())?;
    let agent_id = metadata
        .agent_id
        .as_deref()
        .map(normalize_agent)
        .filter(|agent_id| !agent_id.is_empty())
        .ok_or_else(|| "Worker tool call requires agent_id metadata.".to_string())?;
    let expected_binding_id = format!("{agent_id}:{task_id}");
    if metadata.binding_id.as_deref() != Some(expected_binding_id.as_str()) {
        return Err("Worker tool call binding_id does not match task/agent metadata.".to_string());
    }
    if held_binding(board_state, &agent_id).as_deref() != Some(task_id) {
        return Err(format!(
            "Worker '{agent_id}' does not hold an active binding for task '{task_id}'."
        ));
    }
    if task_bound(board_state, task_id).as_deref() != Some(agent_id.as_str()) {
        return Err(format!(
            "Task '{task_id}' is not actively bound to worker '{agent_id}'."
        ));
    }
    Ok(())
}

pub(crate) fn collect_tool_calls(
    input: CollectToolCallsInput,
) -> CommandResult<CollectToolCallsResult> {
    let native_allowed = input.tools_enabled
        && matches!(
            input.model_tool_transport_policy,
            ToolTransportPolicy::Native
                | ToolTransportPolicy::NativeOrEnvelope
                | ToolTransportPolicy::Unknown
        );
    let envelope_allowed = input.tools_enabled
        && matches!(
            input.model_tool_transport_policy,
            ToolTransportPolicy::TextEnvelope
                | ToolTransportPolicy::NativeOrEnvelope
                | ToolTransportPolicy::Unknown
        )
        && !input.responses_path;
    let envelope_detected = input.assistant_content_this_turn.contains(OPEN_PREFIX)
        || input.assistant_content_this_turn.contains(CLOSE_PREFIX);
    let failed_tool_intent = if input.tools_enabled
        && input.native_tool_calls.is_empty()
        && input.repair_failed_tool_intent
        && !input.responses_path
    {
        detect_failed_tool_intent_expression(&input.assistant_content_this_turn)
    } else {
        None
    };
    let mut diagnostics = ToolTransportDiagnostics {
        selected_policy: input.model_tool_transport_policy.clone(),
        nonce_present: input
            .current_tool_nonce
            .as_deref()
            .is_some_and(|nonce| !nonce.is_empty()),
        nonce_prefix: input
            .current_tool_nonce
            .as_deref()
            .filter(|nonce| !nonce.is_empty())
            .map(|nonce| nonce.chars().take(8).collect()),
        native_tool_call_count: input.native_tool_calls.len(),
        text_envelope_detected: envelope_detected,
        text_envelope_valid: false,
        envelope_parse_failure_reason: None,
        normalized_tool_names: Vec::new(),
        rejected_pseudo_call_text_detected: failed_tool_intent.is_some(),
        rejected_pseudo_call_prefix: failed_tool_intent
            .as_ref()
            .map(|(expression, _)| expression.chars().take(160).collect()),
        arbitration_result: "none".to_string(),
        native_won_over_envelope: false,
        envelope_suppressed_from_display: false,
        warnings: Vec::new(),
    };
    if !input.tools_enabled {
        return Ok(CollectToolCallsResult {
            tool_calls: Vec::new(),
            source: "none".to_string(),
            diagnostics,
            format_error: None,
            corrective_feedback: None,
        });
    }
    if !input.native_tool_calls.is_empty() && native_allowed {
        let normalized = match normalize_native(input.native_tool_calls) {
            Ok(normalized) => normalized,
            Err(error) => {
                diagnostics.envelope_parse_failure_reason = Some(error.reason.clone());
                diagnostics.arbitration_result = "none".to_string();
                return Ok(CollectToolCallsResult {
                    tool_calls: Vec::new(),
                    source: "none".to_string(),
                    diagnostics,
                    corrective_feedback: Some(build_tool_format_correction(&error)),
                    format_error: Some(error),
                });
            }
        };
        diagnostics.normalized_tool_names =
            normalized.iter().map(|call| call.name.clone()).collect();
        diagnostics.arbitration_result = "native".to_string();
        diagnostics.native_won_over_envelope = envelope_detected;
        diagnostics.envelope_suppressed_from_display = envelope_detected;
        return Ok(CollectToolCallsResult {
            tool_calls: normalized,
            source: "native".to_string(),
            diagnostics,
            format_error: None,
            corrective_feedback: None,
        });
    }
    if envelope_allowed {
        match parse_envelope(
            &input.assistant_content_this_turn,
            input.current_tool_nonce.as_deref().unwrap_or(""),
        ) {
            Ok(calls) => {
                diagnostics.text_envelope_valid = true;
                diagnostics.normalized_tool_names =
                    calls.iter().map(|call| call.name.clone()).collect();
                diagnostics.arbitration_result = "text-envelope".to_string();
                diagnostics.envelope_suppressed_from_display = true;
                return Ok(CollectToolCallsResult {
                    tool_calls: calls,
                    source: "text-envelope".to_string(),
                    diagnostics,
                    format_error: None,
                    corrective_feedback: None,
                });
            }
            Err(error) if envelope_detected => {
                diagnostics.envelope_parse_failure_reason = Some(error.reason.clone());
                let feedback = build_tool_format_correction(&error);
                return Ok(CollectToolCallsResult {
                    tool_calls: Vec::new(),
                    source: "none".to_string(),
                    diagnostics,
                    format_error: Some(error),
                    corrective_feedback: Some(feedback),
                });
            }
            Err(_) => {}
        }
    }
    // Transport repair (CommandCode-style "repair and proceed"): the model emitted
    // a tool call as a tag-wrapped JSON object in its visible content instead of a
    // native tool_calls entry. Lift it into the native path so it is normalized,
    // input-repaired, and EXECUTED rather than rejected — open models tend to
    // repeat a rejected malformed call rather than correct it. A valid native call
    // or envelope already returned above, so this only runs as a fallback.
    if native_allowed && input.native_tool_calls.is_empty() {
        if let Some(repaired) = detect_tag_wrapped_native_call(&input.assistant_content_this_turn) {
            match normalize_native(vec![repaired]) {
                Ok(normalized) => {
                    diagnostics.normalized_tool_names =
                        normalized.iter().map(|call| call.name.clone()).collect();
                    diagnostics.arbitration_result = "native-repaired".to_string();
                    diagnostics.warnings.push(
                        "Lifted a tag-wrapped tool call (e.g. <tool_code>) from visible content \
                         into the native transport and executed it; the model should emit native \
                         tool_calls."
                            .to_string(),
                    );
                    return Ok(CollectToolCallsResult {
                        tool_calls: normalized,
                        source: "native".to_string(),
                        diagnostics,
                        format_error: None,
                        corrective_feedback: None,
                    });
                }
                Err(error) => {
                    // Tag-wrapped call found but its arguments could not be
                    // normalized/repaired against the schema: fall into the same
                    // corrective-rejection path as a malformed native call.
                    diagnostics.envelope_parse_failure_reason = Some(error.reason.clone());
                    let feedback = build_tool_format_correction(&error);
                    return Ok(CollectToolCallsResult {
                        tool_calls: Vec::new(),
                        source: "none".to_string(),
                        diagnostics,
                        format_error: Some(error),
                        corrective_feedback: Some(feedback),
                    });
                }
            }
        }
    }
    match crate::tool_call_pipeline::evaluate_inline_tool_call(
        "tool-collection",
        "tool-collection",
        &input.assistant_content_this_turn,
    ) {
        crate::tool_call_pipeline::CandidatePipelineOutcome::Final(_, mut call) => {
            if let Err(error) = validate_or_repair_call(&mut call) {
                diagnostics.envelope_parse_failure_reason = Some(error.reason.clone());
                return Ok(CollectToolCallsResult {
                    tool_calls: Vec::new(),
                    source: "none".to_string(),
                    diagnostics,
                    format_error: Some(error.clone()),
                    corrective_feedback: Some(build_tool_format_correction(&error)),
                });
            }
            diagnostics.normalized_tool_names = vec![call.name.clone()];
            diagnostics.arbitration_result = "inline-canonical".to_string();
            diagnostics.envelope_suppressed_from_display = true;
            return Ok(CollectToolCallsResult {
                tool_calls: vec![call],
                source: "text-envelope".to_string(),
                diagnostics,
                format_error: None,
                corrective_feedback: None,
            });
        }
        crate::tool_call_pipeline::CandidatePipelineOutcome::Malformed(malformed, correction) => {
            let error = format_error(&malformed.reason_code, &malformed.message, None);
            diagnostics.envelope_parse_failure_reason = Some(malformed.reason_code);
            diagnostics.warnings.push(format!(
                "StructuredCorrection requested for malformed tool-call candidate(s): {}.",
                correction.candidate_ids.join(", ")
            ));
            return Ok(CollectToolCallsResult {
                tool_calls: Vec::new(),
                source: "none".to_string(),
                diagnostics,
                format_error: Some(error.clone()),
                corrective_feedback: Some(build_tool_format_correction(&error)),
            });
        }
        crate::tool_call_pipeline::CandidatePipelineOutcome::None => {}
    }
    if let Some((expression, tool_name)) = failed_tool_intent {
        let schema = registry()
            .into_iter()
            .find(|tool| tool.name == tool_name)
            .map(|tool| tool.input_schema);
        let error = ToolFormatError {
            reason: "pseudo_tool_call_prose".to_string(),
            message: format!("Prose function-call text for '{tool_name}' is not executable. Use native tool_calls when available, or emit the nonce-bound Code Dweller envelope exactly."),
            expected_envelope: expected_envelope_shape(
                input.current_tool_nonce.as_deref().unwrap_or("{nonce}"),
            ),
            tool_name: Some(tool_name.clone()),
            expected_schema: schema,
            retry_instruction: "If tool use is still needed, retry using native tool_calls or the corrected nonce envelope only. Do not write prose function calls. Otherwise answer normally without tool metadata.".to_string(),
        };
        diagnostics.rejected_pseudo_call_text_detected = true;
        diagnostics.rejected_pseudo_call_prefix = Some(expression.chars().take(160).collect());
        diagnostics.normalized_tool_names = vec![tool_name];
        diagnostics
            .warnings
            .push("Top-level prose tool-call expression was rejected; prose function calls are not executable.".to_string());
        return Ok(CollectToolCallsResult {
            tool_calls: Vec::new(),
            source: "none".to_string(),
            diagnostics,
            corrective_feedback: Some(build_tool_format_correction(&error)),
            format_error: Some(error),
        });
    }
    Ok(CollectToolCallsResult {
        tool_calls: Vec::new(),
        source: "none".to_string(),
        diagnostics,
        format_error: None,
        corrective_feedback: None,
    })
}

pub(crate) fn transport_policy_allows_native(policy: &ToolTransportPolicy) -> bool {
    matches!(
        policy,
        ToolTransportPolicy::Native
            | ToolTransportPolicy::NativeOrEnvelope
            | ToolTransportPolicy::Unknown
    )
}

pub(crate) fn transport_policy_allows_envelope(policy: &ToolTransportPolicy) -> bool {
    matches!(
        policy,
        ToolTransportPolicy::TextEnvelope
            | ToolTransportPolicy::NativeOrEnvelope
            | ToolTransportPolicy::Unknown
    )
}

pub(crate) fn build_tool_transport_instructions(
    nonce: &str,
    policy: &ToolTransportPolicy,
    allowed_tools: &[String],
) -> String {
    let allowed = if allowed_tools.is_empty() {
        registry()
            .into_iter()
            .map(|tool| tool.name)
            .collect::<Vec<_>>()
            .join(", ")
    } else {
        allowed_tools.join(", ")
    };
    let native_note = if transport_policy_allows_native(policy) {
        "Prefer native function/tool calls when the provider supports them."
    } else {
        "Do not use native function/tool calls for this turn."
    };
    format!(
        "Tool transport for this assistant turn:\n\
         - Allowed tools: {allowed}\n\
         - {native_note}\n\
         - If you cannot emit a native tool call and tool use is required, emit exactly one strict text envelope and no surrounding prose.\n\
         - The envelope nonce is: {nonce}\n\
         - Envelope format:\n\
         {OPEN_PREFIX}{nonce}>>>\n\
         [{{\"name\":\"tool_name\",\"arguments\":{{\"key\":\"value\"}}}}]\n\
         {CLOSE_PREFIX}{nonce}>>>\n\
         - If no tool is needed, answer normally without an envelope."
    )
}

fn normalize_native(
    calls: Vec<NativeToolCallInput>,
) -> Result<Vec<NormalizedToolCall>, ToolFormatError> {
    let mut normalized = Vec::new();
    for (index, call) in calls.into_iter().enumerate() {
        let name = call
            .function
            .as_ref()
            .and_then(|function| function.name.as_deref())
            .unwrap_or("")
            .trim();
        if name.is_empty() {
            return Err(format_error(
                "native_missing_name",
                "Native tool call was missing function.name.",
                None,
            ));
        }
        let raw_arguments = call
            .function
            .as_ref()
            .and_then(|function| function.arguments.as_deref())
            .unwrap_or("{}");
        let parsed = parse_argument_object(raw_arguments).map_err(|message| {
            format_error(
                "native_invalid_json",
                &format!("Native tool call '{name}' had invalid JSON arguments: {message}"),
                Some(name),
            )
        })?;
        let mut normalized_call = NormalizedToolCall {
            id: call
                .id
                .unwrap_or_else(|| format!("native-tool-call-{index}")),
            name: name.to_string(),
            arguments: parsed,
            source: ToolTransportSource::Native,
            raw: None,
            repair: None,
        };
        validate_or_repair_call(&mut normalized_call)?;
        normalized.push(normalized_call);
    }
    Ok(normalized)
}

fn parse_envelope(content: &str, nonce: &str) -> Result<Vec<NormalizedToolCall>, ToolFormatError> {
    if !content.contains(OPEN_PREFIX) && !content.contains(CLOSE_PREFIX) {
        return Err(format_error("none", "No envelope present.", None));
    }
    if nonce.is_empty() {
        return Err(format_error(
            "missing_nonce",
            "Tool-call envelope was present but this turn has no nonce.",
            None,
        ));
    }
    let lines = content
        .replace("\r\n", "\n")
        .split('\n')
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    let open = format!("{OPEN_PREFIX}{nonce}>>>");
    let close = format!("{CLOSE_PREFIX}{nonce}>>>");
    let open_matches = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.trim() == open)
        .map(|(i, _)| i)
        .collect::<Vec<_>>();
    let any_open = lines
        .iter()
        .any(|line| line.trim().starts_with(OPEN_PREFIX));
    if open_matches.is_empty() && any_open {
        return Err(format_error(
            "stale_nonce",
            "Tool-call envelope used a stale or incorrect nonce.",
            None,
        ));
    }
    if open_matches.len() != 1
        || lines
            .iter()
            .filter(|line| line.trim().starts_with(OPEN_PREFIX))
            .count()
            > 1
    {
        return Err(format_error(
            "multiple_envelopes",
            "More than one tool-call envelope appeared.",
            None,
        ));
    }
    let open_index = open_matches[0];
    let Some(close_index) = lines
        .iter()
        .enumerate()
        .find(|(index, line)| *index > open_index && line.trim() == close)
        .map(|(index, _)| index)
    else {
        return Err(format_error(
            "incomplete_envelope",
            "Tool-call envelope opened but did not close.",
            None,
        ));
    };
    if is_inside_fence(&lines, open_index) || is_inside_fence(&lines, close_index) {
        return Err(format_error(
            "markdown_code_block",
            "Markdown blocks are not executable transports.",
            None,
        ));
    }
    if !lines[..open_index].join("\n").trim().is_empty()
        || !lines[close_index + 1..].join("\n").trim().is_empty()
    {
        return Err(format_error(
            "extra_text_outside_envelope",
            "Envelope must be the only assistant content.",
            None,
        ));
    }
    let parsed = serde_json::from_str::<Value>(&lines[open_index + 1..close_index].join("\n"))
        .map_err(|error| {
            format_error(
                "invalid_json",
                &format!("Tool-call envelope contained invalid JSON: {error}"),
                None,
            )
        })?;
    let Some(items) = parsed.as_array() else {
        return Err(format_error(
            "json_not_array",
            "Envelope JSON must be an array.",
            None,
        ));
    };
    let mut calls = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let Some(object) = item.as_object() else {
            return Err(format_error(
                "call_not_object",
                "Envelope item must be an object.",
                None,
            ));
        };
        let name = object
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let Some(args) = object.get("arguments").and_then(Value::as_object) else {
            return Err(format_error(
                "missing_name_or_arguments",
                "Envelope item needs name and object arguments.",
                Some(name),
            ));
        };
        let call = NormalizedToolCall {
            id: object
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.trim().is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("text-envelope-tool-call-{index}")),
            name: name.to_string(),
            arguments: args
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
            source: ToolTransportSource::TextEnvelope,
            raw: None,
            repair: None,
        };
        let mut call = call;
        if let Err(error) = validate_or_repair_call(&mut call) {
            return Err(error);
        }
        calls.push(call);
    }
    Ok(calls)
}

/// True when a `run_command` result is a permission block/denial/timeout rather
/// than a real command failure. These are the recoverable cases where native
/// tools can continue the task instead of stopping.
fn shell_was_blocked_by_policy(parts: &ToolResultParts) -> bool {
    parts
        .error_kind
        .as_deref()
        .is_some_and(|kind| kind.starts_with("permission-"))
}

/// True when the user typed context into their denial. That text is an
/// instruction from the user, and automatic recovery guidance must never
/// contradict it (e.g. "do not call any more tools" vs "continue with
/// native tools").
fn denial_carries_user_context(parts: &ToolResultParts) -> bool {
    parts
        .output
        .as_ref()
        .and_then(|output| output.get("context"))
        .and_then(Value::as_str)
        .is_some_and(|context| !context.trim().is_empty())
}

/// Attach model-readable relational repair notes to a successful tool result,
/// without an error-styled prefix.
fn attach_repair_notes(parts: &mut ToolResultParts, notes: &[String]) {
    if notes.is_empty() {
        return;
    }
    match parts.output.take() {
        Some(Value::Object(mut map)) => {
            map.insert("repairNotes".to_string(), json!(notes));
            parts.output = Some(Value::Object(map));
        }
        Some(other) => {
            parts.output = Some(json!({ "result": other, "repairNotes": notes }));
        }
        None => {
            parts.output = Some(json!({ "repairNotes": notes }));
        }
    }
}

/// Append native-tool recovery guidance to a blocked-shell result. Guidance is
/// informational, surfaced in both the structured output and the model-facing
/// error text; it never auto-executes a native replacement.
fn attach_shell_recovery_guidance(parts: &mut ToolResultParts, guidance: &str) {
    if let Some(Value::Object(map)) = parts.output.as_mut() {
        map.insert("recoveryGuidance".to_string(), json!(guidance));
    }
    parts.error = Some(match parts.error.take() {
        Some(existing) => format!("{existing}\n\n{guidance}"),
        None => guidance.to_string(),
    });
}

/// Emit bounded, redacted telemetry for an applied tool-input repair.
fn emit_tool_input_repaired_event(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    tool_call_id: &str,
    report: &crate::tool_input_repair::ToolInputRepairReport,
    agent_id: Option<&str>,
) -> CommandResult<()> {
    let mut payload = report.redacted_telemetry();
    if let Value::Object(object) = &mut payload {
        object.insert("event".to_string(), json!("tool_input_repaired"));
        object.insert("toolCallId".to_string(), json!(tool_call_id));
        object.insert("agentId".to_string(), json!(agent_id));
        object.insert("timestamp".to_string(), json!(Local::now().to_rfc3339()));
    }
    emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::ToolInputRepaired,
            payload,
        },
    )?;
    Ok(())
}

/// Collection-time validate-then-repair chokepoint. The call is first validated
/// exactly as received (via [`validate_call`]); a valid call is left completely
/// untouched. Only when validation fails are narrow, schema-guided structural
/// repairs applied — and only at validator-reported issue paths — before
/// re-validating. On success the transparent repair metadata is attached to the
/// call (so execution can surface relational notes and emit telemetry); on
/// failure a model-readable retry message is returned instead of a raw blob.
fn validate_or_repair_call(call: &mut NormalizedToolCall) -> Result<(), ToolFormatError> {
    // Raw-argument bypass is forbidden and is never "repaired" around.
    if call.arguments.contains_key(RAW_ARGUMENT_KEY) {
        return Err(format_error(
            "raw_execution_forbidden",
            "Execution-time raw argument bypass is forbidden.",
            Some(&call.name),
        ));
    }
    let Some(definition) = registry().into_iter().find(|tool| tool.name == call.name) else {
        return Err(format_error(
            "unknown_tool",
            &format!("Unknown tool '{}'.", call.name),
            Some(&call.name),
        ));
    };
    // The harness's own validator (`collect_issues`) is the authority here: it is a
    // strict superset of `validate_call` (it additionally reports degenerate
    // markdown auto-links in path fields). `repair_tool_call` runs the first
    // validation pass on the raw args and only mutates when that pass fails (or a
    // read-range relational invariant is incomplete).
    match crate::tool_input_repair::repair_tool_call(&call.name, &mut call.arguments, &definition) {
        crate::tool_input_repair::RepairOutcome::Valid => Ok(()),
        crate::tool_input_repair::RepairOutcome::Repaired(report) => {
            call.repair = Some(report);
            // Defensive: the repaired call must satisfy the authoritative validator.
            validate_call(call)
        }
        crate::tool_input_repair::RepairOutcome::Unrepairable { issues } => Err(format_error(
            "schema_invalid_unrepairable",
            &crate::tool_input_repair::model_readable_failure(&call.name, &issues),
            Some(&call.name),
        )),
    }
}

fn validate_call(call: &NormalizedToolCall) -> Result<(), ToolFormatError> {
    if call.arguments.contains_key(RAW_ARGUMENT_KEY) {
        return Err(format_error(
            "raw_execution_forbidden",
            "Execution-time raw argument bypass is forbidden.",
            Some(&call.name),
        ));
    }
    let Some(definition) = registry().into_iter().find(|tool| tool.name == call.name) else {
        return Err(format_error(
            "unknown_tool",
            &format!("Unknown tool '{}'.", call.name),
            Some(&call.name),
        ));
    };
    for required in &definition.input_schema.required {
        if !call.arguments.contains_key(required) {
            return Err(format_error(
                "schema_invalid",
                &format!(
                    "Tool '{}' arguments are missing required key '{}'.",
                    call.name, required
                ),
                Some(&call.name),
            ));
        }
    }
    for (key, value) in &call.arguments {
        let Some(property) = definition.input_schema.properties.get(key) else {
            continue;
        };
        if !matches_json_type(value, &property.property_type) {
            return Err(format_error(
                "schema_invalid",
                &format!(
                    "Tool '{}' argument '{}' must be {}.",
                    call.name, key, property.property_type
                ),
                Some(&call.name),
            ));
        }
    }
    Ok(())
}

/// Rehydrate any `{{secret:ref-...}}` handles in write-tool arguments back to
/// their raw values, so a Tier-2 write-back restores the real secret to disk.
/// Only handles created by this vault resolve; unknown/malformed ones are left
/// verbatim, and the resolved value is never returned to the renderer or model.
fn rehydrate_write_args(
    app: &AppHandle,
    args: &BTreeMap<String, Value>,
) -> BTreeMap<String, Value> {
    use tauri::Manager;
    let vault = app.state::<std::sync::Arc<crate::secret_vault::SecretVault>>();
    let vault: &crate::secret_vault::SecretVault = &vault;
    let mut out = args.clone();
    for value in out.values_mut() {
        rehydrate_json(value, vault);
    }
    out
}

fn rehydrate_json(value: &mut Value, vault: &crate::secret_vault::SecretVault) {
    match value {
        Value::String(text) => {
            let (rehydrated, _) = vault.rehydrate(text);
            *text = rehydrated;
        }
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| rehydrate_json(item, vault)),
        Value::Object(map) => map
            .values_mut()
            .for_each(|item| rehydrate_json(item, vault)),
        _ => {}
    }
}

/// Rewrite a redirect's `args.path` to an absolute path using the effective run-command cwd.
/// Returns `false` only when the path is relative, non-empty, but cannot be represented as
/// a UTF-8 absolute path after joining — in which case the caller falls through to shell.
fn resolve_redirect_cwd(
    redirect: &mut crate::router_redirect::ToolRedirect,
    args: &BTreeMap<String, Value>,
    paths: &CodeDwellerPaths,
) -> bool {
    if let Some(path_val) = redirect
        .example
        .get("args")
        .and_then(|a| a.get("path"))
        .and_then(Value::as_str)
    {
        let path = std::path::Path::new(path_val);
        if !path.is_absolute() {
            let effective_cwd = effective_run_command_cwd(args, paths);
            let joined = effective_cwd.join(path);
            if joined.is_absolute() {
                if let Some(joined_str) = joined.to_str() {
                    if let Some(args_map) = redirect
                        .example
                        .get_mut("args")
                        .and_then(Value::as_object_mut)
                    {
                        args_map.insert(
                            "path".to_string(),
                            serde_json::Value::String(joined_str.to_string()),
                        );
                        return true;
                    }
                }
            }
            return false;
        }
    }
    true
}

async fn run_allowed_tool_parts(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    browser: Option<&BrowserControllerState>,
    tool_name: &str,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
    vault: &crate::secret_vault::SecretVault,
    redirect_tracker: Option<&mut RedirectLoopTracker>,
) -> ToolResultParts {
    if tool_name == "run_command" {
        if let Some(command) = args.get("command").and_then(Value::as_str) {
            match crate::agent_subprocess::evaluate_agent_command(
                metadata_origin(metadata),
                command,
                metadata.user_explicit_verbatim_shell == Some(true),
            ) {
                crate::agent_subprocess::ContainmentDecision::Deny(denial) => {
                    return agent_subprocess_denial_tool_result_parts(&denial);
                }
                crate::agent_subprocess::ContainmentDecision::AllowContained(_) => {
                    // Post-decision telemetry only. This second classification cannot
                    // revise the already-final AllowContained authorization outcome.
                    if let crate::router_redirect::RedirectClassification::Rejected(candidate) =
                        crate::router_redirect::classify(command)
                    {
                        let _ = emit_rejected_redirect_candidate(
                            app, paths, command, &candidate, metadata,
                        );
                    }
                }
                crate::agent_subprocess::ContainmentDecision::AllowTrusted => {}
                crate::agent_subprocess::ContainmentDecision::Redirect(mut redirect) => {
                    let effective_cwd = effective_run_command_cwd(args, paths);
                    let can_redirect = if resolve_redirect_cwd(&mut redirect, args, paths) {
                        // For list_directory, prove the resolved path is a directory.
                        // This catches `ls README.md` and other file/non-existent targets
                        // that the lexical classifier cannot verify statically.
                        if redirect.use_tool == "list_directory" {
                            redirect
                                .example
                                .get("args")
                                .and_then(|a| a.get("path"))
                                .and_then(Value::as_str)
                                .map(|p| std::path::Path::new(p).is_dir())
                                .unwrap_or(false)
                        } else {
                            true
                        }
                    } else {
                        false
                    };
                    if can_redirect {
                        let agent_id = metadata.agent_id.as_deref().unwrap_or("unbound-agent");
                        let normalized = crate::agent_subprocess::normalize_command(command);
                        let cwd_str = effective_cwd.to_string_lossy().to_string();
                        let occurrence = redirect_tracker
                            .map(|tracker| tracker.observe(agent_id, &cwd_str, normalized))
                            .unwrap_or(RedirectOccurrence::First);
                        let decision = match occurrence {
                            RedirectOccurrence::First => "redirect",
                            RedirectOccurrence::Repeated => "redirect_blocked",
                        };
                        let _ =
                            emit_redirect_event(app, paths, command, &redirect, decision, metadata);
                        return match occurrence {
                            RedirectOccurrence::First => redirect_tool_result_parts(&redirect),
                            RedirectOccurrence::Repeated => {
                                redirect_blocked_tool_result_parts(&redirect)
                            }
                        };
                    }
                }
            }
        }
        return run_command_tool_result_parts(app, paths, args, metadata, vault).await;
    }

    let run = run_tool(app, paths, browser, tool_name, args, metadata).await;
    tool_result_parts_from_run_tool_result(tool_name, run, vault)
}

async fn run_command_tool_result_parts(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
    vault: &crate::secret_vault::SecretVault,
) -> ToolResultParts {
    match run_command(app, paths, args, metadata).await {
        Ok(output) => {
            let classified = classify_action_for_tool("run_command", args, paths);
            if !classified.is_read {
                let root = effective_run_command_cwd(args, paths);
                if let Err(error) = crate::tool_loop::invalidate_validation_after_mutation(paths, &root, "run_command") {
                    return tool_result_parts_from_run_tool_result("run_command", Err(error.to_string()), vault);
                }
            }
            tool_result_parts_from_run_tool_result("run_command", Ok(output), vault)
        }
        Err(RunCommandError::AgentSubprocess(error)) => {
            agent_subprocess_error_tool_result_parts(error)
        }
        Err(RunCommandError::Flint(error)) => flint_error_tool_result_parts(error, vault),
    }
}

async fn run_command(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, RunCommandError> {
    use tauri::Manager;
    let command_line = string_arg(args, "command").map_err(|error| {
        RunCommandError::AgentSubprocess(crate::agent_subprocess::AgentSubprocessError::Runtime(
            error,
        ))
    })?;
    let cwd = effective_run_command_cwd(args, paths);
    let requested_runtime = args
        .get("runtime")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .unwrap_or("flint")
        .to_ascii_lowercase();
    // F3/18e: route this subprocess's network traffic through the loopback egress
    // checkpoint. The parent environment is inherited as-is; only the proxy vars
    // are added (empty until the proxy has bound a port).
    let proxy_env = app
        .state::<crate::secret_egress::EgressProxyState>()
        .shared
        .proxy_env();
    if crate::agent_subprocess::provenance_for_origin(metadata_origin(metadata))
        .is_agent_raw_shell()
    {
        if matches!(requested_runtime.as_str(), "powershell" | "pwsh") {
            if metadata.user_explicit_verbatim_shell != Some(true) {
                return Err(RunCommandError::AgentSubprocess(
                    crate::agent_subprocess::AgentSubprocessError::Runtime(
                        "PowerShell is an explicit fallback lane and requires a user-selected verbatim-shell action; Flint never falls through automatically".to_string(),
                    ),
                ));
            }
            let output = crate::agent_subprocess::spawn_agent_shell(
                command_line.clone(), cwd.clone(), proxy_env,
            ).await?;
            let mut value = build_run_command_output(
                &command_line, &output.runtime, &cwd, output.exit_code,
                output.stdout, output.stderr,
            );
            if let Some(object) = value.as_object_mut() {
                object.insert("containment".to_string(), json!(output.containment));
                object.insert("nativeExitCode".to_string(), json!(output.native_exit_code));
            }
            return Ok(value);
        }
        let flint_command = command_line.clone();
        let flint_cwd = cwd.clone();
        let config_dir = paths.config.clone();
        let output = tokio::task::spawn_blocking(move || {
            crate::flint::execute(&flint_command, &flint_cwd, &config_dir, &proxy_env)
        })
        .await
        .map_err(|error| {
            RunCommandError::AgentSubprocess(
                crate::agent_subprocess::AgentSubprocessError::Runtime(format!(
                    "Flint worker failed: {error}"
                )),
            )
        })?
        .map_err(RunCommandError::Flint)?;
        let semantics = crate::tool_semantics::command_execution_view(&output.evidence);
        let mut value = build_run_command_output(
            &command_line,
            "flint",
            &cwd,
            Some(output.shell_exit_code),
            output.stdout,
            output.stderr,
        );
        if let Some(object) = value.as_object_mut() {
            object.insert("containment".to_string(), json!("flint-effects+agent-default-windows-restricted-token"));
            object.insert("nativeExitCode".to_string(), json!(output.native_exit_code));
            object.insert("__flintRawStdout".to_string(), json!(output.raw_stdout));
            object.insert("__flintRawStderr".to_string(), json!(output.raw_stderr));
            object.insert(
                crate::tool_semantics::SEMANTICS_RESULT_KEY.to_string(),
                serde_json::to_value(semantics).unwrap_or(Value::Null),
            );
        }
        return Ok(value);
    }

    let (program, args_vec) = split_trusted_command_line(&command_line)?;

    let output = tokio::process::Command::new(&program)
        .args(&args_vec)
        .current_dir(&cwd)
        .envs(proxy_env)
        .output()
        .await
        .map_err(|error| {
            RunCommandError::AgentSubprocess(
                crate::agent_subprocess::AgentSubprocessError::Runtime(format!(
                    "command failed: {error}"
                )),
            )
        })?;
    Ok(build_run_command_output(
        &command_line,
        &program,
        &cwd,
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    ))
}

fn split_trusted_command_line(
    command_line: &str,
) -> Result<(String, Vec<String>), crate::agent_subprocess::AgentSubprocessError> {
    if command_line.trim().is_empty() {
        return Err(crate::agent_subprocess::AgentSubprocessError::Runtime(
            "empty command".to_string(),
        ));
    }
    command_parts_from_vec(split_command_line_platform(command_line))
}

#[cfg(windows)]
fn split_command_line_platform(command_line: &str) -> Vec<String> {
    use std::{
        ffi::{c_void, OsStr, OsString},
        os::windows::ffi::{OsStrExt, OsStringExt},
    };
    use windows_sys::Win32::{Foundation::LocalFree, UI::Shell::CommandLineToArgvW};

    let wide = OsStr::new(command_line)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let mut argc = 0;
    let argv = unsafe { CommandLineToArgvW(wide.as_ptr(), &mut argc) };
    if argv.is_null() {
        return portable_split_command_line(command_line);
    }
    let mut parts = Vec::with_capacity(argc as usize);
    for index in 0..argc as isize {
        let ptr = unsafe { *argv.offset(index) };
        if ptr.is_null() {
            continue;
        }
        let mut len = 0usize;
        while unsafe { *ptr.add(len) } != 0 {
            len += 1;
        }
        let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
        parts.push(OsString::from_wide(slice).to_string_lossy().to_string());
    }
    unsafe {
        let _ = LocalFree(argv.cast::<c_void>());
    }
    parts
}

#[cfg(not(windows))]
fn split_command_line_platform(command_line: &str) -> Vec<String> {
    portable_split_command_line(command_line)
}

fn portable_split_command_line(command_line: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    let mut chars = command_line.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '"' | '\'' if quote.is_none() => {
                quote = Some(ch);
                started = true;
            }
            ch if Some(ch) == quote => {
                quote = None;
                started = true;
            }
            '\\' if quote != Some('\'') => {
                if let Some(next) = chars.peek().copied() {
                    if next == '"' || next == '\'' || next == '\\' {
                        current.push(next);
                        chars.next();
                    } else {
                        current.push(ch);
                    }
                } else {
                    current.push(ch);
                }
                started = true;
            }
            ch if ch.is_whitespace() && quote.is_none() => {
                if started {
                    parts.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            ch => {
                current.push(ch);
                started = true;
            }
        }
    }
    if started {
        parts.push(current);
    }
    parts
}

fn command_parts_from_vec(
    mut parts: Vec<String>,
) -> Result<(String, Vec<String>), crate::agent_subprocess::AgentSubprocessError> {
    if parts.first().is_none_or(String::is_empty) {
        return Err(crate::agent_subprocess::AgentSubprocessError::Runtime(
            "empty command".to_string(),
        ));
    }
    let program = parts.remove(0);
    Ok((program, parts))
}

fn build_run_command_output(
    command_line: &str,
    runtime: &str,
    cwd: &Path,
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
) -> Value {
    json!({
        "exitCode": exit_code,
        "status": exit_code,
        "stdout": stdout,
        "stderr": stderr,
        "cwd": cwd.to_string_lossy().to_string(),
        "runtime": runtime,
        "command": command_line,
    })
}

fn command_exit_code(output: &Value) -> Option<i32> {
    output
        .get("exitCode")
        .or_else(|| output.get("status"))
        .and_then(Value::as_i64)
        .and_then(|code| i32::try_from(code).ok())
}

fn command_output_has_exit_field(output: &Value) -> bool {
    output.get("exitCode").is_some() || output.get("status").is_some()
}

fn classify_command_failure(output: &Value) -> Option<CommandFailureClassification> {
    if output
        .get("errorKind")
        .and_then(Value::as_str)
        .is_some_and(|kind| kind == "program_not_found")
    {
        return Some(CommandFailureClassification {
            error_kind: "program_not_found".to_string(),
            failed_executable: output
                .get("failedExecutable")
                .and_then(Value::as_str)
                .map(str::to_string),
            exit_code: command_exit_code(output),
            stderr: output
                .get("rawError")
                .and_then(Value::as_str)
                .map(str::to_string),
            recoverable: true,
        });
    }
    if !command_output_has_exit_field(output) || command_exit_code(output) == Some(0) {
        return None;
    }
    let stderr = output
        .get("stderr")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let failed_executable = failed_executable_from_stderr(&stderr);
    Some(CommandFailureClassification {
        error_kind: if failed_executable.is_some() {
            "command_not_found".to_string()
        } else {
            "command_failed".to_string()
        },
        failed_executable,
        exit_code: command_exit_code(output),
        stderr: Some(stderr),
        recoverable: true,
    })
}

fn failed_executable_from_stderr(stderr: &str) -> Option<String> {
    extract_between(stderr, "The term '", "'")
        .or_else(|| {
            extract_between(
                stderr,
                "'",
                "' is not recognized as an internal or external command",
            )
        })
        .or_else(|| {
            stderr
                .lines()
                .find_map(|line| {
                    line.split_once(" : The term ")
                        .map(|(candidate, _)| candidate)
                })
                .map(str::to_string)
        })
        .and_then(|candidate| {
            let trimmed = candidate
                .trim()
                .trim_matches('\'')
                .trim_matches('"')
                .trim()
                .to_string();
            (!trimmed.is_empty()).then_some(trimmed)
        })
}

fn extract_between(text: &str, start: &str, end: &str) -> Option<String> {
    let after_start = text.split_once(start)?.1;
    let value = after_start.split_once(end)?.0.trim();
    (!value.is_empty()).then(|| value.to_string())
}

fn build_tool_coverage_result(
    ok: bool,
    complete: bool,
    coverage: Option<Value>,
    skips: Vec<ToolSkip>,
    diagnostic: Option<&str>,
) -> ToolCoverageResult {
    ToolCoverageResult {
        ok,
        complete,
        coverage,
        skips,
        diagnostic: diagnostic.map(ToString::to_string),
    }
}

fn build_tool_coverage_incomplete_payload(
    task_id: Option<&str>,
    agent_id: Option<&str>,
    tool_name: &str,
    skips: &[ToolSkip],
    truncated_capped: bool,
) -> Value {
    let representative_reasons = skips
        .iter()
        .take(3)
        .map(|skip| skip.reason.clone())
        .collect::<Vec<_>>();
    let actionable_next_tool = skips
        .iter()
        .find_map(|skip| skip.actionable_next_tool.clone());

    json!({
        "taskId": task_id,
        "agentId": agent_id,
        "toolName": tool_name,
        "skippedCount": skips.len(),
        "truncatedCapped": truncated_capped,
        "representativeReasons": representative_reasons,
        "actionableNextTool": actionable_next_tool,
    })
}

/// Lossy display redaction (keyword/URL pass) for tool output. Bucket 2 only:
/// human/UI/log/evidence surfaces. Never feed the result back to the model —
/// `[REDACTED_*]` tokens are irreversible and corrupt edit round-trips.
fn sanitize_tool_output(mut output: Value) -> Value {
    sanitize_json_value(&mut output);
    output
}

/// Lossy display redaction for tool error text. Bucket 2 only (see
/// `sanitize_tool_output`).
fn sanitize_tool_error(error: &str) -> String {
    sanitize_content(error)
}

/// Clone tool-result parts and apply the lossy display redaction for
/// human/UI/log/evidence sinks. The model-facing `parts` stay exact (vault
/// handles only).
fn display_redacted_parts(parts: &ToolResultParts) -> ToolResultParts {
    let mut display = parts.clone();
    display.output = display.output.take().map(sanitize_tool_output);
    display.error = display
        .error
        .take()
        .map(|error| sanitize_tool_error(&error));
    display.stderr = display
        .stderr
        .take()
        .map(|stderr| sanitize_tool_error(&stderr));
    display
}

fn sanitized_tool_arguments(arguments: &BTreeMap<String, Value>) -> Value {
    let mut value = serde_json::to_value(arguments).unwrap_or_else(|_| json!({}));
    sanitize_json_value(&mut value);
    value
}

/// D5 (evidence-pipeline spec): `arguments` below pass through
/// `sanitize_json_value` while the sibling `commandRan` observation's
/// `command` passes through `sanitize_content` — never join the two records
/// by command string; use `toolCallId` (timestamp equality as legacy fallback).
pub(crate) fn build_tool_observation(
    tool_name: &str,
    tool_call_id: &str,
    arguments: &BTreeMap<String, Value>,
    ok: bool,
    output: Option<Value>,
    error: Option<String>,
    timestamp: &str,
) -> Value {
    // Observations are persisted display/evidence records: apply the lossy
    // display redaction here, at the sink — the model-facing result stays exact.
    let display_output = output.map(sanitize_tool_output);
    // A4 (evidence-pipeline spec): the raw `output` object is compacted away
    // below, so retrieval-coverage evidence must be lifted out and persisted
    // compactly or the evidence extractor can never see incomplete coverage.
    let coverage_compact = display_output
        .as_ref()
        .and_then(|value| value.get("coverage"))
        .map(compact_coverage_for_observation);
    let (output_summary, output_size_chars, output_truncated) = display_output
        .as_ref()
        .map(compact_observation_output)
        .unwrap_or_default();
    let mut observation = json!({
        "type": "tool_executed",
        "toolName": tool_name,
        "toolCallId": tool_call_id,
        "arguments": sanitized_tool_arguments(arguments),
        "ok": ok,
        "outputSummary": output_summary,
        "errorSummary": error.map(|value| cap_observation_text(&sanitize_tool_error(&value)).0),
        "size": {
            "outputChars": output_size_chars,
            "outputTruncated": output_truncated,
        },
        "rawDetailRef": Value::Null,
        "timestamp": timestamp,
    });
    if let (Some(coverage), Some(object)) = (coverage_compact, observation.as_object_mut()) {
        object.insert("coverage".to_string(), coverage);
    }
    observation
}

/// Compact projection of a `ToolCoverageResult` for the persisted observation:
/// the completeness flag plus a capped list of skips (path/reason/size only —
/// no payloads). Sized for JSONL, not display.
fn compact_coverage_for_observation(coverage: &Value) -> Value {
    const MAX_PERSISTED_SKIPS: usize = 20;
    let complete = coverage
        .get("complete")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let skips = coverage
        .get("skips")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let total_skips = skips.len();
    let compact_skips = skips
        .iter()
        .take(MAX_PERSISTED_SKIPS)
        .map(|skip| {
            json!({
                "path": skip.get("path").cloned().unwrap_or(Value::Null),
                "reason": skip.get("reason").cloned().unwrap_or(Value::Null),
                "sizeBytes": skip.get("sizeBytes").cloned().unwrap_or(Value::Null),
            })
        })
        .collect::<Vec<_>>();
    json!({
        // `ok` is carried so the compact record round-trips into
        // ToolCoverageResult (its `ok` field has no serde default).
        "ok": coverage.get("ok").and_then(Value::as_bool).unwrap_or(true),
        "complete": complete,
        "skips": compact_skips,
        "skippedCount": total_skips,
    })
}

const CODE_ACTIVITY_TOOLS: &[(&str, &str)] = &[
    ("read_file", "read"),
    ("write_file", "write"),
    ("write_file_chunked", "write"),
    ("edit_file", "diff"),
    ("apply_patch", "diff"),
];

fn build_code_activity_observation(
    tool_name: &str,
    tool_call_id: &str,
    arguments: &BTreeMap<String, Value>,
    ok: bool,
    timestamp: &str,
) -> Option<Value> {
    let mode = CODE_ACTIVITY_TOOLS
        .iter()
        .find(|(name, _)| *name == tool_name)
        .map(|(_, mode)| *mode)?;
    let path = arguments
        .get("path")
        .and_then(Value::as_str)
        .or_else(|| arguments.get("file_path").and_then(Value::as_str))
        .unwrap_or_default();
    Some(json!({
        "type": "codeActivity",
        "mode": mode,
        "path": path,
        "toolName": tool_name,
        "toolCallId": tool_call_id,
        "timestamp": timestamp,
        "status": if ok { "ok" } else { "failed" },
    }))
}

fn build_status_update_observation(
    tool_name: &str,
    ok: bool,
    error: Option<&str>,
    timestamp: &str,
) -> Value {
    let message = if ok {
        format!("{tool_name} completed")
    } else {
        // Display/evidence sink: lossy-redact the (vault-handled) error text.
        format!(
            "{tool_name} failed: {}",
            sanitize_content(error.unwrap_or("unknown error"))
        )
    };
    json!({
        "type": "statusUpdate",
        "message": message,
        "toolName": tool_name,
        "ok": ok,
        "timestamp": timestamp,
    })
}

/// D5 (evidence-pipeline spec): `command` below passes through
/// `sanitize_content` while the paired `tool_executed` observation's
/// `arguments` pass through `sanitize_json_value` — the two strings can
/// diverge on secret-looking tokens. NEVER join the two records by command
/// string; `toolCallId` is the sanctioned join key (timestamp equality is the
/// legacy fallback for logs written before toolCallId existed here).
pub(crate) fn build_command_observation(
    tool_call_id: &str,
    arguments: &BTreeMap<String, Value>,
    output: Option<&Value>,
    ok: bool,
    timestamp: &str,
) -> Option<Value> {
    let command = output
        .and_then(|value| value.get("command"))
        .and_then(Value::as_str)
        .or_else(|| arguments.get("command").and_then(Value::as_str))?;
    let output = output.unwrap_or(&Value::Null);
    let exit_code = command_exit_code(output);
    let failed = !ok || exit_code.is_some_and(|code| code != 0);
    // Display/evidence sink: lossy-redact the (vault-handled) stream text.
    let stdout = sanitize_content(
        output
            .get("stdout")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    );
    let stderr = sanitize_content(
        output
            .get("stderr")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    );
    let (stdout_summary, stdout_chars, stdout_truncated) = cap_observation_text(&stdout);
    let (stderr_summary, stderr_chars, stderr_truncated) = cap_observation_text(&stderr);
    Some(json!({
        "type": "commandRan",
        "origin": "agent",
        "toolCallId": tool_call_id,
        "command": sanitize_content(command),
        "cwd": output.get("cwd").and_then(Value::as_str).unwrap_or_default(),
        "runtime": output.get("runtime").and_then(Value::as_str).unwrap_or_default(),
        "status": if failed { "failed" } else { "succeeded" },
        "exitCode": exit_code,
        "stdoutSummary": stdout_summary,
        "stderrSummary": stderr_summary,
        "size": {
            "stdoutChars": stdout_chars,
            "stderrChars": stderr_chars,
            "stdoutTruncated": stdout_truncated,
            "stderrTruncated": stderr_truncated,
        },
        "rawDetailRef": Value::Null,
        "timestamp": timestamp,
    }))
}

fn compact_observation_output(output: &Value) -> (String, usize, bool) {
    let raw = match output {
        Value::String(value) => value.clone(),
        Value::Object(map) => {
            for key in [
                "summary",
                "instruction",
                "useTool",
                "content",
                "stdout",
                "stderr",
            ] {
                if let Some(value) = map.get(key).and_then(Value::as_str) {
                    return cap_observation_text(value);
                }
            }
            output.to_string()
        }
        _ => output.to_string(),
    };
    cap_observation_text(&raw)
}

fn cap_observation_text(value: &str) -> (String, usize, bool) {
    const MAX_OBSERVATION_TEXT_CHARS: usize = 1200;
    let char_count = value.chars().count();
    if char_count <= MAX_OBSERVATION_TEXT_CHARS {
        return (value.to_string(), char_count, false);
    }
    let head = value
        .chars()
        .take(MAX_OBSERVATION_TEXT_CHARS)
        .collect::<String>();
    (format!("{head}...[truncated]"), char_count, true)
}

fn observation_event_payload(mut observation: Value) -> Value {
    if let Value::Object(object) = &mut observation {
        object.remove("type");
    }
    observation
}

fn emit_incomplete_coverage<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    paths: &CodeDwellerPaths,
    metadata: &ToolExecutionMetadata,
    tool_name: &str,
    coverage: &ToolCoverageResult,
    truncated_capped: bool,
) {
    if metadata.task_id.is_none() || coverage.complete {
        return;
    }
    let _ = emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::ToolCoverageIncomplete,
            payload: build_tool_coverage_incomplete_payload(
                metadata.task_id.as_deref(),
                metadata.agent_id.as_deref(),
                tool_name,
                &coverage.skips,
                truncated_capped,
            ),
        },
    );
}

fn result_coverage(result: &Value) -> Option<ToolCoverageResult> {
    result
        .get("coverage")
        .and_then(|coverage| serde_json::from_value::<ToolCoverageResult>(coverage.clone()).ok())
}

fn read_file_result(
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    let path = resolve_path(&string_arg(args, "path")?)?;
    let metadata_fs = fs::metadata(&path).map_err(|error| format!("read metadata: {error}"))?;
    let identity = crate::tool_loop::file_identity(&path).map_err(|error| error.to_string())?;
    let key = file_cache_key("read_file", paths, args, &path, &identity, metadata, None);
    if let Some((value, cache)) = crate::tool_loop::cache_lookup(&key, &tool_loop_session_key(metadata)) {
        crate::tool_loop::record_cache_hit(&tool_loop_session_key(metadata));
        return Ok(crate::tool_loop::value_with_cache_metadata(value, cache));
    }

    let is_binary = is_binary_file(&path).unwrap_or(false);
    if is_binary {
        let skip = ToolSkip {
            path: path.to_string_lossy().to_string(),
            reason: "Binary file".to_string(),
            size_bytes: Some(metadata_fs.len()),
            limit_bytes: None,
            actionable_next_tool: None,
            suggested_args: None,
        };
        let coverage = build_tool_coverage_result(
            false,
            false,
            None,
            vec![skip],
            Some("Binary file read attempted"),
        );

        return Ok(json!({
            "path": path,
            "identity": identity,
            "content": "",
            "originalContentBytes": metadata_fs.len(),
            "originalContentChars": 0,
            "coverage": coverage,
        }));
    }

    if metadata_fs.len() > MAX_READ_BYTES {
        let skip = ToolSkip {
            path: path.to_string_lossy().to_string(),
            reason: "File too large for read_file".to_string(),
            size_bytes: Some(metadata_fs.len()),
            limit_bytes: Some(MAX_READ_BYTES),
            actionable_next_tool: Some("read_large_file_range".to_string()),
            suggested_args: Some(json!({
                "path": path.to_string_lossy().to_string(),
                "startLine": 1,
                "endLine": 100,
            })),
        };
        let coverage = build_tool_coverage_result(
            false,
            false,
            None,
            vec![skip],
            Some("File size exceeds limit for read_file"),
        );

        return Ok(json!({
            "path": path,
            "identity": identity,
            "content": "",
            "originalContentBytes": metadata_fs.len(),
            "originalContentChars": 0,
            "coverage": coverage,
        }));
    }

    let content = fs::read_to_string(&path).map_err(|error| format!("read file: {error}"))?;
    let coverage = build_tool_coverage_result(true, true, None, Vec::new(), None);
    let result = json!({
        "path": path,
        "identity": identity,
        "content": content,
        "originalContentBytes": metadata_fs.len(),
        "originalContentChars": content.chars().count(),
        "coverage": coverage,
    });
    let cache = crate::tool_loop::cache_store(&key, &result, metadata.attempt_id.clone());
    Ok(crate::tool_loop::value_with_cache_metadata(result, cache))
}

fn file_cache_key(
    tool: &str,
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    path: &Path,
    identity: &crate::tool_loop::FileBaseIdentity,
    metadata: &ToolExecutionMetadata,
    repository_tree_hash: Option<String>,
) -> crate::tool_loop::ToolCacheKey {
    crate::tool_loop::ToolCacheKey {
        tool: tool.to_string(),
        normalized_args_sha256: crate::tool_loop::normalized_args_hash(args),
        project_root_id: crate::tool_loop::project_root_id(&metadata_working_root(paths, metadata)),
        repository_tree_hash,
        file_hashes: BTreeMap::from([(
            path.to_string_lossy().to_string(),
            identity.sha256.clone(),
        )]),
        runtime_kind: None,
        environment_fingerprint: None,
        effective_policy_fingerprint: Some(crate::tool_loop::effective_policy_fingerprint(paths)),
        tool_schema_version: 2,
    }
}

fn read_file<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    let mut result = read_file_result(paths, args, metadata)?;
    append_staged_diff_note(app, paths, metadata, &mut result);
    if let Some(coverage) = result_coverage(&result) {
        emit_incomplete_coverage(app, paths, metadata, "read_file", &coverage, false);
    }
    Ok(result)
}

fn append_staged_diff_note<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    paths: &CodeDwellerPaths,
    metadata: &ToolExecutionMetadata,
    result: &mut Value,
) {
    if metadata.interaction_mode.as_deref() != Some("code") {
        return;
    }
    let Some(state) = app.try_state::<crate::code_mode::CodeModeState>() else {
        return;
    };
    if crate::code_mode::current_edit_policy(&state) != crate::code_mode::EditPolicy::Staging {
        return;
    }
    let Some(path_text) = result.get("path").and_then(Value::as_str) else {
        return;
    };
    let Ok(Some(root)) = crate::code_mode::current_root(paths, &state) else {
        return;
    };
    let Ok(target) = crate::code_mode::path_inside_root(&root, path_text) else {
        return;
    };
    let Some(diff) = crate::code_mode::pending_diff_for_target(&state, &root, &target) else {
        return;
    };
    let note = format!(
        "\n\n[Code Dweller note: A staged newer version exists for {} (+{} -{}). Disk content above is older until the staged edit is accepted or rejected.]",
        diff.path, diff.added, diff.removed
    );
    if let Some(content) = result
        .get("content")
        .and_then(Value::as_str)
        .map(str::to_string)
    {
        let next = format!("{content}{note}");
        result["content"] = Value::String(next);
    }
    result["stagedNewerVersion"] = json!({
        "path": diff.path,
        "added": diff.added,
        "removed": diff.removed,
        "note": "A staged newer version exists. Disk is older until the diff is accepted or rejected."
    });
}

fn read_file_range_result(
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    let path = resolve_path(&string_arg(args, "path")?)?;
    let start = number_arg(args, "startLine")?.max(1.0) as usize;
    let end = number_arg(args, "endLine")?.max(start as f64) as usize;

    let metadata_fs = fs::metadata(&path).map_err(|error| format!("read metadata: {error}"))?;
    let identity = crate::tool_loop::file_identity(&path).map_err(|error| error.to_string())?;
    let key = file_cache_key("read_file_range", paths, args, &path, &identity, metadata, None);
    if let Some((value, cache)) = crate::tool_loop::cache_lookup(&key, &tool_loop_session_key(metadata)) {
        crate::tool_loop::record_cache_hit(&tool_loop_session_key(metadata));
        return Ok(crate::tool_loop::value_with_cache_metadata(value, cache));
    }
    let is_binary = is_binary_file(&path).unwrap_or(false);
    if is_binary {
        let skip = ToolSkip {
            path: path.to_string_lossy().to_string(),
            reason: "Binary file".to_string(),
            size_bytes: Some(metadata_fs.len()),
            limit_bytes: None,
            actionable_next_tool: None,
            suggested_args: None,
        };
        let coverage = build_tool_coverage_result(
            false,
            false,
            None,
            vec![skip],
            Some("Binary file read attempted"),
        );

        return Ok(json!({
            "path": path,
            "identity": identity,
            "startLine": start,
            "endLine": end,
            "content": "",
            "totalLines": 0,
            "coverage": coverage,
        }));
    }

    let file_content = fs::read_to_string(&path).map_err(|error| format!("read file: {error}"))?;
    let lines = file_content
        .lines()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    let requested_len = end - start + 1;
    let limit_hit = requested_len > MAX_RANGE_LINES;
    let selected = lines
        .iter()
        .skip(start - 1)
        .take(requested_len.min(MAX_RANGE_LINES))
        .cloned()
        .collect::<Vec<_>>();

    let complete = !limit_hit;
    let coverage = build_tool_coverage_result(
        true,
        complete,
        None,
        if limit_hit {
            vec![ToolSkip {
                path: path.to_string_lossy().to_string(),
                reason: format!(
                    "Requested range ({} lines) exceeds MAX_RANGE_LINES ({})",
                    requested_len, MAX_RANGE_LINES
                ),
                size_bytes: Some(metadata_fs.len()),
                limit_bytes: Some(MAX_RANGE_LINES as u64),
                actionable_next_tool: Some("read_large_file_range".to_string()),
                suggested_args: Some(json!({
                    "path": path.to_string_lossy().to_string(),
                    "startLine": start + MAX_RANGE_LINES,
                    "endLine": end,
                })),
            }]
        } else {
            Vec::new()
        },
        None,
    );

    let result = json!({
        "path": path,
        "identity": identity,
        "startLine": start,
        "endLine": end,
        "content": selected.join("\n"),
        "totalLines": lines.len(),
        "coverage": coverage,
    });
    let cache = crate::tool_loop::cache_store(&key, &result, metadata.attempt_id.clone());
    Ok(crate::tool_loop::value_with_cache_metadata(result, cache))
}

fn read_file_range<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    let result = read_file_range_result(paths, args, metadata)?;
    if let Some(coverage) = result_coverage(&result) {
        emit_incomplete_coverage(app, paths, metadata, "read_file_range", &coverage, true);
    }
    Ok(result)
}

fn read_around_match(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    let line = number_arg(args, "line")? as usize;
    let before = args.get("before").and_then(Value::as_f64).unwrap_or(30.0) as usize;
    let after = args.get("after").and_then(Value::as_f64).unwrap_or(60.0) as usize;
    let start = line.saturating_sub(before).max(1);
    let end = line.saturating_add(after);
    let mut next = args.clone();
    next.insert("startLine".to_string(), json!(start));
    next.insert("endLine".to_string(), json!(end));
    read_file_range(app, paths, &next, metadata)
}

fn multi_range_read<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    let ranges = args
        .get("ranges")
        .and_then(Value::as_array)
        .ok_or_else(|| "multi_range_read requires a ranges array".to_string())?;
    if ranges.is_empty() || ranges.len() > 64 {
        return Err("multi_range_read ranges must contain between 1 and 64 entries".to_string());
    }
    let root = metadata_working_root(paths, metadata);
    let mut results = Vec::with_capacity(ranges.len());
    for (index, range) in ranges.iter().enumerate() {
        let Some(object) = range.as_object() else {
            results.push(json!({"index": index, "ok": false, "error": {"code":"invalid_range","retryable":false}}));
            continue;
        };
        let path = object.get("path").and_then(Value::as_str).unwrap_or_default();
        let start = object.get("startLine").or_else(|| object.get("start_line")).and_then(Value::as_u64);
        let end = object.get("endLine").or_else(|| object.get("end_line")).and_then(Value::as_u64);
        let resolved = crate::tool_loop::resolve_inside_root(&root, path);
        let (Ok(resolved), Some(start), Some(end)) = (resolved, start, end) else {
            results.push(json!({"index": index, "path": path, "ok": false, "error": {"code":"invalid_range","retryable":false}}));
            continue;
        };
        let range_args = BTreeMap::from([
            ("path".to_string(), json!(resolved)),
            ("startLine".to_string(), json!(start)),
            ("endLine".to_string(), json!(end)),
        ]);
        match read_file_range_result(paths, &range_args, metadata) {
            Ok(result) => {
                if let Some(coverage) = result_coverage(&result) {
                    emit_incomplete_coverage(app, paths, metadata, "multi_range_read", &coverage, true);
                }
                results.push(json!({"index": index, "path": path, "ok": true, "result": result}));
            }
            Err(error) => results.push(json!({
                "index": index,
                "path": path,
                "ok": false,
                "error": crate::tool_loop::typed_error_payload(&error).unwrap_or_else(|| json!({"code":"read_failed","rawError":error,"retryable":true}))
            })),
        }
    }
    Ok(json!({
        "status": if results.iter().all(|result| result.get("ok") == Some(&Value::Bool(true))) { "success" } else { "partial" },
        "results": results,
    }))
}

fn context_search<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    let queries = args
        .get("queries")
        .and_then(Value::as_array)
        .ok_or_else(|| "context_search requires a queries array".to_string())?;
    if queries.is_empty() || queries.len() > 64 {
        return Err("context_search queries must contain between 1 and 64 entries".to_string());
    }
    let root = metadata_working_root(paths, metadata);
    let mut results = Vec::with_capacity(queries.len());
    for (index, query) in queries.iter().enumerate() {
        let Some(object) = query.as_object() else {
            results.push(json!({"index":index,"ok":false,"error":{"code":"invalid_query","retryable":false}}));
            continue;
        };
        let raw_path = object.get("path").and_then(Value::as_str).unwrap_or(".");
        let pattern = object
            .get("pattern")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let context = object.get("contextLines").and_then(Value::as_u64).unwrap_or(2).min(20) as usize;
        if pattern.is_empty() {
            results.push(json!({"index":index,"path":raw_path,"ok":false,"error":{"code":"invalid_query","retryable":false,"reason":"pattern is required"}}));
            continue;
        }
        let path = match crate::tool_loop::resolve_inside_root(&root, raw_path) {
            Ok(path) => path,
            Err(error) => {
                results.push(json!({"index":index,"path":raw_path,"ok":false,"error":serde_json::to_value(error).unwrap_or(Value::Null)}));
                continue;
            }
        };
        if path.is_file() {
            let identity = crate::tool_loop::file_identity(&path).map_err(|error| error.to_string())?;
            // Per-file pattern cache keyed by file identity: an unchanged
            // file returns the prior search without a reread.
            let cache_args = BTreeMap::from([
                ("path".to_string(), json!(path.to_string_lossy())),
                ("pattern".to_string(), json!(pattern)),
                ("contextLines".to_string(), json!(context)),
            ]);
            let cache_key =
                file_cache_key("context_search", paths, &cache_args, &path, &identity, metadata, None);
            if let Some((value, cache)) =
                crate::tool_loop::cache_lookup(&cache_key, &tool_loop_session_key(metadata))
            {
                crate::tool_loop::record_cache_hit(&tool_loop_session_key(metadata));
                let mut cached = value;
                cached["index"] = json!(index);
                results.push(crate::tool_loop::value_with_cache_metadata(cached, cache));
                continue;
            }
            match fs::read_to_string(&path) {
                Ok(content) => {
                    let matcher = regex::Regex::new(pattern).ok();
                    let lines = content.lines().collect::<Vec<_>>();
                    let mut matches = Vec::new();
                    let collect = |line_index: usize, lines: &[&str], matches: &mut Vec<Value>| {
                        let start = line_index.saturating_sub(context);
                        let end = (line_index + context + 1).min(lines.len());
                        matches.push(json!({
                            "line": line_index + 1,
                            "startLine": start + 1,
                            "endLine": end,
                            "content": lines[start..end].join("\n"),
                        }));
                    };
                    for (line_index, line) in lines.iter().enumerate() {
                        let matched = matcher.as_ref().map(|regex| regex.is_match(line)).unwrap_or_else(|| line.contains(pattern));
                        if matched {
                            collect(line_index, &lines, &mut matches);
                            if matches.len() >= 50 { break; }
                        }
                    }
                    let result = json!({"index":index,"path":path,"ok":true,"identity":identity,"matches":matches});
                    let cache = crate::tool_loop::cache_store(&cache_key, &result, metadata.attempt_id.clone());
                    results.push(crate::tool_loop::value_with_cache_metadata(result, cache));
                }
                Err(error) => results.push(json!({"index":index,"path":path,"ok":false,"error":{"code":"read_failed","rawError":error.to_string(),"retryable":true}})),
            }
        } else {
            let search_args = BTreeMap::from([
                ("path".to_string(), json!(path)),
                ("keyword".to_string(), json!(pattern)),
            ]);
            match search_files(app, paths, &search_args, metadata) {
                Ok(result) => results.push(json!({"index":index,"path":raw_path,"ok":true,"result":result})),
                Err(error) => results.push(json!({"index":index,"path":raw_path,"ok":false,"error":{"code":"search_failed","rawError":error,"retryable":true}})),
            }
        }
    }
    Ok(json!({
        "status": if results.iter().all(|result| result.get("ok") == Some(&Value::Bool(true))) { "success" } else { "partial" },
        "results": results,
    }))
}

fn write_file(
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    chunked: bool,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    let root = metadata_working_root(paths, metadata);
    let raw_path = string_arg(args, "path")?;
    let path = crate::tool_loop::resolve_inside_root(&root, &raw_path)
        .map_err(|error| error.to_string())?;
    let content = string_arg(args, "content")?;
    let expected_base = args
        .get("expectedBase")
        .or_else(|| args.get("expected_base"))
        .cloned()
        .map(serde_json::from_value::<crate::tool_loop::FileBaseIdentity>)
        .transpose()
        .map_err(|error| format!("invalid expectedBase: {error}"))?;
    let create_if_missing = args
        .get("createIfMissing")
        .or_else(|| args.get("create_if_missing"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mode = if chunked {
        Some(string_arg(args, "mode")?)
    } else {
        None
    };
    if chunked && !matches!(mode.as_deref(), Some("start" | "append" | "finish")) {
        return Err(format!(
            "write_file_chunked: unsupported mode {}",
            mode.unwrap_or_default()
        ));
    }
    // Before-image for the semantic edit view (display-only diff card). A
    // non-UTF8 or unreadable existing file simply yields no diff body.
    let old_content = fs::read_to_string(&path).ok();
    let replacement = if chunked && matches!(mode.as_deref(), Some("append" | "finish")) {
        let mut bytes = if path.exists() {
            fs::read(&path).map_err(|error| format!("read existing file: {error}"))?
        } else {
            Vec::new()
        };
        bytes.extend_from_slice(content.as_bytes());
        bytes
    } else {
        content.as_bytes().to_vec()
    };
    let transaction_store = paths.cache.join("tool-loop").join("transactions");
    let commit = crate::tool_loop::commit_file_bytes(
        &transaction_store,
        &path,
        replacement,
        expected_base.as_ref(),
        create_if_missing,
    )
    .map_err(|error| error.to_string())?;
    crate::tool_loop::invalidate_validation_after_mutation(paths, &root, if chunked { "write_file_chunked" } else { "write_file" })
        .map_err(|error| error.to_string())?;
    let new_content = fs::read_to_string(&path).unwrap_or_else(|_| content.clone());
    let semantics = crate::tool_semantics::file_edit_view(
        &path.to_string_lossy(),
        old_content.as_deref(),
        &new_content,
    );
    Ok(json!({
        "path": path,
        "transactionId": commit.transaction_id,
        "bytesWritten": content.len(),
        "before": commit.before,
        "after": commit.after,
        "lineEnding": crate::tool_loop::detect_line_ending(&new_content),
        crate::tool_semantics::SEMANTICS_RESULT_KEY: semantics,
    }))
}

#[cfg(test)]
fn edit_file(paths: &CodeDwellerPaths, args: &BTreeMap<String, Value>) -> Result<Value, String> {
    edit_file_with_metadata(paths, args, &ToolExecutionMetadata::default())
}

fn edit_file_with_metadata(
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    let path = resolve_path(&string_arg(args, "path")?)?;
    let old_string = string_arg(args, "old_string")?;
    let new_string = string_arg(args, "new_string")?;
    let expected_base = args
        .get("expectedBase")
        .or_else(|| args.get("expected_base"))
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|error| format!("invalid expectedBase: {error}"))?;
    if expected_base.is_none() {
        return Err(crate::tool_loop::ToolLoopError::new("expected_base_required", Some(&path), true)
            .detail("reason", "edit_file requires expectedBase")
            .to_string());
    }
    let occurrence = args
        .get("occurrence")
        .and_then(Value::as_u64)
        .map(|value| value as usize);
    let content = fs::read_to_string(&path).map_err(|e| format!("read file: {e}"))?;
    let root = metadata_working_root(paths, metadata);
    let patch = crate::tool_loop::FilePatch {
        path: path.to_string_lossy().to_string(),
        expected_base,
        hunks: vec![crate::tool_loop::PatchHunk {
            old_text: old_string,
            new_text: new_string,
            occurrence,
        }],
    };
    let transaction_store = paths.cache.join("tool-loop").join("transactions");
    let commit = crate::tool_loop::apply_file_patches(&root, &transaction_store, vec![patch])
        .map_err(|error| error.to_string())?;
    crate::tool_loop::invalidate_validation_after_mutation(paths, &root, "edit_file")
        .map_err(|error| error.to_string())?;
    let result = commit.files.into_iter().next().expect("one prepared edit result");
    let updated = fs::read_to_string(&path).map_err(|e| format!("read updated file: {e}"))?;
    let semantics = crate::tool_semantics::file_edit_view(
        &path.to_string_lossy(),
        Some(&content),
        &updated,
    );
    Ok(json!({
        "status": result.status,
        "transactionId": commit.transaction_id,
        "path": path,
        "before": result.before,
        "after": result.after,
        "lineEnding": result.line_ending,
        "hunksApplied": result.hunks_applied,
        "linesAdded": result.lines_added,
        "linesRemoved": result.lines_removed,
        "bytesWritten": updated.len(),
        crate::tool_semantics::SEMANTICS_RESULT_KEY: semantics,
    }))
}

fn apply_patch_tool(
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    let patch_values = args
        .get("patches")
        .and_then(Value::as_array)
        .ok_or_else(|| "apply_patch requires a patches array".to_string())?;
    if patch_values.is_empty() || patch_values.len() > 64 {
        return Err("apply_patch patches must contain between 1 and 64 files".to_string());
    }
    let patches = patch_values
        .iter()
        .cloned()
        .map(serde_json::from_value::<crate::tool_loop::FilePatch>)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("invalid apply_patch request: {error}"))?;
    if let Some(patch) = patches.iter().find(|patch| patch.expected_base.is_none()) {
        let path = PathBuf::from(&patch.path);
        return Err(crate::tool_loop::ToolLoopError::new("expected_base_required", Some(&path), true)
            .detail("reason", "every apply_patch entry requires expectedBase")
            .to_string());
    }
    let root = metadata_working_root(paths, metadata);
    let mut before = BTreeMap::new();
    for patch in &patches {
        let path = crate::tool_loop::resolve_inside_root(&root, &patch.path)
            .map_err(|error| error.to_string())?;
        before.insert(path.clone(), fs::read_to_string(path).ok());
    }
    let transaction_store = paths.cache.join("tool-loop").join("transactions");
    let commit = crate::tool_loop::apply_file_patches(&root, &transaction_store, patches)
        .map_err(|error| error.to_string())?;
    crate::tool_loop::invalidate_validation_after_mutation(paths, &root, "apply_patch")
        .map_err(|error| error.to_string())?;
    let semantics = commit.files
        .iter()
        .map(|result| {
            let path = PathBuf::from(&result.path);
            let after = fs::read_to_string(&path).unwrap_or_default();
            crate::tool_semantics::file_edit_view(
                &result.path,
                before.get(&path).and_then(|value| value.as_deref()),
                &after,
            )
        })
        .collect::<Vec<_>>();
    let mut output = json!({
        "status": "success",
        "transactionId": commit.transaction_id,
        "files": commit.files,
        "filesChanged": semantics.len(),
        "fileEdits": semantics,
    });
    if output["filesChanged"].as_u64() == Some(1) {
        output[crate::tool_semantics::SEMANTICS_RESULT_KEY] = output["fileEdits"][0].clone();
    }
    Ok(output)
}

async fn validate_project_tool(
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    let request = serde_json::from_value::<crate::tool_loop::ValidateProjectRequest>(
        serde_json::to_value(args).unwrap_or(Value::Null),
    )
    .map_err(|error| format!("invalid validate_project request: {error}"))?;
    crate::tool_loop::validate_project(
        paths,
        &metadata_working_root(paths, metadata),
        request,
        &tool_loop_session_key(metadata),
        metadata.attempt_id.clone(),
    )
    .await
    .map_err(|error| error.to_string())
}

fn list_directory(args: &BTreeMap<String, Value>) -> Result<Value, String> {
    let path = resolve_path(&string_arg(args, "path")?)?;
    let entries = fs::read_dir(&path)
        .map_err(|error| format!("read dir: {error}"))?
        .filter_map(Result::ok)
        .filter(|entry| {
            !entry.file_type().map(|t| t.is_dir()).unwrap_or(false)
                || !ignored_directory_name(&entry.file_name().to_string_lossy())
        })
        .take(200)
        .map(|entry| json!({ "name": entry.file_name().to_string_lossy(), "isDirectory": entry.file_type().map(|t| t.is_dir()).unwrap_or(false) }))
        .collect::<Vec<_>>();
    Ok(json!({ "path": path, "entries": entries }))
}

fn ignored_directory_name(name: &str) -> bool {
    IGNORED_DIRECTORY_NAMES.contains(&name)
}

fn search_files_result(
    _paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    _metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    let root = resolve_path(&string_arg(args, "path")?)?;
    let keyword = string_arg(args, "keyword")?;
    let mut matches = Vec::new();
    let mut scanned_files = 0;
    let mut skipped_files = 0;
    let mut skipped_large_files = 0;
    let mut skipped_binary_files = 0;
    let mut skipped_unreadable_files = 0;
    let mut walked_bytes = 0u64;
    let mut skips = Vec::new();
    let mut limit_hit = false;

    search_dir_coverage(
        &root,
        &keyword,
        &mut matches,
        &mut scanned_files,
        &mut skipped_files,
        &mut skipped_large_files,
        &mut skipped_binary_files,
        &mut skipped_unreadable_files,
        &mut walked_bytes,
        &mut skips,
        &mut limit_hit,
    )?;

    let complete = !limit_hit && skipped_files == 0;
    let coverage = build_tool_coverage_result(
        true,
        complete,
        Some(json!({
            "scannedFiles": scanned_files,
            "skippedFiles": skipped_files,
            "skippedLargeFiles": skipped_large_files,
            "skippedBinaryFiles": skipped_binary_files,
            "skippedUnreadableFiles": skipped_unreadable_files,
            "walkedBytes": walked_bytes,
            "maxScannedFiles": MAX_SEARCH_FILES_SCANNED,
            "maxWalkedBytes": MAX_SEARCH_BYTES_WALKED,
            "truncatedResult": limit_hit,
        })),
        skips,
        None,
    );

    Ok(json!({
        "path": root,
        "keyword": keyword,
        "matches": matches,
        "coverage": coverage,
    }))
}

fn search_files<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    let root = resolve_path(&string_arg(args, "path")?)?;
    let tree_hash = crate::tool_loop::repository_tree_hash(&root).map_err(|error| error.to_string())?;
    let key = crate::tool_loop::ToolCacheKey {
        tool: "search_files".to_string(),
        normalized_args_sha256: crate::tool_loop::normalized_args_hash(args),
        project_root_id: crate::tool_loop::project_root_id(&metadata_working_root(paths, metadata)),
        repository_tree_hash: Some(tree_hash),
        file_hashes: BTreeMap::new(),
        runtime_kind: None,
        environment_fingerprint: None,
        effective_policy_fingerprint: Some(crate::tool_loop::effective_policy_fingerprint(paths)),
        tool_schema_version: 2,
    };
    if let Some((value, cache)) = crate::tool_loop::cache_lookup(&key, &tool_loop_session_key(metadata)) {
        crate::tool_loop::record_cache_hit(&tool_loop_session_key(metadata));
        return Ok(crate::tool_loop::value_with_cache_metadata(value, cache));
    }
    let result = search_files_result(paths, args, metadata)?;
    if let Some(coverage) = result_coverage(&result) {
        emit_incomplete_coverage(app, paths, metadata, "search_files", &coverage, true);
    }
    let cache = crate::tool_loop::cache_store(&key, &result, metadata.attempt_id.clone());
    Ok(crate::tool_loop::value_with_cache_metadata(result, cache))
}

fn is_binary_file(path: &Path) -> Result<bool, std::io::Error> {
    use std::io::Read;
    let mut file = fs::File::open(path)?;
    let mut buffer = [0; 1024];
    let n = file.read(&mut buffer)?;
    Ok(buffer[..n].contains(&0))
}

fn search_files_hard_limit_hit(scanned_files: u32, walked_bytes: u64, matches: usize) -> bool {
    matches >= 100
        || scanned_files >= MAX_SEARCH_FILES_SCANNED
        || walked_bytes >= MAX_SEARCH_BYTES_WALKED
}

fn search_dir_coverage(
    root: &Path,
    keyword: &str,
    matches: &mut Vec<Value>,
    scanned_files: &mut u32,
    skipped_files: &mut u32,
    skipped_large_files: &mut u32,
    skipped_binary_files: &mut u32,
    skipped_unreadable_files: &mut u32,
    walked_bytes: &mut u64,
    skips: &mut Vec<ToolSkip>,
    limit_hit: &mut bool,
) -> Result<(), String> {
    if search_files_hard_limit_hit(*scanned_files, *walked_bytes, matches.len()) {
        *limit_hit = true;
        return Ok(());
    }
    let entries = match fs::read_dir(root) {
        Ok(e) => e,
        Err(err) => {
            *skipped_files += 1;
            *skipped_unreadable_files += 1;
            skips.push(ToolSkip {
                path: root.to_string_lossy().to_string(),
                reason: format!("Unreadable directory: {err}"),
                size_bytes: None,
                limit_bytes: None,
                actionable_next_tool: None,
                suggested_args: None,
            });
            return Ok(());
        }
    };
    for entry in entries.filter_map(Result::ok) {
        if search_files_hard_limit_hit(*scanned_files, *walked_bytes, matches.len()) {
            *limit_hit = true;
            return Ok(());
        }
        let path = entry.path();
        let file_type = match entry.file_type() {
            Ok(ft) => ft,
            Err(_) => {
                *skipped_files += 1;
                *skipped_unreadable_files += 1;
                skips.push(ToolSkip {
                    path: path.to_string_lossy().to_string(),
                    reason: "Failed to determine file type".to_string(),
                    size_bytes: None,
                    limit_bytes: None,
                    actionable_next_tool: None,
                    suggested_args: None,
                });
                continue;
            }
        };
        if file_type.is_dir() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !ignored_directory_name(&name) {
                let _ = search_dir_coverage(
                    &path,
                    keyword,
                    matches,
                    scanned_files,
                    skipped_files,
                    skipped_large_files,
                    skipped_binary_files,
                    skipped_unreadable_files,
                    walked_bytes,
                    skips,
                    limit_hit,
                );
                if *limit_hit {
                    return Ok(());
                }
            }
            continue;
        }

        let metadata = match fs::metadata(&path) {
            Ok(meta) => meta,
            Err(err) => {
                *skipped_files += 1;
                *skipped_unreadable_files += 1;
                skips.push(ToolSkip {
                    path: path.to_string_lossy().to_string(),
                    reason: format!("Metadata unreadable: {err}"),
                    size_bytes: None,
                    limit_bytes: None,
                    actionable_next_tool: None,
                    suggested_args: None,
                });
                continue;
            }
        };

        let size = metadata.len();
        *walked_bytes = walked_bytes.saturating_add(size);
        if size > MAX_READ_BYTES {
            *skipped_files += 1;
            *skipped_large_files += 1;
            skips.push(ToolSkip {
                path: path.to_string_lossy().to_string(),
                reason: "File is too large for regular search_files".to_string(),
                size_bytes: Some(size),
                limit_bytes: Some(MAX_READ_BYTES),
                actionable_next_tool: Some("search_large_file".to_string()),
                suggested_args: Some(json!({
                    "path": path.to_string_lossy().to_string(),
                    "keyword": keyword,
                })),
            });
            continue;
        }
        if search_files_hard_limit_hit(*scanned_files, *walked_bytes, matches.len()) {
            *limit_hit = true;
            return Ok(());
        }

        match is_binary_file(&path) {
            Ok(true) => {
                *skipped_files += 1;
                *skipped_binary_files += 1;
                skips.push(ToolSkip {
                    path: path.to_string_lossy().to_string(),
                    reason: "Binary file".to_string(),
                    size_bytes: Some(size),
                    limit_bytes: None,
                    actionable_next_tool: None,
                    suggested_args: None,
                });
                continue;
            }
            Err(err) => {
                *skipped_files += 1;
                *skipped_unreadable_files += 1;
                skips.push(ToolSkip {
                    path: path.to_string_lossy().to_string(),
                    reason: format!("Unsniffable/Unreadable: {err}"),
                    size_bytes: Some(size),
                    limit_bytes: None,
                    actionable_next_tool: None,
                    suggested_args: None,
                });
                continue;
            }
            _ => {}
        }

        match fs::read_to_string(&path) {
            Ok(content) => {
                *scanned_files += 1;
                for (index, line) in content.lines().enumerate() {
                    if line.contains(keyword) {
                        matches.push(json!({
                            "path": path.to_string_lossy().to_string(),
                            "line": index + 1,
                            "preview": line.chars().take(240).collect::<String>(),
                        }));
                        if matches.len() >= 100 {
                            *limit_hit = true;
                            return Ok(());
                        }
                    }
                }
            }
            Err(err) => {
                *skipped_files += 1;
                *skipped_unreadable_files += 1;
                skips.push(ToolSkip {
                    path: path.to_string_lossy().to_string(),
                    reason: format!("Read failed: {err}"),
                    size_bytes: Some(size),
                    limit_bytes: None,
                    actionable_next_tool: None,
                    suggested_args: None,
                });
            }
        }
    }
    Ok(())
}

async fn search_large_file_result(
    _paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    _metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    let path = resolve_path(&string_arg(args, "path")?)?;

    let is_binary = is_binary_file(&path).map_err(|e| format!("failed to sniff file: {e}"))?;
    if is_binary {
        let skip = ToolSkip {
            path: path.to_string_lossy().to_string(),
            reason: "Binary file".to_string(),
            size_bytes: fs::metadata(&path).ok().map(|m| m.len()),
            limit_bytes: None,
            actionable_next_tool: None,
            suggested_args: None,
        };
        let coverage = build_tool_coverage_result(
            false,
            false,
            None,
            vec![skip],
            Some("Binary file rejected"),
        );
        return Ok(json!({
            "path": path,
            "keyword": "",
            "matches": Vec::<Value>::new(),
            "coverage": coverage,
        }));
    }

    let keyword = string_arg(args, "keyword")?;
    let context_lines = args
        .get("contextLines")
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        .max(0.0)
        .min(10.0) as usize;
    let max_matches = args
        .get("maxMatches")
        .and_then(Value::as_f64)
        .unwrap_or(100.0)
        .max(1.0)
        .min(500.0) as usize;

    let file = fs::File::open(&path).map_err(|e| format!("failed to open file: {e}"))?;
    let reader = std::io::BufReader::new(file);
    use std::io::BufRead;

    let mut matches = Vec::new();
    let mut lines = Vec::new();
    let mut match_indices = Vec::new();

    for (index, line_res) in reader.lines().enumerate() {
        let line = line_res.map_err(|e| format!("failed to read line {}: {e}", index + 1))?;
        lines.push(line.clone());
        if line.contains(&keyword) {
            match_indices.push(index);
            if match_indices.len() >= max_matches {
                break;
            }
        }
    }

    let limit_hit = match_indices.len() >= max_matches;
    let mut total_chars = 0;
    let max_chars = 50_000;

    for &match_idx in &match_indices {
        let line_content = &lines[match_idx];
        let line_num = match_idx + 1;

        let start_context = match_idx.saturating_sub(context_lines);
        let end_context = (match_idx + context_lines).min(lines.len() - 1);

        let context_before: Vec<String> = lines[start_context..match_idx].to_vec();
        let context_after: Vec<String> = lines[match_idx + 1..=end_context].to_vec();

        let preview = line_content.chars().take(240).collect::<String>();
        let match_val = json!({
            "line": line_num,
            "preview": preview,
            "contextBefore": context_before,
            "contextAfter": context_after,
        });

        let serialized = match_val.to_string();
        if total_chars + serialized.len() > max_chars {
            break;
        }
        total_chars += serialized.len();
        matches.push(match_val);
    }

    let complete = !limit_hit;
    let coverage = build_tool_coverage_result(
        true,
        complete,
        Some(json!({
            "totalMatchesFound": match_indices.len(),
            "matchesReturned": matches.len(),
            "limitHit": limit_hit,
        })),
        if !complete {
            vec![ToolSkip {
                path: path.to_string_lossy().to_string(),
                reason: "Search truncated/capped due to limits".to_string(),
                size_bytes: fs::metadata(&path).ok().map(|m| m.len()),
                limit_bytes: None,
                actionable_next_tool: Some("search_large_file".to_string()),
                suggested_args: Some(json!({
                    "path": path.to_string_lossy().to_string(),
                    "keyword": keyword,
                    "maxMatches": max_matches * 2,
                })),
            }]
        } else {
            Vec::new()
        },
        None,
    );

    Ok(json!({
        "path": path,
        "keyword": keyword,
        "matches": matches,
        "coverage": coverage,
    }))
}

async fn search_large_file_inner<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    let result = search_large_file_result(paths, args, metadata).await?;
    if let Some(coverage) = result_coverage(&result) {
        emit_incomplete_coverage(app, paths, metadata, "search_large_file", &coverage, true);
    }
    Ok(result)
}

async fn read_large_file_range_result(
    _paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    _metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    let path = resolve_path(&string_arg(args, "path")?)?;

    let is_binary = is_binary_file(&path).unwrap_or(false);
    if is_binary {
        let skip = ToolSkip {
            path: path.to_string_lossy().to_string(),
            reason: "Binary file".to_string(),
            size_bytes: fs::metadata(&path).ok().map(|m| m.len()),
            limit_bytes: None,
            actionable_next_tool: None,
            suggested_args: None,
        };
        let coverage = build_tool_coverage_result(
            false,
            false,
            None,
            vec![skip],
            Some("Binary file rejected"),
        );
        return Ok(json!({
            "path": path,
            "content": "",
            "coverage": coverage,
        }));
    }

    let file = fs::File::open(&path).map_err(|e| format!("failed to open file: {e}"))?;

    let has_bytes = args.contains_key("startByte");
    if has_bytes {
        let start_byte = args
            .get("startByte")
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .max(0.0) as u64;
        let mut end_byte = args
            .get("endByte")
            .and_then(Value::as_f64)
            .unwrap_or((start_byte + 1024) as f64)
            .max(start_byte as f64) as u64;

        let max_bytes = 100_000;
        let mut limit_hit = false;
        if end_byte - start_byte > max_bytes {
            end_byte = start_byte + max_bytes;
            limit_hit = true;
        }

        use std::io::Read;
        use std::io::Seek;
        let mut file = file;
        file.seek(std::io::SeekFrom::Start(start_byte))
            .map_err(|e| format!("seek failed: {e}"))?;
        let len_to_read = (end_byte - start_byte) as usize;
        let mut buffer = vec![0; len_to_read];
        let n = file
            .read(&mut buffer)
            .map_err(|e| format!("read failed: {e}"))?;
        buffer.truncate(n);

        let content = String::from_utf8_lossy(&buffer).to_string();
        let complete = !limit_hit && (n == len_to_read);

        let coverage = build_tool_coverage_result(
            true,
            complete,
            Some(json!({
                "startByte": start_byte,
                "endByte": start_byte + n as u64,
                "bytesRead": n,
            })),
            if !complete {
                vec![ToolSkip {
                    path: path.to_string_lossy().to_string(),
                    reason: "Byte range capped/truncated".to_string(),
                    size_bytes: fs::metadata(&path).ok().map(|m| m.len()),
                    limit_bytes: Some(max_bytes),
                    actionable_next_tool: Some("read_large_file_range".to_string()),
                    suggested_args: Some(json!({
                        "path": path.to_string_lossy().to_string(),
                        "startByte": start_byte + n as u64,
                        "endByte": start_byte + n as u64 + max_bytes,
                    })),
                }]
            } else {
                Vec::new()
            },
            None,
        );

        return Ok(json!({
            "path": path,
            "startByte": start_byte,
            "endByte": start_byte + n as u64,
            "content": content,
            "coverage": coverage,
        }));
    }

    let start_line = args
        .get("startLine")
        .and_then(Value::as_f64)
        .unwrap_or(1.0)
        .max(1.0) as usize;
    let mut end_line = args
        .get("endLine")
        .and_then(Value::as_f64)
        .unwrap_or((start_line + 99) as f64)
        .max(start_line as f64) as usize;

    let max_lines = 1000;
    let mut limit_hit = false;
    if end_line - start_line + 1 > max_lines {
        end_line = start_line + max_lines - 1;
        limit_hit = true;
    }

    use std::io::BufRead;
    let reader = std::io::BufReader::new(file);
    let mut selected_lines = Vec::new();
    let mut line_count = 0;

    for (index, line_res) in reader.lines().enumerate() {
        let line_num = index + 1;
        if line_num >= start_line && line_num <= end_line {
            let line = line_res.map_err(|e| format!("failed to read line {}: {e}", line_num))?;
            selected_lines.push(line);
        }
        line_count = line_num;
        if line_num > end_line {
            break;
        }
    }

    let complete = !limit_hit;
    let coverage = build_tool_coverage_result(
        true,
        complete,
        Some(json!({
            "startLine": start_line,
            "endLine": start_line + selected_lines.len() - 1,
            "linesRead": selected_lines.len(),
            "totalLinesEstimated": line_count,
        })),
        if !complete {
            vec![ToolSkip {
                path: path.to_string_lossy().to_string(),
                reason: "Line range capped/truncated".to_string(),
                size_bytes: fs::metadata(&path).ok().map(|m| m.len()),
                limit_bytes: Some(max_lines as u64),
                actionable_next_tool: Some("read_large_file_range".to_string()),
                suggested_args: Some(json!({
                    "path": path.to_string_lossy().to_string(),
                    "startLine": start_line + selected_lines.len(),
                    "endLine": end_line + max_lines,
                })),
            }]
        } else {
            Vec::new()
        },
        None,
    );

    Ok(json!({
        "path": path,
        "startLine": start_line,
        "endLine": start_line + selected_lines.len() - 1,
        "content": selected_lines.join("\n"),
        "coverage": coverage,
    }))
}

async fn read_large_file_range_inner<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    let result = read_large_file_range_result(paths, args, metadata).await?;
    if let Some(coverage) = result_coverage(&result) {
        emit_incomplete_coverage(
            app,
            paths,
            metadata,
            "read_large_file_range",
            &coverage,
            true,
        );
    }
    Ok(result)
}

fn read_json(args: &BTreeMap<String, Value>) -> Result<Value, String> {
    let value = serde_json::from_str::<Value>(
        &fs::read_to_string(resolve_path(&string_arg(args, "path")?)?)
            .map_err(|error| format!("read json: {error}"))?,
    )
    .map_err(|error| format!("parse json: {error}"))?;
    let query = args
        .get("path_query")
        .or_else(|| args.get("query"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|query| !query.is_empty());
    let Some(query) = query else {
        return Ok(json!({ "value": value }));
    };
    match json_dot_query(&value, query) {
        Some(target) => Ok(json!({ "value": target })),
        None => Ok(json!({
            "found": false,
            "error": {
                "code": "json_path_not_found",
                "message": format!("JSON path '{query}' was not found"),
                "query": query,
            }
        })),
    }
}

fn json_dot_query<'a>(value: &'a Value, query: &str) -> Option<&'a Value> {
    query.split('.').try_fold(value, |current, segment| {
        if segment.is_empty() {
            return None;
        }
        match current {
            Value::Object(map) => map.get(segment),
            Value::Array(items) => segment
                .parse::<usize>()
                .ok()
                .and_then(|index| items.get(index)),
            _ => None,
        }
    })
}

/// Spec §9.7 — report several plan-task state transitions in one call. The
/// board validates every entry first; an invalid batch commits nothing and
/// returns the rejected entries.
/// Spec §7.5 wiring — after a successful file mutation, flip any verified
/// (completed) agentic task whose declared deliverable scope covers the file
/// back to pending review. Best-effort: a reopen failure never fails the edit.
fn reopen_verified_tasks_after_file_mutation(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
) {
    let Some(path) = args.get("path").and_then(Value::as_str) else {
        return;
    };
    let Ok(resolved) = resolve_path(path) else {
        return;
    };
    let _ = crate::task_board::reopen_completed_tasks_touching(app, paths, &resolved);
}

fn plan_transitions_batch(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
) -> Result<Value, String> {
    let entries = args
        .get("transitions")
        .and_then(Value::as_array)
        .ok_or_else(|| "plan_transitions_batch requires a transitions array".to_string())?;
    if entries.is_empty() || entries.len() > 32 {
        return Err("plan_transitions_batch accepts between 1 and 32 transitions".to_string());
    }
    let mut transitions = Vec::with_capacity(entries.len());
    for entry in entries {
        let task_id = entry
            .get("taskId")
            .or_else(|| entry.get("task_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| "every transition requires a taskId".to_string())?;
        let to = entry
            .get("to")
            .and_then(Value::as_str)
            .ok_or_else(|| "every transition requires a target state in `to`".to_string())?;
        let status = match to {
            "queued" => crate::task_board::TaskStatus::Queued,
            "completed" => crate::task_board::TaskStatus::Completed,
            "failed" => crate::task_board::TaskStatus::Failed,
            "cancelled" => crate::task_board::TaskStatus::Cancelled,
            "pending_agent_review" => crate::task_board::TaskStatus::PendingAgentReview,
            other => {
                return Err(format!(
                    "unsupported transition target '{other}'; use queued, completed, failed, cancelled, or pending_agent_review"
                ))
            }
        };
        let reason = entry
            .get("reason")
            .and_then(Value::as_str)
            .map(str::to_string);
        transitions.push((task_id.to_string(), status, reason));
    }
    crate::task_board::apply_plan_transition_batch(app, paths, &transitions)
        .map_err(|error| format!("{error:?}"))
}

fn task_board_status(
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
) -> Result<Value, String> {
    let tasks = crate::task_board::read_tasks(paths).map_err(|error| format!("{error:?}"))?;
    let task_id = args
        .get("task_id")
        .or_else(|| args.get("taskId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(task_id) = task_id {
        let task = tasks
            .iter()
            .find(|task| task.task_id == task_id || task.id == task_id)
            .ok_or_else(|| format!("task not found: {task_id}"))?;
        let observations = crate::task_board::read_observations(paths, &task.task_id)
            .map_err(|error| format!("{error:?}"))?;
        return Ok(json!({
            "task": task,
            "observations": observations,
        }));
    }
    Ok(json!({
        "tasks": tasks
            .into_iter()
            .map(|task| json!({
                "id": task.task_id,
                "description": task.description,
                "status": task.status,
            }))
            .collect::<Vec<_>>()
    }))
}

/// C2 (evidence-pipeline spec): REVIEWER's window into a task's persisted
/// observation log — the truthful `commandRan`/`tool_executed` records — so
/// "verify claims with your own read tools" is a keepable promise for command
/// evidence. Read-only; returns the renderer-compacted (summaries, never raw
/// payloads) records, which were already display-redacted at write time.
///
/// Scope enforcement (never trusted from the model): the requested task must
/// be the bound task itself or a task in its prerequisite/parent chain —
/// the task it waits on, tasks waiting on it, its parent, or a sibling under
/// the same parent (the failure lane reviews prereqs of siblings).
fn read_task_observations(
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    const DEFAULT_TAIL: usize = 50;
    const MAX_TAIL: usize = 200;

    let requested_id = args
        .get("task_id")
        .or_else(|| args.get("taskId"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "read_task_observations requires a task_id".to_string())?;
    let bound_id = metadata
        .task_id
        .as_deref()
        .ok_or_else(|| "read_task_observations requires a bound task context".to_string())?;

    if requested_id != bound_id {
        let tasks = crate::task_board::read_tasks(paths).map_err(|error| format!("{error:?}"))?;
        let find = |id: &str| tasks.iter().find(|task| task.task_id == id);
        let parent_of = |id: &str| -> Option<String> {
            find(id)
                .and_then(|task| task.agentic.as_ref())
                .and_then(|meta| meta.parent_task_id.clone())
        };
        let bound_parent = parent_of(bound_id);
        let requested_parent = parent_of(requested_id);
        let bound_waits_on = find(bound_id).and_then(|task| task.waiting_for_prerequisite.clone());
        let requested_waits_on =
            find(requested_id).and_then(|task| task.waiting_for_prerequisite.clone());
        let in_chain = bound_parent.as_deref() == Some(requested_id)
            || requested_parent.as_deref() == Some(bound_id)
            || (bound_parent.is_some() && bound_parent == requested_parent)
            || bound_waits_on.as_deref() == Some(requested_id)
            || requested_waits_on.as_deref() == Some(bound_id);
        if !in_chain {
            return Err(format!(
                "read_task_observations: task {requested_id} is not in the review scope of {bound_id}"
            ));
        }
    }

    let type_filter = args
        .get("types")
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .filter(|types| !types.is_empty());
    let tail = args
        .get("tail")
        .and_then(Value::as_u64)
        .map(|value| (value as usize).min(MAX_TAIL))
        .unwrap_or(DEFAULT_TAIL);

    let all = crate::task_board::read_observations(paths, requested_id)
        .map_err(|error| format!("{error:?}"))?;
    let total = all.len();
    let filtered = all
        .into_iter()
        .filter(|obs| match &type_filter {
            Some(types) => obs
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(|obs_type| types.iter().any(|wanted| wanted == obs_type)),
            None => true,
        })
        .collect::<Vec<_>>();
    let matched = filtered.len();
    let tailed = filtered
        .into_iter()
        .skip(matched.saturating_sub(tail))
        .collect::<Vec<_>>();

    Ok(json!({
        "taskId": requested_id,
        "totalObservations": total,
        "matchedObservations": matched,
        "returnedObservations": tailed.len(),
        "observations": tailed,
    }))
}

/// Internal progress-only tools that never touch the filesystem or network and
/// carry no completion criteria. They run directly, bypassing the permission
/// classification/broker path entirely (see the run-tool dispatcher), so no
/// permissionRequested/permissionGranted event is ever emitted for them.
fn is_internal_progress_tool(tool_name: &str) -> bool {
    matches!(tool_name, "plan_task_update" | "runtime_doctor_report")
}

/// Validate one `{ taskId, status }` update from a field accessor. Accepts the
/// `task_id` alias. Returns the normalized `(taskId, status)` or a descriptive
/// error — callers validate every update before any event is emitted.
fn validate_plan_task_update<'a>(
    get: impl Fn(&str) -> Option<&'a Value>,
) -> Result<(String, String), String> {
    let task_id = get("taskId")
        .or_else(|| get("task_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "plan_task_update requires a taskId".to_string())?;
    let status = get("status")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if !matches!(status, "in_progress" | "done") {
        return Err(format!(
            "plan_task_update status must be \"in_progress\" or \"done\", got \"{status}\""
        ));
    }
    Ok((task_id.to_string(), status.to_string()))
}

/// PLAN-GATE-001: mark plan task(s) in_progress/done during the Implementing
/// phase. Permission-free — its only effect is progress event(s) the Plan Tasks
/// panel renders; it never touches the filesystem.
///
/// Accepts the single form `{ "taskId": "task-3", "status": "done" }` (with the
/// `task_id` alias) or the batch form `{ "updates": [ { ... }, ... ] }`. Every
/// update is validated up front; if any entry is invalid the whole call fails
/// and no `planTaskUpdated` event is emitted.
fn plan_task_update(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
) -> Result<Value, String> {
    let mut updates: Vec<(String, String)> = Vec::new();
    if let Some(batch) = args.get("updates") {
        let entries = batch
            .as_array()
            .ok_or_else(|| "plan_task_update `updates` must be an array".to_string())?;
        if entries.is_empty() {
            return Err("plan_task_update `updates` must not be empty".to_string());
        }
        for entry in entries {
            let object = entry.as_object().ok_or_else(|| {
                "each plan_task_update in `updates` must be an object".to_string()
            })?;
            updates.push(validate_plan_task_update(|key| object.get(key))?);
        }
    } else {
        updates.push(validate_plan_task_update(|key| args.get(key))?);
    }

    // All updates validated — emit one incremental event per update so the
    // existing store reducer applies them one at a time.
    let plan_id_arg = args
        .get("planId")
        .or_else(|| args.get("plan_id"))
        .and_then(Value::as_str);
    let task_registry = app.state::<crate::plan_gate::PlanTaskRegistry>();
    let plan_id = task_registry.resolve_plan_id(plan_id_arg)?;
    let request_id = task_registry.request_id(&plan_id);
    let tasks = task_registry.apply_updates(&plan_id, &updates)?;

    for (task_id, status) in &updates {
        let _ = emit_execution_event(
            app,
            paths,
            &ExecutionEvent {
                event_type: ExecutionEventType::PlanTaskUpdated,
                payload: json!({
                    "planId": &plan_id,
                    "requestId": &request_id,
                    "taskId": task_id,
                    "status": status,
                }),
            },
        );
    }
    let applied: Vec<Value> = updates
        .iter()
        .map(|(task_id, status)| json!({ "taskId": task_id, "status": status }))
        .collect();
    let remaining: Vec<Value> = tasks
        .into_iter()
        .filter(|task| task.status != "done")
        .map(|task| json!({ "taskId": task.id, "label": task.label, "status": task.status }))
        .collect();
    Ok(json!({ "ok": true, "planId": plan_id, "updates": applied, "remainingTasks": remaining }))
}

pub(crate) fn registry() -> Vec<ToolDefinition> {
    let mut definitions: Vec<ToolDefinition> = TOOL_NAMES
        .iter()
        .map(|name| tool_definition(name))
        .collect();
    // MCP tools discovered from connected user-configured servers join the
    // registry as first-class entries so the schema prompt, validation,
    // repair, and permission pipeline all see them without special cases.
    definitions.extend(crate::mcp::mcp_tool_definitions());
    definitions
}

fn tool_definition(name: &str) -> ToolDefinition {
    let (required, properties, level, network) = match name {
        "cave_tools_search" => (
            vec!["family"],
            vec![(
                "family",
                "string",
                r#"Tool family to expose for this run. Must be exactly one of: "browser", "debug", or "web_search"."#,
            )],
            "low",
            false,
        ),
        "git_status" | "git_branches" => (Vec::new(), Vec::new(), "low", false),
        "git_diff" => (
            Vec::new(),
            vec![
                (
                    "scopeKind",
                    "string",
                    r#"Optional diff scope: "all", "file", or "folder". Omit for the full working-tree diff."#,
                ),
                (
                    "path",
                    "string",
                    "Workspace-relative file or folder path. Required when scopeKind is file or folder.",
                ),
                (
                    "scope",
                    "object",
                    r#"Optional object form: { "kind": "all" | "file" | "folder", "path": "src/file.ts" }."#,
                ),
            ],
            "low",
            false,
        ),
        "read_file" | "list_directory" | "watch_file" | "watch_directory" => {
            (
                vec!["path"],
                vec![(
                    "path",
                    "string",
                    "Absolute or workspace-relative path to the file or directory.",
                )],
                "low",
                false,
            )
        }
        "read_file_range" => (
            vec!["path", "startLine", "endLine"],
            vec![
                (
                    "path",
                    "string",
                    "Absolute or workspace-relative path to the file.",
                ),
                (
                    "startLine",
                    "number",
                    "Line number to begin reading from (1-indexed, inclusive).",
                ),
                (
                    "endLine",
                    "number",
                    "Line number to stop reading at (1-indexed, inclusive).",
                ),
            ],
            "low",
            false,
        ),
        "multi_range_read" => (
            vec!["ranges"],
            vec![(
                "ranges",
                "array",
                "One to 64 independently labeled { path, startLine, endLine } reads. Each successful result includes a file identity for later optimistic edits; sibling errors do not erase successes.",
            )],
            "low",
            false,
        ),
        "context_search" => (
            vec!["queries"],
            vec![(
                "queries",
                "array",
                "One to 64 bounded contextual text-search queries: { path?, pattern, contextLines? }. Patterns are regular expressions when valid and literal substrings otherwise. This is not semantic symbol inspection.",
            )],
            "low",
            false,
        ),
        "read_around_match" => (
            vec!["path", "line"],
            vec![
                (
                    "path",
                    "string",
                    "Absolute or workspace-relative path to the file.",
                ),
                (
                    "line",
                    "number",
                    "The line number to center the context window on (1-indexed). Typically a line number returned by search_files.",
                ),
                (
                    "before",
                    "number",
                    "Number of lines to include above the target line. Omit or set to 0 for none.",
                ),
                (
                    "after",
                    "number",
                    "Number of lines to include below the target line. Omit or set to 0 for none.",
                ),
            ],
            "low",
            false,
        ),
        "write_file" => (
            vec!["path", "content"],
            vec![
                (
                    "path",
                    "string",
                    "Absolute or workspace-relative path to write. Parent directories are created automatically.",
                ),
                (
                    "content",
                    "string",
                    "Full UTF-8 text content to write. Overwrites the file if it exists. Use write_file_chunked for content too large to send in one call.",
                ),
                (
                    "expectedBase",
                    "object",
                    "Required when the target exists: { sha256, byteLength, modifiedAt? } identity returned by a read. A mismatch fails with stale_base before mutation.",
                ),
                (
                    "createIfMissing",
                    "boolean",
                    "Must be true to create a new file. Existing files still require expectedBase.",
                ),
            ],
            "medium",
            false,
        ),
        "write_file_chunked" => (
            vec!["path", "content", "mode"],
            vec![
                (
                    "path",
                    "string",
                    "Absolute or workspace-relative path to write. Use the same path across all chunks of the same file.",
                ),
                (
                    "content",
                    "string",
                    "The chunk of UTF-8 text to write in this call.",
                ),
                (
                    "mode",
                    "string",
                    r#""start" writes the first chunk, overwriting any existing file. "append" appends this chunk to the file started with "start". "finish" appends the final chunk. Always call "start" first, "append" for middle chunks, "finish" for the last chunk. Do not use "append" without a prior "start" on the same path."#,
                ),
                (
                    "expectedBase",
                    "object",
                    "Required current file identity for every operation on an existing file, including each append or finish.",
                ),
                (
                    "createIfMissing",
                    "boolean",
                    "Must be true only when this call is allowed to create a missing target.",
                ),
            ],
            "medium",
            false,
        ),
        "edit_file" => (
            vec!["path", "old_string", "new_string", "expectedBase"],
            vec![
                (
                    "path",
                    "string",
                    "Absolute or workspace-relative path to the file to edit.",
                ),
                (
                    "old_string",
                    "string",
                    "The exact string to find and replace. Must match exactly once in the file - if it appears zero or more than once the edit fails. Include enough surrounding context to make it unique.",
                ),
                (
                    "new_string",
                    "string",
                    "The replacement string. Use an empty string to delete old_string.",
                ),
                (
                    "expectedBase",
                    "object",
                    "Required { sha256, byteLength, modifiedAt? } identity returned by a current read. A mismatch returns stale_base and performs no write.",
                ),
                (
                    "occurrence",
                    "number",
                    "Optional 1-based occurrence to replace. Omit to require a unique normalized match.",
                ),
            ],
            "medium",
            false,
        ),
        "apply_patch" => (
            vec!["patches"],
            vec![(
                "patches",
                "array",
                "Staged multi-file commit with verified rollback: [{ path, expectedBase, hunks: [{ oldText, newText, occurrence? }] }]. All bases and hunks validate before the durable transaction begins. A partial rollback is reported distinctly and recovery artifacts are retained.",
            )],
            "medium",
            false,
        ),
        "run_command" => (
            vec!["command"],
            vec![
                (
                    "command",
                    "string",
                    r#"Command to execute in Flint, Code Dweller's deterministic batch shell.

Use the Bash/POSIX-shaped subset: pipelines, `&&`, `||`, `;`, `!`, `<`, `>`, `>>`, `2>`, `2>&1`, `&>`, single/double quotes, backslash escapes, `$VAR`, `${VAR}`, `${VAR:-default}`, `${VAR:=default}`, `${VAR:+alternate}`, `${#VAR}`, `$(command)`, `$((arithmetic))`, and `*`/`?` globs.

Builtins include cd, pwd, echo, printf, test, export, unset, ls, cat, mkdir, rm, cp, mv, touch, head, tail, wc, sort, uniq, grep, sed substitution, and simple awk field printing. Manifested developer tools include git, cargo, rustc, bun, node, python, and rg when installed.

Unsupported control flow, functions, arrays, here-documents, process substitution, eval, and advanced parameter patterns return a structured error; rewrite with supported syntax or separate tool calls. Never emit PowerShell or CMD syntax."#,
                ),
                (
                    "cwd",
                    "string",
                    "Absolute Windows path for the working directory.\nUse the current workspace root or one of its existing subdirectories.\nOmit only when the tool should use its default working directory.\nThe directory must already exist - this tool does not create it.",
                ),
                (
                    "runtime",
                    "string",
                    r#"Optional execution lane. Omit or use "flint" for the deterministic agent shell. "powershell" is a user-selected verbatim fallback only and never receives automatic fallthrough from a Flint rejection."#,
                ),
            ],
            "high",
            true,
        ),
        "validate_project" => (
            Vec::new(),
            vec![
                (
                    "changedFiles",
                    "array",
                    "Workspace-relative files changed by the task. Manifest triggers select applicable validation commands from .codedweller/project-validation.json.",
                ),
                (
                    "includeFullSuite",
                    "boolean",
                    "Whether full_suite commands may run. Defaults to false.",
                ),
                (
                    "commandIds",
                    "array",
                    "Optional explicit manifest command ids. Unknown ids fail before execution.",
                ),
                (
                    "captureBaseline",
                    "boolean",
                    "Capture failed mandatory command fingerprints as task-start baseline evidence for later deterministic pre-existing-failure comparison.",
                ),
            ],
            "high",
            false,
        ),
        "runtime_doctor_report" => (
            Vec::new(),
            Vec::new(),
            "low",
            false,
        ),
        "search_files" => (
            vec!["path", "keyword"],
            vec![
                (
                    "path",
                    "string",
                    "Absolute or workspace-relative path to the directory to search recursively.",
                ),
                (
                    "keyword",
                    "string",
                    "Literal string or regex pattern to search for across all files under path. Returns matching file paths and line numbers.",
                ),
            ],
            "low",
            false,
        ),
        "search_large_file" => (
            vec!["path", "keyword"],
            vec![
                (
                    "path",
                    "string",
                    "Absolute or workspace-relative path to a single file reported as file_too_large by search_files. Do not use for normal-sized files.",
                ),
                (
                    "keyword",
                    "string",
                    "Literal string or regex pattern to search for within this file.",
                ),
                (
                    "contextLines",
                    "number",
                    "Number of lines to include above and below each match. Defaults to 2 if omitted.",
                ),
                (
                    "maxMatches",
                    "number",
                    "Maximum number of matches to return. Use to cap results on high-frequency patterns.",
                ),
            ],
            "low",
            false,
        ),
        "read_large_file_range" => (
            vec!["path"],
            vec![
                (
                    "path",
                    "string",
                    "Absolute or workspace-relative path to a file reported as file_too_large.",
                ),
                (
                    "startLine",
                    "number",
                    "Line number to begin reading from (1-indexed, inclusive). Use when you know the line range.",
                ),
                (
                    "endLine",
                    "number",
                    "Line number to stop reading at (1-indexed, inclusive).",
                ),
                (
                    "startByte",
                    "number",
                    "Byte offset to begin reading from. Use only when the file has no line structure. Prefer startLine/endLine for text files.",
                ),
                (
                    "endByte",
                    "number",
                    "Byte offset to stop reading at. Pair with startByte only.",
                ),
            ],
            "low",
            false,
        ),
        "run_process_check" => (
            vec!["name"],
            vec![(
                "name",
                "string",
                "Executable filename exactly as it appears in the Windows process list.\nAlways include the file extension: llama-server.exe not llama-server, node.exe not node.\nReturns the PID and status if running, or a not-found result if it is not.\nFor richer process inspection, use run_command with Get-Process.",
            )],
            "low",
            false,
        ),
        "http_request" => (
            vec!["url", "method"],
            vec![
                (
                    "url",
                    "string",
                    "The request URL. Must be a localhost or loopback endpoint (e.g. http://127.0.0.1:8080/path). External URLs are not permitted.",
                ),
                (
                    "method",
                    "string",
                    r#"HTTP method string. Use "GET" for read-only retrieval and "POST" for sending a body. Must be uppercase."#,
                ),
                (
                    "body",
                    "string",
                    r#"Request body serialized to a plain string. Do not pass a JavaScript object - serialize it first. For JSON APIs: convert your payload to a JSON string before putting it here, then set Content-Type to application/json in headers. Example body value: "{\"prompt\": \"hello\", \"max_tokens\": 100}". Omit entirely for GET requests."#,
                ),
                (
                    "headers",
                    "object",
                    r#"HTTP headers as a flat object of string keys to string values. Example: {"Content-Type": "application/json"}. Values must be strings - do not nest objects or arrays inside header values. Omit if no custom headers are needed."#,
                ),
            ],
            "medium",
            true,
        ),
        "brave_search" => (
            vec!["query"],
            vec![
                ("query", "string", "Natural language search query for the live web through Brave Search API."),
                (
                    "count",
                    "number",
                    "Maximum number of search results to return. Defaults to 10 if omitted.",
                ),
            ],
            "medium",
            false,
        ),
        "duckduckgo_search" => (
            vec!["query"],
            vec![
                ("query", "string", "Natural language search query for the live web through the local duckduckgo-search Python library."),
                (
                    "max_results",
                    "number",
                    "Maximum number of search results to return. Defaults to 10 if omitted.",
                ),
            ],
            "medium",
            false,
        ),
        "tavily_search" => (
            vec!["query"],
            vec![
                ("query", "string", "Natural language search query for the live web."),
                (
                    "max_results",
                    "number",
                    "Maximum number of search results to return. Defaults to 5 if omitted.",
                ),
                (
                    "search_depth",
                    "string",
                    r#""basic" for fast surface-level results. "advanced" for deeper, slower retrieval with more content per result. Omit for basic."#,
                ),
            ],
            "medium",
            false,
        ),
        "read_json" => (
            vec!["path"],
            vec![
                (
                    "path",
                    "string",
                    "Absolute or workspace-relative path to a .json file. The file is parsed and its value returned. Use dot-notation path queries for manifests, config, and structured artifacts.",
                ),
                (
                    "path_query",
                    "string",
                    "Optional dot-notation query for a subtree within the parsed JSON value, such as scripts.build or dependencies.react. Omit to return the full value.",
                ),
            ],
            "low",
            false,
        ),
        "task_board_status" => (
            Vec::new(),
            vec![(
                "task_id",
                "string",
                "Optional task id. Omit to list every task's id, description, and status; provide a task id for full task detail plus observations.",
            )],
            "low",
            false,
        ),
        "plan_transitions_batch" => (
            vec!["transitions"],
            vec![(
                "transitions",
                "array",
                r#"1-32 transitions applied as one atomic batch: [{ "taskId": "...", "to": "queued|completed|failed|cancelled|pending_agent_review", "reason": "optional note" }]. If any entry is invalid the whole batch is rejected with per-entry codes and nothing commits."#,
            )],
            "medium",
            false,
        ),
        "read_task_observations" => (
            vec!["task_id"],
            vec![
                (
                    "task_id",
                    "string",
                    "Task id whose persisted observation log to read. Must be the task under review or a task in its prerequisite/parent chain.",
                ),
                (
                    "types",
                    "array",
                    r#"Optional observation-type filter, e.g. ["commandRan"] for command execution records (command, exit code, output summaries) or ["tool_executed"] for tool call records. Omit for all types."#,
                ),
                (
                    "tail",
                    "number",
                    "Maximum number of most-recent matching observations to return. Defaults to 50; capped at 200.",
                ),
            ],
            "low",
            false,
        ),
        "knowledge_search" => (
            vec!["query"],
            vec![
                (
                    "query",
                    "string",
                    "Natural language description of what you are looking for in memory. Used for semantic matching against node titles and summaries. Run this before knowledge_write; if the intended memory is still needed afterward, retry knowledge_write rather than write_file.",
                ),
                (
                    "limit",
                    "number",
                    "Maximum number of matching nodes to return. Defaults to 10 if omitted.",
                ),
                (
                    "sessionId",
                    "string",
                    r#"The current session identifier. Pass the session ID from your context, or "default" if none is available."#,
                ),
            ],
            "low",
            false,
        ),
        "knowledge_query" => (
            Vec::new(),
            vec![
                (
                    "context",
                    "string",
                    "Free-text description of what you are trying to recall or look up. Used to rank nodes by relevance. Omit to retrieve by type only.",
                ),
                (
                    "type",
                    "string",
                    "Node type filter. Valid values: fact, decision, pattern, skill, playbook, contact, project, hypothesis, source, question. Omit to search across all types.",
                ),
                (
                    "limit",
                    "number",
                    "Maximum number of ranked results to return. Defaults to 10 if omitted.",
                ),
                (
                    "sessionId",
                    "string",
                    r#"The current session identifier. Pass the session ID from your context, or "default" if none is available."#,
                ),
            ],
            "low",
            false,
        ),
        "knowledge_write" => (
            vec!["nodeId", "type", "title", "summary", "content"],
            vec![
                (
                    "nodeId",
                    "string",
                    "Unique identifier for this memory node. Format: type-short-description using snake_case, e.g. fact-user-prefers-dark-mode. Must be unique across all nodes. Never use write_file for memory nodes; if this write is rejected for search_before_write_required, run knowledge_search and then retry knowledge_write with this same nodeId.",
                ),
                (
                    "type",
                    "string",
                    "Node type from the registry. Valid values: fact, decision, pattern, skill, playbook, contact, project, hypothesis, source, question. Read the registry via knowledge_get_registry before using an unfamiliar type.",
                ),
                (
                    "title",
                    "string",
                    "Short human-readable title for this node, 5-10 words.",
                ),
                (
                    "summary",
                    "string",
                    "1-2 sentence summary of what this node contains. Used in index lookups - make it specific enough to retrieve this node by relevance.",
                ),
                (
                    "content",
                    "string",
                    "Full content of the node. 50 to 300 lines maximum. If content exceeds this, split into sequential nodes using nodeId-part1, nodeId-part2.",
                ),
                (
                    "edges",
                    "array",
                    r#"Array of edge objects linking this node to related nodes. Each edge: {"type": "edge_type", "targetNodeId": "existing-node-id"}. Valid edge types: supports, contradicts, depends_on, derived_from, related_to, part_of, preceded_by, followed_by, authored, tagged. Omit if none."#,
                ),
                (
                    "confidence",
                    "number",
                    "How confident you are in this memory, from 0.0 to 1.0. Use 0.9-1.0 for confirmed facts, 0.5-0.7 for inferences, 0.1-0.4 for hypotheses.",
                ),
                (
                    "bookmarked",
                    "boolean",
                    "Set to true to pin this node for priority recall. Use sparingly. Defaults to false.",
                ),
                (
                    "sessionId",
                    "string",
                    r#"The current session identifier. Pass the session ID from your context, or "default" if none is available."#,
                ),
                (
                    "incognito",
                    "boolean",
                    "Set to true to write this node for the current session only, without persisting to long-term memory. Defaults to false.",
                ),
            ],
            "medium",
            false,
        ),
        "knowledge_get_registry" => (Vec::new(), Vec::new(), "low", false),
        "browser_navigate" => (
            vec!["url"],
            vec![(
                "url",
                "string",
                "Full URL to navigate to, including protocol: https:// or http://. Web pages only - file://, data:, javascript:, and other non-web schemes are refused (to read a local file, use the read_file tool instead).\nThe browser waits for the initial page load before returning.\nAfter navigation the DOM is new - all previous refs are invalid.\nAlways call browser_snapshot after navigating to get fresh refs before using any other browser tools.",
            )],
            "low",
            true,
        ),
        "browser_scrape" => (
            vec!["selector"],
            vec![(
                "selector",
                "string",
                "CSS selector identifying elements to extract text from.\nReturns the innerText of all matching elements - visible text only, no HTML markup.\nPrefer specific selectors (IDs, data attributes) over generic tag names to avoid pulling unrelated content.\nExamples: '#results-container', '[data-testid=\"item\"]', '.post-body'.\nIf the selector matches nothing, an empty result is returned.",
            )],
            "low",
            false,
        ),
        "browser_search" => (
            vec!["query"],
            vec![(
                "query",
                "string",
                r#"Search query to submit via the browser address bar or default search engine.
Equivalent to the user typing the query and pressing Enter.
This does not interact with in-page search (Ctrl+F).
To interact with a search input field already on a page, use browser_fill followed by browser_press_key with key "Enter"."#,
            )],
            "low",
            true,
        ),
        "browser_screenshot" | "browser_snapshot" => (Vec::new(), Vec::new(), "low", false),
        "browser_eval" => (
            vec!["expression"],
            vec![(
                "expression",
                "string",
                "JavaScript expression to evaluate in the current managed browser page.\nUse this when DOM refs are insufficient for inspecting runtime state or diagnosing a page.\nThe return value must be JSON-serializable.\nThis can execute arbitrary page-context code and therefore requires explicit debug-evaluation permission.\nExamples: 'document.title', 'document.querySelectorAll(\".card\").length', 'JSON.stringify(localStorage)'.",
            )],
            "high",
            false,
        ),
        "browser_click" => (
            vec!["ref"],
            vec![
                (
                    "ref",
                    "string",
                    "CDP node reference ID of the element to click.\nYou MUST obtain this from a browser_snapshot or browser_screenshot call made immediately before this action in the same sequence.\nDo NOT reuse a ref from a previous step - if the page changed at all (navigation, DOM update, modal open/close), the ref is stale and the click will target the wrong node or fail.\nIf in doubt, call browser_snapshot again for fresh refs.",
                ),
                (
                    "intent",
                    "string",
                    "One sentence describing what this click is intended to accomplish in the context of the current task. Be specific - not 'click button' but 'submit the login form to authenticate as the test user'. Used for action logging and narration.",
                ),
            ],
            "high",
            false,
        ),
        "browser_fill" => (
            vec!["ref", "text"],
            vec![
                (
                    "ref",
                    "string",
                    "CDP node reference ID of the input, textarea, or contenteditable element to fill.\nObtain from a browser_snapshot or browser_screenshot call immediately before this action.\nDo not reuse stale refs.\nThe target must be an editable field - filling a non-editable element will fail silently.",
                ),
                (
                    "text",
                    "string",
                    "Exact text to type into the field.\nReplaces any existing value.\nFor multi-line fields, use \\n for line breaks.\nDo not include surrounding quotes in the value - pass the raw string.",
                ),
            ],
            "high",
            false,
        ),
        "browser_select" => (
            vec!["ref", "value"],
            vec![
                (
                    "ref",
                    "string",
                    "CDP node reference ID of the <select> element.\nObtain from a browser_snapshot or browser_screenshot call made before this action.\nStale refs will target the wrong element.",
                ),
                (
                    "value",
                    "string",
                    r#"The value attribute of the <option> to select - NOT the visible display text.
For example, if the DOM contains <option value="us">United States</option>, pass "us" here, not "United States".
Check the snapshot output to find the correct value attribute.
Passing the display label will fail."#,
                ),
            ],
            "high",
            false,
        ),
        "browser_scroll" => (
            Vec::new(),
            vec![
                (
                    "ref",
                    "string",
                    "CDP node reference ID of the element to scroll.\nTo scroll the main page, use the document root ref from browser_snapshot.\nTo scroll an inner panel, modal, or overflow container, use that element's specific ref.\nObtain from a browser_snapshot call.",
                ),
                (
                    "delta",
                    "number",
                    "Scroll distance in pixels as a signed integer.\nPositive scrolls DOWN; negative scrolls UP.\nUse 300-500 for standard page scrolling, 800-1500 to jump to the bottom of longer pages.",
                ),
            ],
            "medium",
            false,
        ),
        "browser_press_key" => (
            vec!["key"],
            vec![(
                "key",
                "string",
                r#"CDP key identifier string - case-sensitive and must match exactly.
Common values: "Enter", "Tab", "Escape", "Backspace", "Delete", "ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "Home", "End", "PageUp", "PageDown", "F5".
Do NOT use lowercase ("enter" will fail).
Do NOT use aliases like "Return" - the correct value is "Enter".
Do NOT use display names like "Ctrl" - key modifiers are not supported here."#,
            )],
            "high",
            false,
        ),
        "browser_wait_for" => (
            vec!["condition"],
            vec![(
                "condition",
                "string",
                "A CSS selector or URL substring to wait for before returning.\nFor element-based waits: pass a CSS selector that appears in the DOM when the page is ready, e.g. '#results-loaded' or '.content-visible'.\nFor navigation waits: pass a URL substring that appears in the address bar once the target page loads, e.g. '/dashboard' or '?step=2'.\nThe tool polls until the condition is satisfied or a timeout elapses.\nOn timeout it returns a failure result - always check before proceeding.",
            )],
            "medium",
            false,
        ),
        "debug_attach" => (
            vec!["endpoint"],
            vec![(
                "endpoint",
                "string",
                "Local CDP HTTP or WebSocket endpoint to attach the debugger to.\nFormat: http://127.0.0.1:PORT or ws://127.0.0.1/devtools/page/UUID.\nOnly localhost/loopback endpoints are permitted - external hosts are blocked.\nThe target process must have been started with --remote-debugging-port=PORT to expose this endpoint.\nExample: 'http://127.0.0.1:9222'.\nCall this tool first before any other debug_ tool in a session.\nYou cannot debug_dom, debug_eval, or debug_drive without attaching first.",
            )],
            "high",
            true,
        ),
        "debug_dom" => (
            Vec::new(),
            vec![(
                "selector",
                "string",
                "CSS selector to query in the attached page's live DOM.\nReturns all matching elements with their attributes, properties, and CDP node reference IDs.\nUse the returned ref IDs in subsequent debug_drive calls.\nRun debug_attach before using this tool.\nIf the DOM has changed since your last query, run debug_dom again to get current refs - stale refs will target wrong nodes.",
            )],
            "medium",
            false,
        ),
        "debug_console" | "debug_network" | "debug_screenshot" | "debug_detach" => {
            (Vec::new(), Vec::new(), "medium", false)
        }
        "debug_eval" => (
            vec!["expression"],
            vec![(
                "expression",
                "string",
                "JavaScript expression to evaluate in the context of the attached page.\nThe return value must be JSON-serializable.\nUse for reading runtime state only: inspecting variables, checking localStorage or sessionStorage, reading React/Zustand store state, counting DOM nodes.\nDo NOT use this to mutate state or trigger side effects - use debug_drive for interactions.\nIf the expression throws, the error is returned as the result.\nExamples: 'document.title', 'window.**zustand_store**.getState().messages.length', 'JSON.stringify(localStorage)'.",
            )],
            "high",
            false,
        ),
        "debug_drive" => (
            vec!["action", "ref"],
            vec![
                (
                    "action",
                    "string",
                    r#"The interaction type to perform.
Exactly one of:
"click" - click the target element;
"fill" - type text into an input or editable field;
"select" - choose an option by value attribute;
"scroll" - scroll the element by a signed pixel delta;
"hover" - move the pointer over the element without clicking.
Must be one of these exact lowercase strings.
No other values are accepted."#,
                ),
                (
                    "ref",
                    "string",
                    "CDP node reference ID of the target element.\nObtain from a prior debug_dom call or a debug snapshot.\nRefs are tied to the live DOM at the moment they were queried.\nIf the page or component has re-rendered since then, call debug_dom again to get fresh refs before driving.",
                ),
                (
                    "text",
                    "string",
                    r#"Text to type into the target element.
Required when action is "fill".
Omit for all other action types.
Replaces the existing field value."#,
                ),
                (
                    "key",
                    "string",
                    r#"CDP key identifier for keyboard input.
Required when driving keyboard events.
Use exact CDP key names: "Enter", "Tab", "Escape", "ArrowDown", etc.
Omit for non-keyboard actions (click, fill, select, scroll, hover)."#,
                ),
            ],
            "high",
            false,
        ),
        "echo_test" => (Vec::new(), Vec::new(), "low", false),
        "plan_task_update" => (
            Vec::new(),
            vec![
                (
                    "planId",
                    "string",
                    r#"Optional accepted plan id. Usually omit this: the runtime targets the active plan checklist. Provide only when asked to disambiguate."#,
                ),
                (
                    "taskId",
                    "string",
                    r#"Single-update form: plan task id from the accepted plan's task list, e.g. "task-2". Provide alongside "status"."#,
                ),
                (
                    "status",
                    "string",
                    r#"Single-update form: new status for the task, "in_progress" or "done"."#,
                ),
                (
                    "updates",
                    "array",
                    r#"Batch form: an array of { "taskId": "task-N", "status": "in_progress" | "done" } objects. Use only to reconcile several tasks that were completed in one physical edit/build pass; prefer the single form for live per-task progress."#,
                ),
            ],
            "low",
            false,
        ),
        _ => (Vec::new(), Vec::new(), "low", false),
    };
    let requires_permission = !matches!(
        name,
        "knowledge_search"
            | "knowledge_query"
            | "knowledge_get_registry"
            | "task_board_status"
            | "read_task_observations"
            | "cave_tools_search"
            | "echo_test"
            | "plan_task_update"
            | "runtime_doctor_report"
    );
    let mut properties = properties;
    if requires_permission {
        properties.push((
            "agentIntent",
            "string",
            "One sentence stating why you are calling this tool right now. Place this value inside your tool call arguments - do not write it as visible text in your response.",
        ));
    }
    ToolDefinition {
        name: name.to_string(),
        description: format!("Code Dweller tool: {name}"),
        input_schema: ToolSchema {
            schema_type: "object".to_string(),
            properties: properties
                .into_iter()
                .map(|(key, property_type, description)| {
                    (
                        key.to_string(),
                        ToolProperty {
                            property_type: property_type.to_string(),
                            description: description.to_string(),
                        },
                    )
                })
                .collect(),
            required: required.into_iter().map(ToString::to_string).collect(),
        },
        permission_level: level.to_string(),
        requires_permission,
        requires_network_check: network,
    }
}

#[cfg(test)]
fn native_input_search() -> Vec<NativeToolCallInput> {
    vec![NativeToolCallInput {
        id: Some("native-1".to_string()),
        call_type: Some("function".to_string()),
        function: Some(NativeFunctionCall {
            name: Some("search_files".to_string()),
            arguments: Some(r#"{"path":"src","keyword":"Tool"}"#.to_string()),
        }),
    }]
}

fn envelope(nonce: &str, body: &str) -> String {
    format!("{OPEN_PREFIX}{nonce}>>>\n{body}\n{CLOSE_PREFIX}{nonce}>>>")
}

pub(crate) fn build_tool_format_correction(error: &ToolFormatError) -> String {
    format!(
        "[Tool format error]\n{}\n\nExpected envelope shape:\n{}\n\n{}",
        error.message, error.expected_envelope, error.retry_instruction
    )
}

fn format_error(reason: &str, message: &str, tool_name: Option<&str>) -> ToolFormatError {
    let expected_schema = tool_name.and_then(|name| {
        registry()
            .into_iter()
            .find(|tool| tool.name == name)
            .map(|tool| tool.input_schema)
    });
    ToolFormatError {
        reason: reason.to_string(),
        message: message.to_string(),
        expected_envelope: envelope("{nonce}", r#"[{"name":"search_files","arguments":{"path":"src","keyword":"text"}}]"#),
        tool_name: tool_name.map(ToString::to_string),
        expected_schema,
        retry_instruction: "If tool use is still needed, retry with a corrected envelope only. Otherwise answer normally without tool metadata.".to_string(),
    }
}

fn expected_envelope_shape(nonce: &str) -> String {
    envelope(
        nonce,
        r#"[{"name":"search_files","arguments":{"path":"src","keyword":"text"}}]"#,
    )
}

fn parse_argument_object(raw: &str) -> Result<BTreeMap<String, Value>, String> {
    let value = serde_json::from_str::<Value>(raw).map_err(|error| error.to_string())?;
    let Some(object) = value.as_object() else {
        return Err("arguments JSON must be an object".to_string());
    };
    Ok(object
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect())
}

pub(crate) fn matches_json_type(value: &Value, property_type: &str) -> bool {
    match property_type {
        "string" => value.is_string(),
        "number" => value.as_f64().is_some_and(f64::is_finite),
        "boolean" => value.is_boolean(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        _ => true,
    }
}

fn detect_failed_tool_intent_expression(content: &str) -> Option<(String, String)> {
    let normalized = strip_complete_leading_think_blocks(&normalize_newlines(content))
        .trim()
        .to_string();
    if normalized.is_empty()
        || normalized.contains("```")
        || normalized.contains("~~~")
        || normalized.starts_with('>')
        || normalized.starts_with('"')
        || normalized.starts_with('\'')
        || normalized.starts_with('`')
    {
        return None;
    }
    let lines = normalized
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>();
    if lines.len() != 1 {
        return None;
    }
    let line = lines[0];
    let open_index = line.find('(')?;
    if !line.ends_with(')') || line.len() > 340 {
        return None;
    }
    let name = line[..open_index].trim();
    if !registry()
        .iter()
        .any(|tool| tool.name.eq_ignore_ascii_case(name))
    {
        return None;
    }
    let canonical = registry()
        .into_iter()
        .find(|tool| tool.name.eq_ignore_ascii_case(name))
        .map(|tool| tool.name)?;
    Some((line.to_string(), canonical))
}

/// Tag wrappers an open model may use to emit a tool call as text instead of a
/// native `tool_calls` array (Gemma-style `<tool_code>`, Hermes/Qwen-style
/// `<tool_call>`), including the common mismatched-close-tag form.
const STRAY_TOOL_CALL_OPEN_TAGS: [&str; 2] = ["<tool_code>", "<tool_call>"];

/// Detect a tool call the model emitted as a tag-wrapped JSON object in its
/// visible content rather than as a native `tool_calls` entry, and lift it into a
/// `NativeToolCallInput` so it can be normalized, input-repaired, and executed
/// (CommandCode-style "repair and proceed" instead of reject-and-reprompt: open
/// models tend to repeat a rejected malformed call rather than correct it).
///
/// Strictly scoped to the explicit `<tool_code>`/`<tool_call>` wrappers carrying a
/// JSON object whose `name` is a registered tool, so it cannot misfire on prose or
/// on report content that merely contains JSON.
fn detect_tag_wrapped_native_call(content: &str) -> Option<NativeToolCallInput> {
    let normalized = strip_complete_leading_think_blocks(&normalize_newlines(content));
    let lower = normalized.to_ascii_lowercase();
    let tag_end = STRAY_TOOL_CALL_OPEN_TAGS
        .iter()
        .filter_map(|tag| lower.find(tag).map(|index| index + tag.len()))
        .min()?;
    let json_slice = extract_first_json_object(&normalized[tag_end..])?;
    let value: Value = serde_json::from_str(json_slice).ok()?;
    let object = value.as_object()?;
    let name = object
        .get("name")
        .and_then(Value::as_str)?
        .trim()
        .to_string();
    if name.is_empty()
        || !registry()
            .iter()
            .any(|tool| tool.name.eq_ignore_ascii_case(&name))
    {
        return None;
    }
    // Arguments may be nested under `arguments`/`parameters`, or splayed as sibling
    // keys of `name` (as in `{"name":"write_file","path":...,"content":...}`).
    let arguments = object
        .get("arguments")
        .or_else(|| object.get("parameters"))
        .filter(|value| value.is_object())
        .cloned()
        .unwrap_or_else(|| {
            let mut rest = object.clone();
            rest.remove("name");
            rest.remove("tool");
            rest.remove("tool_name");
            Value::Object(rest)
        });
    Some(NativeToolCallInput {
        id: None,
        call_type: Some("function".to_string()),
        function: Some(NativeFunctionCall {
            name: Some(name),
            arguments: Some(arguments.to_string()),
        }),
    })
}

/// Return the first brace-balanced JSON object substring, honoring string literals
/// and escapes so braces inside string values do not end the scan early.
fn extract_first_json_object(content: &str) -> Option<&str> {
    let start = content.find('{')?;
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (offset, &byte) in content.as_bytes()[start..].iter().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&content[start..start + offset + 1]);
                }
            }
            _ => {}
        }
    }
    None
}

fn normalize_newlines(value: &str) -> String {
    value.replace("\r\n", "\n").replace('\r', "\n")
}

fn strip_complete_leading_think_blocks(value: &str) -> String {
    let mut next = value.to_string();
    loop {
        let trimmed_start = next.trim_start();
        if !trimmed_start.to_ascii_lowercase().starts_with("<think>") {
            return next;
        }
        let Some(close_index) = trimmed_start.to_ascii_lowercase().find("</think>") else {
            return next;
        };
        next = trimmed_start[close_index + "</think>".len()..]
            .trim_start()
            .to_string();
    }
}

pub(crate) fn suppress_tool_envelope_text(content: &str, nonce: &str) -> String {
    if nonce.is_empty() || !content.contains(OPEN_PREFIX) {
        return content.to_string();
    }
    let lines = normalize_newlines(content)
        .split('\n')
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    let open = format!("{OPEN_PREFIX}{nonce}>>>");
    let close = format!("{CLOSE_PREFIX}{nonce}>>>");
    let Some(open_index) = lines.iter().position(|line| line.trim() == open) else {
        return content.to_string();
    };
    let Some(close_index) = lines
        .iter()
        .enumerate()
        .find(|(index, line)| *index > open_index && line.trim() == close)
        .map(|(index, _)| index)
    else {
        return content.to_string();
    };
    let mut kept = Vec::new();
    kept.extend_from_slice(&lines[..open_index]);
    kept.extend_from_slice(&lines[close_index + 1..]);
    kept.join("\n").trim().to_string()
}

fn is_inside_fence(lines: &[String], index: usize) -> bool {
    lines[..index]
        .iter()
        .filter(|line| line.trim_start().starts_with("```"))
        .count()
        % 2
        == 1
}

pub(crate) fn emit_tool_transport_diagnostic(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    result: &CollectToolCallsResult,
    finish_reason: Option<&str>,
    reasoning_content: Option<&str>,
) -> CommandResult<bool> {
    // Cap the reasoning dump so a long chain-of-thought cannot bloat a log line,
    // while still capturing enough to see whether a tool call was emitted into the
    // reasoning channel (the cause of a `source: none` finalize).
    const REASONING_PREVIEW_LIMIT: usize = 8000;
    let mut payload = serde_json::to_value(&result.diagnostics)
        .map_err(|error| CommandError::SerializationFailed(error.to_string()))?;
    if let Value::Object(object) = &mut payload {
        object.insert("source".to_string(), json!(result.source));
        object.insert(
            "correctiveFeedbackPresent".to_string(),
            json!(result.corrective_feedback.is_some()),
        );
        object.insert(
            "formatErrorReason".to_string(),
            json!(result
                .format_error
                .as_ref()
                .map(|error| error.reason.clone())),
        );
        object.insert("finishReason".to_string(), json!(finish_reason));
        if let Some(reasoning) = reasoning_content {
            object.insert("reasoningLength".to_string(), json!(reasoning.len()));
            let (preview, truncated) = match reasoning.char_indices().nth(REASONING_PREVIEW_LIMIT) {
                Some((byte_idx, _)) => (&reasoning[..byte_idx], true),
                None => (reasoning, false),
            };
            object.insert("reasoningContent".to_string(), json!(preview));
            object.insert("reasoningTruncated".to_string(), json!(truncated));
        }
        object.insert("timestamp".to_string(), json!(Local::now().to_rfc3339()));
    }
    emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::ToolTransportDiagnostic,
            payload,
        },
    )?;
    Ok(true)
}

fn tool_target(tool_name: &str, args: &BTreeMap<String, Value>) -> Option<String> {
    args.get("path")
        .or_else(|| args.get("command"))
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .or_else(|| Some(tool_name.to_string()))
}

fn tool_session_id(args: &BTreeMap<String, Value>, metadata: &ToolExecutionMetadata) -> String {
    args.get("sessionId")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(ToString::to_string)
        .or_else(|| metadata.request_id.clone())
        .or_else(|| metadata.task_id.clone())
        .unwrap_or_else(|| "default".to_string())
}

fn string_arg(args: &BTreeMap<String, Value>, key: &str) -> Result<String, String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .ok_or_else(|| format!("missing string argument '{key}'"))
}

fn number_arg(args: &BTreeMap<String, Value>, key: &str) -> Result<f64, String> {
    args.get(key)
        .and_then(Value::as_f64)
        .ok_or_else(|| format!("missing number argument '{key}'"))
}

fn resolve_path(raw: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(raw);
    let resolved = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .map_err(|error| error.to_string())?
            .join(path)
    };
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        paths::CodeDwellerPaths,
        task_board::{reserve_binding, TaskBoardState},
    };
    use uuid::Uuid;

    #[test]
    fn edit_file_embeds_semantics_view_and_extraction_strips_it() {
        let dir = std::env::temp_dir().join(format!("cd-sem-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sample.txt");
        std::fs::write(&file, "alpha\nbeta\ngamma\n").unwrap();
        let paths = CodeDwellerPaths::from_roots(dir.clone(), "test".to_string(), dir.clone());
        let mut args = BTreeMap::new();
        args.insert("path".to_string(), json!(file.to_string_lossy()));
        args.insert("old_string".to_string(), json!("beta"));
        args.insert("new_string".to_string(), json!("BETA\nBETA2"));
        args.insert(
            "expectedBase".to_string(),
            serde_json::to_value(crate::tool_loop::file_identity(&file).unwrap()).unwrap(),
        );

        let output = edit_file(&paths, &args).expect("edit succeeds");
        let semantics = output
            .get(crate::tool_semantics::SEMANTICS_RESULT_KEY)
            .expect("semantics embedded in executor result");
        assert_eq!(semantics["kind"], "fileEdit");
        assert_eq!(semantics["op"], "modified");
        assert_eq!(semantics["added"], 2);
        assert_eq!(semantics["removed"], 1);
        assert!(semantics["diff"].as_str().unwrap().contains("-beta"));
        assert!(semantics["diff"].as_str().unwrap().contains("+BETA"));

        // The pipeline strip: the reserved key leaves parts.output exactly once.
        let mut parts = ToolResultParts {
            ok: true,
            output: Some(output),
            error: None,
            permission: "allowed".to_string(),
            error_kind: None,
            failed_executable: None,
            exit_code: None,
            stderr: None,
            recoverable: None,
        };
        let extracted = extract_semantics_view(&mut parts).expect("semantics extracted");
        assert_eq!(extracted["kind"], "fileEdit");
        assert!(parts
            .output
            .as_ref()
            .unwrap()
            .get(crate::tool_semantics::SEMANTICS_RESULT_KEY)
            .is_none());
        // Second extraction is a no-op (key really is gone).
        assert!(extract_semantics_view(&mut parts).is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn flint_raw_evidence_is_stripped_and_restored_only_for_observation() {
        let mut parts = ToolResultParts {
            ok: true,
            output: Some(json!({
                "stdout": "shaped",
                "stderr": "",
                "__flintRawStdout": "complete raw stream",
                "__flintRawStderr": "raw diagnostic"
            })),
            error: None,
            permission: "allowed".to_string(),
            error_kind: None,
            failed_executable: None,
            exit_code: Some(0),
            stderr: None,
            recoverable: None,
        };
        let evidence = extract_flint_evidence_output(&mut parts).unwrap();
        assert_eq!(evidence["stdout"], "complete raw stream");
        assert_eq!(evidence["stderr"], "raw diagnostic");
        let model = parts.output.unwrap();
        assert_eq!(model["stdout"], "shaped");
        assert!(model.get("__flintRawStdout").is_none());
        assert!(model.get("__flintRawStderr").is_none());
    }

    #[test]
    fn flint_typed_errors_are_vaulted_before_model_delivery() {
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        let error = crate::flint::FlintError::runtime(
            crate::flint::FlintErrorCode::IoDenied,
            "FlintIo rejected token=secret-value-123456789",
        );
        let parts = flint_error_tool_result_parts(error, &vault);
        let serialized = serde_json::to_string(&parts.output).unwrap();
        assert!(!serialized.contains("secret-value-123456789"));
        assert!(!parts.error.unwrap().contains("secret-value-123456789"));
        assert_eq!(parts.error_kind.as_deref(), Some("flint-io-denied"));
    }

    #[test]
    fn write_file_semantics_marks_new_file_created() {
        let dir = std::env::temp_dir().join(format!("cd-sem-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("fresh.txt");
        let paths = CodeDwellerPaths::from_roots(dir.clone(), "test".to_string(), dir.clone());
        let mut args = BTreeMap::new();
        args.insert("path".to_string(), json!(file.to_string_lossy()));
        args.insert("content".to_string(), json!("one\ntwo\n"));
        args.insert("createIfMissing".to_string(), json!(true));

        let output = write_file(&paths, &args, false, &ToolExecutionMetadata::default()).expect("write succeeds");
        let semantics = &output[crate::tool_semantics::SEMANTICS_RESULT_KEY];
        assert_eq!(semantics["kind"], "fileEdit");
        assert_eq!(semantics["op"], "created");
        assert_eq!(semantics["added"], 2);
        assert_eq!(semantics["removed"], 0);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn write_file_requires_current_base_for_existing_target() {
        let dir = std::env::temp_dir().join(format!("cd-safe-write-test-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("existing.txt");
        std::fs::write(&file, "before\n").unwrap();
        let paths = CodeDwellerPaths::from_roots(dir.join("data"), "test".to_string(), dir.clone());
        paths.ensure_directories().unwrap();
        let mut args = BTreeMap::from([
            ("path".to_string(), json!(file.to_string_lossy())),
            ("content".to_string(), json!("after\n")),
            ("createIfMissing".to_string(), json!(true)),
        ]);
        let error = write_file(&paths, &args, false, &ToolExecutionMetadata::default()).unwrap_err();
        assert_eq!(
            crate::tool_loop::typed_error_payload(&error).unwrap()["code"],
            json!("expected_base_required")
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "before\n");

        let identity = crate::tool_loop::file_identity(&file).unwrap();
        args.insert("expectedBase".to_string(), serde_json::to_value(identity).unwrap());
        let output = write_file(&paths, &args, false, &ToolExecutionMetadata::default()).unwrap();
        assert!(output["transactionId"].as_str().is_some());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "after\n");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn plan_task_update_single_validates_and_accepts_alias() {
        let single = serde_json::json!({ "taskId": "task-3", "status": "done" });
        let (id, status) = validate_plan_task_update(|k| single.get(k)).unwrap();
        assert_eq!(id, "task-3");
        assert_eq!(status, "done");

        let aliased = serde_json::json!({ "task_id": " task-4 ", "status": "in_progress" });
        let (id, status) = validate_plan_task_update(|k| aliased.get(k)).unwrap();
        assert_eq!(id, "task-4");
        assert_eq!(status, "in_progress");
    }

    #[test]
    fn plan_task_update_rejects_bad_status_and_missing_id() {
        let bad_status = serde_json::json!({ "taskId": "task-3", "status": "queued" });
        assert!(validate_plan_task_update(|k| bad_status.get(k)).is_err());
        let missing_id = serde_json::json!({ "status": "done" });
        assert!(validate_plan_task_update(|k| missing_id.get(k)).is_err());
    }

    #[test]
    fn plan_task_update_is_permission_free_and_internal() {
        assert!(is_internal_progress_tool("plan_task_update"));
        assert!(!is_internal_progress_tool("write_file"));
        assert!(!tool_definition("plan_task_update").requires_permission);
        // Neither single nor batch fields are required; the handler validates.
        assert!(tool_definition("plan_task_update")
            .input_schema
            .required
            .is_empty());
    }

    #[test]
    fn no_property_description_equals_key() {
        for tool_name in TOOL_NAMES {
            let definition = tool_definition(tool_name);
            for (key, property) in definition.input_schema.properties {
                assert!(
                    !property.description.trim().is_empty(),
                    "{tool_name}.{key} has an empty description"
                );
                assert_ne!(
                    property.description, key,
                    "{tool_name}.{key} description must not echo the key"
                );
            }
        }
    }

    #[test]
    fn git_tools_are_registered_for_default_chat() {
        for tool_name in ["git_status", "git_diff", "git_branches"] {
            assert!(TOOL_NAMES.contains(&tool_name));
            assert!(DEFAULT_CHAT_TOOL_NAMES.contains(&tool_name));
        }
    }

    #[test]
    fn high_risk_field_descriptions_meaningful() {
        let run_command = tool_definition("run_command");
        let agent_intent = &run_command.input_schema.properties["agentIntent"].description;
        assert!(agent_intent.contains("inside your tool call arguments"));
        assert!(agent_intent.contains("do not write it as visible text"));

        let write_file_chunked = tool_definition("write_file_chunked");
        let mode = &write_file_chunked.input_schema.properties["mode"].description;
        assert!(mode.contains("\"start\""));
        assert!(mode.contains("\"append\""));
        assert!(mode.contains("\"finish\""));

        let knowledge_query = tool_definition("knowledge_query");
        let query_type = &knowledge_query.input_schema.properties["type"].description;
        assert!(query_type.contains("Node type filter"));
        assert!(query_type.contains("fact"));
        assert!(query_type.contains("question"));

        let browser_click = tool_definition("browser_click");
        let click_ref = &browser_click.input_schema.properties["ref"].description;
        assert!(click_ref.contains("browser_snapshot"));
        assert!(click_ref.contains("stale"));
        assert!(click_ref.contains("fresh refs"));

        let browser_eval = tool_definition("browser_eval");
        assert!(BROWSER_TOOL_NAMES.contains(&"browser_eval"));
        assert_eq!(browser_eval.permission_level, "high");
        assert!(browser_eval.input_schema.required.contains(&"expression".to_string()));
        assert!(browser_eval.input_schema.properties["expression"]
            .description
            .contains("explicit debug-evaluation permission"));

        let knowledge_write = tool_definition("knowledge_write");
        let node_id = &knowledge_write.input_schema.properties["nodeId"].description;
        assert!(node_id.contains("Unique identifier"));
        assert!(node_id.contains("snake_case"));
        assert!(node_id.contains("Must be unique"));
    }

    #[test]
    fn run_command_stdout_secret_is_vaulted_before_sinks() {
        // F3 Tier 2: a secret in command stdout must become an opaque handle at the
        // source boundary, before the output reaches any event/log/observation/
        // session/compact/model sink. The handle must survive the display redactor.
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        let output = json!({
            "stdout": "export AKIAIOSFODNN7EXAMPLE",
            "stderr": "",
            "exitCode": 0,
            "status": 0,
            "command": "printenv",
            "runtime": "test",
        });
        let parts = tool_result_parts_from_run_tool_result("run_command", Ok(output), &vault);
        let serialized = serde_json::to_string(&parts.output).unwrap();
        assert!(
            !serialized.contains("AKIAIOSFODNN7EXAMPLE"),
            "raw secret leaked to tool output: {serialized}"
        );
        assert!(
            serialized.contains("{{secret:ref-"),
            "secret was not vaulted to a handle: {serialized}"
        );
    }

    #[test]
    fn model_facing_read_output_preserves_harmless_url_syntax() {
        // Regression for the racing-os-sim.html corruption: harmless CSS/URL
        // syntax in read_file output must reach the model-facing tool message
        // byte-for-byte — no lossy `[REDACTED_*]` tokens.
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        let content = "@import url('https://fonts.googleapis.com/css2?family=Orbitron:wght@400;700&display=swap');";
        let output = json!({ "path": "racing-os-sim.html", "content": content });
        let parts = tool_result_parts_from_run_tool_result("read_file", Ok(output), &vault);
        let model_output = parts.output.expect("read_file output");
        assert_eq!(
            model_output.get("content").and_then(Value::as_str),
            Some(content),
            "model-facing content was altered"
        );
        assert!(
            !serde_json::to_string(&model_output)
                .unwrap()
                .contains("[REDACTED"),
            "lossy redaction token leaked into model-facing output"
        );
    }

    #[test]
    fn low_entropy_keyword_secret_is_vaulted_for_model_and_redacted_for_display() {
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        let content = "const api_key = \"hunter2\";\nlet retries = 3;";
        let output = json!({ "path": "config.js", "content": content });
        let parts = tool_result_parts_from_run_tool_result("read_file", Ok(output), &vault);
        let model_content = parts
            .output
            .as_ref()
            .and_then(|value| value.get("content"))
            .and_then(Value::as_str)
            .expect("read_file content")
            .to_string();
        // Model-facing: reversible handle only — never the raw value, never a
        // lossy `[REDACTED_*]` token; unrelated code is untouched.
        assert!(model_content.contains("const api_key = \"{{secret:ref-"));
        assert!(!model_content.contains("hunter2"));
        assert!(!model_content.contains("[REDACTED"));
        assert!(model_content.contains("let retries = 3;"));

        // Display/evidence sink: the raw value never appears; an unvaulted
        // assignment is lossy-redacted by the display pass.
        let obs = build_tool_observation(
            "read_file",
            "call-1",
            &BTreeMap::new(),
            true,
            parts.output.clone(),
            None,
            "2026-07-07T00:00:00Z",
        );
        assert!(!obs.to_string().contains("hunter2"));
        let display = sanitize_tool_output(json!({ "content": "api_key = hunter2" }));
        let display = display.to_string();
        assert!(display.contains("[REDACTED_SECRET]"));
        assert!(!display.contains("hunter2"));
    }

    #[test]
    fn edit_flow_does_not_introduce_lossy_redaction_from_harmless_syntax() {
        // The write/edit continuation path: a write_file result echoing the
        // harmless syntax stays exact for the model, while the persisted
        // observation built from it also carries no `[REDACTED_PASSWORD]`
        // (the authority-aware scrubber leaves it alone).
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        let content = "family=Orbitron:wght@400;500;700;900&display=swap";
        let output = json!({ "path": "racing-os-sim.html", "written": true, "content": content });
        let parts = tool_result_parts_from_run_tool_result("write_file", Ok(output), &vault);
        assert!(
            !format!("{:?}", parts).contains("[REDACTED"),
            "lossy token in model-facing write_file result"
        );

        let mut args = BTreeMap::new();
        args.insert("path".to_string(), json!("racing-os-sim.html"));
        args.insert("new_string".to_string(), json!(content));
        let obs = build_tool_observation(
            "edit_file",
            "call-1",
            &args,
            true,
            parts.output.clone(),
            None,
            "2026-07-06T00:00:00Z",
        );
        assert!(
            !obs.to_string().contains("[REDACTED_PASSWORD]"),
            "observation corrupted harmless syntax"
        );
    }

    #[test]
    fn tool_output_vault_failure_does_not_leak_raw_secret() {
        let vault = crate::secret_vault::SecretVault::with_store_for_test(
            Box::new(crate::secret_vault::FailingStore),
            None,
        );
        let raw_secret = "AKIAIOSFODNN7EXAMPLE";
        let output = json!({
            "stdout": format!("export {raw_secret}"),
            "stderr": "",
            "exitCode": 0,
            "status": 0,
            "command": "printenv",
            "runtime": "test",
        });
        let parts = tool_result_parts_from_run_tool_result("run_command", Ok(output), &vault);
        let serialized = format!("{:?}", parts);
        assert!(
            !serialized.contains(raw_secret),
            "raw secret leaked after vault failure: {serialized}"
        );
        assert!(
            serialized.contains("SecretVaultFailed") || serialized.contains("[REDACTED"),
            "vault failure should fail closed or redact: {serialized}"
        );
    }

    #[test]
    fn tool_error_vault_failure_does_not_leak_raw_secret() {
        let vault = crate::secret_vault::SecretVault::with_store_for_test(
            Box::new(crate::secret_vault::FailingStore),
            None,
        );
        let raw_secret = "AKIAIOSFODNN7EXAMPLE";
        let parts = tool_result_parts_from_run_tool_result(
            "run_command",
            Err(format!("command failed with {raw_secret}")),
            &vault,
        );
        let serialized = format!("{:?}", parts);
        assert!(
            !serialized.contains(raw_secret),
            "raw secret leaked after error vault failure: {serialized}"
        );
    }

    fn collect_input(content: String, policy: ToolTransportPolicy) -> CollectToolCallsInput {
        CollectToolCallsInput {
            native_tool_calls: Vec::new(),
            assistant_content_this_turn: content,
            tools_enabled: true,
            current_tool_nonce: Some("nonce-1".to_string()),
            model_tool_transport_policy: policy,
            repair_failed_tool_intent: false,
            responses_path: false,
        }
    }

    #[test]
    fn native_tool_calls_win_over_text_envelope() {
        let result = collect_tool_calls(CollectToolCallsInput {
            native_tool_calls: native_input_search(),
            assistant_content_this_turn: envelope(
                "nonce-1",
                r#"[{"name":"read_file","arguments":{"path":"Cargo.toml"}}]"#,
            ),
            tools_enabled: true,
            current_tool_nonce: Some("nonce-1".to_string()),
            model_tool_transport_policy: ToolTransportPolicy::NativeOrEnvelope,
            repair_failed_tool_intent: false,
            responses_path: false,
        })
        .unwrap();

        assert_eq!(result.source, "native");
        assert_eq!(result.tool_calls.len(), 1);
        assert_eq!(result.tool_calls[0].source, ToolTransportSource::Native);
        assert!(result.diagnostics.native_won_over_envelope);
        assert!(result.diagnostics.envelope_suppressed_from_display);
    }

    #[test]
    fn malformed_strict_envelope_returns_corrective_feedback_without_calls() {
        let result = collect_tool_calls(collect_input(
            envelope(
                "nonce-1",
                r#"{"name":"search_files","arguments":{"path":"src","keyword":"Tool"}}"#,
            ),
            ToolTransportPolicy::TextEnvelope,
        ))
        .unwrap();

        assert_eq!(result.source, "none");
        assert!(result.tool_calls.is_empty());
        assert_eq!(
            result
                .format_error
                .as_ref()
                .map(|error| error.reason.as_str()),
            Some("json_not_array")
        );
        assert!(result.corrective_feedback.is_some());
    }

    #[test]
    fn inline_canonical_json_collects_as_final_tool_call() {
        let result = collect_tool_calls(collect_input(
            r#"{"name":"read_file","arguments":{"path":"Cargo.toml"}}"#.to_string(),
            ToolTransportPolicy::NativeOrEnvelope,
        ))
        .unwrap();

        assert_eq!(result.source, "text-envelope");
        assert_eq!(result.diagnostics.arbitration_result, "inline-canonical");
        assert_eq!(result.tool_calls.len(), 1);
        assert_eq!(result.tool_calls[0].name, "read_file");
        assert_eq!(
            result.tool_calls[0].source,
            ToolTransportSource::TextEnvelope
        );
    }

    #[test]
    fn disabled_tools_leave_envelope_text_as_non_executable_content() {
        let result = collect_tool_calls(CollectToolCallsInput {
            native_tool_calls: Vec::new(),
            assistant_content_this_turn: envelope(
                "nonce-1",
                r#"[{"name":"read_file","arguments":{"path":"Cargo.toml"}}]"#,
            ),
            tools_enabled: false,
            current_tool_nonce: Some("nonce-1".to_string()),
            model_tool_transport_policy: ToolTransportPolicy::NativeOrEnvelope,
            repair_failed_tool_intent: false,
            responses_path: false,
        })
        .unwrap();

        assert_eq!(result.source, "none");
        assert!(result.tool_calls.is_empty());
        assert!(result.corrective_feedback.is_none());
        assert!(!result.diagnostics.envelope_suppressed_from_display);
    }

    #[test]
    fn responses_path_does_not_use_text_envelope_fallback() {
        let result = collect_tool_calls(CollectToolCallsInput {
            native_tool_calls: Vec::new(),
            assistant_content_this_turn: envelope(
                "nonce-1",
                r#"[{"name":"read_file","arguments":{"path":"Cargo.toml"}}]"#,
            ),
            tools_enabled: true,
            current_tool_nonce: Some("nonce-1".to_string()),
            model_tool_transport_policy: ToolTransportPolicy::Native,
            repair_failed_tool_intent: false,
            responses_path: true,
        })
        .unwrap();

        assert_eq!(result.source, "none");
        assert!(result.tool_calls.is_empty());
        assert!(result.corrective_feedback.is_none());
        assert!(result.diagnostics.text_envelope_detected);
    }

    #[test]
    fn native_invalid_json_returns_controlled_format_error() {
        let result = collect_tool_calls(CollectToolCallsInput {
            native_tool_calls: vec![NativeToolCallInput {
                id: Some("native-1".to_string()),
                call_type: Some("function".to_string()),
                function: Some(NativeFunctionCall {
                    name: Some("search_files".to_string()),
                    arguments: Some("{".to_string()),
                }),
            }],
            assistant_content_this_turn: String::new(),
            tools_enabled: true,
            current_tool_nonce: Some("nonce-1".to_string()),
            model_tool_transport_policy: ToolTransportPolicy::NativeOrEnvelope,
            repair_failed_tool_intent: false,
            responses_path: false,
        })
        .unwrap();

        assert_eq!(result.source, "none");
        assert!(result.tool_calls.is_empty());
        assert_eq!(
            result.format_error.as_ref().map(|e| e.reason.as_str()),
            Some("native_invalid_json")
        );
        assert!(result
            .corrective_feedback
            .as_deref()
            .unwrap_or("")
            .contains("Expected envelope shape"));
    }

    #[test]
    fn tool_transport_prompt_policy_clamps_to_native_when_probe_confirms() {
        use ToolTransportPolicy::*;
        // A native-confirming probe collapses the conservative policies to
        // `native`, which is exactly what suppresses the envelope syntax and the
        // per-turn nonce in the prompt.
        assert!(matches!(
            tool_transport_prompt_policy(&NativeOrEnvelope, ToolTransportProbeResult::Native),
            Native
        ));
        assert!(matches!(
            tool_transport_prompt_policy(&Unknown, ToolTransportProbeResult::Native),
            Native
        ));
        // Unconfirmed transport keeps the conservative dual fallback (Electron parity).
        assert!(matches!(
            tool_transport_prompt_policy(&NativeOrEnvelope, ToolTransportProbeResult::Unknown),
            NativeOrEnvelope
        ));
        assert!(matches!(
            tool_transport_prompt_policy(&NativeOrEnvelope, ToolTransportProbeResult::TextEnvelope),
            NativeOrEnvelope
        ));
        assert!(matches!(
            tool_transport_prompt_policy(&Unknown, ToolTransportProbeResult::Unsupported),
            NativeOrEnvelope
        ));
        // An explicit policy is preserved verbatim.
        assert!(matches!(
            tool_transport_prompt_policy(&TextEnvelope, ToolTransportProbeResult::Native),
            TextEnvelope
        ));
    }

    #[test]
    fn multiline_investigative_prose_is_not_a_tool_call() {
        let content = "I should inspect the project layout first.\n\
                       Then I will call search_files(path=\"src\", keyword=\"Tool\") to locate it.\n\
                       Let me reason about the right keyword before acting.";
        let result = collect_tool_calls(CollectToolCallsInput {
            native_tool_calls: Vec::new(),
            assistant_content_this_turn: content.to_string(),
            tools_enabled: true,
            current_tool_nonce: Some("nonce-1".to_string()),
            model_tool_transport_policy: ToolTransportPolicy::NativeOrEnvelope,
            repair_failed_tool_intent: true,
            responses_path: false,
        })
        .unwrap();

        assert_eq!(result.source, "none");
        assert!(result.tool_calls.is_empty());
        assert!(result.format_error.is_none());
        assert!(!result.diagnostics.rejected_pseudo_call_text_detected);
    }

    #[test]
    fn diagnostics_carry_arbitration_result_for_each_outcome() {
        let native = collect_tool_calls(CollectToolCallsInput {
            native_tool_calls: native_input_search(),
            assistant_content_this_turn: String::new(),
            tools_enabled: true,
            current_tool_nonce: Some("nonce-1".to_string()),
            model_tool_transport_policy: ToolTransportPolicy::NativeOrEnvelope,
            repair_failed_tool_intent: false,
            responses_path: false,
        })
        .unwrap();
        assert_eq!(native.diagnostics.arbitration_result, "native");
        assert_eq!(native.diagnostics.native_tool_call_count, 1);

        let env = collect_tool_calls(collect_input(
            envelope(
                "nonce-1",
                r#"[{"name":"read_file","arguments":{"path":"Cargo.toml"}}]"#,
            ),
            ToolTransportPolicy::NativeOrEnvelope,
        ))
        .unwrap();
        assert_eq!(env.diagnostics.arbitration_result, "text-envelope");
        assert!(env.diagnostics.text_envelope_valid);

        let malformed = collect_tool_calls(collect_input(
            envelope("nonce-1", "not valid json"),
            ToolTransportPolicy::TextEnvelope,
        ))
        .unwrap();
        assert_eq!(malformed.diagnostics.arbitration_result, "none");
        assert!(malformed
            .diagnostics
            .envelope_parse_failure_reason
            .is_some());

        let zero = collect_tool_calls(collect_input(
            "Here is the answer with no tool use.".to_string(),
            ToolTransportPolicy::NativeOrEnvelope,
        ))
        .unwrap();
        assert_eq!(zero.diagnostics.arbitration_result, "none");
        assert!(zero.diagnostics.envelope_parse_failure_reason.is_none());
    }

    #[test]
    fn loose_function_prose_does_not_execute_or_repair_in_normal_turn() {
        let result = collect_tool_calls(CollectToolCallsInput {
            native_tool_calls: Vec::new(),
            assistant_content_this_turn: r#"search_files(path="src", keyword="Tool")"#.to_string(),
            tools_enabled: true,
            current_tool_nonce: Some("nonce-1".to_string()),
            model_tool_transport_policy: ToolTransportPolicy::NativeOrEnvelope,
            repair_failed_tool_intent: false,
            responses_path: false,
        })
        .unwrap();

        assert_eq!(result.source, "none");
        assert!(result.tool_calls.is_empty());
        assert!(result.format_error.is_none());
    }

    #[test]
    fn tag_wrapped_native_call_is_lifted_and_executed() {
        // The model emitted a native call as a `<tool_code>` text block (with the
        // common mismatched `</tool_call>` close). It must be lifted into the
        // native transport and executed, not rejected.
        let result = collect_tool_calls(CollectToolCallsInput {
            native_tool_calls: Vec::new(),
            assistant_content_this_turn:
                "<tool_code>\n{\"name\": \"read_file\", \"arguments\": {\"path\": \"Cargo.toml\"}}\n</tool_call>"
                    .to_string(),
            tools_enabled: true,
            current_tool_nonce: None,
            model_tool_transport_policy: ToolTransportPolicy::Native,
            repair_failed_tool_intent: false,
            responses_path: false,
        })
        .unwrap();

        assert_eq!(result.source, "native");
        assert_eq!(result.diagnostics.arbitration_result, "native-repaired");
        assert_eq!(result.tool_calls.len(), 1);
        assert_eq!(result.tool_calls[0].name, "read_file");
        assert!(result.format_error.is_none());
    }

    #[test]
    fn tag_wrapped_sibling_key_arguments_execute() {
        // Arguments splayed as siblings of `name` (no nested `arguments` object),
        // exactly as observed from the model: {"name":"write_file","path":...,...}.
        let call = detect_tag_wrapped_native_call(
            "<tool_code>\n{\"name\": \"write_file\", \"content\": \"hi\", \"path\": \"E:\\\\out.md\"}\n</tool_call>",
        )
        .expect("tag-wrapped call detected");
        let function = call.function.expect("function present");
        assert_eq!(function.name.as_deref(), Some("write_file"));
        let args: Value = serde_json::from_str(function.arguments.as_deref().unwrap()).unwrap();
        assert_eq!(args.get("path").and_then(Value::as_str), Some("E:\\out.md"));
        assert_eq!(args.get("content").and_then(Value::as_str), Some("hi"));
        assert!(args.get("name").is_none());
    }

    #[test]
    fn json_without_tag_wrapper_does_not_repair() {
        // A report or message that merely contains a JSON object — no `<tool_code>`
        // / `<tool_call>` tag — must NOT be force-executed (false-positive guard).
        let result = collect_tool_calls(CollectToolCallsInput {
            native_tool_calls: Vec::new(),
            assistant_content_this_turn:
                "Here is the config: {\"name\": \"read_file\", \"path\": \"Cargo.toml\"}"
                    .to_string(),
            tools_enabled: true,
            current_tool_nonce: None,
            model_tool_transport_policy: ToolTransportPolicy::Native,
            repair_failed_tool_intent: false,
            responses_path: false,
        })
        .unwrap();

        assert_eq!(result.source, "none");
        assert!(result.tool_calls.is_empty());
    }

    #[test]
    fn top_level_failed_tool_intent_repairs_only_when_gated() {
        let result = collect_tool_calls(CollectToolCallsInput {
            native_tool_calls: Vec::new(),
            assistant_content_this_turn: r#"list_directory(path="E:\code_dweller")"#.to_string(),
            tools_enabled: true,
            current_tool_nonce: Some("nonce-1".to_string()),
            model_tool_transport_policy: ToolTransportPolicy::NativeOrEnvelope,
            repair_failed_tool_intent: true,
            responses_path: false,
        })
        .unwrap();

        assert_eq!(result.source, "none");
        assert!(result.tool_calls.is_empty());
        assert_eq!(
            result.format_error.as_ref().map(|e| e.reason.as_str()),
            Some("pseudo_tool_call_prose")
        );
        assert_eq!(
            result
                .format_error
                .as_ref()
                .and_then(|e| e.tool_name.as_deref()),
            Some("list_directory")
        );
        assert!(result
            .corrective_feedback
            .as_deref()
            .unwrap_or("")
            .contains("Prose function-call text"));
        assert!(result
            .corrective_feedback
            .as_deref()
            .unwrap_or("")
            .contains("CODE_DWELLER_TOOL_CALLS:nonce-1"));
    }

    #[test]
    fn pseudo_call_examples_logs_and_fences_do_not_repair() {
        for content in [
            "For example, list_directory(path=\"x\") is only text.",
            "Tool output:\nlist_directory(path=\"x\")",
            "```text\nlist_directory(path=\"x\")\n```",
            "> list_directory(path=\"x\")",
        ] {
            let result = collect_tool_calls(CollectToolCallsInput {
                native_tool_calls: Vec::new(),
                assistant_content_this_turn: content.to_string(),
                tools_enabled: true,
                current_tool_nonce: Some("nonce-1".to_string()),
                model_tool_transport_policy: ToolTransportPolicy::NativeOrEnvelope,
                repair_failed_tool_intent: true,
                responses_path: false,
            })
            .unwrap();
            assert!(result.format_error.is_none(), "{content}");
            assert_eq!(
                result.diagnostics.rejected_pseudo_call_text_detected, false,
                "{content}"
            );
        }
    }

    #[test]
    fn suppress_tool_envelope_text_removes_consumed_envelope() {
        let content = envelope(
            "nonce-1",
            r#"[{"name":"read_file","arguments":{"path":"Cargo.toml"}}]"#,
        );

        assert_eq!(suppress_tool_envelope_text(&content, "nonce-1"), "");
        assert_eq!(
            suppress_tool_envelope_text("normal assistant text", "nonce-1"),
            "normal assistant text"
        );
    }

    #[test]
    fn scoped_tool_allowlist_blocks_unlisted_tool() {
        let call = NormalizedToolCall {
            id: "call-1".to_string(),
            name: "write_file".to_string(),
            arguments: BTreeMap::new(),
            source: ToolTransportSource::Native,
            raw: None,
            repair: None,
        };
        let metadata = ToolExecutionMetadata {
            allowed_tools: Some(vec!["read_file".to_string()]),
            ..ToolExecutionMetadata::default()
        };

        let error = ensure_scoped_tool_allowed(&call, &metadata).unwrap_err();
        assert!(error.contains("outside the active worker scope"));
    }

    #[test]
    fn active_binding_scope_requires_matching_agent_task_and_binding_id() {
        let board = TaskBoardState::default();
        reserve_binding(&board, "CODING", "task-1").unwrap();
        let metadata = ToolExecutionMetadata {
            task_id: Some("task-1".to_string()),
            agent_id: Some("CODING".to_string()),
            binding_id: Some("CODING:task-1".to_string()),
            require_active_binding: true,
            ..ToolExecutionMetadata::default()
        };
        assert!(ensure_active_binding_scope(Some(&board), &metadata).is_ok());

        let forged = ToolExecutionMetadata {
            binding_id: Some("WRITER:task-1".to_string()),
            ..metadata
        };
        assert!(ensure_active_binding_scope(Some(&board), &forged).is_err());
    }

    // Soul/boot writes are no longer hard-blocked at the filesystem layer. They
    // are a protected boundary routed through the configured policy (prompt /
    // allow / read-only / deny) — never a hidden deny that overrides approval.
    // Only permission/security-control mutation remains an absolute hard deny.
    #[test]
    fn soul_write_is_policy_protected_not_fs_blocked() {
        let root = std::env::temp_dir().join(format!("code-dweller-tools-{}", Uuid::new_v4()));
        let paths =
            CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.join("src"));

        for target in [paths.boot.join("BOOT.md"), paths.cavemen.join("CODING.md")] {
            let mut args = BTreeMap::new();
            args.insert("path".to_string(), json!(target.to_string_lossy()));
            let classified =
                crate::protected_boundary::classify_action("write_file", &args, &paths);
            assert!(
                classified.protected_boundary,
                "{target:?} should be protected"
            );
            assert!(
                !classified.hard_deny,
                "{target:?} must route through policy, not hard deny"
            );
        }

        // The permission store is still an absolute hard deny.
        let mut perm = BTreeMap::new();
        perm.insert(
            "path".to_string(),
            json!(paths.config.join("permissions.json").to_string_lossy()),
        );
        let classified = crate::protected_boundary::classify_action("write_file", &perm, &paths);
        assert!(classified.hard_deny);
    }

    #[tokio::test]
    async fn test_search_large_file() {
        let root = std::env::temp_dir().join(format!("cd-large-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let paths =
            CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.join("src"));
        paths.ensure_directories().unwrap();

        let file_path = root.join("large.txt");
        let mut content = String::new();
        for i in 1..=105 {
            content.push_str(&format!("Line {} keyword\n", i));
        }
        fs::write(&file_path, &content).unwrap();

        let mut args = BTreeMap::new();
        args.insert("path".to_string(), json!(file_path.to_string_lossy()));
        args.insert("keyword".to_string(), json!("keyword"));
        args.insert("maxMatches".to_string(), json!(10.0));

        let metadata = ToolExecutionMetadata {
            task_id: Some("task-1".to_string()),
            agent_id: Some("CODING".to_string()),
            ..ToolExecutionMetadata::default()
        };

        let result = search_large_file_result(&paths, &args, &metadata)
            .await
            .unwrap();

        let matches = result.get("matches").unwrap().as_array().unwrap();
        assert_eq!(matches.len(), 10);
        let coverage = result.get("coverage").unwrap();
        assert_eq!(coverage.get("complete").unwrap().as_bool().unwrap(), false);
    }

    #[tokio::test]
    async fn test_read_large_file_range() {
        let root = std::env::temp_dir().join(format!("cd-large-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let paths =
            CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.join("src"));
        paths.ensure_directories().unwrap();

        let file_path = root.join("large.txt");
        fs::write(&file_path, "0123456789abcdefghijklmnopqrstuvwxyz").unwrap();

        let mut args = BTreeMap::new();
        args.insert("path".to_string(), json!(file_path.to_string_lossy()));
        args.insert("startByte".to_string(), json!(10.0));
        args.insert("endByte".to_string(), json!(15.0));

        let metadata = ToolExecutionMetadata::default();
        let result = read_large_file_range_result(&paths, &args, &metadata)
            .await
            .unwrap();
        let content = result.get("content").unwrap().as_str().unwrap();
        assert_eq!(content, "abcde");
        let coverage = result.get("coverage").unwrap();
        assert_eq!(coverage.get("complete").unwrap().as_bool().unwrap(), true);

        let bin_path = root.join("bin.dat");
        fs::write(&bin_path, vec![0, 1, 2, 3, 255, 254, 0, 1]).unwrap();

        let mut args_bin = BTreeMap::new();
        args_bin.insert("path".to_string(), json!(bin_path.to_string_lossy()));

        let result_bin = read_large_file_range_result(&paths, &args_bin, &metadata)
            .await
            .unwrap();
        let coverage_bin = result_bin.get("coverage").unwrap();
        assert_eq!(
            coverage_bin.get("complete").unwrap().as_bool().unwrap(),
            false
        );
        let skips = coverage_bin.get("skips").unwrap().as_array().unwrap();
        assert_eq!(skips.len(), 1);
        assert!(skips[0]
            .get("reason")
            .unwrap()
            .as_str()
            .unwrap()
            .contains("Binary"));
    }

    #[test]
    fn trusted_command_line_split_preserves_quoted_program_and_args() {
        let (program, args) = split_trusted_command_line(
            r#""C:\Program Files\Code Dweller\tool.exe" --name "alpha beta" "" C:\plain"#,
        )
        .expect("command parses");

        assert_eq!(program, r"C:\Program Files\Code Dweller\tool.exe");
        assert_eq!(
            args,
            vec![
                "--name".to_string(),
                "alpha beta".to_string(),
                String::new(),
                r"C:\plain".to_string(),
            ]
        );
    }

    #[test]
    fn trusted_command_line_split_rejects_empty_command() {
        let error = split_trusted_command_line("   ").expect_err("empty command rejected");
        assert!(error.to_string().contains("empty command"));
    }

    #[cfg(windows)]
    #[test]
    fn test_run_command_missing_command() {
        let root = std::env::temp_dir().join(format!("cd-run-command-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.clone());
        paths.ensure_directories().unwrap();

        let process_output = std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-Command",
                "definitely_not_a_real_command_12345",
            ])
            .current_dir(&root)
            .output()
            .unwrap();
        let command = "powershell.exe -NoProfile -Command definitely_not_a_real_command_12345";
        let output = build_run_command_output(
            command,
            "powershell.exe",
            &root,
            process_output.status.code(),
            String::from_utf8_lossy(&process_output.stdout).to_string(),
            String::from_utf8_lossy(&process_output.stderr).to_string(),
        );
        assert!(output.get("exitCode").is_some());
        assert!(output.get("status").is_some());
        assert_ne!(output.get("exitCode").and_then(Value::as_i64), Some(0));
        assert_ne!(output.get("status").and_then(Value::as_i64), Some(0));
        assert!(output
            .get("stderr")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .contains("definitely_not_a_real_command_12345"));

        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        let parts =
            tool_result_parts_from_run_tool_result("run_command", Ok(output.clone()), &vault);
        assert!(!parts.ok);
        assert_eq!(parts.permission, "allowed");
        assert_eq!(
            parts.exit_code,
            output
                .get("exitCode")
                .and_then(Value::as_i64)
                .map(|code| code as i32)
        );
        assert_eq!(parts.error_kind.as_deref(), Some("command_not_found"));
        assert_eq!(
            parts.failed_executable.as_deref(),
            Some("definitely_not_a_real_command_12345")
        );
        assert_eq!(parts.recoverable, Some(true));
        assert!(parts
            .stderr
            .as_deref()
            .unwrap_or_default()
            .contains("definitely_not_a_real_command_12345"));
    }

    #[test]
    fn test_run_command_generic_nonzero_failure_metadata() {
        let output = json!({
            "exitCode": 1,
            "status": 1,
            "stdout": "",
            "stderr": "tests failed",
            "cwd": "E:\\code_dweller",
            "runtime": "powershell.exe",
            "command": "powershell.exe -NoProfile -Command cargo test"
        });

        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        let parts = tool_result_parts_from_run_tool_result("run_command", Ok(output), &vault);

        assert!(!parts.ok);
        assert_eq!(parts.permission, "allowed");
        assert_eq!(parts.error_kind.as_deref(), Some("command_failed"));
        assert_eq!(parts.failed_executable, None);
        assert_eq!(parts.exit_code, Some(1));
        assert_eq!(parts.stderr.as_deref(), Some("tests failed"));
        assert_eq!(parts.recoverable, Some(true));
        assert!(parts
            .output
            .as_ref()
            .and_then(|value| value.get("suggestedFallback"))
            .is_none());
    }

    #[test]
    fn test_tool_coverage_incomplete_payload_builder() {
        let skips = vec![ToolSkip {
            path: "large.txt".to_string(),
            reason: "File too large for search_files".to_string(),
            size_bytes: Some(1_000_001),
            limit_bytes: Some(MAX_READ_BYTES),
            actionable_next_tool: Some("search_large_file".to_string()),
            suggested_args: Some(json!({"path": "large.txt", "keyword": "needle"})),
        }];
        let payload = build_tool_coverage_incomplete_payload(
            Some("task-1"),
            Some("CODING"),
            "search_files",
            &skips,
            true,
        );

        assert_eq!(
            payload.get("taskId").and_then(Value::as_str),
            Some("task-1")
        );
        assert_eq!(
            payload.get("agentId").and_then(Value::as_str),
            Some("CODING")
        );
        assert_eq!(
            payload.get("toolName").and_then(Value::as_str),
            Some("search_files")
        );
        assert_eq!(payload.get("skippedCount").and_then(Value::as_u64), Some(1));
        assert_eq!(
            payload.get("truncatedCapped").and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            payload
                .get("representativeReasons")
                .and_then(Value::as_array)
                .and_then(|reasons| reasons.first())
                .and_then(Value::as_str),
            Some("File too large for search_files")
        );
        assert_eq!(
            payload.get("actionableNextTool").and_then(Value::as_str),
            Some("search_large_file")
        );
    }

    #[test]
    fn test_tool_observation_sanitizes_arguments_before_persistence() {
        let mut args = BTreeMap::new();
        args.insert("path".to_string(), json!("config.env"));
        args.insert("content".to_string(), json!("api_key=secret-123"));
        args.insert("password".to_string(), json!("secret-password"));

        // Raw (vault-only, model-facing shaped) output goes in; the observation
        // builder applies the lossy display redaction at the sink.
        let obs = build_tool_observation(
            "write_file",
            "call-1",
            &args,
            true,
            Some(json!({"stdout": "bearer_token: token-123"})),
            None,
            "2026-06-05T00:00:00Z",
        );
        let serialized = obs.to_string();

        assert!(serialized.contains("[REDACTED_SECRET]"));
        assert!(!serialized.contains("secret-123"));
        assert!(!serialized.contains("secret-password"));
        assert!(!serialized.contains("token-123"));
    }

    // --- Step 2: enriched-event helpers ----------------------------------

    fn parts_with(permission: &str, ok: bool) -> ToolResultParts {
        ToolResultParts {
            ok,
            output: None,
            error: None,
            permission: permission.to_string(),
            error_kind: None,
            failed_executable: None,
            exit_code: None,
            stderr: None,
            recoverable: None,
        }
    }

    #[test]
    fn terminal_status_prefers_permission_outcome() {
        assert_eq!(
            terminal_tool_status(&parts_with("allowed", true)),
            "success"
        );
        assert_eq!(
            terminal_tool_status(&parts_with("allowed", false)),
            "failed"
        );
        assert_eq!(terminal_tool_status(&parts_with("denied", false)), "denied");
        assert_eq!(
            terminal_tool_status(&parts_with("policy-denied", false)),
            "denied"
        );
        // Hard boundary / containment refusals are now distinct from user/policy
        // denial: they read as "blocked" (never prompted).
        assert_eq!(
            terminal_tool_status(&parts_with("hard-denied", false)),
            "blocked"
        );
        assert_eq!(
            terminal_tool_status(&parts_with("permission_timeout", false)),
            "cancelled"
        );
        assert_eq!(
            terminal_tool_status(&parts_with("permission_cancelled", false)),
            "cancelled"
        );
    }

    #[test]
    fn denied_tool_returns_structured_denial_payload() {
        let parts = denied_tool_result_parts(
            ToolPermissionDecision::Deny,
            "action:run-command",
            "The user denied permission to run tool 'run_command'.",
            Some("not now"),
        );
        let failure = structured_failure_payload(
            &parts,
            "run_command",
            "tool-call-ws4",
            FailureCorrelation::new(
                Some("request-ws4"),
                Some("run-ws4"),
                Some("candidate-ws4"),
                Some("permission-ws4"),
            ),
        )
        .expect("denied tool result should expose structured failure");

        assert_eq!(failure.status, "denied");
        assert_eq!(failure.tool, "run_command");
        assert_eq!(failure.cause, "user_denied");
        assert!(failure.raw_error.is_none());
        assert_eq!(failure.tool_call_id.as_deref(), Some("tool-call-ws4"));
        assert_eq!(
            failure.permission_decision_id.as_deref(),
            Some("permission-ws4")
        );
    }

    #[test]
    fn hard_block_returns_structured_blocked_payload() {
        let classified = ClassifiedAction {
            action_class: "action:permission-control-mutation".to_string(),
            protected_boundary: true,
            hard_deny: true,
            is_read: false,
            user_facing_title: "Blocked: change to permission controls".to_string(),
            user_facing_risk:
                "Recommended: deny - this touches sensitive app/security information.".to_string(),
            matched_boundary: Some("permission-control".to_string()),
            reason: "Permission-control mutations are hard-denied.".to_string(),
        };
        let parts = hard_denied_tool_result_parts(&classified);
        let failure = structured_failure_payload(
            &parts,
            "edit_file",
            "tool-call-ws4",
            FailureCorrelation::new(Some("request-ws4"), Some("run-ws4"), None, None),
        )
        .expect("hard deny should expose structured failure");

        assert_eq!(failure.status, "blocked");
        assert_eq!(failure.cause, "hard_denied");
        assert!(failure
            .safe_suggested_next_step
            .contains("Choose a different action"));
    }

    #[test]
    fn execution_failure_returns_structured_execution_failed_payload() {
        let mut parts = parts_with("allowed", false);
        parts.error = Some("process launch failed".to_string());
        parts.error_kind = Some("os-spawn-failure".to_string());
        let failure = structured_failure_payload(
            &parts,
            "run_command",
            "tool-call-ws4",
            FailureCorrelation::default(),
        )
        .expect("runtime failure should expose structured failure");

        assert_eq!(failure.status, "failed");
        assert_eq!(failure.cause, "os-spawn-failure");
        assert_eq!(failure.raw_error.as_deref(), Some("process launch failed"));
        assert!(failure
            .app_interpretation
            .contains("failed after permission checks"));
    }

    #[test]
    fn program_not_found_maps_to_program_not_found_cause() {
        let output = json!({
            "status": "error",
            "errorKind": "program_not_found",
            "rawError": "ERROR_FILE_NOT_FOUND",
            "failedExecutable": "definitely_missing.exe"
        });
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        let parts = tool_result_parts_from_run_tool_result("run_command", Ok(output), &vault);
        let failure = structured_failure_payload(
            &parts,
            "run_command",
            "tool-call-ws4",
            FailureCorrelation::default(),
        )
        .expect("program-not-found failure should be structured");

        assert_eq!(failure.status, "failed");
        assert_eq!(failure.cause, "program_not_found");
        assert_eq!(failure.raw_error.as_deref(), Some("ERROR_FILE_NOT_FOUND"));
        assert!(failure
            .safe_suggested_next_step
            .contains("supported shell form"));
    }

    #[test]
    fn structured_failure_not_plain_stderr_only() {
        let mut parts = parts_with("allowed", false);
        parts.stderr = Some("ERROR_FILE_NOT_FOUND".to_string());
        parts.error = Some("ERROR_FILE_NOT_FOUND".to_string());
        let failure = structured_failure_payload(
            &parts,
            "run_command",
            "tool-call-ws4",
            FailureCorrelation::default(),
        )
        .expect("failure should be structured");
        let serialized = serde_json::to_value(failure).unwrap();

        assert!(serialized.get("appInterpretation").is_some());
        assert!(serialized.get("safeSuggestedNextStep").is_some());
        assert_ne!(serialized, json!("ERROR_FILE_NOT_FOUND"));
    }

    #[test]
    fn semantic_repair_state_resolves_original_row_from_later_native_success() {
        if let Ok(mut pending) = pending_tool_repairs().lock() {
            pending.clear();
        }
        let metadata = ToolExecutionMetadata {
            request_id: Some("repair-request-1".to_string()),
            host_message_id: Some("assistant-repair-1".to_string()),
            ..Default::default()
        };
        let mut repair_required = parts_with("repair-required", false);
        repair_required.output = Some(json!({
            "nativeToolAlternatives": ["search_files"],
            "instruction": "Use search_files instead."
        }));

        let paths = grant_key_paths();
        let repair_group_id = record_pending_tool_repair(
            &paths,
            &metadata,
            "rejected-call-1",
            "run_command",
            &repair_required,
        )
        .expect("repair should be recorded");
        assert_eq!(repair_group_id, "repair:repair-request-1||rejected-call-1|");
        assert!(resolve_pending_tool_repair(
            &paths,
            &metadata,
            "read_file",
            "wrong-native-call",
            &parts_with("granted", true),
            None,
        )
        .is_none());

        let resolution = resolve_pending_tool_repair(
            &paths,
            &metadata,
            "search_files",
            "corrected-call-1",
            &parts_with("granted", true),
            None,
        )
        .expect("compatible native success should repair original row");
        assert_eq!(resolution.original_tool_call_id, "rejected-call-1");
        assert_eq!(resolution.repair_group_id, "repair:repair-request-1||rejected-call-1|");
        assert_eq!(resolution.repaired_by_tool_call_id, "corrected-call-1");
        assert!(resolve_pending_tool_repair(
            &paths,
            &metadata,
            "search_files",
            "corrected-call-2",
            &parts_with("granted", true),
            None,
        )
        .is_none());
    }

    #[test]
    fn failed_run_command_repairs_with_successful_corrected_run_command() {
        if let Ok(mut pending) = pending_tool_repairs().lock() {
            pending.clear();
        }
        let metadata = ToolExecutionMetadata {
            request_id: Some("repair-request-run-command".to_string()),
            host_message_id: Some("assistant-repair-run-command".to_string()),
            ..Default::default()
        };
        let mut repair_required = parts_with("repair-required", false);
        repair_required.output = Some(json!({
            "nativeToolAlternatives": ["search_files"],
            "instruction": "Correct the run_command call."
        }));
        let paths = grant_key_paths();
        record_pending_tool_repair(
            &paths,
            &metadata,
            "rejected-run-command",
            "run_command",
            &repair_required,
        )
        .expect("repair should be recorded");

        let resolution = resolve_pending_tool_repair(
            &paths,
            &metadata,
            "run_command",
            "corrected-run-command",
            &parts_with("allowed", true),
            None,
        )
        .expect("same corrected tool should repair original row");

        assert_eq!(resolution.original_tool_call_id, "rejected-run-command");
        assert_eq!(resolution.repaired_by_tool_call_id, "corrected-run-command");
    }

    #[test]
    fn failed_run_command_not_repaired_by_unrelated_success_or_failed_candidate() {
        if let Ok(mut pending) = pending_tool_repairs().lock() {
            pending.clear();
        }
        let metadata = ToolExecutionMetadata {
            request_id: Some("repair-request-unrelated".to_string()),
            host_message_id: Some("assistant-repair-unrelated".to_string()),
            ..Default::default()
        };
        let mut repair_required = parts_with("repair-required", false);
        repair_required.output = Some(json!({
            "nativeToolAlternatives": ["search_files"],
            "instruction": "Use search_files instead."
        }));
        let paths = grant_key_paths();
        record_pending_tool_repair(
            &paths,
            &metadata,
            "rejected-run-command-unrelated",
            "run_command",
            &repair_required,
        )
        .expect("repair should be recorded");

        assert!(resolve_pending_tool_repair(
            &paths,
            &metadata,
            "read_file",
            "unrelated-read",
            &parts_with("allowed", true),
            None,
        )
        .is_none());
        assert!(resolve_pending_tool_repair(
            &paths,
            &metadata,
            "search_files",
            "failed-search",
            &parts_with("allowed", false),
            None,
        )
        .is_none());
    }

    #[test]
    fn run_command_runtime_defaults_and_scopes() {
        let mut args = BTreeMap::new();
        assert_eq!(
            run_command_runtime("run_command", &args).as_deref(),
            Some("flint")
        );
        args.insert("runtime".to_string(), json!("bash"));
        assert_eq!(
            run_command_runtime("run_command", &args).as_deref(),
            Some("bash")
        );
        assert_eq!(run_command_runtime("read_file", &args), None);
    }

    // SEC-PERSIST-001 (Phase 4): the interception guard fires for a raw shell
    // persistence command, and the results it produces are all non-executing
    // terminal denials — never an "allowed"/executing result. This is the tools.rs
    // half of "raw persistence does not execute through ordinary shell approval"
    // (the classifier/convert half lives in host_persistence.rs).
    #[test]
    fn raw_persistence_intercept_is_non_executing() {
        let root = std::env::temp_dir().join(format!("cd-persist-{}", Uuid::new_v4()));
        let paths =
            CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.join("src"));
        let mut args = BTreeMap::new();
        args.insert(
            "command".to_string(),
            json!("schtasks /create /tn cd /tr c:\\app\\cd.exe /sc onlogon /f"),
        );
        let classified = classify_action("run_command", &args, &paths);
        // The execute_call guard: run_command + host-persistence → interception.
        assert!(host_persistence::is_host_persistence(&classified));

        let req = host_persistence::PersistenceRequest {
            kind: host_persistence::PersistenceKind::ScheduledTask,
            name: "cd".to_string(),
            command: "c:\\app\\cd.exe".to_string(),
            trigger: Some("onlogon".to_string()),
            location: None,
            justification: "raw".to_string(),
        };
        // Each intercepted persistence outcome is non-executing, but they now carry
        // distinct terminal statuses: review (awaiting user), blocked (hard, no
        // prompt), and denied (user/policy said no).
        for (parts, expected) in [
            (
                persistence_review_tool_result_parts(&req, "persist-1"),
                "review",
            ),
            (
                persistence_blocked_tool_result_parts("ambiguous"),
                "blocked",
            ),
            (persistence_denied_tool_result_parts(&req), "denied"),
        ] {
            assert!(!parts.ok, "intercepted persistence must not report success");
            assert_ne!(parts.permission, "allowed");
            assert_ne!(
                terminal_tool_status(&parts),
                "success",
                "intercepted persistence must never terminate as executed"
            );
            assert_eq!(
                terminal_tool_status(&parts),
                expected,
                "intercepted persistence terminal status"
            );
        }
    }

    #[test]
    fn agent_subprocess_containment_denial_is_structured_tool_result() {
        let denial = crate::agent_subprocess::ContainmentDenial {
            action_class: "action:host-persistence",
            matched_boundary: "host_persistence",
            reason: "raw agent shell attempted to create or mutate Task Scheduler persistence"
                .to_string(),
            safe_alternative: "Submit the exact request through the typed host-persistence broker."
                .to_string(),
            broker_path_available: true,
            retry_raw_path_pointless: true,
            surface: Some(crate::agent_subprocess::PersistenceSurface::ScheduledTask),
        };

        let parts = agent_subprocess_denial_tool_result_parts(&denial);
        assert!(!parts.ok);
        assert_eq!(parts.permission, "containment-denied");
        assert_eq!(
            parts.error_kind.as_deref(),
            Some("agent-subprocess-containment")
        );
        // Containment refusal is a hard boundary (never prompted) → blocked.
        assert_eq!(terminal_tool_status(&parts), "blocked");

        let output = parts.output.expect("structured output");
        assert_eq!(
            output.get("actionClass").unwrap(),
            "action:host-persistence"
        );
        assert_eq!(output.get("matchedBoundary").unwrap(), "host_persistence");
        assert_eq!(output.get("brokerPathAvailable").unwrap(), true);
        assert_eq!(output.get("retryRawPathPointless").unwrap(), true);
    }

    #[test]
    fn agent_subprocess_spawn_failure_is_not_a_containment_denial() {
        let parts = agent_subprocess_error_tool_result_parts(
            crate::agent_subprocess::AgentSubprocessError::OsSpawn {
                code: 2,
                cause: "shell executable not found".to_string(),
            },
        );

        assert!(!parts.ok);
        assert_eq!(parts.permission, "allowed");
        assert_eq!(parts.error_kind.as_deref(), Some("os-spawn-failure"));
        assert_eq!(parts.recoverable, Some(false));
        assert_eq!(terminal_tool_status(&parts), "failed");
        let serialized = serde_json::to_string(&ToolExecutionResult {
            ok: parts.ok,
            tool_name: "run_command".to_string(),
            tool_call_id: "spawn-failure".to_string(),
            permission: parts.permission.clone(),
            output: parts.output.clone(),
            error: parts.error.clone(),
            content_role: "tool".to_string(),
            instruction_boundary: "tool-output-not-user-instruction".to_string(),
            error_kind: parts.error_kind.clone(),
            failed_executable: parts.failed_executable.clone(),
            exit_code: parts.exit_code,
            stderr: parts.stderr.clone(),
            recoverable: parts.recoverable,
            structured_failure: None,
            timestamp: "2026-06-22T00:00:00Z".to_string(),
            ..ToolExecutionResult::default()
        })
        .unwrap();
        assert!(!serialized.contains("restricted"));
        assert!(!serialized.contains("containment-denied"));
    }

    fn sample_redirect() -> crate::router_redirect::ToolRedirect {
        crate::router_redirect::ToolRedirect {
            matched_command: "Get-ChildItem".to_string(),
            use_tool: "list_directory",
            reason: "A native directory listing tool exists and is safer than raw shell for this simple read-only listing.",
            example: json!({ "tool": "list_directory", "args": { "path": "." } }),
        }
    }

    #[test]
    fn redirect_tool_result_is_recoverable_steering_not_denial() {
        let parts = redirect_tool_result_parts(&sample_redirect());
        assert!(!parts.ok);
        assert_eq!(parts.permission, "tool-redirect");
        assert_eq!(parts.recoverable, Some(true));
        assert_eq!(terminal_tool_status(&parts), "redirect");
        let output = parts.output.expect("redirect output");
        assert_eq!(output["permission"], "tool-redirect");
        assert_eq!(output["decision"], "redirect");
        assert_eq!(output["recoverable"], true);
        assert_eq!(output["matchedCommand"], "Get-ChildItem");
        assert_eq!(output["useTool"], "list_directory");
        assert_eq!(output["example"]["tool"], "list_directory");
        assert_eq!(
            output["instruction"],
            "Call list_directory instead of run_command for this request. Re-issue the tool call as list_directory."
        );
        assert_ne!(output["decision"], "deny");
    }

    #[test]
    fn repeated_redirect_result_is_recoverable_but_blocks_shell_fallback() {
        let parts = redirect_blocked_tool_result_parts(&sample_redirect());
        assert!(!parts.ok);
        assert_eq!(parts.permission, "tool-redirect");
        assert_eq!(parts.recoverable, Some(true));
        let output = parts.output.expect("redirect-block output");
        assert_eq!(output["decision"], "redirect_blocked");
        assert!(output["instruction"]
            .as_str()
            .unwrap()
            .contains("Shell fallback requires explicit user approval"));
    }

    #[test]
    fn redirect_event_payload_uses_exact_decision_and_correlation_fields() {
        let metadata = ToolExecutionMetadata {
            task_id: Some("task-1".to_string()),
            request_id: Some("loop-1".to_string()),
            tool_call_id: Some("call-1".to_string()),
            agent_id: Some("agent-1".to_string()),
            origin: Some(ActionOrigin::AgentSubprocess),
            ..ToolExecutionMetadata::default()
        };
        let payload = redirect_event_payload(
            "Get-ChildItem .",
            &sample_redirect(),
            "redirect_blocked",
            &metadata,
        );
        assert_eq!(payload["decision"], "redirect_blocked");
        assert_eq!(payload["originalCommand"], "Get-ChildItem .");
        assert_eq!(payload["matchedCommand"], "Get-ChildItem");
        assert_eq!(payload["useTool"], "list_directory");
        assert_eq!(payload["reasonCode"], "native-directory-listing");
        assert_eq!(payload["mappingSource"], "static");
        assert_eq!(payload["taskId"], "task-1");
        assert_eq!(payload["requestId"], "loop-1");
        assert_eq!(payload["toolCallId"], "call-1");
        assert_eq!(payload["agentId"], "agent-1");
    }

    #[test]
    fn redirect_loop_tracker_spans_tool_call_ids_but_not_generations_or_agents() {
        let cwd = r"E:\repo";
        let mut first_loop = RedirectLoopTracker::new("request-1");
        assert_eq!(
            first_loop.observe("agent-1", cwd, "get-childitem ."),
            RedirectOccurrence::First
        );
        assert_eq!(
            first_loop.observe("agent-1", cwd, "get-childitem ."),
            RedirectOccurrence::Repeated
        );
        // Different agent → distinct key.
        assert_eq!(
            first_loop.observe("agent-2", cwd, "get-childitem ."),
            RedirectOccurrence::First
        );

        let mut next_loop = RedirectLoopTracker::new("request-2");
        assert_eq!(
            next_loop.observe("agent-1", cwd, "get-childitem ."),
            RedirectOccurrence::First
        );
        assert_ne!(first_loop.loop_id(), next_loop.loop_id());
    }

    #[test]
    fn redirect_loop_tracker_distinguishes_same_command_in_different_cwd() {
        let mut tracker = RedirectLoopTracker::new("request-1");
        // Same command in repo-A is First.
        assert_eq!(
            tracker.observe("agent-1", r"E:\repoA", "ls ."),
            RedirectOccurrence::First
        );
        // Same command in repo-B must also be First, not Repeated.
        assert_eq!(
            tracker.observe("agent-1", r"E:\repoB", "ls ."),
            RedirectOccurrence::First
        );
        // Repeat in repo-A is Repeated.
        assert_eq!(
            tracker.observe("agent-1", r"E:\repoA", "ls ."),
            RedirectOccurrence::Repeated
        );
    }

    #[test]
    fn wire_cannot_forge_explicit_verbatim_shell_intent() {
        let metadata: ToolExecutionMetadata = serde_json::from_value(json!({
            "userExplicitVerbatimShell": true,
            "agentId": "agent-1"
        }))
        .unwrap();
        assert_eq!(metadata.user_explicit_verbatim_shell, None);
        assert_eq!(metadata.agent_id.as_deref(), Some("agent-1"));
    }

    #[test]
    fn redirect_candidate_audit_deduplicates_and_caps_each_task_scope() {
        let mut audit = RedirectCandidateAudit::default();
        let first = audit.observe("task:one", "get-childitem|flag+arg");
        assert!(first.emit);
        assert_eq!(first.repeat_count, 1);

        let repeated = audit.observe("task:one", "get-childitem|flag+arg");
        assert!(!repeated.emit);
        assert_eq!(repeated.repeat_count, 2);

        let mut emitted = 1usize;
        for index in 0..(MAX_REDIRECT_CANDIDATE_EVENTS_PER_TASK + 5) {
            emitted += usize::from(
                audit
                    .observe("task:one", &format!("grep|shape-{index}"))
                    .emit,
            );
        }
        assert_eq!(emitted, MAX_REDIRECT_CANDIDATE_EVENTS_PER_TASK);
        assert!(audit.observe("task:two", "grep|arg+arg").emit);
    }

    #[test]
    fn redirect_candidate_audit_scope_prefers_task_then_request_then_unscoped() {
        let task = ToolExecutionMetadata {
            task_id: Some("task-1".to_string()),
            request_id: Some("request-1".to_string()),
            ..ToolExecutionMetadata::default()
        };
        assert_eq!(redirect_candidate_audit_scope(&task), "task:task-1");
        let request = ToolExecutionMetadata {
            request_id: Some("request-1".to_string()),
            ..ToolExecutionMetadata::default()
        };
        assert_eq!(
            redirect_candidate_audit_scope(&request),
            "request:request-1"
        );
        assert_eq!(
            redirect_candidate_audit_scope(&ToolExecutionMetadata::default()),
            "unscoped"
        );
    }

    #[test]
    fn redirect_candidate_event_payload_is_static_post_decision_telemetry() {
        let candidate = crate::router_redirect::RejectedRedirectCandidate {
            matched_command: "Get-ChildItem".to_string(),
            reason_code: "unsupported-flag",
            argument_shape: "flag+arg".to_string(),
        };
        let metadata = ToolExecutionMetadata {
            task_id: Some("task-1".to_string()),
            agent_id: Some("agent-1".to_string()),
            ..ToolExecutionMetadata::default()
        };
        let payload = redirect_candidate_event_payload(
            "Get-ChildItem -Recurse src",
            &candidate,
            1,
            &metadata,
        );
        assert_eq!(payload["originalCommand"], "Get-ChildItem -Recurse src");
        assert_eq!(payload["matchedCommand"], "Get-ChildItem");
        assert_eq!(payload["reasonCode"], "unsupported-flag");
        assert_eq!(payload["argumentShape"], "flag+arg");
        assert_eq!(payload["repeatCount"], 1);
        assert_eq!(payload["mappingSource"], "static");
        assert_eq!(payload["taskId"], "task-1");
        assert_eq!(payload["agentId"], "agent-1");
    }

    #[test]
    fn tool_output_view_projects_structured_fields() {
        let parts = ToolResultParts {
            ok: true,
            output: Some(json!({ "stdout": "hello", "exitCode": 0 })),
            error: None,
            permission: "allowed".to_string(),
            error_kind: None,
            failed_executable: None,
            exit_code: Some(0),
            stderr: Some("warn".to_string()),
            recoverable: None,
        };
        let view = tool_output_view_json(&parts);
        assert_eq!(view.get("stdout").unwrap(), "hello");
        assert_eq!(view.get("stderr").unwrap(), "warn");
        assert_eq!(view.get("exitCode").unwrap(), 0);
        // No structured-vs-text confusion: text fallback omitted when structured.
        assert!(view.get("text").is_none());
    }

    #[test]
    fn direct_chat_tool_call_started_carries_non_null_host_message_id() {
        // Direct chat: inference_generate threads host_message_id onto per-call
        // metadata. The emitted ToolCallStarted payload must carry it.
        let metadata = ToolExecutionMetadata {
            request_id: Some("chat-req-1".to_string()),
            host_message_id: Some("assistant-bubble-7".to_string()),
            ..ToolExecutionMetadata::default()
        };
        let target = build_target_view("run_command", &{
            let mut a = BTreeMap::new();
            a.insert("command".to_string(), json!("where lms"));
            a
        });
        let payload =
            tool_call_started_payload("run_command", "call-1", &metadata, &target, "pending");
        assert_eq!(payload.get("hostMessageId").unwrap(), "assistant-bubble-7");
        assert_eq!(payload.get("requestId").unwrap(), "chat-req-1");
        assert_eq!(payload.get("status").unwrap(), "pending");
        assert!(payload.get("taskId").unwrap().is_null());
    }

    #[test]
    fn task_bound_tool_call_started_carries_non_null_host_message_id() {
        // Agentic/Code: the worker reads task.host_message_id (persisted at chat
        // launch) into metadata. The emitted payload must carry it.
        let metadata = ToolExecutionMetadata {
            task_id: Some("task-20260609".to_string()),
            host_message_id: Some("assistant-notice-3".to_string()),
            ..ToolExecutionMetadata::default()
        };
        let target = build_target_view("read_file", &{
            let mut a = BTreeMap::new();
            a.insert("path".to_string(), json!("E:\\src\\main.ts"));
            a
        });
        let payload =
            tool_call_started_payload("read_file", "call-2", &metadata, &target, "running");
        assert_eq!(payload.get("hostMessageId").unwrap(), "assistant-notice-3");
        assert_eq!(payload.get("taskId").unwrap(), "task-20260609");
        assert_eq!(payload.get("status").unwrap(), "running");
    }

    // SEC-ORIGIN-001: the emitted lifecycle record carries the provenance derived
    // from the call metadata (single derivation, shared with execute_call).
    #[test]
    fn tool_call_started_payload_carries_origin() {
        let target = build_target_view("read_file", &{
            let mut a = BTreeMap::new();
            a.insert("path".to_string(), json!("notes.txt"));
            a
        });

        // Agent path: autonomous mode resolves to autonomous-preapproved.
        let agent = ToolExecutionMetadata {
            autonomous_mode: Some(AutonomousMode::Autonomous),
            ..ToolExecutionMetadata::default()
        };
        let payload = tool_call_started_payload("read_file", "call-a", &agent, &target, "pending");
        assert_eq!(payload.get("origin").unwrap(), "autonomous-preapproved");

        // A caller-declared direct user UI action is carried verbatim.
        let user = ToolExecutionMetadata {
            origin: Some(ActionOrigin::UserUi),
            ..ToolExecutionMetadata::default()
        };
        let payload = tool_call_started_payload("read_file", "call-b", &user, &target, "pending");
        assert_eq!(payload.get("origin").unwrap(), "user-ui");

        // Fail safe: unknown provenance is agent-subprocess, never a user gesture.
        let payload = tool_call_started_payload(
            "read_file",
            "call-c",
            &ToolExecutionMetadata::default(),
            &target,
            "pending",
        );
        assert_eq!(payload.get("origin").unwrap(), "agent-subprocess");
    }

    // SEC-ORIGIN-001: the policy-denied audit record carries the requesting origin
    // so an agent-originated denial is distinguishable from a user one.
    #[test]
    fn policy_denied_event_payload_carries_origin() {
        let root = std::env::temp_dir().join(format!("cd-origin-{}", Uuid::new_v4()));
        let paths =
            CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.join("src"));
        let mut args = BTreeMap::new();
        args.insert(
            "command".to_string(),
            json!("schtasks /create /tn cd /tr c:\\evil.exe /sc onlogon"),
        );
        let classified = crate::protected_boundary::classify_action("run_command", &args, &paths);
        let mut config = protected_policy::ProtectedPolicyConfig::default();
        config.builtins.insert(
            "host_persistence".to_string(),
            protected_policy::ProtectedPolicy::AlwaysDeny,
        );
        let routing = protected_policy::route_action(
            &classified,
            "run_command",
            &args,
            AutonomousMode::Autonomous,
            ActionOrigin::AgentSubprocess,
            &config,
            &paths,
            PolicyDecision::Allow,
        );
        assert_eq!(routing.policy_decision, PolicyDecision::Deny);
        let payload = policy_denied_event_payload("run_command", "call-1", &routing);
        assert_eq!(payload.get("origin").unwrap(), "agent-subprocess");
        assert_eq!(payload.get("decision").unwrap(), "deny");
    }

    // SEC-ORIGIN-001 (forgery): a wire/IPC payload to `tools_execute_call` cannot
    // declare a trusted user origin. `origin` is `skip_deserializing`, so a renderer-
    // or model-supplied `"origin": "user-ui"` is dropped at deserialization and the
    // call resolves to an agent origin.
    #[test]
    fn wire_supplied_origin_cannot_forge_user_origin() {
        for forged in ["user-ui", "user-approved-broker"] {
            let request: ToolExecuteRequest = serde_json::from_value(json!({
                "call": {
                    "id": "call-forge",
                    "name": "run_command",
                    "arguments": {},
                    "source": "native",
                },
                "metadata": { "origin": forged },
            }))
            .expect("request with a forged origin still deserializes");
            let metadata = request.metadata.expect("metadata present");
            // The forged field never lands on the struct...
            assert_eq!(
                metadata.origin, None,
                "wire origin {forged:?} must be dropped"
            );
            // ...and the derived provenance is an agent origin, not the forged user one.
            let derived = metadata_origin(&metadata);
            assert!(
                derived.is_agent_originated(),
                "wire origin {forged:?} forged a user provenance: {derived:?}"
            );
        }
    }

    // SEC-ORIGIN-001 (forgery): the IPC-supplied `explicit_permission_granted` flag is
    // not proof of a user grant and must never mint `UserApprovedBroker`.
    #[test]
    fn wire_explicit_grant_cannot_forge_user_approved_broker() {
        let request: ToolExecuteRequest = serde_json::from_value(json!({
            "call": {
                "id": "call-grant",
                "name": "run_command",
                "arguments": {},
                "source": "native",
            },
            "metadata": { "explicitPermissionGranted": true },
        }))
        .expect("request deserializes");
        let metadata = request.metadata.expect("metadata present");
        assert_eq!(metadata.explicit_permission_granted, Some(true));
        let derived = metadata_origin(&metadata);
        assert!(
            derived.is_agent_originated(),
            "a wire explicit-grant flag forged a user provenance: {derived:?}"
        );
    }

    // SEC-ORIGIN-001: the legitimate trusted path is preserved — backend Rust
    // construction (not the wire) can still establish both user-origin categories.
    #[test]
    fn backend_constructed_origin_still_produces_user_origin() {
        for declared in [ActionOrigin::UserUi, ActionOrigin::UserApprovedBroker] {
            let metadata = ToolExecutionMetadata {
                origin: Some(declared),
                ..ToolExecutionMetadata::default()
            };
            assert_eq!(metadata_origin(&metadata), declared);
            assert!(metadata_origin(&metadata).is_user_originated());
        }
    }

    // SEC-ORIGIN-001: `tools_execute_call` cannot prove a user gesture (any capability
    // webview can invoke it programmatically), so it does not stamp UserUi. An arbitrary
    // renderer invocation — even one that claims a user origin on the wire — resolves to
    // an agent origin: the fail-safe when provenance is unprovable.
    #[test]
    fn renderer_invocation_does_not_mint_user_ui() {
        let request: ToolExecuteRequest = serde_json::from_value(json!({
            "call": { "id": "c", "name": "run_command", "arguments": {}, "source": "native" },
            "metadata": { "origin": "user-ui", "explicitPermissionGranted": true },
        }))
        .expect("request deserializes");
        let metadata = request.metadata.expect("metadata");
        assert_eq!(metadata.origin, None, "wire origin must be dropped");
        assert!(
            metadata_origin(&metadata).is_agent_originated(),
            "an unprovable renderer invocation must fail safe to an agent origin"
        );
    }

    // SEC-ORIGIN-001: an agent/tool action cannot obtain `UserUi`. The agent loop builds
    // metadata in the backend (origin: None) and uses the internal `execute_call`, never
    // `tools_execute_call`; and a wire-forged "user-ui" origin is dropped.
    #[test]
    fn agent_path_cannot_obtain_user_ui() {
        for mode in [
            AutonomousMode::Manual,
            AutonomousMode::Autonomous,
            AutonomousMode::Fafo,
        ] {
            let agent = ToolExecutionMetadata {
                autonomous_mode: Some(mode),
                ..ToolExecutionMetadata::default()
            };
            assert!(metadata_origin(&agent).is_agent_originated());
            assert_ne!(metadata_origin(&agent), ActionOrigin::UserUi);
        }
        let forged: ToolExecuteRequest = serde_json::from_value(json!({
            "call": { "id": "c", "name": "run_command", "arguments": {}, "source": "native" },
            "metadata": { "origin": "user-ui" },
        }))
        .expect("request deserializes");
        assert_eq!(forged.metadata.expect("metadata").origin, None);
    }

    // SEC: the debug-eval prompt bypass is governed by TRUSTED backend standing only.
    // The decision function takes no metadata, so a renderer-supplied
    // `explicit_permission_granted: true` (which is not a trusted standing grant) can
    // never authorize the bypass.
    #[test]
    fn debug_eval_bypass_requires_trusted_standing_not_renderer_flag() {
        use crate::permissions::PermissionStandingScope::{Persistent, Session};
        // No trusted standing → never pre-approved (a forged renderer flag has no input).
        assert!(!debug_eval_preapproved("action:debug-eval", None));
        // Only a real recorded grant (session or persisted) pre-approves it.
        assert!(debug_eval_preapproved("action:debug-eval", Some(Session)));
        assert!(debug_eval_preapproved(
            "action:debug-eval",
            Some(Persistent)
        ));
        // The bypass is scoped to debug-eval and nothing else.
        assert!(!debug_eval_preapproved("action:write-file", Some(Session)));
    }

    #[test]
    fn emitted_target_view_is_sanitized_not_raw_arguments() {
        // The exact transform the ToolCallStarted/ToolExecuted/PermissionRequested
        // payloads use: build_target_view -> target_view_json. A secret in the
        // command must be redacted before it can reach any event payload.
        let mut args = BTreeMap::new();
        args.insert(
            "command".to_string(),
            json!("export API_KEY=supersecretvalue && ./run"),
        );
        let view_json = target_view_json(&build_target_view("run_command", &args));
        let serialized = view_json.to_string();
        assert!(serialized.contains("[REDACTED_SECRET]"));
        assert!(!serialized.contains("supersecretvalue"));
        // Proves it is the sanitized view, not a passthrough of raw arguments.
        assert!(view_json.get("commandPreview").is_some());
    }

    #[test]
    fn test_search_files_coverage() {
        let root = std::env::temp_dir().join(format!("cd-search-cov-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.clone());
        paths.ensure_directories().unwrap();

        let small_file = root.join("small.txt");
        fs::write(&small_file, "hello keyword world").unwrap();

        let large_file = root.join("large.txt");
        let mut large_data = vec![b'a'; 1_000_001];
        large_data[0..7].copy_from_slice(b"keyword");
        fs::write(&large_file, large_data).unwrap();

        let bin_file = root.join("bin.dat");
        fs::write(&bin_file, vec![0, 1, 2, 3, 0, 4]).unwrap();

        let mut args = BTreeMap::new();
        args.insert("path".to_string(), json!(root.to_string_lossy()));
        args.insert("keyword".to_string(), json!("keyword"));

        let metadata = ToolExecutionMetadata::default();
        let result = search_files_result(&paths, &args, &metadata).unwrap();

        let coverage_val = result.get("coverage").unwrap();
        let coverage: ToolCoverageResult = serde_json::from_value(coverage_val.clone()).unwrap();

        assert_eq!(coverage.complete, false);
        let skips = &coverage.skips;
        assert!(skips
            .iter()
            .any(|s| s.reason.contains("too large") || s.reason.contains("large")));
        assert!(skips.iter().any(|s| s.reason.contains("Binary")));

        let cov_info = coverage.coverage.unwrap();
        assert_eq!(
            cov_info.get("skippedLargeFiles").unwrap().as_i64().unwrap(),
            1
        );
        assert_eq!(
            cov_info
                .get("skippedBinaryFiles")
                .unwrap()
                .as_i64()
                .unwrap(),
            1
        );

        fs::remove_file(&large_file).unwrap();
        fs::remove_file(&bin_file).unwrap();

        let result_ok = search_files_result(&paths, &args, &metadata).unwrap();
        let coverage_ok_val = result_ok.get("coverage").unwrap();
        let coverage_ok: ToolCoverageResult =
            serde_json::from_value(coverage_ok_val.clone()).unwrap();
        assert_eq!(coverage_ok.complete, true);
        assert!(coverage_ok.skips.is_empty());
    }

    #[test]
    fn list_directory_filters_ignored_directories_before_limit() {
        let root = std::env::temp_dir().join(format!("cd-list-dir-filter-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();

        for ignored in IGNORED_DIRECTORY_NAMES {
            fs::create_dir_all(root.join(ignored)).unwrap();
        }
        for index in 0..200 {
            fs::write(root.join(format!("relevant-{index:03}.txt")), "ok").unwrap();
        }

        let mut args = BTreeMap::new();
        args.insert("path".to_string(), json!(root.to_string_lossy()));

        let result = list_directory(&args).unwrap();
        let entries = result["entries"].as_array().unwrap();
        let names = entries
            .iter()
            .filter_map(|entry| entry["name"].as_str())
            .collect::<Vec<_>>();

        assert_eq!(entries.len(), 200);
        assert!(IGNORED_DIRECTORY_NAMES
            .iter()
            .all(|ignored| !names.contains(ignored)));
        assert!(names.iter().any(|name| name.starts_with("relevant-")));

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn search_files_has_match_independent_hard_limits_and_ignores_binaries_dir() {
        assert!(IGNORED_DIRECTORY_NAMES.contains(&"binaries"));
        assert!(IGNORED_DIRECTORY_NAMES.contains(&"vendor"));
        assert!(search_files_hard_limit_hit(MAX_SEARCH_FILES_SCANNED, 0, 0));
        assert!(search_files_hard_limit_hit(0, MAX_SEARCH_BYTES_WALKED, 0));
        assert!(!search_files_hard_limit_hit(
            MAX_SEARCH_FILES_SCANNED - 1,
            MAX_SEARCH_BYTES_WALKED - 1,
            0
        ));
    }

    #[test]
    fn read_json_supports_optional_dot_query_without_changing_full_read() {
        let root = std::env::temp_dir().join(format!("cd-read-json-query-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let manifest = root.join("manifest.json");
        let source = json!({
            "scripts": {
                "build": "bun run tauri build",
                "test": "bun test"
            },
            "dependencies": {
                "alpha": "1.0.0",
                "beta": "2.0.0",
                "nested": { "keep": true }
            }
        });
        fs::write(&manifest, serde_json::to_string(&source).unwrap()).unwrap();

        let mut full_args = BTreeMap::new();
        full_args.insert("path".to_string(), json!(manifest.to_string_lossy()));
        let full = read_json(&full_args).unwrap();
        assert_eq!(full, json!({ "value": source }));

        let mut query_args = full_args.clone();
        query_args.insert("path_query".to_string(), json!("scripts.build"));
        let queried = read_json(&query_args).unwrap();
        assert_eq!(queried, json!({ "value": "bun run tauri build" }));
        assert!(queried.to_string().len() < full.to_string().len());

        query_args.insert("path_query".to_string(), json!("scripts.missing"));
        let missing = read_json(&query_args).unwrap();
        assert_eq!(missing["found"], false);
        assert_eq!(missing["error"]["code"], "json_path_not_found");
        assert!(missing.get("value").is_none());

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn test_read_file_coverage() {
        let root = std::env::temp_dir().join(format!("cd-read-cov-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.clone());
        paths.ensure_directories().unwrap();

        let file_path = root.join("small.txt");
        fs::write(&file_path, "hello world").unwrap();

        let mut args = BTreeMap::new();
        args.insert("path".to_string(), json!(file_path.to_string_lossy()));

        let metadata = ToolExecutionMetadata::default();
        let result = read_file_result(&paths, &args, &metadata).unwrap();
        let coverage_val = result.get("coverage").unwrap();
        let coverage: ToolCoverageResult = serde_json::from_value(coverage_val.clone()).unwrap();
        assert_eq!(coverage.complete, true);

        let bin_path = root.join("bin.dat");
        fs::write(&bin_path, vec![0, 1, 2, 3]).unwrap();

        let mut args_bin = BTreeMap::new();
        args_bin.insert("path".to_string(), json!(bin_path.to_string_lossy()));

        let result_bin = read_file_result(&paths, &args_bin, &metadata).unwrap();
        let coverage_bin_val = result_bin.get("coverage").unwrap();
        let coverage_bin: ToolCoverageResult =
            serde_json::from_value(coverage_bin_val.clone()).unwrap();
        assert_eq!(coverage_bin.complete, false);
        assert_eq!(coverage_bin.ok, false);
        assert_eq!(coverage_bin.skips.len(), 1);
        assert_eq!(coverage_bin.skips[0].reason, "Binary file");

        let missing_path = root.join("missing.txt");
        let mut args_missing = BTreeMap::new();
        args_missing.insert("path".to_string(), json!(missing_path.to_string_lossy()));

        let err = read_file_result(&paths, &args_missing, &metadata).unwrap_err();
        assert!(err.contains("read metadata") || err.contains("os error"));
    }

    #[test]
    fn oversized_read_file_uses_real_limit_and_existing_large_range_tool() {
        let root = std::env::temp_dir().join(format!("cd-read-limit-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.clone());
        paths.ensure_directories().unwrap();
        let file_path = root.join("oversized.txt");
        fs::write(&file_path, vec![b'x'; MAX_READ_BYTES as usize + 1]).unwrap();
        let args = BTreeMap::from([("path".to_string(), json!(file_path.to_string_lossy()))]);

        let result = read_file_result(&paths, &args, &ToolExecutionMetadata::default()).unwrap();
        assert_eq!(result["content"], "");
        let coverage: ToolCoverageResult =
            serde_json::from_value(result["coverage"].clone()).unwrap();
        assert!(!coverage.ok);
        assert!(!coverage.complete);
        assert_eq!(coverage.skips[0].limit_bytes, Some(MAX_READ_BYTES));
        assert_eq!(
            coverage.skips[0].actionable_next_tool.as_deref(),
            Some("read_large_file_range")
        );
    }

    #[test]
    fn test_truncate_tool_output_value() {
        let short = json!("short string");
        assert_eq!(truncate_tool_output_value(short.clone()), short);

        let long_str = "A".repeat(10_000);
        let long = json!(long_str);
        let truncated = truncate_tool_output_value(long);
        let truncated_str = truncated.as_str().unwrap();
        assert!(truncated_str.starts_with(&"A".repeat(8000)));
        assert!(truncated_str.ends_with("...[truncated 2000 chars]"));
        assert_eq!(truncated_str.len(), 8000 + 25);

        let nested = json!({
            "array": ["B".repeat(9000)],
            "obj": {
                "key": "C".repeat(8500)
            }
        });
        let trunc_nested = truncate_tool_output_value(nested);
        let arr_str = trunc_nested.get("array").unwrap().as_array().unwrap()[0]
            .as_str()
            .unwrap();
        assert!(arr_str.starts_with(&"B".repeat(8000)));
        assert!(arr_str.ends_with("...[truncated 1000 chars]"));

        let obj_str = trunc_nested
            .get("obj")
            .unwrap()
            .get("key")
            .unwrap()
            .as_str()
            .unwrap();
        assert!(obj_str.starts_with(&"C".repeat(8000)));
        assert!(obj_str.ends_with("...[truncated 500 chars]"));
    }

    #[test]
    fn task_observation_summary_does_not_embed_full_raw_tool_output() {
        let args = BTreeMap::from([("path".to_string(), json!("src/App.tsx"))]);
        let huge = "raw evidence ".repeat(2_000);
        let obs = build_tool_observation(
            "read_file",
            "call-1",
            &args,
            true,
            Some(json!({ "content": huge.clone() })),
            None,
            "2026-06-27T00:00:00Z",
        );

        assert!(obs.get("output").is_none());
        assert!(obs["outputSummary"].as_str().unwrap().len() < huge.len());
        assert_eq!(obs["size"]["outputTruncated"], true);
        assert_eq!(obs["rawDetailRef"], Value::Null);
    }

    #[test]
    fn command_observation_caps_stdout_and_stderr_for_renderer_payloads() {
        let args = run_command_args("bun test");
        let stdout = "test output ".repeat(2_000);
        let stderr = "warning ".repeat(2_000);
        let output = json!({
            "command": "bun test",
            "cwd": "E:\\code_dweller_tauri_dev",
            "runtime": "powershell",
            "exitCode": 1,
            "stdout": stdout.clone(),
            "stderr": stderr.clone(),
        });

        let obs = build_command_observation(
            "call-1",
            &args,
            Some(&output),
            false,
            "2026-06-27T00:00:00Z",
        )
        .expect("command observation");

        assert_eq!(obs["toolCallId"], "call-1");
        assert!(obs.get("stdout").is_none());
        assert!(obs.get("stderr").is_none());
        assert!(obs["stdoutSummary"].as_str().unwrap().len() < stdout.len());
        assert_eq!(obs["size"]["stdoutTruncated"], true);
        assert_eq!(obs["size"]["stderrTruncated"], true);
    }

    fn grant_key_paths() -> CodeDwellerPaths {
        let root = std::env::temp_dir().join(format!("cd-grantkey-{}", Uuid::new_v4()));
        CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.join("src"))
    }

    fn run_command_args(command: &str) -> BTreeMap<String, Value> {
        let mut args = BTreeMap::new();
        args.insert("command".to_string(), json!(command));
        args
    }

    // SEC: run_command grant keys are command-scoped — exact command + cwd —
    // so approving one shell command never authorizes a different one. Other tools
    // keep the bare action class. `runtime` is display-only and not in the key.
    #[test]
    fn permission_grant_key_is_command_scoped_for_run_command() {
        let paths = grant_key_paths();
        let class = "action:reversible-local";

        let git_status = permission_grant_key(
            "run_command",
            &run_command_args("git status"),
            class,
            &paths,
        );
        let git_log =
            permission_grant_key("run_command", &run_command_args("git log"), class, &paths);
        let date = permission_grant_key("run_command", &run_command_args("date"), class, &paths);

        // Distinct commands → distinct keys, and none collapses to the bare class.
        assert_ne!(git_status, git_log);
        assert_ne!(git_status, date);
        assert_ne!(git_status, class);
        // Whitespace/case normalization makes equivalent spellings match.
        assert_eq!(
            git_status,
            permission_grant_key(
                "run_command",
                &run_command_args("GIT   status"),
                class,
                &paths
            )
        );
        // runtime is display-only metadata and does NOT change the grant key.
        let mut with_runtime = run_command_args("git status");
        with_runtime.insert("runtime".to_string(), json!("bash"));
        assert_eq!(
            git_status,
            permission_grant_key("run_command", &with_runtime, class, &paths)
        );

        // Non-run_command tools keep the bare action class as the grant key.
        assert_eq!(
            permission_grant_key("read_file", &BTreeMap::new(), "action:read-file", &paths),
            "action:read-file"
        );
    }

    #[test]
    fn knowledge_query_permission_prompt_metadata_is_specific_and_capped() {
        let paths = grant_key_paths();
        let long_query = "search project context ".repeat(40);
        let classified = classify_action("knowledge_query", &BTreeMap::new(), &paths);
        let target_view = ToolTargetView {
            summary: "Knowledge lookup".to_string(),
            path: None,
            cwd: None,
            command_preview: None,
            url: None,
            query: Some(long_query),
            agent_intent: None,
        };
        let risk_scope = permission_risk_scope(
            "knowledge_query",
            classified.action_class.as_str(),
            &target_view,
            classified.is_read,
        );

        assert_eq!(classified.user_facing_title, "Knowledge query");
        assert_eq!(classified.action_class, "action:knowledge-query");
        assert!(risk_scope.contains("access=read-only"));
        assert!(risk_scope.contains("...[truncated]"));
        assert!(risk_scope.len() < 260);
    }

    #[test]
    fn classifier_assessment_not_shown_as_agent_stated_intent_for_permission_payload() {
        let payload = PermissionAttributionPayload::new(
            "request-knowledge",
            "request-knowledge",
            "tool-knowledge",
            None,
            None,
            "read-only project/context knowledge lookup",
            "prompt",
            false,
            "action:knowledge-query",
            "tool=knowledge_query; actionClass=action:knowledge-query; access=read-only; target=Knowledge lookup",
            "once",
            RuntimeCorrelation {
                request_id: "request-knowledge".to_string(),
                run_id: "request-knowledge".to_string(),
                tool_call_id: Some("tool-knowledge".to_string()),
                permission_id: Some("permission-knowledge".to_string()),
                finalization_id: None,
            },
        );

        assert!(!payload.agent_intent_available);
        assert_eq!(
            payload.agent_intent_text,
            "No agent-stated intent available."
        );
        assert_ne!(payload.agent_intent_text, payload.app_assessment_text);
    }

    #[test]
    fn knowledge_query_permission_decision_logic_unchanged() {
        let paths = grant_key_paths();
        let classified = classify_action("knowledge_query", &BTreeMap::new(), &paths);

        assert_eq!(
            permission_grant_key(
                "knowledge_query",
                &BTreeMap::new(),
                classified.action_class.as_str(),
                &paths,
            ),
            "action:knowledge-query"
        );
    }

    #[test]
    fn git_tools_are_read_file_tier_low_risk_tools() {
        let paths = grant_key_paths();
        for tool_name in ["git_status", "git_diff", "git_branches"] {
            let definition = tool_definition(tool_name);
            assert_eq!(definition.permission_level, "low");
            assert!(!definition.requires_network_check);

            let classified = classify_action_for_tool(tool_name, &BTreeMap::new(), &paths);
            assert_eq!(classified.action_class, "action:read-file");
            assert!(classified.is_read);
            assert!(!classified.protected_boundary);
            assert!(!classified.hard_deny);
        }
    }

    #[test]
    fn permission_grant_key_uses_effective_cwd() {
        let paths = grant_key_paths();
        let class = "action:reversible-local";

        // No cwd → uses source_root → same key for both.
        let key_no_cwd = permission_grant_key(
            "run_command",
            &run_command_args("git status"),
            class,
            &paths,
        );

        // Same command with different absolute cwds → different keys.
        let mut args_a = run_command_args("git status");
        args_a.insert("cwd".to_string(), json!(r"C:\repoA"));
        let mut args_b = run_command_args("git status");
        args_b.insert("cwd".to_string(), json!(r"C:\repoB"));
        let key_a = permission_grant_key("run_command", &args_a, class, &paths);
        let key_b = permission_grant_key("run_command", &args_b, class, &paths);
        assert_ne!(
            key_a, key_b,
            "different cwds must produce different grant keys"
        );
        assert_ne!(key_a, key_no_cwd);
    }

    // The terminal status splits authorization outcomes from execution failure:
    // hard boundary/containment → blocked, user/policy → denied, broker review →
    // review, and an authorized-but-failed spawn → failed (rendered "execution
    // failed"). This is the `date` regression: an allowed command that fails to
    // spawn must read as failed, never denied.
    #[test]
    fn terminal_tool_status_distinguishes_denial_block_review_and_failure() {
        for permission in ["hard-denied", "persistence-blocked", "containment-denied"] {
            assert_eq!(
                terminal_tool_status(&parts_with(permission, false)),
                "blocked"
            );
        }
        assert_eq!(
            terminal_tool_status(&parts_with("repair-required", false)),
            "repairing"
        );
        for permission in ["denied", "policy-denied", "persistence-denied"] {
            assert_eq!(
                terminal_tool_status(&parts_with(permission, false)),
                "denied"
            );
        }
        assert_eq!(
            terminal_tool_status(&parts_with("persistence-review", false)),
            "review"
        );
        assert_eq!(
            terminal_tool_status(&parts_with("permission_timeout", false)),
            "cancelled"
        );
        assert_eq!(
            terminal_tool_status(&parts_with("permission_cancelled", false)),
            "cancelled"
        );
        // Authorized command that failed at the OS/runtime layer (the `date` case).
        assert_eq!(
            terminal_tool_status(&parts_with("granted", false)),
            "failed"
        );
        assert_eq!(
            terminal_tool_status(&parts_with("granted", true)),
            "success"
        );
    }

    #[test]
    fn run_command_semantic_rejection_is_not_executed_or_rewritten() {
        for command in [
            r#"pwd && find . -maxdepth 2 -type f \( -name 'package.json' \)"#,
            r#"Get-Content path\to\file.txt"#,
            r#"gc path\to\file.txt"#,
            r#"sls needle path\to\file.txt"#,
            r#"gci path\to"#,
            r#"git status"#,
        ] {
            let mut args = run_command_args(command);
            args.insert("runtime".to_string(), json!("powershell"));
            let rejection =
                run_command_semantic_rejection("run_command", &args).expect("rejection");
            let parts = run_command_repair_required_tool_result_parts(&rejection);

            assert!(!parts.ok);
            assert_eq!(parts.permission, "repair-required");
            assert_eq!(terminal_tool_status(&parts), "repairing");
            assert_eq!(parts.failed_executable, None);
            assert_eq!(parts.exit_code, None);
            assert_eq!(parts.stderr, None);
            let output = parts.output.expect("repair output");
            assert_eq!(output["status"], "not_executed");
            assert_eq!(output["originalCommand"], command);
            if command == "git status" {
                assert!(output["nativeToolAlternatives"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("git_status")));
            }
            assert!(output["instruction"]
                .as_str()
                .unwrap()
                .contains("Emit corrected tool calls"));
        }
    }

    #[test]
    fn native_semantic_repair_only_for_provable_wrong_tool_cases() {
        let root = std::env::temp_dir().join(format!("cd-native-repair-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let file = root.join("Cargo.toml");
        fs::write(&file, "[package]\nname = \"x\"\n").unwrap();
        let missing = root.join("missing.txt");

        let dir_args = BTreeMap::from([("path".to_string(), json!(root.to_string_lossy()))]);
        let file_args = BTreeMap::from([("path".to_string(), json!(file.to_string_lossy()))]);
        let missing_args = BTreeMap::from([("path".to_string(), json!(missing.to_string_lossy()))]);
        let paths =
            CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.join("src"));

        let read_dir = native_tool_semantic_rejection("read_file", &dir_args, &paths).unwrap();
        assert!(read_dir.expected_correction.contains("list_directory"));

        let search_dir =
            native_tool_semantic_rejection("search_large_file", &dir_args, &paths).unwrap();
        assert!(search_dir.expected_correction.contains("search_files"));

        let list_file =
            native_tool_semantic_rejection("list_directory", &file_args, &paths).unwrap();
        assert!(list_file.expected_correction.contains("read_file"));

        let read_non_json =
            native_tool_semantic_rejection("read_json", &file_args, &paths).unwrap();
        assert!(read_non_json
            .reason
            .contains("does not have a .json extension"));

        assert!(native_tool_semantic_rejection("read_file", &missing_args, &paths).is_none());
        assert!(native_tool_semantic_rejection("list_directory", &missing_args, &paths).is_none());
    }

    #[test]
    fn raw_knowledge_node_write_requests_semantic_repair() {
        let root = std::env::temp_dir().join(format!("cd-knowledge-repair-{}", Uuid::new_v4()));
        let paths =
            CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.join("src"));
        let node_path = paths
            .knowledge
            .join("nodes")
            .join("fact_security-audit-guidance.json");
        let args = BTreeMap::from([
            ("path".to_string(), json!(node_path.to_string_lossy())),
            ("content".to_string(), json!("{}")),
        ]);

        let rejection =
            native_tool_semantic_rejection("write_file", &args, &paths).expect("repair rejection");
        let parts = native_repair_required_tool_result_parts(&rejection);

        assert!(!parts.ok);
        assert_eq!(parts.permission, "repair-required");
        let output = parts.output.expect("repair output");
        assert_eq!(output["status"], "not_executed");
        assert_eq!(output["nativeToolAlternatives"][0], "knowledge_search");
        assert_eq!(output["nativeToolAlternatives"][1], "knowledge_write");
        let instruction = output["instruction"].as_str().unwrap();
        assert!(instruction.contains("knowledge_search"));
        assert!(instruction.contains("knowledge_write"));
        assert!(instruction.contains("fact_security-audit-guidance"));
    }

    fn redirect_paths() -> CodeDwellerPaths {
        let root = PathBuf::from(r"C:\work\project");
        CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.join("src"))
    }

    #[test]
    fn test_resolve_redirect_cwd() {
        use crate::router_redirect::ToolRedirect;

        let paths = redirect_paths();

        // Case 1: no cwd in args — relative path stays as-is (no cwd to join against,
        // source_root is not applied at this point; execution cwd will be source_root).
        let mut redirect = ToolRedirect {
            matched_command: "ls".to_string(),
            use_tool: "list_directory",
            reason: "test",
            example: json!({ "tool": "list_directory", "args": { "path": "src" } }),
        };
        let args = BTreeMap::new();
        // No cwd in args → effective_cwd is source_root, path gets rewritten.
        assert!(resolve_redirect_cwd(&mut redirect, &args, &paths));
        let expected = paths.source_root.join("src").to_str().unwrap().to_string();
        assert_eq!(redirect.example["args"]["path"], expected);

        // Case 2: relative path and absolute cwd
        let mut redirect = ToolRedirect {
            matched_command: "ls".to_string(),
            use_tool: "list_directory",
            reason: "test",
            example: json!({ "tool": "list_directory", "args": { "path": "src" } }),
        };
        let mut args = BTreeMap::new();
        args.insert(
            "cwd".to_string(),
            Value::String(r"C:\work\project\sub".to_string()),
        );
        assert!(resolve_redirect_cwd(&mut redirect, &args, &paths));
        let expected = PathBuf::from(r"C:\work\project\sub")
            .join("src")
            .to_str()
            .unwrap()
            .to_string();
        assert_eq!(redirect.example["args"]["path"], expected);

        // Case 3: relative path and relative cwd → joined against source_root
        let mut redirect = ToolRedirect {
            matched_command: "ls".to_string(),
            use_tool: "list_directory",
            reason: "test",
            example: json!({ "tool": "list_directory", "args": { "path": "src" } }),
        };
        let mut args = BTreeMap::new();
        args.insert("cwd".to_string(), Value::String("sub".to_string()));
        assert!(resolve_redirect_cwd(&mut redirect, &args, &paths));
        let expected = paths
            .source_root
            .join("sub")
            .join("src")
            .to_str()
            .unwrap()
            .to_string();
        assert_eq!(redirect.example["args"]["path"], expected);

        // Case 4: already absolute path — left unchanged regardless of cwd.
        let mut redirect = ToolRedirect {
            matched_command: "ls".to_string(),
            use_tool: "list_directory",
            reason: "test",
            example: json!({ "tool": "list_directory", "args": { "path": r"C:\other\src" } }),
        };
        let mut args = BTreeMap::new();
        args.insert(
            "cwd".to_string(),
            Value::String(r"C:\work\project\sub".to_string()),
        );
        assert!(resolve_redirect_cwd(&mut redirect, &args, &paths));
        assert_eq!(redirect.example["args"]["path"], r"C:\other\src");
    }

    #[test]
    fn effective_run_command_cwd_resolution() {
        let paths = redirect_paths();

        // No cwd → source_root.
        assert_eq!(
            effective_run_command_cwd(&BTreeMap::new(), &paths),
            paths.source_root
        );

        // Absolute cwd → used as-is.
        let mut args = BTreeMap::new();
        args.insert("cwd".to_string(), json!(r"C:\absolute\path"));
        assert_eq!(
            effective_run_command_cwd(&args, &paths),
            PathBuf::from(r"C:\absolute\path")
        );

        // Relative cwd → joined against source_root.
        let mut args = BTreeMap::new();
        args.insert("cwd".to_string(), json!("subdir"));
        assert_eq!(
            effective_run_command_cwd(&args, &paths),
            paths.source_root.join("subdir")
        );

        // Empty / whitespace-only cwd → source_root.
        let mut args = BTreeMap::new();
        args.insert("cwd".to_string(), json!("  "));
        assert_eq!(effective_run_command_cwd(&args, &paths), paths.source_root);
    }

    #[test]
    fn two_same_batch_repairs_keep_independent_attempt_correlation() {
        if let Ok(mut pending) = pending_tool_repairs().lock() {
            pending.clear();
        }
        let paths = grant_key_paths();
        let mut repair_required = parts_with("repair-required", false);
        repair_required.output = Some(json!({"nativeToolAlternatives":["search_files"]}));
        let common = ToolExecutionMetadata {
            request_id: Some("request-shared".into()),
            host_message_id: Some("host-shared".into()),
            tool_batch_id: Some("batch-shared".into()),
            model_round_id: Some("round-shared".into()),
            ..Default::default()
        };
        let mut first = common.clone();
        first.attempt_id = Some("attempt-original-a".into());
        first.root_tool_call_id = Some("root-a".into());
        let mut second = common.clone();
        second.attempt_id = Some("attempt-original-b".into());
        second.root_tool_call_id = Some("root-b".into());
        record_pending_tool_repair(&paths, &first, "failed-a", "run_command", &repair_required).unwrap();
        record_pending_tool_repair(&paths, &second, "failed-b", "run_command", &repair_required).unwrap();

        let mut ambiguous = common.clone();
        assert!(attach_pending_repair_metadata(&mut ambiguous, "search_files", None, None).is_none());

        let mut corrected_a = common.clone();
        assert_eq!(
            attach_pending_repair_metadata(&mut corrected_a, "search_files", Some("failed-a"), None).as_deref(),
            Some("failed-a")
        );
        assert_eq!(corrected_a.parent_attempt_id.as_deref(), Some("attempt-original-a"));
        assert_eq!(corrected_a.root_tool_call_id.as_deref(), Some("root-a"));
        let resolved_a = resolve_pending_tool_repair(
            &paths,
            &corrected_a,
            "search_files",
            "corrected-a",
            &parts_with("allowed", true),
            Some("failed-a"),
        )
        .unwrap();
        assert_eq!(resolved_a.original_tool_call_id, "failed-a");
        assert!(pending_tool_repairs()
            .lock()
            .unwrap()
            .contains_key(&repair_identity(&second, "failed-b")));

        let mut corrected_b = common;
        assert_eq!(
            attach_pending_repair_metadata(&mut corrected_b, "search_files", Some("failed-b"), None).as_deref(),
            Some("failed-b")
        );
        assert_eq!(corrected_b.parent_attempt_id.as_deref(), Some("attempt-original-b"));
        assert_eq!(corrected_b.root_tool_call_id.as_deref(), Some("root-b"));
        let resolved_b = resolve_pending_tool_repair(
            &paths,
            &corrected_b,
            "search_files",
            "corrected-b",
            &parts_with("allowed", true),
            Some("failed-b"),
        )
        .unwrap();
        assert_eq!(resolved_b.original_tool_call_id, "failed-b");
        assert!(pending_tool_repairs().lock().unwrap().is_empty());
    }

    #[test]
    fn pending_repairs_require_exact_scope_and_are_cleared_with_request_lifecycle() {
        if let Ok(mut pending) = pending_tool_repairs().lock() {
            pending.clear();
        }
        let paths = grant_key_paths();
        let metadata = ToolExecutionMetadata {
            request_id: Some("request-owned".into()),
            task_id: Some("task-owned".into()),
            host_message_id: Some("host-owned".into()),
            tool_batch_id: Some("batch-owned".into()),
            model_round_id: Some("round-owned".into()),
            session_id: Some("session-owned".into()),
            attempt_id: Some("attempt-owned".into()),
            ..Default::default()
        };
        let mut repair_required = parts_with("repair-required", false);
        repair_required.output = Some(json!({"nativeToolAlternatives":["search_files"]}));
        record_pending_tool_repair(
            &paths,
            &metadata,
            "failed-owned",
            "run_command",
            &repair_required,
        )
        .unwrap();

        let mut missing_request = metadata.clone();
        missing_request.request_id = None;
        assert!(attach_pending_repair_metadata(
            &mut missing_request,
            "search_files",
            Some("failed-owned"),
            None,
        )
        .is_none());

        let mut different_task = metadata.clone();
        different_task.task_id = Some("task-other".into());
        assert!(attach_pending_repair_metadata(
            &mut different_task,
            "search_files",
            Some("failed-owned"),
            None,
        )
        .is_none());
        assert!(pending_tool_repairs()
            .lock()
            .unwrap()
            .contains_key(&repair_identity(&metadata, "failed-owned")));

        clear_pending_tool_repairs_for_request("request-owned");
        assert!(pending_tool_repairs().lock().unwrap().is_empty());
    }

    #[test]
    fn same_raw_tool_call_ids_are_isolated_by_request_attempt_and_session() {
        if let Ok(mut pending) = pending_tool_repairs().lock() {
            pending.clear();
        }
        let paths = grant_key_paths();
        let mut repair_required = parts_with("repair-required", false);
        repair_required.output = Some(json!({"nativeToolAlternatives":["search_files"]}));
        for raw_id in ["call_1", "native-tool-call-0", "text-envelope-tool-call-0"] {
            let first = ToolExecutionMetadata {
                request_id: Some(format!("request-a-{raw_id}")),
                session_id: Some("session-a".into()),
                attempt_id: Some("attempt-a".into()),
                model_round_id: Some("round-a".into()),
                ..Default::default()
            };
            let second = ToolExecutionMetadata {
                request_id: Some(format!("request-b-{raw_id}")),
                session_id: Some("session-b".into()),
                attempt_id: Some("attempt-b".into()),
                model_round_id: Some("round-b".into()),
                ..Default::default()
            };
            record_pending_tool_repair(&paths, &first, raw_id, "run_command", &repair_required)
                .unwrap();
            record_pending_tool_repair(&paths, &second, raw_id, "run_command", &repair_required)
                .unwrap();
            assert_ne!(repair_identity(&first, raw_id), repair_identity(&second, raw_id));
            assert!(pending_tool_repairs()
                .lock()
                .unwrap()
                .contains_key(&repair_identity(&first, raw_id)));
            assert!(pending_tool_repairs()
                .lock()
                .unwrap()
                .contains_key(&repair_identity(&second, raw_id)));

            let mut corrected_first = first.clone();
            assert_eq!(
                attach_pending_repair_metadata(
                    &mut corrected_first,
                    "search_files",
                    Some(raw_id),
                    None,
                )
                .as_deref(),
                Some(raw_id)
            );
            resolve_pending_tool_repair(
                &paths,
                &corrected_first,
                "search_files",
                "corrected-a",
                &parts_with("allowed", true),
                Some(raw_id),
            )
            .unwrap();
            assert!(pending_tool_repairs()
                .lock()
                .unwrap()
                .contains_key(&repair_identity(&second, raw_id)));
            clear_pending_tool_repairs_for_request(first.request_id.as_deref().unwrap());
            assert!(pending_tool_repairs()
                .lock()
                .unwrap()
                .contains_key(&repair_identity(&second, raw_id)));
            clear_pending_tool_repairs_for_request(second.request_id.as_deref().unwrap());
        }
        assert!(pending_tool_repairs().lock().unwrap().is_empty());
    }

    #[test]
    fn session_working_root_drives_shell_and_relative_file_defaults() {
        let root = std::env::temp_dir().join(format!("cd-project-root-{}", Uuid::new_v4()));
        let source = root.join("source");
        let project = root.join("project");
        fs::create_dir_all(&source).unwrap();
        fs::create_dir_all(&project).unwrap();
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), source);
        let metadata = ToolExecutionMetadata {
            working_root: Some(project.to_string_lossy().to_string()),
            ..ToolExecutionMetadata::default()
        };

        let mut command_args = BTreeMap::from([("command".to_string(), json!("git status"))]);
        apply_working_root_defaults("run_command", &mut command_args, &paths, &metadata);
        assert_eq!(
            command_args.get("cwd").and_then(Value::as_str),
            Some(project.to_string_lossy().as_ref())
        );

        let mut relative_command_args = BTreeMap::from([
            ("command".to_string(), json!("git status")),
            ("cwd".to_string(), json!("nested")),
        ]);
        apply_working_root_defaults(
            "run_command",
            &mut relative_command_args,
            &paths,
            &metadata,
        );
        assert_eq!(
            relative_command_args.get("cwd").and_then(Value::as_str),
            Some(project.join("nested").to_string_lossy().as_ref())
        );

        let mut file_args = BTreeMap::from([("path".to_string(), json!("src/main.rs"))]);
        apply_working_root_defaults("read_file", &mut file_args, &paths, &metadata);
        assert_eq!(
            file_args.get("path").and_then(Value::as_str),
            Some(project.join("src/main.rs").to_string_lossy().as_ref())
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn tool_result_payload_output_preview_is_capped() {
        let payload = ToolResultPayload {
            tool_call_id: "tool-1".to_string(),
            tool_name: "read_file".to_string(),
            ok: true,
            permission: "granted".to_string(),
            output_preview: ProvenanceEnvelope::capped_preview("output", &"x".repeat(2_000)),
            structured_failure: None,
        };

        assert!(payload.output_preview.len() <= 512);
        assert!(payload.output_preview.starts_with("output: "));
    }
}
