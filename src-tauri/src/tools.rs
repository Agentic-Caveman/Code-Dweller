use crate::{
    sanitize::{sanitize_content, sanitize_json_value},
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
    session_attention::{self, AttentionRecord},
    session_identity::OwnerIdentity,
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
    process::Stdio,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};
use tauri::{AppHandle, Manager, State};
use uuid::Uuid;

const OPEN_PREFIX: &str = "<<<CODE_DWELLER_TOOL_CALLS:";
const CLOSE_PREFIX: &str = "<<<END_CODE_DWELLER_TOOL_CALLS:";

const MAX_READ_BYTES: u64 = 1_000_000;
/// Classifier-owned semantic refinement is intentionally tiny. Anything larger
/// remains residual and follows the normal permission path without being read.
const MAX_CLASSIFIER_PAYLOAD_REFINEMENT_BYTES: u64 = 64 * 1024;
/// Structured JSON pages are intentionally smaller than the generic file cap.
/// The parser may inspect the complete local value, but the model-facing page
/// never exceeds this budget.
const MAX_JSON_PAGE_BYTES: usize = 64_000;
/// Floor for a caller-supplied `maxBytes`. A page smaller than this cannot make
/// forward progress once the cursor is snapped to a character boundary, and a
/// page of zero would hand back the cursor it was given forever.
const MIN_JSON_PAGE_BYTES: usize = 256;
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
/// Backstop for a foreground command. Long-lived processes must use the
/// tool-level background disposition so the model regains control to poll.
const DEFAULT_FOREGROUND_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const FOREGROUND_COMMAND_TIMEOUT_MESSAGE: &str =
    "run_command: default 30-second foreground timeout reached; use disposition=background for long-lived commands\n";

fn evidence_reference(
    metadata: &ToolExecutionMetadata,
    source_kind: crate::tool_evidence::EvidenceSourceKind,
    source_path: Option<String>,
) -> crate::tool_evidence::EvidenceReference {
    let tool_call_id = metadata
        .tool_call_id
        .clone()
        .or_else(|| metadata.request_id.clone())
        .unwrap_or_else(|| "unknown-tool-call".to_string());
    let mut reference = crate::tool_evidence::EvidenceReference::new(tool_call_id, source_kind);
    reference.session_id = metadata.session_id.clone();
    reference.source_path = source_path;
    reference
}

fn attach_evidence_view(result: &mut Value, view: crate::tool_evidence::EvidenceView) {
    // Fail-open on purpose: a malformed view must not fail the tool call that
    // produced it. But a dropped envelope is indistinguishable from a tool that
    // was never instrumented, so say so rather than vanishing.
    if let Err(reason) = view.validate() {
        eprintln!(
            "[evidence] dropped malformed view for {} ({}): {reason} — result ships without a provenance envelope",
            view.tool_call_id, view.tool_name
        );
        return;
    }
    let Ok(encoded) = serde_json::to_value(view) else {
        return;
    };
    // Keep the pre-existing tool result fields for timeline/replay consumers,
    // while exposing the additive provenance contract at the same boundary.
    result["evidenceView"] = encoded.clone();
    if let Some(object) = encoded.as_object() {
        for key in ["schemaVersion", "viewKind", "nextRequest"] {
            if let Some(value) = object.get(key) {
                result[key] = value.clone();
            }
        }
        // ToolCoverageResult already owns the legacy top-level `coverage`
        // field used by search/read readiness checks. Keep EvidenceView's
        // source coverage nested and expose an additive alias instead of
        // changing the meaning of the legacy field.
        if let Some(value) = object.get("coverage") {
            result["evidenceCoverage"] = value.clone();
        }
    }
}

fn streaming_file_identity(path: &Path) -> Result<crate::tool_loop::FileBaseIdentity, String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;

    let mut file = fs::File::open(path).map_err(|error| format!("read file: {error}"))?;
    let mut hasher = Sha256::new();
    let mut byte_length = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|error| format!("read file: {error}"))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        byte_length = byte_length.saturating_add(read as u64);
    }
    let modified_at = fs::metadata(path)
        .ok()
        .and_then(|metadata| metadata.modified().ok())
        .map(chrono::DateTime::<chrono::Utc>::from)
        .map(|timestamp| timestamp.to_rfc3339());
    Ok(crate::tool_loop::FileBaseIdentity {
        sha256: format!("{:x}", hasher.finalize()),
        byte_length,
        modified_at,
    })
}

fn source_identity_for_path(path: &Path) -> Option<crate::tool_evidence::EvidenceSourceIdentity> {
    let identity = streaming_file_identity(path).ok()?;
    Some(crate::tool_evidence::EvidenceSourceIdentity {
        sha256: identity.sha256,
        byte_length: identity.byte_length,
        modified_at: identity.modified_at,
    })
}


#[derive(Debug, Clone)]
struct PendingToolRepair {
    original_tool_call_id: String,
    original_tool_name: String,
    original_attempt_id: String,
    root_tool_call_id: String,
    repair_group_id: String,
    native_tool_alternatives: HashSet<String>,
    request_id: Option<String>,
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

// ToolLoop Reliability and Efficiency Spec §11.2 — `execute_call` computes
// `normalized_at`/`queued_at`/`started_at` well before its many `?`
// early-returns, but `CommandError` carries no timing fields, so an error
// path used to lose that data even though it was already known. This
// side-channel lets `execute_call` stash whatever timing it has reached so
// far, keyed by `tool_call_id`, so the error path (which only receives the
// bare `CommandError`) can still recover it instead of hardcoding `None`.
#[derive(Debug, Clone, Default)]
struct PartialToolTiming {
    normalized_at: Option<String>,
    queued_at: Option<String>,
    started_at: Option<String>,
}

static PARTIAL_TOOL_TIMING: OnceLock<Mutex<HashMap<String, PartialToolTiming>>> = OnceLock::new();

fn partial_tool_timing_store() -> &'static Mutex<HashMap<String, PartialToolTiming>> {
    PARTIAL_TOOL_TIMING.get_or_init(|| Mutex::new(HashMap::new()))
}

fn stash_partial_tool_timing(tool_call_id: &str, update: impl FnOnce(&mut PartialToolTiming)) {
    if let Ok(mut store) = partial_tool_timing_store().lock() {
        let entry = store.entry(tool_call_id.to_string()).or_default();
        update(entry);
    }
}

/// Called from both the success and error paths of `execute_call` so the
/// side-channel never accumulates entries for calls that have finished.
pub(crate) fn take_partial_tool_timing(tool_call_id: &str) -> Option<PartialToolTimingSnapshot> {
    let mut store = partial_tool_timing_store().lock().ok()?;
    store.remove(tool_call_id).map(|t| PartialToolTimingSnapshot {
        normalized_at: t.normalized_at,
        queued_at: t.queued_at,
        started_at: t.started_at,
    })
}

/// Public shape returned to callers outside this module (`inference.rs`).
pub(crate) struct PartialToolTimingSnapshot {
    pub normalized_at: Option<String>,
    pub queued_at: Option<String>,
    pub started_at: Option<String>,
}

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

pub(crate) const TOOL_NAMES: &[&str] = &[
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
    "read_command_job",
    "read_command_output",
    "stop_command_job",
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
    "read_tool_output",
    "knowledge_search",
    "knowledge_query",
    "knowledge_write",
    "knowledge_get_registry",
    "browser_navigate",
    "browser_open_local",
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
    "plan_resume_validate",
    "search_large_file",
    "read_large_file_range",
    "create_image",
    "delegate_agent",
    "request_agent_capability_transition",
    "list_agents",
    "read_agent",
    "message_agent",
    "message_session",
    "accept_agent",
    "stop_agent",
    "takeover_agent",
    "wait_agent",
    "ask_user",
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
    "read_command_job",
    "read_command_output",
    "stop_command_job",
    // The other half of the background-command workflow. `run_command`'s own
    // description tells the model to start long-lived work with
    // `disposition=background` and then verify it with these; all three
    // main-agent prompts (`CAVEMAN.md`, `AGENTIC_CAVEMAN.md`,
    // `CODE_DWELLER.md`) list all four under "Observe:". They were in
    // `TOOL_NAMES` and in no exposure list, so every one of those instructions
    // pointed at a tool the model could not call: `ensure_scoped_tool_allowed`
    // refused it, and starting a background server left no way to check it
    // came up.
    //
    // Cheap and bounded: `watch_*` and `run_process_check` classify as READ,
    // and `http_request` is loopback-only — `local_probes::loopback_host`
    // parses the authority (so userinfo cannot spoof the host) and REFUSES
    // named hosts rather than resolving them, so a name that resolves to
    // loopback once cannot be reused to reach elsewhere.
    "watch_file",
    "watch_directory",
    "run_process_check",
    "http_request",
    "runtime_doctor_report",
    // §6.2/§6.4 floor: retrieval of durable tool evidence is available at
    // every continuity tier, including Off — it is never gated by
    // `continuityTier` and must ship in the default tool set unconditionally.
    "read_tool_output",
    "knowledge_search",
    "knowledge_query",
    "knowledge_write",
    "knowledge_get_registry",
    // Image generation is a capability, not a property of the active route
    // (image-generation spec §5): a local model can call it, and the tool
    // description says plainly that doing so sends the prompt to ChatGPT.
    "create_image",
    // AgentRun lifecycle is a normal parent-chat capability. Keeping these
    // tools in the default set is what makes the durable roster reachable
    // from the conversation that owns it; Subagents still receive their
    // soul-scoped tool set from `agent_runs`.
    "delegate_agent",
    "request_agent_capability_transition",
    "list_agents",
    "read_agent",
    "message_agent",
    "message_session",
    "accept_agent",
    "stop_agent",
    "takeover_agent",
    "wait_agent",
    // Generic ask_user: ambiguity/conflict resolution through the user. It
    // is for questions, not authority — an answer grants nothing; only the
    // permission broker grants. Main/non-worker sessions only.
    "ask_user",
];

const BROWSER_TOOL_NAMES: &[&str] = &[
    "browser_navigate",
    "browser_open_local",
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
const VERIFICATION_TOOL_NAMES: &[&str] = &["validate_project"];

pub(crate) fn default_chat_tool_names() -> Vec<String> {
    DEFAULT_CHAT_TOOL_NAMES
        .iter()
        .map(|name| name.to_string())
        .collect()
}

/// Every family `cave_tools_search` can expose. MUST list exactly the keys
/// `cave_tool_family_names` answers to: callers that need the whole deferred
/// surface up front — establishing a run's stable tool universe, so a
/// mid-run expansion changes callability instead of the serialized
/// definitions — enumerate through this.
pub(crate) const CAVE_TOOL_FAMILIES: &[&str] = &["browser", "debug", "web_search", "verification"];

pub(crate) fn cave_tool_family_names(family: &str) -> Option<&'static [&'static str]> {
    match family.trim() {
        // The browser tools drive the in-app pane, which is Windows-only
        // (`browser_pane` is `#![cfg(windows)]`). They used to fall back to a
        // headless Chrome elsewhere; that engine is gone and the planned port
        // will bring the pane rather than bring it back. Advertising them where
        // nothing handles them would offer the agent tools that only ever fail.
        #[cfg(windows)]
        "browser" => Some(BROWSER_TOOL_NAMES),
        "debug" => Some(DEBUG_TOOL_NAMES),
        "web_search" => Some(WEB_SEARCH_TOOL_NAMES),
        "verification" => Some(VERIFICATION_TOOL_NAMES),
        _ => None,
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolProperty {
    pub property_type: String,
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub items: Option<ToolArrayItems>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_items: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_items: Option<usize>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ToolArrayItems {
    #[serde(rename = "type")]
    pub property_type: String,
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
    Reasoning,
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
    /// Names the model actually sent on a batch that normalization rejected.
    /// `normalized_tool_names` is necessarily empty there — normalization
    /// returns on the first bad call and produces no names — so without this a
    /// diagnostic records that *a* tool name was unrecognized while withholding
    /// which one, and an `unknown_tool` rejection cannot be acted on from logs.
    pub rejected_tool_names: Vec<String>,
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
    #[serde(default)]
    pub assistant_reasoning_this_turn: Option<String>,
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
    pub request_id: Option<String>,
    pub tool_call_id: Option<String>,
    /// Backend-owned id of the exact model payload/stream that proposed this call.
    #[serde(default, skip_serializing_if = "Option::is_none", skip_deserializing)]
    pub model_round_id: Option<String>,
    /// Backend-owned group id for sibling tools approved from one model round.
    #[serde(default, skip_serializing_if = "Option::is_none", skip_deserializing)]
    pub tool_batch_id: Option<String>,
    /// Immutable execution-attempt id. Repaired replacements receive a new id.
    ///
    /// This is the *tool call's* attempt, minted per call by the tool-call
    /// repair pipeline and unconditionally overwritten there — it has nothing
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
    /// Key the binding registry is actually reserved under. Workers reserve by
    /// `worker_instance_id` (`SOUL:task:attempt`), while `agent_id` carries the
    /// soul name for prompt/persona/routing — the two are not interchangeable,
    /// and looking the binding up by soul name never matches. Backend-only
    /// (`skip_deserializing`): a wire payload must not be able to name the key
    /// its own binding is checked against. Falls back to `agent_id` when absent
    /// so non-delegated callers that bind under the soul name still work.
    #[serde(default, skip_serializing_if = "Option::is_none", skip_deserializing)]
    pub binding_agent_id: Option<String>,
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
    /// SEC-REVIEW-SCOPE: when set, this execution is an internal AgentRun review
    /// obligation bound to exactly this run. TRUSTED backend-only construction:
    /// `skip_deserializing`, so no IPC/model/renderer payload can forge or aim
    /// it. While present, every agent tool is restricted to this single target
    /// regardless of parent-session ownership (see
    /// `agent_runs::ensure_review_scope`).
    #[serde(default, skip_serializing_if = "Option::is_none", skip_deserializing)]
    pub review_target_run_id: Option<String>,
    /// Backend-only execution provenance for capabilities that must authorize
    /// the actual runtime caller rather than a wire-deserializable session id.
    #[serde(skip)]
    pub(crate) trusted_execution: Option<TrustedToolExecutionContext>,
    /// One-shot outside-project authorization stamped by the dispatcher after
    /// the permission broker Allowed an armed outside-root retry. TRUSTED
    /// backend-only (`skip_deserializing`): no IPC/model payload can create
    /// one. It authorizes exactly this tool, canonical target, workspace, and
    /// session — never the path in general, never any other call.
    #[serde(default, skip_serializing_if = "Option::is_none", skip_deserializing)]
    pub outside_path_authorization: Option<OutsidePathAuthorization>,
}

impl Default for ToolExecutionMetadata {
    fn default() -> Self {
        Self {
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
            binding_agent_id: None,
            binding_id: None,
            allowed_tools: None,
            require_active_binding: false,
            interaction_mode: None,
            working_root: None,
            review_target_run_id: None,
            trusted_execution: None,
            outside_path_authorization: None,
        }
    }
}

/// One-shot, backend-stamped authorization for a single outside-project
/// mutation whose retried tool call the user explicitly allowed through the
/// permission broker. The `blockedOperationId` ties it back to the exact
/// recorded denial; every field is backend-derived and the model never
/// supplies any of them.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutsidePathAuthorization {
    pub blocked_operation_id: String,
    pub tool: String,
    pub canonical_target: String,
    pub workspace_root_id: String,
    pub source_session: String,
}

/// The trusted session/run identity a tool execution is attributed to. Used
/// both by the mutation gate (denial recording / authorization matching) and
/// the armed-retry matcher, so both sides of the escalation always compute
/// the same identity.
pub(crate) fn tool_execution_source_session(metadata: &ToolExecutionMetadata) -> String {
    metadata
        .session_id
        .clone()
        .or_else(|| metadata.request_id.clone())
        .unwrap_or_else(|| "unscoped".to_string())
}

/// Structural match of an armed blocked operation against the actual retried
/// call. The model never echoes or supplies the blocked-operation id: the
/// match is recomputed from the call's real target path, the tool name, and
/// the trusted session/workspace context. A changed path, tool, session, or
/// workspace never matches, so the old route cannot be reused for a different
/// operation.
fn take_matching_outside_retry(
    paths: &CodeDwellerPaths,
    tool_name: &str,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Option<crate::path_authority::BlockedOperation> {
    if !matches!(
        tool_name,
        "write_file" | "write_file_chunked" | "edit_file"
    ) {
        return None;
    }
    let raw_path = args
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|path| !path.is_empty())?;
    let root = metadata_working_root(paths, metadata);
    let resolution = crate::path_safety::resolve_with_execution_path(Path::new(raw_path));
    let workspace_root_id = crate::tool_loop::project_root_id(&root);
    let source_session = tool_execution_source_session(metadata);
    crate::path_authority::take_matching_armed(
        tool_name,
        &resolution.comparison_identity,
        &workspace_root_id,
        &source_session,
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TrustedToolExecutionContext {
    source_session_id: Option<String>,
    canonical_tool_call_id: String,
}

impl TrustedToolExecutionContext {
    fn new(source_session_id: Option<String>, canonical_tool_call_id: &str) -> Self {
        Self {
            source_session_id: source_session_id
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty()),
            canonical_tool_call_id: canonical_tool_call_id.to_string(),
        }
    }

    fn message_session_identity(&self) -> Result<(&str, &str), String> {
        let source_session_id = self
            .source_session_id
            .as_deref()
            .ok_or_else(|| "message_session requires a trusted runtime source session.".to_string())?;
        Ok((source_session_id, self.canonical_tool_call_id.as_str()))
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub semantics_view: Option<Value>,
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

struct ToolExecutedEventInput<'a> {
    tool_name: &'a str,
    tool_call_id: &'a str,
    parts: &'a ToolResultParts,
    metadata: &'a ToolExecutionMetadata,
    origin_label: &'a str,
    timestamp: &'a str,
    target_view: Value,
    call_arguments: &'a BTreeMap<String, Value>,
    display_parts: &'a ToolResultParts,
    semantics_view: Option<Value>,
    display_structured_failure: Option<StructuredFailurePayload>,
    repair_group_id: Option<&'a str>,
    repairs_tool_call_id: Option<&'a str>,
    repaired_by_tool_call_id: Option<&'a str>,
}

/// Build the authoritative terminal lifecycle event for an ordinary tool call.
/// The runtime `toolResult` event is useful for provenance, but the chat
/// timeline is keyed and finalized by this top-level `toolExecuted` event.
fn build_tool_executed_event(input: ToolExecutedEventInput<'_>) -> ExecutionEvent {
    let ToolExecutedEventInput {
        tool_name,
        tool_call_id,
        parts,
        metadata,
        origin_label,
        timestamp,
        target_view,
        call_arguments,
        display_parts,
        semantics_view,
        display_structured_failure,
        repair_group_id,
        repairs_tool_call_id,
        repaired_by_tool_call_id,
    } = input;

    ExecutionEvent {
        event_type: ExecutionEventType::ToolExecuted,
        payload: json!({
            "toolName": tool_name,
            "toolCallId": tool_call_id,
            "ok": parts.ok,
            "origin": origin_label,
            "status": terminal_tool_status(parts),
            "timestamp": timestamp,
            "contentRole": "tool",
            "requestId": metadata.request_id,
            "hostMessageId": metadata.host_message_id,
            "attemptId": metadata.attempt_id,
            "parentAttemptId": metadata.parent_attempt_id,
            "rootToolCallId": metadata.root_tool_call_id,
            "toolBatchId": metadata.tool_batch_id,
            "modelRoundId": metadata.model_round_id,
            "targetView": target_view,
            "permission": parts.permission,
            "runtime": run_command_runtime(tool_name, call_arguments),
            "outputView": tool_output_view_json(display_parts),
            "semanticsView": semantics_view,
            "output": display_parts.output.clone(),
            "error": display_parts.error.clone(),
            "errorKind": parts.error_kind,
            "failedExecutable": parts.failed_executable,
            "exitCode": parts.exit_code,
            "stderr": display_parts.stderr.clone(),
            "recoverable": parts.recoverable,
            "structuredFailure": display_structured_failure,
            "repairGroupId": repair_group_id,
            "repairsToolCallId": repairs_tool_call_id,
            "repairedByToolCallId": repaired_by_tool_call_id,
        }),
    }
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
        .request_id
        .as_ref()
        .map(|request_id| format!("request:{request_id}"))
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
    mut redirect_tracker: Option<&mut RedirectLoopTracker>,
    trusted_source_session_id: Option<String>,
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
    stash_partial_tool_timing(&tool_call_id, |t| t.normalized_at = Some(normalized_at.clone()));
    let mut metadata = request.metadata.unwrap_or_default();
    metadata.trusted_execution = Some(TrustedToolExecutionContext::new(
        trusted_source_session_id,
        &tool_call_id,
    ));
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
    stash_partial_tool_timing(&tool_call_id, |t| t.queued_at = Some(queued_at.clone()));
    let queue_ms = normalized_clock.elapsed().as_millis() as u64;
    let repair_attempt = call.repair.is_some() || repair_target_tool_call_id.is_some();
    let tool_loop_session_key_value = tool_loop_session_key(&metadata);
    let normalized_args_hash_value = crate::tool_loop::normalized_args_hash(&call.arguments);
    // Generic duplicate-ineffective-retry guard: the same tool called with the
    // same normalized arguments that already failed retryably, with no
    // relevant tool/filesystem state change since, is blocked BEFORE
    // execution rather than being run again to reproduce the same failure.
    let duplicate_retry_blocked = crate::tool_loop::duplicate_ineffective_retry_check(
        paths,
        &tool_loop_session_key_value,
        &tool_name,
        &normalized_args_hash_value,
    );
    let attempt_timer = crate::tool_loop::record_attempt_started(
        paths,
        &tool_loop_session_key_value,
        metadata.model_round_id.as_deref(),
        metadata.tool_batch_id.as_deref(),
        &tool_name,
        &normalized_args_hash_value,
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
    stash_partial_tool_timing(&tool_call_id, |t| t.started_at = Some(started_at.clone()));
    let mut flint_preflight: Option<crate::flint::FlintPreparedCommand> = None;
    let mut parts = if let Some(prior_error_code) = duplicate_retry_blocked {
        duplicate_retry_blocked_tool_result_parts(&tool_name, &prior_error_code)
    } else {
        match validate_call(&call) {
        Ok(()) => {
            if let Err(error) = ensure_durable_run_tool_allowed(paths, &call, &metadata) {
                tool_result_parts_from_run_tool_result(&tool_name, Err(error), vault)
            } else if let Err(error) = ensure_scoped_tool_allowed(&call, &metadata) {
                tool_result_parts_from_run_tool_result(&tool_name, Err(error), vault)
            } else if let Err(error) = crate::agent_runs::ensure_active_run_scope(paths, &metadata) {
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
                    flint_preflight.take(),
                )
                .await
            } else {
                // SEC-CLASSIFY-001A: classify the precise protected-boundary
                // meaning of this call before consulting the autonomous gate.
                let mut classified = classify_action_for_tool(&tool_name, &call.arguments, paths);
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
                    let refinement_mode = metadata.autonomous_mode.unwrap_or_else(|| {
                        if let Some(session_id) = metadata.session_id.as_deref() {
                            autonomous.effective_mode_for_session(session_id)
                        } else {
                            let snapshot = autonomous.snapshot_for(None);
                            if snapshot.fafo {
                                AutonomousMode::Fafo
                            } else if snapshot.enabled && !snapshot.paused {
                                AutonomousMode::Autonomous
                            } else {
                                AutonomousMode::Manual
                            }
                        }
                    });
                    // Resolve protected locations before any optional classifier read.
                    // This includes custom user-configured protected paths, which are
                    // stronger than residual execution refinement just like built-ins.
                    let policy_config = protected_policy::read_config(paths);
                    let preliminary_routing = protected_policy::route_action(
                        &classified,
                        &tool_name,
                        &call.arguments,
                        refinement_mode,
                        origin,
                        &policy_config,
                        paths,
                        PolicyDecision::Prompt,
                    );
                    let preflight_error = if tool_name == "run_command"
                        && should_preflight_flint(&call.arguments, &metadata)
                    {
                        match preflight_flint_command(
                            app,
                            paths,
                            &call.arguments,
                            metadata.session_id.clone(),
                            refinement_mode,
                            preliminary_routing.matched_boundary.clone(),
                            policy_config.clone(),
                        )
                        .await
                        {
                            Ok((prepared, refined_semantics)) => {
                                flint_preflight = Some(prepared);
                                if let Some(semantics) = refined_semantics {
                                    classified = crate::protected_boundary::classify_run_command_with_semantics(
                                        &call.arguments,
                                        paths,
                                        semantics,
                                    );
                                }
                                None
                            }
                            Err(error) => Some(flint_error_tool_result_parts(error, vault)),
                        }
                    } else {
                        None
                    };
                    if let Some(parts) = preflight_error {
                        parts
                    } else {
                    let action_type = classified.required_permissions.first()
                        .cloned()
                        .unwrap_or_else(|| classified.action_class.clone());
                    let mut gate = autonomous.evaluate_action(
                        app,
                        paths,
                        AutonomousEvaluationInput {
                            action_type: action_type.clone(),
                            description: format!("Tool call: {tool_name}"),
                            target: tool_target(&tool_name, &call.arguments),
                            mode: metadata.autonomous_mode,
                            // The tool call belongs to a session; its mode governs.
                            session_id: metadata.session_id.clone(),
                            snapshot_available: tool_name.starts_with("write_file")
                                || matches!(tool_name.as_str(), "edit_file" | "apply_patch")
                                || tool_name == "knowledge_write",
                            snapshot_id: metadata
                                .session_id
                                .as_ref()
                                .map(|session| format!("tool-snapshot:{session}")),
                        },
                        None,
                        // The resume-capable prompt is emitted from
                        // await_tool_permission_decision once the waiter is
                        // registered, so the gate must not emit its own prompt here.
                        false,
                        true,
                    )?;
                    // Compound Flint semantics require every ordinary
                    // capability they exercise. Keep the prompt/grant command
                    // scoped, but never let one pre-approved facet authorize a
                    // second facet (for example git fetch = Network + Write).
                    for permission in classified.required_permissions.iter().skip(1) {
                        let facet = autonomous.evaluate_action(
                            app,
                            paths,
                            AutonomousEvaluationInput {
                                action_type: permission.clone(),
                                description: format!("Tool call: {tool_name}"),
                                target: tool_target(&tool_name, &call.arguments),
                                mode: Some(gate.mode),
                                session_id: metadata.session_id.clone(),
                                snapshot_available: false,
                                snapshot_id: None,
                            },
                            None,
                            false,
                            true,
                        )?;
                        if facet.prompt_required {
                            gate.prompt_required = true;
                            gate.silent = false;
                            gate.decision = "prompt";
                            gate.reason = "compound-permission-required";
                        }
                    }
                    // SEC-POLICY-001B: the autonomous gate decides ordinary,
                    // non-protected actions (normal pre-approval / FAFO). Protected
                    // boundaries and custom path entries ignore that decision and
                    // route through the user's protected-boundary policy instead.
                    let ordinary_decision = if gate.prompt_required {
                        PolicyDecision::Prompt
                    } else {
                        PolicyDecision::Allow
                    };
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
                    let grant_scope = if classified.protected_boundary {
                        format!("protected:{}", classified.matched_boundary.as_deref().unwrap_or(&classified.action_class))
                    } else {
                        action_type.clone()
                    };
                    let grant_key =
                        permission_grant_key(&tool_name, &call.arguments, &grant_scope, paths);
                    let session_id = metadata.session_id.as_deref();
                    let agent_intent = agent_intent_from_tool_arguments(&call.arguments);
                    // Outside-project escalation: an armed blocked operation
                    // routes the matching retried call to the permission
                    // broker instead of terminating at the outside-project
                    // path gate. The user's earlier ask_user answer granted
                    // nothing by itself; the broker decision here is the only
                    // authority. On Allow the call executes with a one-shot,
                    // backend-stamped outside-path authorization; on Deny the
                    // armed state is cleared and a normal non-retryable denial
                    // is returned.
                    let armed_outside_retry_parts: Option<ToolResultParts> =
                        if let Some(blocked) = take_matching_outside_retry(
                            paths,
                            &tool_name,
                            &call.arguments,
                            &metadata,
                        ) {
                            Some(
                                match await_tool_permission_decision(
                                    app,
                                    paths,
                                    &classified,
                                    &format!(
                                        "outside-project {} requires approval",
                                        blocked.operation
                                    ),
                                    &tool_name,
                                    &tool_call_id,
                                    metadata.request_id.as_deref(),
                                    metadata.host_message_id.as_deref(),
                                    agent_intent
                                        .as_deref()
                                        .or(blocked.intent_note.as_deref()),
                                    &target_view,
                                    &routing,
                                    &grant_key,
                                    &attempt_timer,
                                    session_id,
                                )
                                .await
                                {
                                    ToolPermissionGate::Allowed => {
                                        metadata.outside_path_authorization =
                                            Some(OutsidePathAuthorization {
                                                blocked_operation_id: blocked
                                                    .blocked_operation_id
                                                    .clone(),
                                                tool: blocked.tool.clone(),
                                                canonical_target: blocked
                                                    .canonical_target
                                                    .clone(),
                                                workspace_root_id: blocked
                                                    .workspace_root_id
                                                    .clone(),
                                                source_session: blocked.source_session.clone(),
                                            });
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
                                            flint_preflight.take(),
                                        )
                                        .await
                                    }
                                    ToolPermissionGate::Denied(parts) => {
                                        crate::path_authority::clear(
                                            &blocked.blocked_operation_id,
                                        );
                                        parts
                                    }
                                },
                            )
                        } else {
                            None
                        };
                    if let Some(parts) = armed_outside_retry_parts {
                        parts
                    } else {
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
                                        // Same reason as the Prompt arm below: an
                                        // allow that never showed a prompt emits no
                                        // resumed event, so the row needs the
                                        // pending -> running upsert here.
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
                                            flint_preflight.take(),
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
                                    flint_preflight.take(),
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
                                    // A standing/session grant short-circuits the
                                    // prompt, so no permissionResolved/resumed event
                                    // reaches the row. Without this upsert it stays
                                    // `pending` for its whole execution and the badge
                                    // reports permission history, not run state.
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
                                        flint_preflight.take(),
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
            }
        }
        Err(error) => tool_result_parts_from_run_tool_result(&tool_name, Err(error.message), vault),
        }
    };

    // Record the outcome for the duplicate-ineffective-retry guard. `is_read`
    // comes from the same protected-boundary classification used for
    // permission decisions, so a read that "fails" never counts as a state
    // change and a mutating success always clears pending guard entries.
    {
        let is_mutating = !classify_action_for_tool(&tool_name, &call.arguments, paths).is_read;
        crate::tool_loop::record_tool_attempt_outcome(
            paths,
            &tool_loop_session_key_value,
            &tool_name,
            &normalized_args_hash_value,
            is_mutating,
            parts.ok,
            parts.error_kind.as_deref(),
            parts.recoverable.unwrap_or(false),
        );
    }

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
        let native_tools =
            crate::tool_input_repair::native_retry_tools_for_command(command);
        attach_shell_recovery_guidance(&mut parts, &guidance, &native_tools);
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


    let mut repair_group_id = None;
    let mut repairs_tool_call_id = None;
    let mut repaired_by_tool_call_id = None;
    if parts.permission == "repair-required" {
        repair_group_id =
            record_pending_tool_repair(paths, &metadata, &tool_call_id, &tool_name, &parts);
    } else if let Some(resolution) = resolve_pending_tool_repair(
            paths,
            &metadata,
            &tool_name,
            &tool_call_id,
            &parts,
            repair_target_tool_call_id.as_deref(),
        )
    {
        repair_group_id = Some(resolution.repair_group_id);
        repairs_tool_call_id = Some(resolution.original_tool_call_id);
        repaired_by_tool_call_id = Some(resolution.repaired_by_tool_call_id);
    }
    let structured_failure = structured_failure_payload(
        &parts,
        &tool_name,
        &tool_call_id,
        FailureCorrelation::from_metadata(&metadata),
    );
    // Bucket-2 projection: display/log/UI copies get the lossy redaction. The
    // model-facing `parts` (and the `structured_failure` returned on the tool
    // result) stay exact so edit round-trips never write `[REDACTED_*]` tokens.
    let mut display_parts = display_redacted_parts(&parts);
    // Bound the *display* copy, not the model's. `MAX_TOOL_STRING_CHARS` is a
    // serialization safety valve for emitted payloads — it belongs on the same
    // side of this seam as the redaction just above it.
    //
    // It used to be applied to `parts.output` at result-construction time, which
    // put a flat 8k clip in front of every consumer including the model. That
    // contradicted `read_file`, which refuses only above `MAX_READ_BYTES` (1 MB)
    // precisely so the model is never handed a partial read as if it were whole.
    // A 118 KB spec reached the model as its first 8,000 characters, and the
    // model reported the document as ending mid-sentence. `browser_screenshot`
    // lost the tail of every `pngBase64` the same way.
    display_parts.output = display_parts.output.map(truncate_tool_output_value);
    let display_structured_failure = structured_failure_payload(
        &display_parts,
        &tool_name,
        &tool_call_id,
        FailureCorrelation::from_metadata(&metadata),
    );

    let executed_event = build_tool_executed_event(ToolExecutedEventInput {
        tool_name: &tool_name,
        tool_call_id: &tool_call_id,
        parts: &parts,
        metadata: &metadata,
        origin_label,
        timestamp: &timestamp,
        target_view: target_view_json(&target_view),
        call_arguments: &call.arguments,
        display_parts: &display_parts,
        semantics_view: semantics_view.clone(),
        display_structured_failure: display_structured_failure.clone(),
        repair_group_id: repair_group_id.as_deref(),
        repairs_tool_call_id: repairs_tool_call_id.as_deref(),
        repaired_by_tool_call_id: repaired_by_tool_call_id.as_deref(),
    });
    emit_execution_event(app, paths, &executed_event)?;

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
            semantics_view,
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
    // Reached full completion normally; the error path's side-channel entry
    // (if any partial timing was ever stashed for this id) is now stale.
    let _ = take_partial_tool_timing(&tool_call_id);
    let exact_result = ToolExecutionResult {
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
        // Exact. Model/provider context overflow is reported by inference rather
        // than pre-emptively clipping successful tool evidence here.
        output: parts.output,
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
    };
    let exact_value = serde_json::to_value(&exact_result)
        .map_err(|error| CommandError::SerializationFailed(error.to_string()))?;
    crate::execution_stream::append_durable_tool_evidence(
        paths,
        &exact_value,
        json!({
            "sourceKind": "toolOutput",
            "sessionId": metadata.session_id,
            "requestId": metadata.request_id,
            "modelRoundId": exact_result.model_round_id,
            "toolBatchId": exact_result.tool_batch_id,
            "attemptId": exact_result.attempt_id,
        }),
    )?;
    if metadata.request_id.is_some() {
        if let Some(plan_id) = metadata.request_id.as_deref().and_then(|request_id| {
            app.try_state::<crate::plan_gate::PlanTaskRegistry>()
                .and_then(|registry| registry.plan_id_for_request(request_id))
        }) {
            let summary_source = exact_value
                .get("output")
                .or_else(|| exact_value.get("error"))
                .map(|value| serde_json::to_string(value).unwrap_or_default())
                .unwrap_or_else(|| "tool completed without a structured output".to_string());
            let summary = summary_source.chars().take(600).collect::<String>();
            let _ = crate::plan_gate::record_plan_run_evidence(
                paths,
                &plan_id,
                metadata.request_id.as_deref().unwrap_or_default(),
                exact_result.tool_call_id.as_str(),
                exact_result.tool_name.as_str(),
                exact_result.execution_status.as_str(),
                &summary,
            );
            if exact_result.ok {
                let touched_paths = plan_touched_paths_for_call(
                    paths,
                    &exact_result.tool_name,
                    &call.arguments,
                    &metadata,
                );
                if !touched_paths.is_empty() {
                    let _ = crate::plan_gate::record_plan_touched_paths(
                        paths,
                        &plan_id,
                        metadata.request_id.as_deref().unwrap_or_default(),
                        &touched_paths,
                    );
                }
            }
        }
    }
    Ok(exact_result)
}

fn plan_touched_paths_for_call(
    paths: &CodeDwellerPaths,
    tool_name: &str,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Vec<String> {
    let raw_paths: Vec<String> = match tool_name {
        "write_file" | "write_file_chunked" | "edit_file" => args
            .get("path")
            .and_then(Value::as_str)
            .map(|path| vec![path.to_string()])
            .unwrap_or_default(),
        "apply_patch" => args
            .get("patches")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|patch| {
                patch
                    .get("path")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .collect(),
        _ => Vec::new(),
    };
    if raw_paths.is_empty() {
        return Vec::new();
    }
    let root = metadata_working_root(paths, metadata);
    raw_paths
        .into_iter()
        .filter_map(|raw_path| {
            crate::tool_loop::resolve_inside_root(&root, &raw_path)
                .ok()
                .and_then(|path| path.strip_prefix(&root).ok().map(Path::to_path_buf))
                .map(|path| path.to_string_lossy().replace('\\', "/"))
        })
        .collect()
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
            action_class: crate::permission_registry::SEARCH_LIST.to_string(),
            required_permissions: vec![crate::permission_registry::SEARCH_LIST.to_string()],
            protected_boundary: false,
            hard_deny: false,
            is_read: true,
            resolved_paths: Vec::new(),
            user_facing_title: "Git inspect".to_string(),
            user_facing_risk: "Normal read-only access.".to_string(),
            matched_boundary: None,
            reason: "read-only git workspace inspection tool".to_string(),
        };
    }
    if tool_name == "validate_project" {
        return ClassifiedAction {
            action_class: crate::permission_registry::WRITE.to_string(),
            required_permissions: vec![crate::permission_registry::WRITE.to_string()],
            protected_boundary: false,
            hard_deny: false,
            is_read: false,
            resolved_paths: Vec::new(),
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
        let mut protected = None;
        let mut resolved_paths = Vec::new();
        for patch in patches {
            let Some(path) = patch.get("path").and_then(Value::as_str) else {
                continue;
            };
            let mut classified = classify_action(
                "edit_file",
                &BTreeMap::from([("path".to_string(), Value::String(path.to_string()))]),
                paths,
            );
            for resolved in &classified.resolved_paths {
                if !resolved_paths.contains(resolved) {
                    resolved_paths.push(resolved.clone());
                }
            }
            if classified.hard_deny {
                classified.resolved_paths = resolved_paths;
                return classified;
            }
            if classified.protected_boundary {
                if protected.is_none() {
                    protected = Some(classified);
                }
            } else {
                ordinary = Some(classified);
            }
        }
        if let Some(mut classified) = protected.or(ordinary) {
            classified.resolved_paths = resolved_paths;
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
    let event = ExecutionEvent {
        event_type: ExecutionEventType::ToolCallStarted,
        payload: tool_call_started_payload(
            tool_name,
            tool_call_id,
            metadata,
            target_view,
            status,
        ),
    };
    emit_execution_event(app, paths, &event)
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
/// A2 wake hook: if `session_id` is a delegated run's session, signal that
/// run's parent (a permission prompt appearing or resolving is a meaningful
/// event for a parent blocked in `wait_agent`). Non-run sessions are a cheap
/// no-op lookup miss.
fn notify_parent_of_run_session_change(app: &AppHandle, paths: &CodeDwellerPaths, session_id: Option<&str>) {
    let Some(session_id) = session_id.map(str::trim).filter(|value| !value.is_empty()) else {
        return;
    };
    let Ok(Some(run)) = crate::sessions::read_agent_run(paths, session_id) else {
        return;
    };
    if let Some(hub) = app.try_state::<crate::run_signals::RunSignalHub>() {
        hub.notify_parent(&run.parent_session_id);
    }
}

fn metadata_origin(metadata: &ToolExecutionMetadata) -> ActionOrigin {
    ActionOrigin::resolve(
        metadata.origin,
        metadata.autonomous_mode.unwrap_or(AutonomousMode::Manual),
        false,
    )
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
        "resource-interrupted" => "blocked",
        "permission_timeout" | "permission_cancelled" => "cancelled",
        _ => {
            if background_command_is_running(parts) {
                "running"
            } else if parts.ok {
                "success"
            } else {
                // Authorized, but the OS/runtime failed to run it â€” distinct from a
                // denial (the frontend renders this as "execution failed").
                "failed"
            }
        }
    }
}

fn background_command_is_running(parts: &ToolResultParts) -> bool {
    parts
        .output
        .as_ref()
        .and_then(|output| output.get("background"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
        && parts
            .output
            .as_ref()
            .and_then(|output| output.get("status"))
            .and_then(Value::as_str)
            == Some("running")
}

/// The first response to a background call is a live handle, not a terminal
/// success. The eventual monitor event changes this same tool-call row.
fn immutable_execution_status(parts: &ToolResultParts) -> &'static str {
    match parts.permission.as_str() {
        "denied" | "policy-denied" | "persistence-denied" | "hard-denied" => "denied",
        "permission_timeout" | "permission_cancelled" => "cancelled",
        "repair-required" | "persistence-review" | "tool-redirect" => "not_executed",
        _ if background_command_is_running(parts) => "running",
        _ if parts.ok => "success",
        _ => "failed",
    }
}

/*
 * Keep the old status derivation in the diff context above: it is intentionally
 * permission-first. Background handles are the only additional non-terminal
 * state and are recognized by the explicit `{background:true,status:running}`
 * contract rather than by guessing from `ok`.
 */
/*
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
*/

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
        "resource-interrupted" => "resource_interrupted".to_string(),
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
        Some("base_target_missing") => {
            return "The target does not exist, so there is no base to match and rereading cannot help. Retry the same write with expectedBase omitted to create it.".to_string();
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
    let native_tools = crate::tool_input_repair::native_retry_tools_for_command(Some(
        &rejection.original_command,
    ));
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
            "nativeToolAlternatives": native_tools,
            "nativeRetryRequired": true,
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

/// Generic (not write_file-specific) duplicate-ineffective-retry guard result:
/// the model repeated the exact same tool call (same tool name, same
/// normalized arguments) that already failed with `prior_error_code`, and
/// nothing relevant has changed since (no matching filesystem/tool state
/// change was observed). Blocking before re-execution avoids reproducing the
/// identical failure and instead tells the model to correct its arguments.
fn duplicate_retry_blocked_tool_result_parts(tool_name: &str, prior_error_code: &str) -> ToolResultParts {
    let instruction = format!(
        "This exact {tool_name} call (identical tool name and arguments) already failed with \
         error \"{prior_error_code}\" and nothing relevant has changed since (no file at the \
         affected path changed, no other mutating tool call succeeded). Re-running it unchanged \
         would fail the same way. Correct the arguments based on the prior error before retrying, \
         or take a different action."
    );
    ToolResultParts {
        ok: false,
        output: Some(json!({
            "permission": "repair-required",
            "decision": "duplicate_retry_blocked",
            "status": "not_executed",
            "toolName": tool_name,
            "priorErrorCode": prior_error_code,
            "instruction": instruction,
        })),
        error: Some(instruction),
        permission: "repair-required".to_string(),
        error_kind: Some("duplicate_ineffective_retry".to_string()),
        failed_executable: None,
        exit_code: None,
        stderr: None,
        recoverable: Some(true),
    }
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

fn permission_attention_id(permission_id: &str) -> String {
    format!("permission-required:{permission_id}")
}

/// The identity/provenance content of a permission attention record (B2).
/// Pure: no AppHandle, so the routing metadata is unit-testable.
///
/// For a run-owned prompt (a delegated run raised the permission), the record
/// carries the trusted identity tuple the UI needs to route and label:
/// permission owner = the run session, parent = the CAVEMAN session, run id =
/// the same delegated run, display = the run's display name, target = the
/// agents/workspace surface. Ownership does NOT move: `owner.session_id`
/// stays the run session; the parent field is routing metadata only.
fn permission_attention_record(
    paths: &CodeDwellerPaths,
    session_id: &str,
    permission_id: &str,
    request_id: Option<&str>,
    tool_name: &str,
    reason: &str,
) -> AttentionRecord {
    // Resolve the run context from the durable record, never from caller
    // claims. Non-run sessions keep the plain chat-targeted shape.
    let run = crate::sessions::read_agent_run(paths, session_id).ok().flatten();
    let display_name = run
        .as_ref()
        .map(|run| run.display_name.clone())
        .unwrap_or_else(|| session_id.to_string());
    AttentionRecord {
        attention_id: permission_attention_id(permission_id),
        owner: crate::session_identity::OwnerIdentity {
            // The permission OWNER stays the run session. B2 fixes the
            // navigation interpretation and the bogus run_id=request_id
            // usage; it must not move the permission onto the parent.
            session_id: session_id.to_string(),
            project_id: None,
            request_id: request_id
                .map(str::to_string)
                .or_else(|| Some(permission_id.to_string())),
            run_id: run.as_ref().map(|_| session_id.to_string()),
            subagent_id: run.as_ref().map(|_| session_id.to_string()),
            server_id: None,
            parent_session_id: run
                .as_ref()
                .map(|run| run.parent_session_id.clone()),
        },
        kind: crate::session_attention::AttentionKind::PermissionRequired,
        title: if run.is_some() {
            format!("{display_name} needs approval")
        } else {
            "Permission required".to_string()
        },
        body_preview: format!(
            "Tool '{tool_name}' is waiting for approval. {reason}"
        ),
        target_panel: Some(if run.is_some() { "agents" } else { "chat" }.to_string()),
        created_at: Local::now().to_rfc3339(),
        read_at: None,
        resolved_at: None,
    }
}

/// Permission prompts are owner-scoped attention, not just a global modal.
/// Persisting the record before emitting the execution event means a prompt
/// raised for a background session remains discoverable when another session
/// is visible, and the owner can be restored from the toast.
fn append_permission_attention(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    session_id: Option<&str>,
    permission_id: &str,
    request_id: Option<&str>,
    tool_name: &str,
    reason: &str,
) {
    let Some(session_id) = session_id.map(str::trim).filter(|value| !value.is_empty()) else {
        return;
    };
    let record = permission_attention_record(
        paths,
        session_id,
        permission_id,
        request_id,
        tool_name,
        reason,
    );
    match session_attention::append_attention_with_status(paths, record) {
        Ok((record, true)) => {
            if let Err(error) = crate::session_attention::emit_session_attention_updated(app, &record) {
                eprintln!("[permission] attention event failed: {error:?}");
            }
        }
        Ok((_record, false)) => {}
        Err(error) => eprintln!("[permission] attention persistence failed: {error:?}"),
    }
}

fn resolve_permission_attention(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    session_id: Option<&str>,
    permission_id: &str,
) {
    let Some(session_id) = session_id.map(str::trim).filter(|value| !value.is_empty()) else {
        return;
    };
    match session_attention::resolve_attention_with_record(
        paths,
        session_id,
        &permission_attention_id(permission_id),
    ) {
        Ok(Some(record)) => {
            if let Err(error) = crate::session_attention::emit_session_attention_updated(app, &record) {
                eprintln!("[permission] resolved attention event failed: {error:?}");
            }
        }
        Ok(None) => {}
        Err(error) => eprintln!("[permission] attention resolution failed: {error:?}"),
    }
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
                    "sessionId": session_id,
                    "toolName": tool_name,
                    "toolCallId": tool_call_id,
                    "hostRequestId": request_id,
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
        session_id: session_id.map(str::to_string),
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
    // A2 wake hook: a run's permission prompt APPEARING is a meaningful event
    // for a parent blocked in wait_agent.
    notify_parent_of_run_session_change(app, paths, session_id);
    // B2: resolve the run context once (display name + parent) for the prompt
    // event payload. None for ordinary chat sessions.
    let run_context = session_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .and_then(|session_id| crate::sessions::read_agent_run(paths, session_id).ok().flatten());
    // What a standing grant on this call would actually cover, from the same
    // projection the Settings list renders. `label` is the canonical registry
    // label, null when the boundary has no registry identity — the modal must
    // not invent one. `command`/`cwd` are present only for command-scoped
    // `run_command` grants, where the grant is NOT the whole capability and the
    // copy has to say so.
    let standing_display = crate::permissions::standing_display_projection(grant_key);
    let standing_grant = json!({
        "label": crate::permissions::grant_key_definition(grant_key)
            .map(|definition| definition.label),
        "command": standing_display.command,
        "cwd": standing_display.cwd,
    });
    let permission_event = ExecutionEvent {
        event_type: ExecutionEventType::PermissionRequested,
        payload: json!({
                // `requestId` is the permission-request id and remains the key
                // the permission store/modal uses to clear the prompt on
                // resolution. The inference/chat correlation is carried
                // separately as `hostRequestId` (+ toolCallId/hostMessageId).
                "requestId": permission_id,
                "permissionId": permission_id,
                "sessionId": session_id,
                "actionType": action_class,
                "actionClass": action_class,
                "requiredPermissions": classified.required_permissions,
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
                    "hostMessageId": host_message_id,
                },
                // SEC-CLASSIFY-001A: plain-language metadata for a future
                // permission UI; canonical class stays above for audit.
                "userFacingTitle": classified.user_facing_title,
                "userFacingRisk": classified.user_facing_risk,
                "protectedBoundary": routing.protected_boundary,
                "matchedBoundary": routing.matched_boundary,
                // The concrete action this prompt is asking about ("Read
                // AGENTS.md", "Run cargo test"), in the present tense because
                // the call has not run yet. Derived from the same target view
                // below, so the modal never has to compose a label itself.
                "actionLabel": crate::tool_timeline::permission_action_label(target_view),
                // What a standing grant on this call would cover (see above).
                "standingGrant": standing_grant,
                // SEC-POLICY-001B: the policy state that produced this prompt and
                // the effective mode, so the action log / UI can explain it.
                "protectedPolicy": routing.protected_policy,
                "policyDecision": routing.policy_decision,
                "mode": routing.mode,
                "awaitsDecision": true,
                // Timeline correlation so this prompt attaches to the same keyed
                // tool row in chat/agentic/code without client-side inference.
                "hostRequestId": request_id,
                "hostMessageId": host_message_id,
                // Sanitized input view (path/cwd/command/url/query) — never raw
                // call.arguments — so the modal can show the actual target.
                "targetView": target_view_json(target_view),
                // Available decision scopes for the modal (UI options only).
                "scopeOptions": ["once", "session", "standing"],
                // B2: run-owned prompts carry routing/label metadata so the UI
                // can surface them globally (labeled with the run's display
                // name, routable to its surface) without a second source of
                // truth. Both are absent for ordinary chat sessions.
                "runDisplayName": run_context.as_ref().map(|run| run.display_name.clone()),
                "parentSessionId": run_context.as_ref().map(|run| run.parent_session_id.clone()),
                "suggestionPayload": {
                    "suggest": true,
                    "actionType": action_class,
                },
                "timestamp": Local::now().to_rfc3339(),
        }),
    };
    let _ = emit_execution_event(app, paths, &permission_event);
    append_permission_attention(
        app,
        paths,
        session_id,
        &permission_id,
        request_id,
        tool_name,
        reason,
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
    // B2: the attention record resolves with the prompt - allow, deny,
    // timeout, or cancellation all clear it, so a stale "needs approval"
    // item can never outlive its pending permission. Emitted so the UI's
    // attention store (and any roster badge derived from it) clears too.
    if let Some(session_id) = session_id.map(str::trim).filter(|value| !value.is_empty()) {
        match session_attention::resolve_attention_with_record(
            paths,
            session_id,
            &permission_attention_id(&permission_id),
        ) {
            Ok(Some(record)) => {
                if let Err(error) =
                    session_attention::emit_session_attention_updated(app, &record)
                {
                    eprintln!("[permission] attention resolve event failed: {error:?}");
                }
            }
            _ => {}
        }
    }
    // A2: a run's permission prompt RESOLVING is a meaningful event for a
    // parent blocked in wait_agent (permission_required wake). Cheap no-op for
    // non-run sessions: the parent lookup misses and nothing is signaled.
    notify_parent_of_run_session_change(app, paths, session_id);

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
                "sessionId": session_id,
                "toolCallId": tool_call_id,
                "actionClass": action_class,
                "origin": routing.origin,
                "decision": decision.as_str(),
                "allowed": decision.is_allow(),
                "source": "tool",
                "timestamp": Local::now().to_rfc3339(),
                "hostRequestId": request_id,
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
    resolve_permission_attention(app, paths, session_id, &permission_id);

    if decision == ToolPermissionDecision::Timeout {
        let _ = emit_execution_event(
            app,
            paths,
            &ExecutionEvent {
                event_type: ExecutionEventType::PermissionTimedOut,
                payload: json!({
                    "permissionId": permission_id,
                    "requestId": permission_id,
                    "sessionId": session_id,
                    "toolCallId": tool_call_id,
                    "actionClass": action_class,
                    "timestamp": Local::now().to_rfc3339(),
                    "hostRequestId": request_id,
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
                "sessionId": session_id,
                "origin": routing.origin,
                "decision": decision.as_str(),
                "timestamp": Local::now().to_rfc3339(),
                "hostRequestId": request_id,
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
            object.insert("hostMessageId".to_string(), json!(metadata.host_message_id));
            object.insert("sessionId".to_string(), json!(metadata.session_id));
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
                    state.register(
                        request_id.clone(),
                        req.clone(),
                        origin,
                        metadata.session_id.clone(),
                    );
                    append_permission_attention(
                        app,
                        paths,
                        metadata.session_id.as_deref(),
                        &request_id,
                        metadata.request_id.as_deref(),
                        "host persistence",
                        "Awaiting explicit approval before host persistence can run.",
                    );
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

fn redirect_reason_code(use_tool: &str) -> &'static str {
    match use_tool {
        "list_directory" => "native-directory-listing",
        "read_file" | "read_file_range" => "native-file-reading",
        "search_files" => "native-text-search",
        _ => "native-tool-equivalent",
    }
}

/// REDIRECT-FLIP-001: the classification outlived the refusal it used to
/// justify. `decision` is now "executed" — the record of which shell command
/// maps to which native tool, which is demand signal nothing else measures.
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
        "requestId": metadata.request_id,
        "toolCallId": metadata.tool_call_id,
        "agentId": metadata.agent_id,
        "mappingSource": "static",
        "timestamp": Local::now().to_rfc3339(),
    })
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
        crate::agent_subprocess::AgentSubprocessError::Runtime(message) => {
            let (error_kind, recoverable) =
                if message == crate::worker_execution::containment_blocked_message() {
                    (EXECUTION_BLOCKED_ERROR_KIND, false)
                } else if message == crate::worker_execution::WORKER_EXECUTION_AUTHORITY_BLOCKED {
                    (EXECUTION_BLOCKED_ERROR_KIND, false)
                } else if message == crate::worker_execution::WORKER_DIRECT_ARGV_UNAVAILABLE {
                    (EXECUTION_BLOCKED_ERROR_KIND, false)
                } else if message == AGENT_POWERSHELL_FALLBACK_REJECTION {
                    ("shell-fallback-rejected", true)
                } else if message
                    == crate::worker_execution::AGENT_WORKER_POWERSHELL_INCOMPATIBLE
                {
                    ("worker-powershell-incompatible", true)
                } else {
                    ("os-runtime-failure", false)
                };
            ToolResultParts {
                ok: false,
                output: None,
                error: Some(message),
                permission: "allowed".to_string(),
                error_kind: Some(error_kind.to_string()),
                failed_executable: None,
                exit_code: None,
                stderr: None,
                recoverable: Some(recoverable),
            }
        }
    }
}

pub(crate) const EXECUTION_BLOCKED_ERROR_KIND: &str = "execution-blocked";
const AGENT_POWERSHELL_FALLBACK_REJECTION: &str = "PowerShell is an explicit fallback lane and requires a user-selected verbatim-shell action; Flint never falls through automatically";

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

    let resource_interrupted = error
        .message
        .starts_with(crate::worker_execution::WORKER_RESOURCE_INTERRUPTED_PREFIX);
    let (permission, decision, error_kind, recoverable) = if resource_interrupted {
        (
            "resource-interrupted",
            "resource_interrupted",
            "worker-resource-interrupted",
            true,
        )
    } else {
        match error.code {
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
        // A builtin ran past `timeout N` or the foreground budget. Retryable —
        // the command was well-formed and permitted, it just did not finish, so
        // a narrower scope or a background run is the recovery.
        FlintErrorCode::TimedOut => (
            "allow",
            "allow",
            "flint-timed-out",
            true,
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
        }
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
        // I2: the machine-readable steer rides the denial payload so the
        // model sees the sanctioned alternative in the tool result.
        "steer": error.steer,
    });
    if resource_interrupted {
        if let Some(object) = output.as_object_mut() {
            let reason = error
                .message
                .strip_prefix(crate::worker_execution::WORKER_RESOURCE_INTERRUPTED_PREFIX)
                .unwrap_or(error.message.as_str())
                .trim();
            object.insert("resourceInterruption".to_string(), json!(true));
            object.insert("resourceReason".to_string(), json!(reason));
        }
    }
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

#[cfg(test)]
mod citation_hint_tests {
    use super::*;

    /// The hint reaches the model on the result of the tools that produce
    /// citable content, and on nothing else.
    #[test]
    fn citation_guidance_rides_on_citable_tool_results_only() {
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();

        for tool in ["read_file", "search_files", "brave_search", "tavily_search"] {
            let parts = tool_result_parts_from_run_tool_result(
                tool,
                Ok(json!({ "content": "fn main() {}" })),
                &vault,
            );
            let hint = parts
                .output
                .as_ref()
                .and_then(|value| value.get("citationHint"))
                .and_then(Value::as_str)
                .unwrap_or_else(|| panic!("{tool} lost its citation hint"));
            // Names the claim, not the read -- the distinction that separates
            // provenance from the tool-call log this feature used to emit.
            assert!(hint.contains("CLAIM"), "{tool}: hint must name the claim");
            // Markdown link form: `parseSourceReference` parses an href, so a
            // bare `file.rs:12` in prose never becomes a Sources entry.
            assert!(hint.contains("]("), "{tool}: hint must show markdown link form");
        }

        // A tool whose output is an action, not a source, must stay clean --
        // this is the guard against Sources becoming a log of every tool call.
        for tool in ["run_command", "write_file", "validate_project"] {
            let parts = tool_result_parts_from_run_tool_result(
                tool,
                Ok(json!({ "status": "passed" })),
                &vault,
            );
            assert!(
                parts
                    .output
                    .as_ref()
                    .and_then(|value| value.get("citationHint"))
                    .is_none(),
                "{tool} must not carry citation guidance"
            );
        }
    }

    /// A non-object result must not be silently dropped when the hint cannot be
    /// attached to it.
    #[test]
    fn a_non_object_result_survives_the_hint_pass() {
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        let parts =
            tool_result_parts_from_run_tool_result("read_file", Ok(json!("raw string")), &vault);
        assert_eq!(parts.output, Some(json!("raw string")));
        assert!(parts.ok);
    }
}

/// Per-tool citation guidance, appended to the tool's own result.
///
/// The instruction names the TRIGGER (stating something drawn from this
/// content) rather than the ACTION (reading it). "Cite what you read" produces
/// a log of every tool call, which is what an earlier version of this feature
/// did and why it was removed. "Cite the claim" produces provenance: a short
/// set of places a reader might want to check.
///
/// The link syntax is not decorative — `parseSourceReference` in
/// `src/lib/sourceReference.ts` parses the href, and only an href. A bare
/// `App.tsx:1152` sitting in prose is not a link, never reaches the click
/// handler, and never becomes a Sources entry.
///
/// Attachments are deliberately absent. `AgentRunInput` carries inline content
/// with no stable path, so a filename citation would parse as a file reference
/// and then fail to open — a broken link is worse than no link. That needs an
/// open-an-input path before it can be instructed.
fn citation_hint(tool_name: &str) -> Option<&'static str> {
    match tool_name {
        "read_file" | "read_large_file" | "search_files" | "search_large_file" => Some(
            "CITATION: when a statement in your answer draws on this file, end that line with a \
             markdown link to the exact location, e.g. [src/App.tsx:1152](src/App.tsx:1152) or a \
             range [src/App.tsx:1152-1160](src/App.tsx:1152-1160). Cite the CLAIM, not the read: \
             a line the reader might want to verify, never every file you opened. Repeated \
             citations of one file collapse to a single entry, so citing the same file on several \
             claims costs nothing.",
        ),
        "brave_search" | "duckduckgo_search" | "tavily_search" => Some(
            "CITATION: when a statement in your answer draws on one of these results, end that \
             line with a markdown link to that result's URL, e.g. [ggml-org discussion \
             #13606](https://github.com/ggml-org/llama.cpp/discussions/13606). Cite the CLAIM, \
             not the search: a reader checking your answer should be able to reach the page the \
             statement came from. Do not append a link to statements you did not take from these \
             results.",
        ),
        _ => None,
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
            // Citation guidance rides on the RESULT, not the system prompt.
            //
            // A system-prompt rule is read once at the top of a long conversation
            // and competes with everything else there; this arrives attached to
            // the content it governs, at the moment the model is holding it, on
            // every call. The renderer and the workspace Sources panel are both
            // already built and both key off `viewKind: "citation"` — the model
            // emitting a reference is the only missing half.
            if let Some(hint) = citation_hint(tool_name) {
                if let Some(map) = output.as_object_mut() {
                    map.insert("citationHint".to_string(), Value::String(hint.to_string()));
                }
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
    // F2 (four-mode plan §4.4): every harness-owned source mutation contends
    // on the WORKSPACE MUTATION DOMAIN, not on run identity. Main built-in
    // edits, shared-subagent edits, private-worker edits, and the code-mode
    // override below all coordinate with environment publication and snapshots
    // of the same physical checkout — a shared child and Main writing the same
    // workspace can no longer mutate concurrently.
    let mutating_source = matches!(
        tool_name,
        "write_file" | "write_file_chunked" | "edit_file" | "apply_patch"
    );
    let mutation_owner = if mutating_source {
        Some(execution_owner_session_id(metadata).map_err(|error| {
            format!("workspace mutation authority is unavailable: {error}")
        })?)
    } else {
        None
    };
    let _workspace_mutation_lease = if mutating_source {
        match mutation_owner.as_deref() {
            Some(session_id) => {
                match crate::worker_workspace::workspace_mutation_domain_for_session(
                    app,
                    paths,
                    session_id,
                ) {
                    Ok(Some(domain)) => Some(
                        crate::worker_workspace::acquire_workspace_mutation_lease_for_domain(
                            &domain,
                        ),
                    ),
                    Ok(None) => {
                        return Err(format!(
                            "execution_assignment_unavailable: owner {session_id} has no workspace mutation domain"
                        ));
                    }
                    Err(error) => {
                        return Err(format!(
                            "workspace mutation authority is unavailable: {error}"
                        ));
                    }
                }
            }
            None => unreachable!("mutating source tools require an execution owner"),
        }
    } else {
        None
    };
    let mut source_mutation_epoch = if mutating_source {
        let owner = mutation_owner
            .as_deref()
            .expect("mutating source tools require an execution owner");
        Some(
            crate::workspace_assignment::begin_source_mutation_epoch_for_owner(paths, owner)
                .map_err(|error| {
                    format!("workspace source mutation identity is unavailable: {error:?}")
                })?,
        )
    } else {
        None
    };
    let active_verification_plan = metadata
        .request_id
        .as_deref()
        .and_then(|request_id| {
            app.try_state::<crate::plan_gate::PlanTaskRegistry>()
                .and_then(|registry| registry.plan_id_for_request(request_id))
        })
        .filter(|plan_id| {
            crate::plan_gate::load_plan_record(paths, plan_id)
                .is_some_and(|record| record.status == "verifying_resume")
        });
    if active_verification_plan.is_some() && !is_resume_verification_observation_tool(tool_name)
    {
        return Err(
            "workspace drift verification is active; only read/search/diff/validation tools and plan_resume_validate are available until validation succeeds"
                .to_string(),
        );
    }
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
            if let Some(epoch) = source_mutation_epoch.as_mut() {
                epoch.close().map_err(|error| {
                    format!("workspace source mutation identity could not close: {error:?}")
                })?;
            }
            return Ok(result);
        }
    }
    if tool_name.starts_with(crate::mcp::MCP_TOOL_PREFIX) {
        return crate::mcp::call_tool(app, tool_name, args).await;
    }
    let result = match tool_name {
        "message_session" => {
            let (source_session_id, canonical_tool_call_id) = metadata
                .trusted_execution
                .as_ref()
                .ok_or_else(|| "message_session requires trusted execution context.".to_string())?
                .message_session_identity()?;
            let target = args
                .get("target")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| "message_session requires a target.".to_string())?;
            let message = args
                .get("message")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| "message_session requires a message.".to_string())?;
            crate::agent_runs::message_session(
                app,
                paths,
                source_session_id,
                target,
                message,
                Some(canonical_tool_call_id),
            )
            .await
        }
        "delegate_agent"
        | "request_agent_capability_transition"
        | "list_agents"
        | "read_agent"
        | "message_agent"
        | "accept_agent"
        | "stop_agent"
        | "takeover_agent"
        // `execute_agent_tool` has handled this since it was written; it was
        // simply absent from the list that routes to it, so a granted,
        // advertised tool with a schema and an implementation answered
        // "No executor implemented for wait_agent".
        | "wait_agent" => crate::agent_runs::execute_agent_tool(
            app,
            paths,
            tool_name,
            args,
            metadata.session_id.as_deref(),
            metadata,
        )
        .await,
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
            Ok(result)
        }
        "write_file_chunked" => {
            let result = write_file(paths, args, true, metadata)?;
            Ok(result)
        }
        "edit_file" => {
            let result = edit_file_with_metadata(paths, args, metadata)?;
            Ok(result)
        }
        "apply_patch" => {
            let result = apply_patch_tool(paths, args, metadata)?;
            Ok(result)
        }
        "list_directory" => list_directory(args),
        "search_files" => search_files(app, paths, args, metadata),
        "search_large_file" => search_large_file_inner(app, paths, args, metadata).await,
        "read_large_file_range" => read_large_file_range_inner(app, paths, args, metadata).await,
        "read_json" => read_json_with_metadata(args, metadata),
        "validate_project" => validate_project_tool(paths, args, metadata).await,
        "runtime_doctor_report" => Ok(crate::tool_loop::runtime_doctor_report(
            paths,
            &tool_loop_session_key(metadata),
        )),
        "read_tool_output" => read_tool_output(paths, args),
        "read_command_job" | "read_command_output" => read_command_job(app, args, metadata),
        "stop_command_job" => stop_command_job(app, args, metadata),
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
        // The browser tools drive the pane the user is looking at. They used
        // to drive a headless Chrome nobody could see, which meant the agent
        // and the user were never on the same page — literally.
        #[cfg(windows)]
        name if crate::browser_pane::agent::handles(name) => {
            crate::browser_pane::agent::execute(app, paths, name, args, metadata).await
        }
        "debug_attach" | "debug_dom" | "debug_console" | "debug_network" | "debug_screenshot"
        | "debug_eval" | "debug_drive" | "debug_detach" => {
            let browser = browser.ok_or_else(|| {
                "Browser Controller state unavailable for debug bridge tool execution".to_string()
            })?;
            crate::browser_controller::execute_debug_tool(
                app, paths, browser, tool_name, args,
            )
            .await
        }
        "echo_test" => Ok(json!({ "echo": args })),
        "ask_user" => crate::ask_user::execute_ask_user(app, paths, args, metadata).await,
        "plan_task_update" => plan_task_update(app, paths, args),
        "plan_resume_validate" => plan_resume_validate(app, paths, args, metadata),
        "run_process_check" => crate::local_probes::run_process_check(args),
        "http_request" => crate::local_probes::http_request(args).await,
        "watch_file" => crate::local_probes::watch_file(args, paths),
        "watch_directory" => crate::local_probes::watch_directory(args, paths),
        "create_image" => {
            crate::image_generation::execute_create_image(
                app,
                paths,
                &Value::Object(args.clone().into_iter().collect()),
                metadata,
            )
            .await
        }
        "brave_search" => crate::brave_search::execute_brave_search(args).await,
        "duckduckgo_search" => crate::duckduckgo_search::execute_duckduckgo_search(args),
        "tavily_search" => crate::tavily::execute_tavily_search(args).await,
        _ => Err(format!("No executor implemented for {tool_name}")),
    };
    if let Some(epoch) = source_mutation_epoch.as_mut() {
        epoch.close().map_err(|error| {
            format!("workspace source mutation identity could not close: {error:?}")
        })?;
    }
    result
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
    crate::code_mode::current_root(paths, &state, metadata.session_id.as_deref())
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
    // Only Code Mode reaches this override; the agentic path that used to bind
    // it to a board task no longer exists.
    if !code_mode {
        return Ok(None);
    }
    let state = app.state::<crate::code_mode::CodeModeState>();
    let root = if code_mode {
        if metadata.working_root.is_some() {
            metadata_working_root(paths, metadata)
        } else {
            let Some(root) = crate::code_mode::current_root(paths, &state, metadata.session_id.as_deref())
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
        crate::code_mode::current_edit_policy_for_session(&state, metadata.session_id.as_deref())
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
            let provenance = metadata
                .host_message_id
                .clone()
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
        CommandError::InferenceCallFailed(failure) => failure.detail,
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
        | CommandError::LocalModelStartResourceFailure(message)
        | CommandError::SessionRequestConflict(message)
        | CommandError::SessionOwnerMismatch(message)
        | CommandError::ModelProviderDisconnected(message)
        | CommandError::SessionPersistenceFailed(message)
        | CommandError::ModelProfileFailed(message)
        | CommandError::EmbeddingFailed(message)
        | CommandError::CompactFailed(message)
        | CommandError::ContextCapacityExhausted(message)
        | CommandError::LocalModelCapacityExhausted(message)
        | CommandError::SessionFailed(message)
        | CommandError::InvalidInput(message)
        | CommandError::SessionRevisionConflict(message)
        | CommandError::SlashCommandFailed(message)
        | CommandError::BootFailed(message)
        | CommandError::BootstrapFailed(message)
        | CommandError::PreferencesFailed(message)
        | CommandError::KnowledgeFailed(message)
        | CommandError::PulseFailed(message)
        | CommandError::SubAgentFailed(message)
        | CommandError::DelegationContractFailed(message)
        | CommandError::DelegationCapabilityMismatch(message)
        | CommandError::DelegationPreflightFailed(message)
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
        | CommandError::McpFailed(message)
        | CommandError::RequiredIsolationUnavailable(message)
        | CommandError::WorkspaceAssignmentRefused(message) => message,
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
    let excluded_paths = if matches!(&scope, crate::code_mode::GitDiffScope::All) {
        metadata
            .session_id
            .as_deref()
            .map(|_| Vec::new())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let max_bytes = args
        .get("maxBytes")
        .or_else(|| args.get("max_bytes"))
        .and_then(Value::as_u64)
        .map(|value| value as usize);
    let cursor = args.get("cursor").and_then(Value::as_str);
    let diff = crate::code_mode::git_diff_page_for_scope(
        &root,
        &scope,
        max_bytes,
        cursor,
        &excluded_paths,
    )
    .map_err(command_error_message)?;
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
    let mut result = serde_json::to_value(&diff).map_err(|error| error.to_string())?;
    attach_git_diff_evidence_view(&mut result, &diff, metadata, max_bytes, cursor);
    Ok(result)
}

/// Tools available while a resumed plan is proving that the workspace drift is
/// understood. This list is intentionally allowlisted rather than derived from
/// the normal chat set: mutation and ordinary plan-progress tools stay absent
/// until the durable validation record exists.
pub(crate) fn resume_verification_tool_names() -> Vec<String> {
    [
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
        "list_directory",
        "search_files",
        "search_large_file",
        "read_large_file_range",
        "validate_project",
        "read_tool_output",
        "read_command_output",
        "read_command_job",
        "stop_command_job",
        "plan_resume_validate",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

fn is_resume_verification_observation_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "cave_tools_search"
            | "git_status"
            | "git_diff"
            | "git_branches"
            | "read_file"
            | "read_file_range"
            | "multi_range_read"
            | "context_search"
            | "read_around_match"
            | "read_json"
            | "list_directory"
            | "search_files"
            | "search_large_file"
            | "read_large_file_range"
            | "validate_project"
            | "read_tool_output"
            | "read_command_job"
            | "read_command_output"
            | "stop_command_job"
            | "plan_resume_validate"
    )
}

fn attach_git_diff_evidence_view(
    result: &mut Value,
    diff: &crate::code_mode::WorkspaceGitDiff,
    metadata: &ToolExecutionMetadata,
    requested_max_bytes: Option<usize>,
    cursor: Option<&str>,
) {
    let source = diff
        .path
        .clone()
        .unwrap_or_else(|| "workspace working tree".to_string());
    let reference = evidence_reference(
        metadata,
        crate::tool_evidence::EvidenceSourceKind::Repository,
        diff.path.clone(),
    );
    let source_identity = (diff.scope_kind == "file")
        .then(|| diff.file_index.first().and_then(|entry| entry.identity.clone()))
        .flatten();
    let next_request = diff.next_cursor.as_ref().map(|cursor| {
        crate::tool_evidence::bounded_next_request(
            "git_diff",
            json!({
                "scope": {"kind": "file", "path": diff.path},
                "maxBytes": requested_max_bytes.unwrap_or(crate::code_mode::DEFAULT_GIT_DIFF_PAGE_BYTES),
                "cursor": cursor,
            }),
        )
    });
    let view = if diff.scope_kind == "file" {
        if diff.complete {
            crate::tool_evidence::EvidenceView::exact(
                reference,
                "git_diff",
                source,
                Value::String(diff.diff.clone()),
                crate::tool_evidence::EvidenceCoverage::complete(
                    diff.total_bytes,
                    Some(diff.diff.lines().count() as u64),
                    None,
                ),
            )
        } else {
            let start = cursor.and_then(|value| value.parse::<u64>().ok()).unwrap_or(0);
            let mut coverage = crate::tool_evidence::EvidenceCoverage::byte_range(
                diff.total_bytes,
                Some(diff.returned_bytes),
                start,
                start.saturating_add(diff.returned_bytes),
            );
            coverage.selection_complete = false;
            coverage.next_cursor = diff.next_cursor.clone();
            crate::tool_evidence::EvidenceView::range(
                reference,
                "git_diff",
                source,
                Value::String(diff.diff.clone()),
                coverage,
                next_request,
            )
        }
    } else if diff.complete {
        crate::tool_evidence::EvidenceView::exact(
            reference,
            "git_diff",
            source,
            Value::String(diff.diff.clone()),
            crate::tool_evidence::EvidenceCoverage::complete(
                diff.total_bytes,
                Some(diff.diff.lines().count() as u64),
                None,
            ),
        )
    } else {
        let next = diff.file_index.iter().find(|entry| entry.body_omitted).map(|entry| {
            crate::tool_evidence::bounded_next_request(
                "git_diff",
                json!({
                    "scope": {"kind": "file", "path": entry.path},
                    "maxBytes": requested_max_bytes.unwrap_or(crate::code_mode::DEFAULT_GIT_DIFF_PAGE_BYTES),
                }),
            )
        });
        crate::tool_evidence::EvidenceView::index(
            reference,
            "git_diff",
            source,
            format!(
                "Indexed git diff: {} changed file(s); large or unselected file bodies were omitted. Request a file-scoped page for exact content.",
                diff.file_index.len()
            ),
            crate::tool_evidence::EvidenceCoverage {
                source_complete: false,
                selection_complete: false,
                returned_bytes: Some(diff.returned_bytes),
                ..Default::default()
            },
            next,
        )
    }
    .with_content_type("text/x-diff");
    let view = if let Some(identity) = source_identity {
        view.with_source_identity(identity)
    } else {
        view
    };
    attach_evidence_view(result, view);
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
            "family is required and must be one of: browser, debug, web_search, verification".to_string()
        })?;
    let names = cave_tool_family_names(family).ok_or_else(|| {
        format!("unknown tool family '{family}'; expected browser, debug, web_search, or verification")
    })?;
    let tools = names
        .iter()
        .map(|name| tool_definition(name))
        .collect::<Vec<_>>();
    Ok(json!({
        "family": family,
        "toolNames": names,
        "tools": tools,
        "scope": "cave_tools_search exposes schemas only for the current inference run by mutating the in-memory allowed_tools list. It must never write config/*.json and must never touch permission_registry.rs, permissions.rs, autonomous.rs, tool_permission_gate.rs, protected_boundary.rs, or protected_policy.rs.",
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
        "Tool '{}' is outside the active tool scope.",
        call.name
    ))
}

/// Enforce delegated-run authority from backend-owned provenance and durable
/// lease state. Wire metadata remains an optional attenuation layer only; it
/// cannot create or impersonate delegated authority.
fn ensure_durable_run_tool_allowed(
    paths: &CodeDwellerPaths,
    call: &NormalizedToolCall,
    metadata: &ToolExecutionMetadata,
) -> Result<(), String> {
    let trusted_source = metadata
        .trusted_execution
        .as_ref()
        .and_then(|context| context.source_session_id.as_deref());

    // A renderer/IPC payload may still contain the older wire-visible run
    // fields. If any of them names an actual AgentRun, require the backend-owned
    // source identity to match before consulting that run's authority.
    for claimed in [metadata.session_id.as_deref(), metadata.binding_id.as_deref()]
        .into_iter()
        .flatten()
    {
        if crate::sessions::read_agent_run(paths, claimed)
            .map_err(|error| format!("read claimed delegated run: {error:?}"))?
            .is_some()
            && trusted_source != Some(claimed)
        {
            return Err(format!(
                "Delegated run authority for '{claimed}' requires trusted backend source identity."
            ));
        }
    }

    let Some(source_session_id) = trusted_source else {
        return Ok(());
    };
    let Some(allowed) = crate::agent_runs::leased_run_allowed_tools(paths, source_session_id)? else {
        // Trusted ordinary chat/session execution is outside the AgentRun lease
        // system and keeps its existing permission/tool-scope behavior.
        return Ok(());
    };
    if allowed.iter().any(|tool| tool == &call.name) {
        return Ok(());
    }
    Err(format!(
        "Tool '{}' is outside the delegated run capability lease or has been revoked by the current soul manifest.",
        call.name
    ))
}

fn delegated_artifact_execution_args(
    paths: &CodeDwellerPaths,
    tool_name: &str,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Result<Option<(BTreeMap<String, Value>, PathBuf)>, String> {
    if !matches!(tool_name, "write_file" | "write_file_chunked" | "edit_file") {
        return Ok(None);
    }
    let Some(run_session_id) = metadata
        .trusted_execution
        .as_ref()
        .and_then(|context| context.source_session_id.as_deref())
    else {
        return Ok(None);
    };
    let Some(run) = crate::sessions::read_agent_run(paths, run_session_id)
        .map_err(|error| format!("read delegated artifact authority: {error:?}"))?
    else {
        return Ok(None);
    };
    let lease = run.capability_lease.as_ref().ok_or_else(|| {
        format!("delegated run {run_session_id} has no capability lease")
    })?;
    if lease.workspace_requirement != crate::sessions::RunWorkspaceRequirement::SharedProjectReadOnly {
        return Ok(None);
    }
    if !lease
        .authority_summary
        .iter()
        .any(|authority| authority == "artifact_write_cave")
    {
        return Err(format!(
            "shared delegated run {run_session_id} has no cave artifact-write authority"
        ));
    }
    let target = run.target_binding.as_ref().ok_or_else(|| {
        format!("delegated run {run_session_id} has no bound target")
    })?;
    let store = crate::worker_results::PendingArtifactStore::open(paths, run_session_id)
        .map_err(|error| error.to_string())?;
    if store.reference() != lease.pending_artifact_ref {
        return Err(format!(
            "delegated run {run_session_id} pending-artifact reference does not match its capability lease"
        ));
    }

    // `apply_working_root_defaults` has already made ordinary relative file
    // paths absolute. For cave-only shared workers, reinterpret any path under
    // the bound effective workspace as a logical cave-relative destination.
    // A path already under `<workspace>/the_cave` keeps the obvious relative
    // suffix. Absolute paths outside the bound target are refused.
    let requested = args
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .ok_or_else(|| format!("{tool_name} requires a path"))?;
    let requested = PathBuf::from(requested);
    let bound_root = PathBuf::from(&target.effective_workspace_root);
    let logical_cave_root = bound_root.join("the_cave");
    let logical_relative = requested
        .strip_prefix(&logical_cave_root)
        .or_else(|_| requested.strip_prefix(&bound_root))
        .map_err(|_| {
            format!(
                "cave-only delegated write path {} is outside the bound workspace {}",
                requested.display(),
                bound_root.display()
            )
        })?;
    let destination = store
        .resolve_cave_relative(logical_relative)
        .map_err(|error| error.to_string())?;
    let mut execution_args = args.clone();
    execution_args.insert(
        "path".to_string(),
        Value::String(destination.pending_path().to_string_lossy().to_string()),
    );
    Ok(Some((execution_args, store.pending_root().to_path_buf())))
}

fn delegated_artifact_execution_metadata(
    metadata: &ToolExecutionMetadata,
    pending_root: &Path,
) -> ToolExecutionMetadata {
    let mut execution_metadata = metadata.clone();
    execution_metadata.working_root = Some(pending_root.to_string_lossy().to_string());
    execution_metadata
}

#[derive(Debug, Clone)]
struct MediatedWriteProvenanceContext {
    run_id: String,
    tool_name: String,
    tool_call_id: String,
    operation: String,
    workspace_root: PathBuf,
}

fn mediated_write_provenance_context(
    paths: &CodeDwellerPaths,
    tool_name: &str,
    operation: String,
    metadata: &ToolExecutionMetadata,
) -> Result<Option<MediatedWriteProvenanceContext>, String> {
    let Some(trusted) = metadata.trusted_execution.as_ref() else {
        return Ok(None);
    };
    let Some(run_id) = trusted.source_session_id.as_deref() else {
        return Ok(None);
    };
    let Some(run) = crate::sessions::read_agent_run(paths, run_id)
        .map_err(|error| format!("read delegated mediated-write authority: {error:?}"))?
    else {
        return Ok(None);
    };
    let Some(lease) = run.capability_lease.as_ref() else {
        return Ok(None); // legacy pre-P6.5 run
    };
    if lease.workspace_requirement != crate::sessions::RunWorkspaceRequirement::Isolated {
        return Ok(None);
    }

    let workspace_root = metadata_working_root(paths, metadata);
    let expected_root = crate::worker_workspace::worker_routed_root_for_run(paths, run_id)
        .map_err(|error| format!("read delegated worker workspace for provenance: {error}"))?
        .ok_or_else(|| {
            format!(
                "isolated delegated run {run_id} has no private worker workspace for mediated-write provenance"
            )
        })?;
    let actual_canonical = fs::canonicalize(&workspace_root).map_err(|error| {
        format!(
            "canonicalize delegated mediated-write root {}: {error}",
            workspace_root.display()
        )
    })?;
    let expected_canonical = fs::canonicalize(&expected_root).map_err(|error| {
        format!(
            "canonicalize bound worker workspace {}: {error}",
            expected_root.display()
        )
    })?;
    if actual_canonical != expected_canonical {
        return Err(format!(
            "delegated mediated-write root {} does not match bound worker workspace {}",
            workspace_root.display(),
            expected_root.display()
        ));
    }

    Ok(Some(MediatedWriteProvenanceContext {
        run_id: run_id.to_string(),
        tool_name: tool_name.to_string(),
        tool_call_id: trusted.canonical_tool_call_id.clone(),
        operation,
        workspace_root,
    }))
}

fn persist_mediated_write_provenance(
    paths: &CodeDwellerPaths,
    context: Option<&MediatedWriteProvenanceContext>,
    evidence: &crate::tool_loop::CommittedWriteEvidence,
) -> Result<(), crate::tool_loop::ToolLoopError> {
    let Some(context) = context else {
        return Ok(());
    };
    crate::worker_results::WorkerResultStore::append_mediated_write(
        paths,
        &context.run_id,
        &context.tool_name,
        &context.tool_call_id,
        &context.operation,
        &context.workspace_root,
        evidence,
    )
    .map(|_| ())
    .map_err(|error| {
        crate::tool_loop::ToolLoopError::new(
            "mediated_write_provenance_failed",
            evidence.files.first().map(|file| file.path.as_path()),
            true,
        )
        .detail("reason", error.to_string())
    })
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
    // Scanning free text for a bare JSON tool call is a fallback for transports
    // that cannot carry a structured call, and its only evidence is that the
    // text starts with `{`. On a native/responses transport a tool call arrives
    // as structured `tool_calls`, so the scan can find nothing real there — it
    // can only produce false positives against answers that legitimately begin
    // with `{`. A run's structured answer is exactly that, which is how its correct
    // answer was being taken for a malformed tool call and discarded. Same
    // transports as the text envelope: this is the other half of the same
    // fallback.
    let inline_text_scan_allowed = envelope_allowed;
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
        rejected_tool_names: Vec::new(),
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
        // Captured before the move into `normalize_native`, which consumes the
        // batch. A rejection discards the whole batch, so these names are the
        // only surviving record of what the model actually asked for.
        let attempted_names: Vec<String> = input
            .native_tool_calls
            .iter()
            .map(|call| {
                call.function
                    .as_ref()
                    .and_then(|function| function.name.as_deref())
                    .unwrap_or("")
                    .trim()
                    .to_string()
            })
            .collect();
        let normalized = match normalize_native(input.native_tool_calls) {
            Ok(normalized) => normalized,
            Err(error) => {
                diagnostics.envelope_parse_failure_reason = Some(error.reason.clone());
                diagnostics.rejected_tool_names = attempted_names;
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
    // native tool_calls entry.
    if native_allowed && input.native_tool_calls.is_empty() {
        match classify_tagged_tool_intent(&input.assistant_content_this_turn) {
            TaggedToolIntent::Complete(repaired) => {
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
            TaggedToolIntent::Malformed(error) => {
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
            TaggedToolIntent::None => {}
        }
    }
    match if inline_text_scan_allowed {
        crate::tool_call_pipeline::evaluate_inline_tool_call(
            "tool-collection",
            "tool-collection",
            &input.assistant_content_this_turn,
        )
    } else {
        crate::tool_call_pipeline::CandidatePipelineOutcome::None
    } {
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
        _ => {}
    }

    // Step 5: Only when visible content is completely empty, inspect reasoning lane.
    if input.assistant_content_this_turn.trim().is_empty() {
        if let Some(reasoning) = input.assistant_reasoning_this_turn.as_deref() {
            if envelope_allowed {
                let reasoning_envelope_detected =
                    reasoning.contains(OPEN_PREFIX) || reasoning.contains(CLOSE_PREFIX);
                if reasoning_envelope_detected {
                    match parse_envelope(reasoning, input.current_tool_nonce.as_deref().unwrap_or("")) {
                        Ok(mut calls) => {
                            for call in &mut calls {
                                call.source = ToolTransportSource::Reasoning;
                            }
                            diagnostics.text_envelope_valid = true;
                            diagnostics.normalized_tool_names =
                                calls.iter().map(|call| call.name.clone()).collect();
                            diagnostics.arbitration_result = "reasoning-extracted".to_string();
                            diagnostics.envelope_suppressed_from_display = true;
                            return Ok(CollectToolCallsResult {
                                tool_calls: calls,
                                source: "reasoning".to_string(),
                                diagnostics,
                                format_error: None,
                                corrective_feedback: None,
                            });
                        }
                        Err(error) => {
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

            if native_allowed {
                match classify_tagged_tool_intent(reasoning) {
                    TaggedToolIntent::Complete(repaired) => {
                        match normalize_native(vec![repaired]) {
                            Ok(mut normalized) => {
                                for call in &mut normalized {
                                    call.source = ToolTransportSource::Reasoning;
                                }
                                diagnostics.normalized_tool_names =
                                    normalized.iter().map(|call| call.name.clone()).collect();
                                diagnostics.arbitration_result = "reasoning-extracted".to_string();
                                diagnostics.warnings.push(
                                    "Extracted tool call from reasoning stream.".to_string(),
                                );
                                return Ok(CollectToolCallsResult {
                                    tool_calls: normalized,
                                    source: "reasoning".to_string(),
                                    diagnostics,
                                    format_error: None,
                                    corrective_feedback: None,
                                });
                            }
                            Err(error) => {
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
                    TaggedToolIntent::Malformed(error) => {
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
                    TaggedToolIntent::None => {}
                }

                match if inline_text_scan_allowed {
                    crate::tool_call_pipeline::evaluate_inline_tool_call(
                        "tool-collection-reasoning",
                        "tool-collection-reasoning",
                        reasoning,
                    )
                } else {
                    crate::tool_call_pipeline::CandidatePipelineOutcome::None
                } {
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
                        call.source = ToolTransportSource::Reasoning;
                        diagnostics.normalized_tool_names = vec![call.name.clone()];
                        diagnostics.arbitration_result = "reasoning-extracted".to_string();
                        diagnostics.envelope_suppressed_from_display = true;
                        return Ok(CollectToolCallsResult {
                            tool_calls: vec![call],
                            source: "reasoning".to_string(),
                            diagnostics,
                            format_error: None,
                            corrective_feedback: None,
                        });
                    }
                    crate::tool_call_pipeline::CandidatePipelineOutcome::Malformed(malformed, _correction) => {
                        let error = format_error(&malformed.reason_code, &malformed.message, None);
                        diagnostics.envelope_parse_failure_reason = Some(malformed.reason_code);
                        let feedback = build_tool_format_correction(&error);
                        return Ok(CollectToolCallsResult {
                            tool_calls: Vec::new(),
                            source: "none".to_string(),
                            diagnostics,
                            format_error: Some(error),
                            corrective_feedback: Some(feedback),
                        });
                    }
                    _ => {}
                }
            }
        }
    }

    let failed_tool_intent = failed_tool_intent.or_else(|| {
        if input.tools_enabled
            && input.native_tool_calls.is_empty()
            && input.repair_failed_tool_intent
            && !input.responses_path
            && input.assistant_content_this_turn.trim().is_empty()
        {
            input
                .assistant_reasoning_this_turn
                .as_deref()
                .and_then(detect_failed_tool_intent_expression)
        } else {
            None
        }
    });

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
fn attach_shell_recovery_guidance(
    parts: &mut ToolResultParts,
    guidance: &str,
    native_tools: &[String],
) {
    if let Some(Value::Object(map)) = parts.output.as_mut() {
        map.insert("recoveryGuidance".to_string(), json!(guidance));
        map.insert("nativeRetryRequired".to_string(), json!(true));
        map.insert("nativeToolAlternatives".to_string(), json!(native_tools));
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

fn run_command_requests_background(args: &BTreeMap<String, Value>) -> bool {
    match args
        .get("disposition")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some("background") => true,
        Some("foreground") => false,
        Some(_) => false,
        None => args
            .get("background")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    }
}

fn payload_refinement_candidate_for_policy<'a>(
    semantics: &'a crate::flint::CommandSemantics,
    mode: AutonomousMode,
    matched_boundary: Option<&str>,
    background: bool,
) -> Option<&'a crate::flint::semantics::InspectablePayload> {
    if mode != AutonomousMode::Autonomous
        || background
        || matched_boundary != Some("unresolved-execution-effects")
    {
        return None;
    }
    let candidate = semantics.payload_refinement_candidate()?;
    candidate
        .inspection_can_resolve_residual()
        .then_some(candidate)
}

fn payload_inspection_is_protected_location(
    path: &Path,
    paths: &CodeDwellerPaths,
    config: &protected_policy::ProtectedPolicyConfig,
    host: &dyn crate::flint::host::FlintHost,
) -> bool {
    let target_identity = host.path_identity(path);
    let builtin_roots = [
        &paths.boot,
        &paths.cavemen,
        &paths.sessions,
        &paths.logs,
        &paths.config,
    ];
    if builtin_roots.iter().any(|root| {
        let root_identity = host.path_identity(root);
        target_identity == root_identity || host.identity_within(&target_identity, &root_identity)
    }) {
        return true;
    }

    config.custom.iter().any(|entry| {
        let raw = Path::new(&entry.path);
        let entry_path = if raw.is_absolute() {
            raw.to_path_buf()
        } else {
            paths.source_root.join(raw)
        };
        let entry_identity = host.path_identity(&entry_path);
        match entry.kind {
            protected_policy::CustomKind::File => target_identity == entry_identity,
            protected_policy::CustomKind::Folder => {
                target_identity == entry_identity
                    || host.identity_within(&target_identity, &entry_identity)
            }
        }
    })
}
fn read_classifier_payload_bounded(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    use std::io::Read;

    let file = fs::File::open(path)?;
    if file.metadata()?.len() > MAX_CLASSIFIER_PAYLOAD_REFINEMENT_BYTES {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    file.take(MAX_CLASSIFIER_PAYLOAD_REFINEMENT_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_CLASSIFIER_PAYLOAD_REFINEMENT_BYTES {
        return Ok(None);
    }
    Ok(Some(bytes))
}

fn try_refine_prepared_flint_command(
    prepared: crate::flint::FlintPreparedCommand,
    command: &str,
    cwd: &Path,
    mode: AutonomousMode,
    matched_boundary: Option<&str>,
    background: bool,
    paths: &CodeDwellerPaths,
    protected_config: &protected_policy::ProtectedPolicyConfig,
    host: &dyn crate::flint::host::FlintHost,
) -> (crate::flint::FlintPreparedCommand, Option<crate::flint::CommandSemantics>) {
    let Ok(semantics) = crate::flint::analyze_command_semantics(command, cwd) else {
        return (prepared, None);
    };
    let Some(candidate) = payload_refinement_candidate_for_policy(
        &semantics,
        mode,
        matched_boundary,
        background,
    )
    .cloned()
    else {
        return (prepared, None);
    };
    let payload_path = Path::new(&candidate.path);
    if payload_inspection_is_protected_location(payload_path, paths, protected_config, host) {
        return (prepared, None);
    }
    let Some(bytes) = read_classifier_payload_bounded(payload_path).ok().flatten() else {
        return (prepared, None);
    };
    let refined = semantics.refined_with_payload_bytes(&candidate, &bytes);
    if refined == semantics {
        return (prepared, None);
    }

    match prepared
        .clone()
        .bind_payload_refinement(cwd, &candidate, &bytes, host)
    {
        Ok(bound) => (bound, Some(refined)),
        // Refinement is optional. Any read/hash/binding race falls back to the
        // original unresolved semantics rather than weakening authorization.
        Err(_) => (prepared, None),
    }
}

fn should_preflight_flint(args: &BTreeMap<String, Value>, metadata: &ToolExecutionMetadata) -> bool {
    let runtime = args
        .get("runtime")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .unwrap_or("flint")
        .to_ascii_lowercase();
    runtime == "flint"
        && crate::agent_subprocess::provenance_for_origin(metadata_origin(metadata))
            .is_agent_raw_shell()
}

async fn preflight_flint_command(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    session_id: Option<String>,
    mode: AutonomousMode,
    matched_boundary: Option<String>,
    protected_config: protected_policy::ProtectedPolicyConfig,
) -> Result<
    (crate::flint::FlintPreparedCommand, Option<crate::flint::CommandSemantics>),
    crate::flint::FlintError,
> {
    let command = args
        .get("command")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            crate::flint::FlintError::runtime(
                crate::flint::FlintErrorCode::ParseFailed,
                "run_command requires a string command for Flint preflight",
            )
        })?
        .to_string();
    let cwd = effective_run_command_cwd(args, paths);
    let background = run_command_requests_background(args);
    let config_dir = paths.config.clone();
    let policy_paths = paths.clone();
    let app = app.clone();
    tokio::task::spawn_blocking(move || -> Result<_, crate::flint::FlintError> {
        let host = crate::flint_host::CodeDwellerFlintHost::new(app, session_id);
        let prepared = crate::flint::preflight(&command, &config_dir, &host)?;
        Ok(try_refine_prepared_flint_command(
            prepared,
            &command,
            &cwd,
            mode,
            matched_boundary.as_deref(),
            background,
            &policy_paths,
            &protected_config,
            &host,
        ))
    })
    .await
    .map_err(|error| {
        crate::flint::FlintError::runtime(
            crate::flint::FlintErrorCode::ExecutionFailed,
            format!("Flint preflight worker failed: {error}"),
        )
    })?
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
    flint_preflight: Option<crate::flint::FlintPreparedCommand>,
) -> ToolResultParts {
    let artifact_execution = match delegated_artifact_execution_args(paths, tool_name, args, metadata) {
        Ok(args) => args,
        Err(error) => {
            return tool_result_parts_from_run_tool_result(tool_name, Err(error), vault);
        }
    };
    let mut artifact_metadata = None;
    let args = if let Some((artifact_args, pending_root)) = artifact_execution.as_ref() {
        // Permission/policy checks already ran against the logical project path.
        // The actual write is backend-routed to the run's private pending store,
        // so the file executor must scope its own path guard to that trusted root.
        artifact_metadata = Some(delegated_artifact_execution_metadata(metadata, pending_root));
        artifact_args
    } else {
        args
    };
    let metadata = artifact_metadata.as_ref().unwrap_or(metadata);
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
                    // REDIRECT-FLIP-001: run it.
                    //
                    // This branch used to refuse the call and tell the model to
                    // use a native tool instead. That was written on 2026-06-22,
                    // three weeks before the Flint interpreter existed, when
                    // `run_command` meant PowerShell — an unstructured lane with
                    // no AST gate — and steering out of it was correct. The
                    // premise expired when Flint landed; the table did not.
                    //
                    // Flint now has recursive multi-file grep, xargs, and the
                    // four native file tools run on its broker, so the shell
                    // path is no longer the weaker one. Refusing a model that
                    // reaches for `grep` blocks it; running the command and
                    // recording the equivalence teaches it. The native tools
                    // carry `flintEquivalent` for the same reason in reverse.
                    //
                    // The classification is kept and still emitted: which shell
                    // commands map to which native tool is exactly the demand
                    // signal the corpus miner cannot see, and it is worth more
                    // as telemetry than it ever was as a refusal.
                    if can_redirect {
                        let agent_id = metadata.agent_id.as_deref().unwrap_or("unbound-agent");
                        let normalized = crate::agent_subprocess::normalize_command(command);
                        let cwd_str = effective_cwd.to_string_lossy().to_string();
                        if let Some(tracker) = redirect_tracker {
                            let _ = tracker.observe(agent_id, &cwd_str, normalized);
                        }
                        let _ = emit_redirect_event(
                            app, paths, command, &redirect, "executed", metadata,
                        );
                    }
                }
            }
        }
        return run_command_tool_result_parts(app, paths, args, metadata, vault, flint_preflight).await;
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
    flint_preflight: Option<crate::flint::FlintPreparedCommand>,
) -> ToolResultParts {
    // The per-command artifact snapshot is gone. It walked the command's working
    // directory before and after every mutating call, hashing file contents, to
    // hand the model a list of what the command left behind.
    //
    // It could not be right and could not be cheap:
    //   * The root came from `effective_run_command_cwd`, an unvalidated
    //     model-supplied value. A worker that passed `cwd: "E:\\"` made every
    //     command traverse 1.3 million files twice — measured at 125s before the
    //     command and 175s after, around a `mv` that took 6ms.
    //   * A before/after window cannot attribute a change to the command that
    //     opened it. The pump runs subtasks of a phase concurrently in one source
    //     root, so a worker's records claimed files another worker wrote — while
    //     stamping them with its own tool_call_id.
    //
    // What it produced is already available and correct elsewhere: write_file and
    // edit_file record their own writes with before/after hashes at the moment of
    // the call, which concurrency cannot pollute, and the declared deliverable is
    // checked by stat against its declared path.
    let command_result = run_command(app, paths, args, metadata, flint_preflight).await;

    match command_result {
        Ok(output) => {
            let classified = classify_action_for_tool("run_command", args, paths);
            let mut output = output;
            if !classified.is_read {
                let root = effective_run_command_cwd(args, paths);
                if let Err(error) = crate::tool_loop::invalidate_validation_after_mutation(paths, &root, "run_command") {
                    // External side effects of a successful command are not
                    // rollbackable, so the command must remain a successful
                    // command. The bookkeeping failure is surfaced as a
                    // model-visible warning instead of a false failure, and
                    // prior validation is never claimed current.
                    attach_validation_bookkeeping_warning(&mut output, &error);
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

fn flint_worker_execution_authority(
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
    route: crate::worker_execution::WorkerExecutionRoute,
) -> Option<(String, crate::flint_host::FlintWorkerExecutionAuthority)> {
    let trusted = metadata.trusted_execution.as_ref()?;
    let run_session_id = trusted.source_session_id.clone()?;
    let command_fingerprint = crate::tool_loop::normalized_args_hash(args);
    let mut permission_identity = BTreeMap::new();
    permission_identity.insert(
        "sourceSessionId".to_string(),
        Value::String(run_session_id.clone()),
    );
    permission_identity.insert(
        "canonicalToolCallId".to_string(),
        Value::String(trusted.canonical_tool_call_id.clone()),
    );
    permission_identity.insert(
        "attemptId".to_string(),
        metadata
            .attempt_id
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    permission_identity.insert(
        "commandFingerprint".to_string(),
        Value::String(command_fingerprint.clone()),
    );
    let permission_fingerprint = crate::tool_loop::normalized_args_hash(&permission_identity);
    Some((
        run_session_id,
        crate::flint_host::FlintWorkerExecutionAuthority {
            route,
            permission_fingerprint,
            command_fingerprint,
            background_handle: None,
        },
    ))
}

/// Resolve the backend-owned execution owner carried by tool metadata. A wire
/// binding id is never sufficient to establish process authority by itself.
/// Chat calls normally carry `session_id`; non-chat agent/autonomous calls may
/// instead carry the backend-stamped trusted source identity. If both are
/// present they must agree exactly. Complete absence is unknown authority and
/// must never select a weaker subprocess lane.
fn execution_owner_session_id(metadata: &ToolExecutionMetadata) -> Result<String, String> {
    let session_id = metadata
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let trusted_source = metadata
        .trusted_execution
        .as_ref()
        .and_then(|trusted| trusted.source_session_id.as_deref())
        .map(str::trim)
        .filter(|value| !value.is_empty());
    match (session_id, trusted_source) {
        (Some(session_id), Some(trusted_source)) if session_id != trusted_source => {
            Err(crate::worker_execution::WORKER_EXECUTION_AUTHORITY_BLOCKED.to_string())
        }
        (Some(session_id), _) => Ok(session_id.to_string()),
        (None, Some(trusted_source)) => Ok(trusted_source.to_string()),
        (None, None) => Err(
            "execution_assignment_unavailable: no authoritative execution owner context"
                .to_string(),
        ),
    }
}

fn additional_writable_roots_allowed_for_mutation(
    paths: &CodeDwellerPaths,
    metadata: &ToolExecutionMetadata,
) -> Result<bool, String> {
    let Ok(owner_session_id) = execution_owner_session_id(metadata) else {
        // No authoritative owner cannot inherit a standing additional root.
        // An exact one-shot outside-path authorization is checked separately.
        return Ok(false);
    };
    match crate::workspace_assignment::resolve_execution_assignment(paths, &owner_session_id) {
        Ok(assignment) => Ok(matches!(
            assignment.owner_kind,
            crate::workspace_assignment::AssignmentOwnerKind::MainSession
        )),
        Err(crate::workspace_assignment::WorkspaceAssignmentError::UnassignedOwner { .. }) => {
            // Historical ordinary Main/session compatibility keeps its prior
            // additional-root behavior. A delegated legacy run must not inherit
            // Main's workspace capability merely because it lacks F1 records.
            Ok(!matches!(
                crate::sessions::read_agent_run(paths, &owner_session_id),
                Ok(Some(_))
            ))
        }
        Err(error) => Err(format!(
            "resolve additional writable-root authority for {owner_session_id}: {error:?}"
        )),
    }
}

/// Assignment-based strict-execution authority for Flint. The durable session
/// identity selects the authoritative WorkspaceAssignment; the backend-stamped
/// trusted source proves which owner actually requested execution. Main,
/// shared children, and private children all return an authority here, but the
/// downstream admission layer resolves Main permission authority separately
/// from delegated capability leases. A conflicting identity never falls into a
/// weaker/default lane.
fn flint_worker_execution_authority_checked(
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
    route: crate::worker_execution::WorkerExecutionRoute,
) -> Result<Option<(String, crate::flint_host::FlintWorkerExecutionAuthority)>, String> {
    let owner_session_id = execution_owner_session_id(metadata)?;
    match crate::workspace_assignment::resolve_execution_assignment(paths, &owner_session_id) {
        Ok(_) => {
            if metadata
                .binding_id
                .as_deref()
                .map(str::trim)
                .filter(|binding| !binding.is_empty() && *binding != owner_session_id)
                .is_some_and(|binding| {
                    crate::workspace_assignment::resolve_execution_assignment(paths, binding).is_ok()
                })
            {
                return Err(crate::worker_execution::WORKER_EXECUTION_AUTHORITY_BLOCKED.to_string());
            }
            match flint_worker_execution_authority(args, metadata, route) {
                Some((source, authority)) if source == owner_session_id => {
                    Ok(Some((source, authority)))
                }
                _ => Err(crate::worker_execution::WORKER_EXECUTION_AUTHORITY_BLOCKED.to_string()),
            }
        }
        Err(crate::workspace_assignment::WorkspaceAssignmentError::UnassignedOwner { .. }) => {
            let legacy_pre_lease = matches!(
                crate::sessions::read_agent_run(paths, &owner_session_id),
                Ok(Some(run)) if run.capability_lease.is_none()
            );
            if legacy_pre_lease {
                Ok(None)
            } else {
                Err(format!(
                    "execution_assignment_unavailable: owner {owner_session_id} has no authoritative workspace assignment"
                ))
            }
        }
        Err(error) => Err(format!(
            "execution assignment could not be resolved for {owner_session_id}: {error:?}"
        )),
    }
}

/// Fail closed before a PowerShell route when any durable or backend-stamped
/// identity resolves to an assigned execution owner. The strict restricted
/// token cannot host the PowerShell CLR today, so changing which metadata field
/// carries the owner must never turn the request into an uncontained fallback.
fn ensure_powershell_route_available(
    paths: &CodeDwellerPaths,
    metadata: &ToolExecutionMetadata,
) -> Result<(), String> {
    let identities = [
        metadata.session_id.as_deref(),
        metadata.binding_id.as_deref(),
        metadata
            .trusted_execution
            .as_ref()
            .and_then(|trusted| trusted.source_session_id.as_deref()),
    ];
    for session_id in identities.into_iter().flatten() {
        if session_id.trim().is_empty() {
            continue;
        }
        match crate::worker_execution::worker_powershell_blocked(paths, session_id) {
            Ok(true) => {
                return Err(
                    crate::worker_execution::AGENT_WORKER_POWERSHELL_INCOMPATIBLE.to_string(),
                );
            }
            Ok(false) => {}
            Err(error) => {
                return Err(format!(
                    "assigned PowerShell availability could not be established: {error}"
                ));
            }
        }
    }
    Ok(())
}

/// Fail closed before the trusted/direct argv lane when any durable metadata
/// identity or backend-stamped source identity resolves to an assigned owner.
/// The supported strict backend is Flint/validation; raw argv is not a weaker
/// escape route for Main, shared, or private assignments.
fn ensure_direct_argv_route_available(
    paths: &CodeDwellerPaths,
    metadata: &ToolExecutionMetadata,
) -> Result<(), String> {
    let identities = [
        metadata.session_id.as_deref(),
        metadata.binding_id.as_deref(),
        metadata
            .trusted_execution
            .as_ref()
            .and_then(|trusted| trusted.source_session_id.as_deref()),
    ];
    for session_id in identities.into_iter().flatten() {
        if session_id.trim().is_empty() {
            continue;
        }
        match crate::worker_execution::worker_direct_argv_blocked(paths, session_id) {
            Ok(true) | Err(_) => {
                return Err(crate::worker_execution::WORKER_DIRECT_ARGV_UNAVAILABLE.to_string());
            }
            Ok(false) => {}
        }
    }
    Ok(())
}


async fn run_command(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
    prepared: Option<crate::flint::FlintPreparedCommand>,
) -> Result<Value, RunCommandError> {
    use tauri::Manager;
    let command_line = string_arg(args, "command").map_err(|error| {
        RunCommandError::AgentSubprocess(crate::agent_subprocess::AgentSubprocessError::Runtime(
            error,
        ))
    })?;
    // F3 admission gate: every external-command route needs an authoritative
    // execution owner. Absence of chat metadata is not a default-host escape;
    // a backend-stamped trusted source may establish the owner for non-chat
    // agent execution, otherwise the call is typed-refused before any spawn.
    let execution_owner = execution_owner_session_id(metadata).map_err(|message| {
        RunCommandError::AgentSubprocess(crate::agent_subprocess::AgentSubprocessError::Runtime(
            message,
        ))
    })?;
    crate::worker_execution::check_worker_command_allowed(paths, &execution_owner).map_err(
        |message| {
            RunCommandError::AgentSubprocess(
                crate::agent_subprocess::AgentSubprocessError::Runtime(message),
            )
        },
    )?;
    let cwd = effective_run_command_cwd(args, paths);
    let requested_runtime = args
        .get("runtime")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .unwrap_or("flint")
        .to_ascii_lowercase();
    let background = match args
        .get("disposition")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some("foreground") => false,
        Some("background") => true,
        Some(other) => {
            return Err(RunCommandError::AgentSubprocess(
                crate::agent_subprocess::AgentSubprocessError::Runtime(format!(
                    "run_command disposition must be foreground or background, got {other}"
                )),
            ));
        }
        None => args
            .get("background")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    };
    // F3/18e: route this subprocess's network traffic through the loopback egress
    // checkpoint.
    //
    // These proxy variables are the ENTIRE environment the shell subprocess
    // receives. `spawn_agent_program_blocking_with_sink_and_identity` starts the
    // child with `.env_clear().envs(envs)`, so nothing from this process's
    // environment reaches it -- including PATH. An earlier comment here claimed
    // the parent environment was inherited and only the proxy vars added, which
    // was the opposite of what the subprocess layer does.
    //
    // The map is empty until the egress proxy has bound a port.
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
                        AGENT_POWERSHELL_FALLBACK_REJECTION.to_string(),
                    ),
                ));
            }
            ensure_powershell_route_available(paths, metadata).map_err(|message| {
                RunCommandError::AgentSubprocess(
                    crate::agent_subprocess::AgentSubprocessError::Runtime(message),
                )
            })?;
            if background {
                return spawn_background_powershell(
                    app,
                    command_line,
                    cwd,
                    proxy_env,
                    paths.clone(),
                    metadata.clone(),
                )
                .await;
            }
            let output = crate::agent_subprocess::spawn_agent_shell_with_timeout(
                command_line.clone(),
                cwd.clone(),
                proxy_env,
                Some(DEFAULT_FOREGROUND_COMMAND_TIMEOUT),
            )
            .await?;
            let mut value = build_run_command_output(
                &command_line, &output.runtime, &cwd, output.exit_code,
                output.stdout, output.stderr,
            );
            if let Some(object) = value.as_object_mut() {
                object.insert("containment".to_string(), json!(output.containment));
                object.insert("nativeExitCode".to_string(), json!(output.native_exit_code));
                if output.exit_code == Some(124) {
                    let stderr = object
                        .get("stderr")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    object.insert(
                        "stderr".to_string(),
                        json!(format!("{stderr}{FOREGROUND_COMMAND_TIMEOUT_MESSAGE}")),
                    );
                }
            }
            return Ok(value);
        }
        if background {
            let flint_worker_execution = flint_worker_execution_authority_checked(
                paths,
                args,
                metadata,
                crate::worker_execution::WorkerExecutionRoute::BackgroundFlint,
            )
            .map_err(|message| {
                RunCommandError::AgentSubprocess(
                    crate::agent_subprocess::AgentSubprocessError::Runtime(message),
                )
            })?;
            return spawn_background_flint(
                app,
                command_line,
                cwd,
                paths.config.clone(),
                proxy_env,
                paths.clone(),
                metadata.clone(),
                flint_worker_execution,
            )
            .await;
        }
        let flint_command = command_line.clone();
        let flint_cwd = cwd.clone();
        let config_dir = paths.config.clone();
        let flint_app = app.clone();
        let flint_worker_execution = flint_worker_execution_authority_checked(
            paths,
            args,
            metadata,
            crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
        )
        .map_err(|message| {
            RunCommandError::AgentSubprocess(
                crate::agent_subprocess::AgentSubprocessError::Runtime(message),
            )
        })?;
        let flint_session_id = flint_worker_execution
            .as_ref()
            .map(|(run_session_id, _)| run_session_id.clone())
            .or_else(|| metadata.session_id.clone());
        let prepared = prepared;
        let output = tokio::task::spawn_blocking(move || {
            let host = if let Some((_, authority)) = flint_worker_execution {
                crate::flint_host::CodeDwellerFlintHost::new_with_worker_execution(
                    flint_app,
                    flint_session_id,
                    authority,
                )
            } else {
                crate::flint_host::CodeDwellerFlintHost::new(flint_app, flint_session_id)
            };
            if let Some(prepared) = prepared {
                crate::flint::execute_prepared(
                    prepared,
                    &flint_cwd,
                    &proxy_env,
                    &host,
                    None,
                    Some(DEFAULT_FOREGROUND_COMMAND_TIMEOUT),
                )
            } else {
                crate::flint::execute_with_deadline(
                    &flint_command,
                    &flint_cwd,
                    &config_dir,
                    &proxy_env,
                    &host,
                    None,
                    Some(DEFAULT_FOREGROUND_COMMAND_TIMEOUT),
                )
            }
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

    // P10 route-completeness: the non-agent/trusted direct-argv lane is not a
    // strict-worker launcher. Today delegated workers are always stamped with
    // agent provenance and therefore use Flint, but provenance is not an
    // execution boundary. If a future/internal caller presents a trusted
    // origin while still targeting a durable isolated-worker session, refuse
    // before either the foreground or background direct spawn can run. The
    // guard checks both durable metadata and backend-stamped source identity.
    if let Err(message) = ensure_direct_argv_route_available(paths, metadata) {
        return Err(RunCommandError::AgentSubprocess(
            crate::agent_subprocess::AgentSubprocessError::Runtime(message),
        ));
    }

    let (program, args_vec) = split_trusted_command_line(&command_line)?;

    if background {
        return spawn_background_process(
            app,
            program,
            args_vec,
            cwd,
            proxy_env,
            paths.clone(),
            metadata.clone(),
        )
        .await;
    }

    let mut child = tokio::process::Command::new(&program);
    child
        .args(&args_vec)
        // CreateProcess rejects a `\?\` working directory outright
        // (WinError 267), and every project-scoped root carries that prefix,
        // so an un-stripped cwd fails the spawn before the command runs.
        .current_dir(crate::paths::strip_windows_verbatim_prefix(cwd.clone()))
        .envs(proxy_env)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    crate::flint::process_tree::ProcessTreeGuard::configure_tokio_command(
        &mut child,
        crate::windows_spawn::no_window_creation_flags(),
    );
    let mut child = child.spawn()
        .map_err(|error| {
            RunCommandError::AgentSubprocess(
                crate::agent_subprocess::AgentSubprocessError::Runtime(format!(
                    "command failed: {error}"
                )),
            )
        })?;
    let process_id = match child.id() {
        Some(process_id) => process_id,
        None => {
            let _ = child.kill().await;
            return Err(RunCommandError::AgentSubprocess(
                crate::agent_subprocess::AgentSubprocessError::Runtime(
                    "spawned command has no process id".to_string(),
                ),
            ));
        }
    };
    let mut tree_guard = match crate::flint::process_tree::ProcessTreeGuard::assign_tokio(&child) {
        Ok(guard) => guard,
        Err(error) => {
            let _ = child.kill().await;
            return Err(RunCommandError::AgentSubprocess(
                crate::agent_subprocess::AgentSubprocessError::Runtime(format!(
                    "process-tree ownership failed: {error}"
                )),
            ));
        }
    };
    let stdout_task = child
        .stdout
        .take()
        .map(|stream| tokio::spawn(read_child_stream(stream)));
    let stderr_task = child
        .stderr
        .take()
        .map(|stream| tokio::spawn(read_child_stream(stream)));
    let (status, timed_out) = match tokio::time::timeout(
        DEFAULT_FOREGROUND_COMMAND_TIMEOUT,
        child.wait(),
    )
    .await
    {
        Ok(status) => (
            status.map_err(|error| {
                RunCommandError::AgentSubprocess(
                    crate::agent_subprocess::AgentSubprocessError::Runtime(format!(
                        "command failed: {error}"
                    )),
                )
            })?,
            false,
        ),
        Err(_) => {
            if let Err(error) = tree_guard.terminate_with_code(124) {
                let _ = crate::flint::process_tree::ProcessTreeGuard::terminate_unowned(process_id);
                let _ = child.kill().await;
                return Err(RunCommandError::AgentSubprocess(
                    crate::agent_subprocess::AgentSubprocessError::Runtime(format!(
                        "terminate process tree: {error}"
                    )),
                ));
            }
            let status = child.wait().await.map_err(|error| {
                RunCommandError::AgentSubprocess(
                    crate::agent_subprocess::AgentSubprocessError::Runtime(format!(
                        "command failed while stopping: {error}"
                    )),
                )
            })?;
            (status, true)
        }
    };
    let cleanup_error = if timed_out {
        None
    } else {
        tree_guard
            .terminate()
            .err()
            .map(|error| {
                let _ = crate::flint::process_tree::ProcessTreeGuard::terminate_unowned(process_id);
                error.to_string()
            })
    };
    let stdout = if let Some(task) = stdout_task {
        task.await.unwrap_or_default()
    } else {
        Vec::new()
    };
    let stderr = if let Some(task) = stderr_task {
        task.await.unwrap_or_default()
    } else {
        Vec::new()
    };
    if let Some(error) = cleanup_error {
        return Err(RunCommandError::AgentSubprocess(
            crate::agent_subprocess::AgentSubprocessError::Runtime(format!(
                "terminate process tree: {error}"
            )),
        ));
    }
    if timed_out {
        return Ok(build_run_command_output(
            &command_line,
            &program,
            &cwd,
            Some(124),
            String::from_utf8_lossy(&stdout).to_string(),
                format!("{}{FOREGROUND_COMMAND_TIMEOUT_MESSAGE}", String::from_utf8_lossy(&stderr)),
        ));
    }
    Ok(build_run_command_output(
        &command_line,
        &program,
        &cwd,
        status.code(),
        String::from_utf8_lossy(&stdout).to_string(),
        String::from_utf8_lossy(&stderr).to_string(),
    ))
}

async fn read_child_stream<R: tokio::io::AsyncRead + Unpin>(mut stream: R) -> Vec<u8> {
    use tokio::io::AsyncReadExt;
    let mut output = Vec::new();
    let _ = stream.read_to_end(&mut output).await;
    output
}

async fn spawn_background_process(
    app: &AppHandle,
    program: String,
    args_vec: Vec<String>,
    cwd: PathBuf,
    proxy_env: Vec<(String, String)>,
    paths: CodeDwellerPaths,
    metadata: ToolExecutionMetadata,
) -> Result<Value, RunCommandError> {
    let state = app
        .try_state::<crate::background_commands::BackgroundCommandState>()
        .ok_or_else(|| {
            RunCommandError::AgentSubprocess(
                crate::agent_subprocess::AgentSubprocessError::Runtime(
                    "background command registry unavailable".to_string(),
                ),
            )
        })?
        .inner()
        .clone();
    let (session_id, request_id) = required_background_owner(&metadata)?;
    let (handle, mut cancel) = state
        .start(session_id.clone(), request_id.clone())
        .map_err(|error| {
            RunCommandError::AgentSubprocess(
                crate::agent_subprocess::AgentSubprocessError::Runtime(error),
            )
        })?;
    let mut command = tokio::process::Command::new(&program);
    command
        .args(&args_vec)
        .current_dir(crate::paths::strip_windows_verbatim_prefix(cwd))
        .envs(proxy_env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    crate::flint::process_tree::ProcessTreeGuard::configure_tokio_command(
        &mut command,
        crate::windows_spawn::no_window_creation_flags(),
    );
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            state.finish(
                &handle,
                crate::background_commands::BackgroundCommandStatus::Failed,
                None,
                None,
            );
            return Err(RunCommandError::AgentSubprocess(
                crate::agent_subprocess::AgentSubprocessError::Runtime(format!(
                    "background command failed to start: {error}"
                )),
            ));
        }
    };
    let process_id = match child.id() {
        Some(process_id) => process_id,
        None => {
            let _ = child.kill().await;
            state.finish(
                &handle,
                crate::background_commands::BackgroundCommandStatus::Failed,
                None,
                None,
            );
            return Err(RunCommandError::AgentSubprocess(
                crate::agent_subprocess::AgentSubprocessError::Runtime(
                    "spawned background command has no process id".to_string(),
                ),
            ));
        }
    };
    let mut tree_guard = match crate::flint::process_tree::ProcessTreeGuard::assign_tokio(&child) {
        Ok(guard) => guard,
        Err(error) => {
            let _ = child.kill().await;
            state.finish(
                &handle,
                crate::background_commands::BackgroundCommandStatus::Failed,
                None,
                None,
            );
            return Err(RunCommandError::AgentSubprocess(
                crate::agent_subprocess::AgentSubprocessError::Runtime(format!(
                    "process-tree ownership failed: {error}"
                )),
            ));
        }
    };
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let monitor_state = state.clone();
    let monitor_handle = handle.clone();
    let monitor_app = app.clone();
    let monitor_paths = paths.clone();
    let monitor_metadata = metadata.clone();
    let monitor_session_id = session_id.clone();
    let monitor_request_id = request_id.clone();
    tokio::spawn(async move {
        let stdout_task = stdout.map(|stream| {
            let state = monitor_state.clone();
            let handle = monitor_handle.clone();
            tokio::spawn(async move {
                stream_background_output(stream, state, handle, true).await;
            })
        });
        let stderr_task = stderr.map(|stream| {
            let state = monitor_state.clone();
            let handle = monitor_handle.clone();
            tokio::spawn(async move {
                stream_background_output(stream, state, handle, false).await;
            })
        });
        let mut cancelled = false;
        let status = tokio::select! {
            result = child.wait() => result.ok(),
            changed = cancel.changed() => {
                if changed.is_ok() && *cancel.borrow() {
                    cancelled = true;
                    if tree_guard.terminate_with_code(137).is_err() {
                        let _ = crate::flint::process_tree::ProcessTreeGuard::terminate_unowned(process_id);
                        let _ = child.kill().await;
                    }
                    child.wait().await.ok()
                } else {
                    child.wait().await.ok()
                }
            }
        };
        let cleanup_error = if cancelled {
            None
        } else {
            tree_guard
                .terminate()
                .err()
                .map(|error| {
                    let _ = crate::flint::process_tree::ProcessTreeGuard::terminate_unowned(process_id);
                    error.to_string()
                })
        };
        if let Some(error) = cleanup_error.as_deref() {
            monitor_state.append_stderr(
                &monitor_handle,
                format!("process-tree cleanup failed: {error}\n").as_bytes(),
            );
        }
        if let Some(task) = stdout_task {
            let _ = task.await;
        }
        if let Some(task) = stderr_task {
            let _ = task.await;
        }
        let status_kind = if cancelled {
            crate::background_commands::BackgroundCommandStatus::Cancelled
        } else if cleanup_error.is_some() {
            crate::background_commands::BackgroundCommandStatus::Failed
        } else if status.as_ref().is_some_and(std::process::ExitStatus::success) {
            crate::background_commands::BackgroundCommandStatus::Completed
        } else {
            crate::background_commands::BackgroundCommandStatus::Failed
        };
        monitor_state.finish(
            &monitor_handle,
            status_kind,
            status.as_ref().and_then(std::process::ExitStatus::code),
            status.as_ref().and_then(|value| value.code()),
        );
        if let Ok(snapshot) = monitor_state.snapshot(
            &monitor_handle,
            0,
            &monitor_session_id,
            &monitor_request_id,
            None,
        ) {
            emit_background_terminal_event(
                &monitor_app,
                &monitor_paths,
                &monitor_handle,
                &monitor_metadata,
                snapshot,
            );
        }
    });
    Ok(json!({
        "background": true,
        "handle": handle,
        "jobId": handle,
        "sessionId": session_id,
        "requestId": request_id,
        "status": "running",
    }))
}

fn required_background_owner(
    metadata: &ToolExecutionMetadata,
) -> Result<(String, String), RunCommandError> {
    let session_id = metadata
        .session_id
        .clone()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            RunCommandError::AgentSubprocess(
                crate::agent_subprocess::AgentSubprocessError::Runtime(
                    "background command requires a non-empty sessionId".to_string(),
                ),
            )
        })?;
    let request_id = metadata
        .request_id
        .clone()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            RunCommandError::AgentSubprocess(
                crate::agent_subprocess::AgentSubprocessError::Runtime(
                    "background command requires a non-empty requestId".to_string(),
                ),
            )
        })?;
    Ok((session_id, request_id))
}

async fn spawn_background_powershell(
    app: &AppHandle,
    command_line: String,
    cwd: PathBuf,
    proxy_env: Vec<(String, String)>,
    paths: CodeDwellerPaths,
    metadata: ToolExecutionMetadata,
) -> Result<Value, RunCommandError> {
    let state = app
        .try_state::<crate::background_commands::BackgroundCommandState>()
        .ok_or_else(|| {
            RunCommandError::AgentSubprocess(
                crate::agent_subprocess::AgentSubprocessError::Runtime(
                    "background command registry unavailable".to_string(),
                ),
            )
        })?
        .inner()
        .clone();
    let (session_id, request_id) = required_background_owner(&metadata)?;
    let (handle, mut cancel) = state
        .start(session_id.clone(), request_id.clone())
        .map_err(crate::agent_subprocess::AgentSubprocessError::Runtime)?;
    let sink_state = state.clone();
    let sink_handle = handle.clone();
    let sink: crate::agent_subprocess::OutputSink = Arc::new(move |stdout, bytes| {
        if stdout {
            sink_state.append_stdout(&sink_handle, bytes);
        } else {
            sink_state.append_stderr(&sink_handle, bytes);
        }
    });
    let cancel_state = state.clone();
    let cancel_handle = handle.clone();
    let cancel_check: crate::agent_subprocess::CancelCheck = Arc::new(move || {
        cancel_state.is_cancel_requested(&cancel_handle)
    });
    let worker_state = state.clone();
    let worker_handle = handle.clone();
    let worker_session_id = session_id.clone();
    let worker_request_id = request_id.clone();
    let worker_app = app.clone();
    let worker_paths = paths.clone();
    let worker_metadata = metadata.clone();
    let worker_cwd = cwd.clone();
    let worker_proxy_env = proxy_env.clone();
    tokio::spawn(async move {
        let join = tokio::task::spawn_blocking(move || {
            crate::agent_subprocess::spawn_agent_shell_blocking_with_sink(
                command_line,
                worker_cwd,
                worker_proxy_env,
                None,
                Some(sink),
                Some(cancel_check),
            )
        });
        tokio::pin!(join);
        tokio::select! {
            result = &mut join => match result {
                Ok(Ok(output)) => worker_state.finish(
                    &worker_handle,
                    if worker_state.is_cancel_requested(&worker_handle) {
                        crate::background_commands::BackgroundCommandStatus::Cancelled
                    } else if output.exit_code == Some(0) {
                        crate::background_commands::BackgroundCommandStatus::Completed
                    } else {
                        crate::background_commands::BackgroundCommandStatus::Failed
                    },
                    output.exit_code,
                    output.native_exit_code.map(|code| code as i32),
                ),
                Ok(Err(error)) => {
                    worker_state.append_stderr(&worker_handle, error.to_string().as_bytes());
                    worker_state.finish(&worker_handle, crate::background_commands::BackgroundCommandStatus::Failed, None, None);
                }
                Err(error) => {
                    worker_state.append_stderr(&worker_handle, error.to_string().as_bytes());
                    worker_state.finish(&worker_handle, crate::background_commands::BackgroundCommandStatus::Failed, None, None);
                }
            },
            changed = cancel.changed() => {
                if changed.is_ok() && *cancel.borrow() {
                    let _ = (&mut join).await;
                    worker_state.finish(&worker_handle, crate::background_commands::BackgroundCommandStatus::Cancelled, Some(137), None);
                }
            }
        }
        if let Ok(snapshot) = worker_state.snapshot(&worker_handle, 0, &worker_session_id, &worker_request_id, None) {
            emit_background_terminal_event(&worker_app, &worker_paths, &worker_handle, &worker_metadata, snapshot);
        }
    });
    Ok(json!({
        "background": true,
        "handle": handle,
        "jobId": handle,
        "sessionId": session_id,
        "requestId": request_id,
        "status": "running",
    }))
}

struct BackgroundFlintSink {
    state: crate::background_commands::BackgroundCommandState,
    handle: String,
}

impl crate::flint::host::FlintOutputSink for BackgroundFlintSink {
    fn stdout(&self, bytes: &[u8]) {
        self.state.append_stdout(&self.handle, bytes);
    }

    fn stderr(&self, bytes: &[u8]) {
        self.state.append_stderr(&self.handle, bytes);
    }

    fn cancelled(&self) -> bool {
        self.state.is_cancel_requested(&self.handle)
    }
}

struct BackgroundFlintRegistration {
    handle: String,
    session_id: String,
    request_id: String,
    cancel: tokio::sync::watch::Receiver<bool>,
    sink: Arc<dyn crate::flint::host::FlintOutputSink>,
}

fn register_background_flint_execution(
    state: &crate::background_commands::BackgroundCommandState,
    metadata: &ToolExecutionMetadata,
    flint_worker_execution: &mut Option<(
        String,
        crate::flint_host::FlintWorkerExecutionAuthority,
    )>,
) -> Result<BackgroundFlintRegistration, RunCommandError> {
    let (session_id, request_id) = required_background_owner(metadata)?;
    let (handle, cancel) = state
        .start(session_id.clone(), request_id.clone())
        .map_err(|error| {
            RunCommandError::AgentSubprocess(
                crate::agent_subprocess::AgentSubprocessError::Runtime(error),
            )
        })?;
    if let Some((_, authority)) = flint_worker_execution.as_mut() {
        authority.background_handle = Some(handle.clone());
    }
    let sink: Arc<dyn crate::flint::host::FlintOutputSink> = Arc::new(BackgroundFlintSink {
        state: state.clone(),
        handle: handle.clone(),
    });
    Ok(BackgroundFlintRegistration {
        handle,
        session_id,
        request_id,
        cancel,
        sink,
    })
}

async fn spawn_background_flint(
    app: &AppHandle,
    command_line: String,
    cwd: PathBuf,
    config_dir: PathBuf,
    proxy_env: Vec<(String, String)>,
    paths: CodeDwellerPaths,
    metadata: ToolExecutionMetadata,
    mut flint_worker_execution: Option<(
        String,
        crate::flint_host::FlintWorkerExecutionAuthority,
    )>,
) -> Result<Value, RunCommandError> {
    let state = app
        .try_state::<crate::background_commands::BackgroundCommandState>()
        .ok_or_else(|| {
            RunCommandError::AgentSubprocess(
                crate::agent_subprocess::AgentSubprocessError::Runtime(
                    "background command registry unavailable".to_string(),
                ),
            )
        })?
        .inner()
        .clone();
    let registration = register_background_flint_execution(
        &state,
        &metadata,
        &mut flint_worker_execution,
    )?;
    let handle = registration.handle;
    let session_id = registration.session_id;
    let request_id = registration.request_id;
    let mut cancel = registration.cancel;
    let sink = registration.sink;
    let flint_app = app.clone();
    let worker_handle = handle.clone();
    let worker_state = state.clone();
    let worker_command = command_line.clone();
    let worker_app = app.clone();
    let worker_paths = paths.clone();
    let worker_metadata = metadata.clone();
    let worker_session_id = session_id.clone();
    let flint_session_id = flint_worker_execution
        .as_ref()
        .map(|(run_session_id, _)| run_session_id.clone())
        .unwrap_or_else(|| session_id.clone());
    let worker_request_id = request_id.clone();
    tokio::spawn(async move {
        let join = tokio::task::spawn_blocking(move || {
            let host = if let Some((_, authority)) = flint_worker_execution {
                crate::flint_host::CodeDwellerFlintHost::new_with_worker_execution(
                    flint_app,
                    Some(flint_session_id),
                    authority,
                )
            } else {
                crate::flint_host::CodeDwellerFlintHost::new(
                    flint_app,
                    Some(flint_session_id),
                )
            };
            crate::flint::execute_with_output_sink(
                &worker_command,
                &cwd,
                &config_dir,
                &proxy_env,
                &host,
                Some(sink),
            )
        });
        tokio::pin!(join);
        tokio::select! {
            result = &mut join => {
                match result {
                    Ok(Ok(output)) => worker_state.finish(
                        &worker_handle,
                        if worker_state.is_cancel_requested(&worker_handle) {
                            crate::background_commands::BackgroundCommandStatus::Cancelled
                        } else if output.shell_exit_code == 0 {
                            crate::background_commands::BackgroundCommandStatus::Completed
                        } else {
                            crate::background_commands::BackgroundCommandStatus::Failed
                        },
                        Some(output.shell_exit_code),
                        output.native_exit_code.map(|code| code as i32),
                    ),
                    Ok(Err(error)) => {
                        worker_state.append_stderr(&worker_handle, error.to_string().as_bytes());
                        worker_state.finish(
                            &worker_handle,
                            crate::background_commands::BackgroundCommandStatus::Failed,
                            None,
                            None,
                        );
                    }
                    Err(error) => {
                        worker_state.append_stderr(&worker_handle, error.to_string().as_bytes());
                        worker_state.finish(
                            &worker_handle,
                            crate::background_commands::BackgroundCommandStatus::Failed,
                            None,
                            None,
                        );
                    }
                }
            }
            changed = cancel.changed() => {
                if changed.is_ok() && *cancel.borrow() {
                    let _ = (&mut join).await;
                    worker_state.finish(
                        &worker_handle,
                        crate::background_commands::BackgroundCommandStatus::Cancelled,
                        None,
                        None,
                    );
                }
            }
        }
        if let Ok(snapshot) = worker_state.snapshot(
            &worker_handle,
            0,
            &worker_session_id,
            &worker_request_id,
            None,
        ) {
            emit_background_terminal_event(
                &worker_app,
                &worker_paths,
                &worker_handle,
                &worker_metadata,
                snapshot,
            );
        }
    });
    Ok(json!({
        "background": true,
        "handle": handle,
        "jobId": handle,
        "sessionId": session_id,
        "requestId": request_id,
        "status": "running",
    }))
}

async fn stream_background_output<R: tokio::io::AsyncRead + Unpin>(
    mut stream: R,
    state: crate::background_commands::BackgroundCommandState,
    handle: String,
    stdout: bool,
) {
    use tokio::io::AsyncReadExt;
    let mut buffer = [0u8; 16 * 1024];
    loop {
        let read = match stream.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        if stdout {
            state.append_stdout(&handle, &buffer[..read]);
        } else {
            state.append_stderr(&handle, &buffer[..read]);
        }
    }
}

fn emit_background_terminal_event(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    handle: &str,
    metadata: &ToolExecutionMetadata,
    snapshot: crate::background_commands::BackgroundCommandSnapshot,
) {
    persist_background_job_attention(app, paths, metadata, &snapshot);
    let ok = snapshot.status == "completed";
    let status = match snapshot.status.as_str() {
        "cancelled" => "cancelled",
        "completed" => "success",
        _ => "failed",
    };
    let tool_call_id = metadata
        .tool_call_id
        .clone()
        .unwrap_or_else(|| format!("background:{handle}"));
    let origin = metadata_origin(metadata).as_str().to_string();
    let output = serde_json::to_value(snapshot).unwrap_or_else(|_| json!({
        "handle": handle,
        "status": status,
    }));
    let _ = emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::ToolExecuted,
            payload: json!({
                "toolName": "run_command",
                "toolCallId": tool_call_id,
                "background": true,
                "ok": ok,
                "origin": origin,
                "status": status,
                "timestamp": Local::now().to_rfc3339(),
                "contentRole": "tool",
                "requestId": metadata.request_id,
                "sessionId": metadata.session_id,
                "hostMessageId": metadata.host_message_id,
                "attemptId": metadata.attempt_id,
                "output": output,
            }),
        },
    );
    if !ok {
        emit_tool_run_status(
            app,
            paths,
            metadata.request_id.as_deref(),
            status,
            Some("background command reached a terminal non-success state"),
            Some(&tool_call_id),
        );
    }
}

/// Persist a single owner-scoped attention record for a terminal background
/// job, then enqueue one durable Workflow delivery for the owning session.
/// Polling never creates another record.
fn persist_background_job_attention(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    metadata: &ToolExecutionMetadata,
    snapshot: &crate::background_commands::BackgroundCommandSnapshot,
) {
    let Some(session_id) = metadata
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return;
    };
    let Some(request_id) = metadata
        .request_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return;
    };
    let (kind, title, steer_text) = match snapshot.status.as_str() {
        "completed" => (
            crate::session_attention::AttentionKind::WorkCompleted,
            "Background command completed",
            "A background command completed. Use read_command_job for its retained output.",
        ),
        "cancelled" => (
            crate::session_attention::AttentionKind::WorkWaiting,
            "Background command cancelled",
            "A background command was cancelled. Use read_command_job for its retained output.",
        ),
        _ => (
            crate::session_attention::AttentionKind::WorkFailed,
            "Background command failed",
            "A background command failed. Use read_command_job for its retained output.",
        ),
    };
    let attention = crate::session_attention::AttentionRecord {
        attention_id: format!("background-job:{}", snapshot.job_id),
        owner: OwnerIdentity {
            session_id: session_id.to_string(),
            project_id: None,
            request_id: Some(request_id.to_string()),
            run_id: Some(session_id.to_string()),
            subagent_id: metadata.agent_id.clone(),
            server_id: None,
            parent_session_id: None,
        },
        kind,
        title: title.to_string(),
        body_preview: format!("{title}. Job {}. Use read_command_job for retained output.", snapshot.job_id),
        target_panel: Some("agents".to_string()),
        created_at: snapshot
            .finished_at
            .clone()
            .unwrap_or_else(|| chrono::Utc::now().to_rfc3339()),
        read_at: None,
        resolved_at: None,
    };
    let Ok((record, created)) = crate::session_attention::append_attention_with_status(paths, attention) else {
        return;
    };
    if !created {
        return;
    }
    if let Err(error) = crate::session_attention::emit_session_attention_updated(app, &record) {
        eprintln!("[background-command] attention event failed: {error:?}");
    }
    // A background command finishing is a runtime fact for this session, and
    // it goes to the durable inbox like every other one.
    //
    // It used to push onto the owning request's volatile steer queue, which
    // meant the completion existed only for as long as that request did: if
    // the request ended before draining — the ordinary finalization race — the
    // notice was gone, with nothing durable behind it. The inbox keeps it
    // until a model has actually been shown it. The guarded wake is registered
    // on enqueue, and renderer terminal retirement re-drives it if the current
    // request had already crossed its final inbox boundary.
    let mut item = crate::session_inbox::new_item(
        crate::session_inbox::InputKind::Workflow,
        session_id,
        steer_text,
    );
    item.dedupe_key = Some(record.attention_id.clone());
    item.recipient = crate::session_inbox::InputRecipient {
        session_id: session_id.to_string(),
        agent_name: None,
    };
    if let Err(error) = crate::session_inbox::enqueue(paths, session_id, item) {
        eprintln!("[background-command] could not queue completion: {error:?}");
    } else {
        // Always register delivery demand. A request that exists at this exact
        // instant may already have crossed its final inbox boundary; treating
        // existence as ownership strands the completion when it exits next.
        // The guarded wake stands down while a real foreground owner remains,
        // and renderer terminal retirement re-drives it afterwards.
        crate::agent_runs::wake_for_unread_input(app, session_id);
    }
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

#[cfg(test)]
fn sanitized_tool_arguments(arguments: &BTreeMap<String, Value>) -> Value {
    let mut value = serde_json::to_value(arguments).unwrap_or_else(|_| json!({}));
    sanitize_json_value(&mut value);
    value
}

/// D5 (evidence-pipeline spec): `arguments` below pass through
/// `sanitize_json_value` while the sibling `commandRan` observation's
/// `command` passes through `sanitize_content` — never join the two records
/// by command string; use `toolCallId` (timestamp equality as legacy fallback).
/// Record *who* made a tool call on the persisted observation.
///
/// One task's observation log is written by more than one actor: the worker
/// sub-agent executing the work, and later anything reading the same run's
/// evidence with its own tools. Unstamped, the two trails interleave in one
/// JSONL file with nothing but timestamps to tell them apart — so any consumer
/// asking "what did the worker actually do?" is really reading "what did
/// anything do to this run", and a later reader's `list_directory` is
/// indistinguishable from the worker's.
#[cfg(test)]
pub(crate) fn stamp_observation_actor(observation: &mut Value, metadata: &ToolExecutionMetadata) {
    let Some(object) = observation.as_object_mut() else {
        return;
    };
    if let Some(agent_id) = metadata.agent_id.as_deref() {
        object.insert("actorAgentId".to_string(), json!(agent_id));
    }
}

#[cfg(test)]
fn evidence_view_from_output(output: &Value) -> Option<&Value> {
    output
        .get("evidenceView")
        .or_else(|| output.get("viewKind").map(|_| output))
}

/// Persist only the address and coverage boundary of an EvidenceView in the
/// task observation. The exact result remains in the durable evidence record;
/// this renderer/audit projection must never duplicate its source body.
#[cfg(test)]
fn compact_evidence_view_for_observation(view: &Value) -> Value {
    let mut compact = serde_json::Map::new();
    if let Some(view_kind) = view.get("viewKind") {
        compact.insert("viewKind".to_string(), view_kind.clone());
    }
    if let Some(source) = view.get("source").and_then(Value::as_str) {
        compact.insert(
            "source".to_string(),
            Value::String(cap_observation_text(source).0),
        );
    }
    if let Some(coverage) = view.get("coverage").and_then(Value::as_object) {
        let mut bounded = serde_json::Map::new();
        for key in [
            "sourceComplete",
            "selectionComplete",
            "sourceBytes",
            "returnedBytes",
            "startByte",
            "endByteExclusive",
            "totalLines",
            "startLine",
            "endLine",
            "totalTokens",
            "startToken",
            "endTokenExclusive",
        ] {
            if let Some(value) = coverage.get(key) {
                bounded.insert(key.to_string(), value.clone());
            }
        }
        for key in ["query", "nextCursor"] {
            if let Some(value) = coverage.get(key).and_then(Value::as_str) {
                bounded.insert(
                    key.to_string(),
                    Value::String(cap_observation_text(value).0),
                );
            }
        }
        compact.insert("coverage".to_string(), Value::Object(bounded));
    }
    Value::Object(compact)
}

#[cfg(test)]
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
    let evidence_view_compact = display_output
        .as_ref()
        .and_then(evidence_view_from_output)
        .map(compact_evidence_view_for_observation);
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
    if let (Some(evidence_view), Some(object)) = (evidence_view_compact, observation.as_object_mut()) {
        object.insert("evidenceView".to_string(), evidence_view);
    }
    observation
}

/// Compact projection of a `ToolCoverageResult` for the persisted observation:
/// the completeness flag plus a capped list of skips (path/reason/size only —
/// no payloads). Sized for JSONL, not display.
#[cfg(test)]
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

#[cfg(test)]
#[allow(dead_code)]
const CODE_ACTIVITY_TOOLS: &[(&str, &str)] = &[
    ("read_file", "read"),
    ("write_file", "write"),
    ("write_file_chunked", "write"),
    ("edit_file", "diff"),
    ("apply_patch", "diff"),
];

#[cfg(test)]
#[allow(dead_code)]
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


#[cfg(test)]
#[allow(dead_code)]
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

#[cfg(test)]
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
    if metadata.session_id.is_none() || coverage.complete {
        return;
    }
    let _ = emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::ToolCoverageIncomplete,
            payload: build_tool_coverage_incomplete_payload(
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

pub(crate) fn read_file_result(
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    let path = resolve_path(&string_arg(args, "path")?)?;
    // SEARCH-UNIFY-002: size and content both come through Flint's broker, so
    // read_file shares one containment path with every other file operation.
    let lowered = native_tool_lowering_enabled();
    let host = crate::flint::host::StandaloneHost::new();
    let file_size = if lowered {
        crate::flint::search::file_size(&host, &path).map_err(|error| error.message)?
    } else {
        fs::metadata(&path)
            .map_err(|error| format!("read metadata: {error}"))?
            .len()
    };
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
            size_bytes: Some(file_size),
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

        let mut result = json!({
            "path": path,
            "identity": identity,
            "content": "",
            "originalContentBytes": file_size,
            "originalContentChars": 0,
            "coverage": coverage,
        });
        let evidence = crate::tool_evidence::EvidenceView::omitted(
            evidence_reference(
                metadata,
                crate::tool_evidence::EvidenceSourceKind::Repository,
                Some(path.to_string_lossy().to_string()),
            ),
            "read_file",
            path.to_string_lossy().to_string(),
            crate::tool_evidence::EvidenceOmissionReason::Unavailable,
            crate::tool_evidence::EvidenceCoverage {
                source_complete: false,
                selection_complete: false,
                source_bytes: Some(file_size),
                returned_bytes: Some(0),
                ..Default::default()
            },
            None,
        )
        .with_content_type("application/octet-stream")
        .with_source_identity(crate::tool_evidence::EvidenceSourceIdentity {
            sha256: identity.sha256.clone(),
            byte_length: identity.byte_length,
            modified_at: identity.modified_at.clone(),
        });
        attach_evidence_view(&mut result, evidence);
        return Ok(result);
    }

    if file_size > MAX_READ_BYTES {
        let skip = ToolSkip {
            path: path.to_string_lossy().to_string(),
            reason: "File too large for read_file".to_string(),
            size_bytes: Some(file_size),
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

        let mut result = json!({
            "path": path,
            "identity": identity,
            "content": "",
            "originalContentBytes": file_size,
            "originalContentChars": 0,
            "coverage": coverage,
        });
        let next_request = crate::tool_evidence::bounded_next_request(
            "read_large_file_range",
            json!({"path": path, "startLine": 1, "endLine": 100}),
        );
        let evidence = crate::tool_evidence::EvidenceView::summary(
            evidence_reference(
                metadata,
                crate::tool_evidence::EvidenceSourceKind::Repository,
                Some(path.to_string_lossy().to_string()),
            ),
            "read_file",
            path.to_string_lossy().to_string(),
            format!("File is {file_size} bytes and exceeds the read_file limit; request a bounded range."),
            crate::tool_evidence::EvidenceCoverage {
                source_complete: false,
                selection_complete: false,
                source_bytes: Some(file_size),
                returned_bytes: Some(0),
                ..Default::default()
            },
            Some(next_request),
        )
        .with_content_type("text/plain")
        .with_source_identity(crate::tool_evidence::EvidenceSourceIdentity {
            sha256: identity.sha256.clone(),
            byte_length: identity.byte_length,
            modified_at: identity.modified_at.clone(),
        });
        attach_evidence_view(&mut result, evidence);
        return Ok(result);
    }

    let full = if lowered {
        crate::flint::search::read_text(&host, &path)
            .map_err(|error| error.message)?
            .0
    } else {
        fs::read_to_string(&path).map_err(|error| format!("read file: {error}"))?
    };
    let (content, truncation) = cap_read_file_content(&full);
    let total_lines = truncation.total_lines as u64;
    let coverage = if let Some(next_line) = truncation.next_line {
        // The continuation is computed rather than described: a truncation the
        // model has to work out how to resume is one it will resume by reading
        // the whole file again.
        let mut skips = vec![ToolSkip {
            path: path.to_string_lossy().to_string(),
            reason: format!(
                "read_file returns at most {MAX_READ_FILE_LINES} lines or {MAX_READ_FILE_BYTES} bytes; this file has more"
            ),
            size_bytes: Some(file_size),
            limit_bytes: Some(MAX_READ_FILE_BYTES as u64),
            actionable_next_tool: Some("read_file_range".to_string()),
            suggested_args: Some(json!({
                "path": path.to_string_lossy().to_string(),
                "startLine": next_line,
                "endLine": next_line + MAX_READ_FILE_LINES - 1,
            })),
        }];
        if let Some(skip) = shortened_line_continuation_skip(
            &path,
            file_size,
            truncation.shortened_lines,
            truncation.first_shortened_resume_byte,
        ) {
            skips.push(skip);
        }
        build_tool_coverage_result(
            true,
            false,
            Some(json!({ "startLine": 1, "endLine": next_line - 1 })),
            skips,
            Some("read_file output was capped; the rest of the file is unread, not absent"),
        )
    } else if truncation.shortened_lines > 0 {
        // Every line number was returned, but overlong lines were shortened in
        // place: the content differs from the source, so this is not complete
        // coverage even though there is no unread line to continue from.
        build_tool_coverage_result(
            true,
            false,
            None,
            shortened_line_continuation_skip(
                &path,
                file_size,
                truncation.shortened_lines,
                truncation.first_shortened_resume_byte,
            )
            .into_iter()
            .collect(),
            Some(
                "read_file output was shortened inside returned lines; continue from the supplied byte offset to recover omitted source",
            ),
        )
    } else {
        // The no-truncation arm is the only one allowed to claim complete
        // coverage; guard the struct contract that guarantees it.
        debug_assert!(!truncation.is_truncated());
        build_tool_coverage_result(true, true, None, Vec::new(), None)
    };
    let mut result = json!({
        "path": path,
        "identity": identity,
        "content": content,
        "originalContentBytes": file_size,
        "originalContentChars": content.chars().count(),
        "coverage": coverage,
    });
    // Evidence semantics mirror git_diff/read_file_range: only a read whose
    // returned content is the whole source may be Exact. An exact view that
    // covers neither the whole source nor a complete selection fails
    // validation, and the rejection drops the whole provenance envelope — so
    // every truncated read speaks the range contract instead of faking a
    // label. The two truncation modes are reported separately because they
    // mean different things: omitted whole lines are recoverable by ranged
    // read; shortened lines are characters no line-number continuation
    // addresses.
    let truncated_bytes = (truncation.omitted_bytes_in_lines
        + truncation.omitted_bytes_in_omitted_lines) as u64;
    let truncation_metadata = crate::tool_evidence::EvidenceTruncation {
        original_bytes: Some(file_size),
        returned_bytes: Some(content.len() as u64),
        omitted_bytes: Some(truncated_bytes),
        original_lines: Some(total_lines),
        returned_lines: None,
        omitted_lines: None,
        reason: Some(crate::tool_evidence::EvidenceOmissionReason::ResultBudget),
        ..Default::default()
    };
    let evidence = match truncation.next_line {
        Some(next_line) => {
            let returned_lines = next_line.saturating_sub(1) as u64;
            // The selection is complete only when every returned line was
            // returned whole; a shortened line inside the range means the
            // selection itself is partial even though its line numbers are
            // all present.
            let selection_complete = truncation.shortened_lines == 0;
            let coverage = crate::tool_evidence::EvidenceCoverage {
                source_complete: false,
                selection_complete,
                source_bytes: Some(file_size),
                returned_bytes: Some(content.len() as u64),
                total_lines: Some(total_lines),
                start_line: Some(1),
                end_line: Some(returned_lines),
                truncation: Some(crate::tool_evidence::EvidenceTruncation {
                    returned_lines: Some(returned_lines),
                    omitted_lines: Some(total_lines.saturating_sub(returned_lines)),
                    ..truncation_metadata
                }),
                ..Default::default()
            };
            let next_request = crate::tool_evidence::bounded_next_request(
                "read_file_range",
                json!({
                    "path": path.to_string_lossy(),
                    "startLine": next_line,
                    "endLine": next_line.saturating_add(MAX_READ_FILE_LINES).saturating_sub(1),
                }),
            );
            let mut view = crate::tool_evidence::EvidenceView::range(
                evidence_reference(
                    metadata,
                    crate::tool_evidence::EvidenceSourceKind::Repository,
                    Some(path.to_string_lossy().to_string()),
                ),
                "read_file",
                path.to_string_lossy().to_string(),
                Value::String(content.clone()),
                coverage,
                Some(next_request),
            );
            // A reviewer reads the summary before parsing coverage: the
            // source was incomplete, and the rest of the file is unread, not
            // absent. When returned lines were also shortened, say so — the
            // inline marker is visibility, not completeness.
            view.summary = Some(if selection_complete {
                format!(
                    "read_file returned lines 1-{returned_lines} of {total_lines}; the remainder is unread, not absent. Continue with read_file_range."
                )
            } else {
                format!(
                    "read_file returned lines 1-{returned_lines} of {total_lines}; {} returned line(s) were shortened in place (first at line {}) and the remainder is unread, not absent. Continue whole-line coverage with read_file_range; recover shortened-line bytes with the supplied read_large_file_range continuation.",
                    truncation.shortened_lines,
                    truncation.first_shortened_line.unwrap_or(1)
                )
            });
            view
        }
        None if truncation.shortened_lines > 0 => {
            // In-place shortening only: the whole line range is present, but
            // parts of returned lines are missing. There is no unread line to
            // continue from, so there is no line-position nextRequest — the
            // omitted characters are recovered by re-reading the marked lines
            // with read_file_range, which returns lines whole.
            let coverage = crate::tool_evidence::EvidenceCoverage {
                source_complete: false,
                selection_complete: false,
                source_bytes: Some(file_size),
                returned_bytes: Some(content.len() as u64),
                total_lines: Some(total_lines),
                start_line: Some(1),
                end_line: Some(total_lines),
                truncation: Some(crate::tool_evidence::EvidenceTruncation {
                    returned_lines: Some(total_lines),
                    omitted_lines: Some(0),
                    ..truncation_metadata
                }),
                ..Default::default()
            };
            let mut view = crate::tool_evidence::EvidenceView::range(
                evidence_reference(
                    metadata,
                    crate::tool_evidence::EvidenceSourceKind::Repository,
                    Some(path.to_string_lossy().to_string()),
                ),
                "read_file",
                path.to_string_lossy().to_string(),
                Value::String(content.clone()),
                coverage,
                None,
            );
            view.summary = Some(format!(
                "read_file returned all {total_lines} lines, but {} line(s) were shortened in place (first at line {}); the marked lines are not complete source. Recover omitted bytes with the supplied read_large_file_range continuation.",
                truncation.shortened_lines,
                truncation.first_shortened_line.unwrap_or(1)
            ));
            view
        }
        None => crate::tool_evidence::EvidenceView::exact(
            evidence_reference(
                metadata,
                crate::tool_evidence::EvidenceSourceKind::Repository,
                Some(path.to_string_lossy().to_string()),
            ),
            "read_file",
            path.to_string_lossy().to_string(),
            Value::String(content.clone()),
            crate::tool_evidence::EvidenceCoverage::complete(Some(file_size), Some(total_lines), None),
        ),
    }
    .with_content_type("text/plain")
    .with_source_identity(crate::tool_evidence::EvidenceSourceIdentity {
        sha256: identity.sha256.clone(),
        byte_length: identity.byte_length,
        modified_at: identity.modified_at.clone(),
    });
    attach_evidence_view(&mut result, evidence);
    if let Some(equivalent) = flint_equivalent("read_file", args) {
        result["flintEquivalent"] = json!(equivalent);
    }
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
    if crate::code_mode::current_edit_policy_for_session(&state, metadata.session_id.as_deref()) != crate::code_mode::EditPolicy::Staging {
        return;
    }
    let Some(path_text) = result.get("path").and_then(Value::as_str) else {
        return;
    };
    let Ok(Some(root)) = crate::code_mode::current_root(paths, &state, metadata.session_id.as_deref()) else {
        return;
    };
    let Ok(target) = crate::code_mode::path_inside_root(&root, path_text) else {
        return;
    };
    let Some(diff) = crate::code_mode::pending_diff_for_target(&state, &root, &target) else {
        return;
    };
    result["stagedNewerVersion"] = json!({
        "path": diff.path,
        "added": diff.added,
        "removed": diff.removed,
        "note": "A staged newer version exists. Disk is older until the diff is accepted or rejected."
    });
    // Round-trip through the typed envelope rather than poking the serialized
    // object: `with_annotation` is the only sanctioned way to attach a Code
    // Dweller note, and `validate` re-checks that the note did not land in a
    // source-derived field on the way back out.
    let Some(view_value) = result.get("evidenceView") else {
        return;
    };
    let Ok(view) = serde_json::from_value::<crate::tool_evidence::EvidenceView>(view_value.clone())
    else {
        return;
    };
    let annotated = view.with_annotation(json!({
        "kind": "stagedEdit",
        "path": diff.path,
        "added": diff.added,
        "removed": diff.removed,
        "message": "A staged newer version exists; disk content is older until the edit is accepted or rejected."
    }));
    if annotated.validate().is_err() {
        return;
    }
    if let Ok(reserialized) = serde_json::to_value(&annotated) {
        result["evidenceView"] = reserialized;
    }
}

fn read_file_range_result(
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    read_file_range_result_with_budget(
        paths,
        args,
        metadata,
        MAX_READ_FILE_BYTES,
        MAX_READ_FILE_LINES,
    )
}

fn read_file_range_result_with_budget(
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
    max_output_bytes: usize,
    max_output_lines: usize,
) -> Result<Value, String> {
    let path = resolve_path(&string_arg(args, "path")?)?;
    let start = number_arg(args, "startLine")?.max(1.0) as usize;
    let end = number_arg(args, "endLine")?.max(start as f64) as usize;

    let metadata_fs = fs::metadata(&path).map_err(|error| format!("read metadata: {error}"))?;
    let identity = streaming_file_identity(&path)?;
    let mut cache_args = args.clone();
    cache_args.insert("__resultBudgetBytes".to_string(), json!(max_output_bytes));
    cache_args.insert("__resultBudgetLines".to_string(), json!(max_output_lines));
    let key = file_cache_key("read_file_range", paths, &cache_args, &path, &identity, metadata, None);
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

    let requested_len = end - start + 1;
    let range_limit_hit = requested_len > MAX_RANGE_LINES;
    let bounded_end = start.saturating_add(requested_len.min(MAX_RANGE_LINES)).saturating_sub(1);
    let (lines, total_lines) = if native_tool_lowering_enabled() {
        let host = crate::flint::host::StandaloneHost::new();
        crate::flint::search::read_line_range(
            &host,
            &path,
            start,
            bounded_end,
            MAX_READ_FILE_LINE_CHARS,
        )
            .map_err(|error| error.message)?
    } else {
        direct_line_range_with_offsets(&path, start, bounded_end)?
    };
    let window = bound_text_window(
        lines,
        start,
        max_output_lines.min(MAX_READ_FILE_LINES),
        max_output_bytes.min(MAX_READ_FILE_BYTES),
    );
    let range_next = start.saturating_add(MAX_RANGE_LINES);
    let range_next_line = (range_limit_hit && total_lines >= range_next).then_some(range_next);
    let next_line = window.next_line.or(range_next_line);
    let shortened = window.shortened_lines > 0;
    let complete = next_line.is_none() && !shortened;
    let actual_end = window
        .returned_lines
        .checked_sub(1)
        .map(|offset| start.saturating_add(offset));

    let mut skips = Vec::new();
    if let Some(next_line) = next_line {
        skips.push(ToolSkip {
            path: path.to_string_lossy().to_string(),
            reason: format!(
                "Text range exceeded the bounded read window ({MAX_READ_FILE_BYTES} aggregate bytes, {MAX_READ_FILE_LINES} lines, {MAX_READ_FILE_LINE_CHARS} characters per line)"
            ),
            size_bytes: Some(metadata_fs.len()),
            limit_bytes: Some(max_output_bytes.min(MAX_READ_FILE_BYTES) as u64),
            actionable_next_tool: Some("read_file_range".to_string()),
            suggested_args: Some(json!({
                "path": path.to_string_lossy().to_string(),
                "startLine": next_line,
                "endLine": end,
            })),
        });
    }
    if let Some(resume_byte) = window.first_shortened_resume_byte {
        skips.push(ToolSkip {
            path: path.to_string_lossy().to_string(),
            reason: format!(
                "{} returned line(s) exceeded the {MAX_READ_FILE_LINE_CHARS}-character per-line limit and were shortened in place",
                window.shortened_lines
            ),
            size_bytes: Some(metadata_fs.len()),
            limit_bytes: None,
            actionable_next_tool: Some("read_large_file_range".to_string()),
            suggested_args: Some(json!({
                "path": path.to_string_lossy().to_string(),
                "startByte": resume_byte,
                "endByte": resume_byte.saturating_add(MAX_READ_FILE_BYTES as u64),
            })),
        });
    }
    let coverage = build_tool_coverage_result(
        true,
        complete,
        Some(json!({
            "startLine": start,
            "endLine": actual_end,
            "linesRead": window.returned_lines,
            "totalLines": total_lines,
        })),
        skips,
        (!complete).then_some("Text range was bounded; use the supplied continuation instead of treating the returned end as EOF"),
    );

    let selected_content = window.content;
    let mut result = json!({
        "path": path,
        "identity": identity,
        "startLine": start,
        "endLine": actual_end,
        "content": selected_content,
        "totalLines": total_lines,
        "coverage": coverage,
    });
    let next_request = next_line.map(|next_line| {
        crate::tool_evidence::bounded_next_request(
            "read_file_range",
            json!({"path": path, "startLine": next_line, "endLine": end}),
        )
    });
    let evidence = crate::tool_evidence::EvidenceView::range(
        evidence_reference(
            metadata,
            crate::tool_evidence::EvidenceSourceKind::Repository,
            Some(path.to_string_lossy().to_string()),
        ),
        "read_file_range",
        path.to_string_lossy().to_string(),
        Value::String(selected_content.clone()),
        crate::tool_evidence::EvidenceCoverage {
            source_complete: false,
            selection_complete: complete,
            source_bytes: Some(metadata_fs.len()),
            returned_bytes: Some(selected_content.len() as u64),
            total_lines: Some(total_lines as u64),
            start_line: Some(start as u64),
            end_line: actual_end.map(|line| line as u64),
            ..Default::default()
        },
        next_request,
    )
    .with_content_type("text/plain")
    .with_source_identity(crate::tool_evidence::EvidenceSourceIdentity {
        sha256: identity.sha256.clone(),
        byte_length: identity.byte_length,
        modified_at: identity.modified_at.clone(),
    });
    attach_evidence_view(&mut result, evidence);
    if let Some(equivalent) = flint_equivalent("read_file_range", args) {
        result["flintEquivalent"] = json!(equivalent);
    }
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

fn multi_range_read_result(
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
    let mut aggregate_content_bytes = 0usize;
    let mut aggregate_lines = 0usize;
    let mut continuation_ranges: Option<Vec<Value>> = None;

    for (index, range) in ranges.iter().enumerate() {
        if aggregate_content_bytes >= MAX_READ_FILE_BYTES || aggregate_lines >= MAX_READ_FILE_LINES {
            continuation_ranges = Some(ranges[index..].to_vec());
            break;
        }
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
        let remaining_bytes = MAX_READ_FILE_BYTES.saturating_sub(aggregate_content_bytes);
        let remaining_lines = MAX_READ_FILE_LINES.saturating_sub(aggregate_lines);
        match read_file_range_result_with_budget(
            paths,
            &range_args,
            metadata,
            remaining_bytes,
            remaining_lines,
        ) {
            Ok(result) => {
                let content_bytes = result
                    .get("content")
                    .and_then(Value::as_str)
                    .map(str::len)
                    .unwrap_or(0);
                let returned_lines = result
                    .get("coverage")
                    .and_then(|coverage| coverage.get("coverage"))
                    .and_then(|coverage| coverage.get("linesRead"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as usize;
                aggregate_content_bytes = aggregate_content_bytes.saturating_add(content_bytes);
                aggregate_lines = aggregate_lines.saturating_add(returned_lines);
                let next_line = result
                    .get("nextRequest")
                    .and_then(|request| request.get("arguments"))
                    .and_then(|arguments| arguments.get("startLine"))
                    .and_then(Value::as_u64);
                results.push(json!({"index": index, "path": path, "ok": true, "result": result}));

                if let Some(next_line) = next_line {
                    let mut remaining = Vec::with_capacity(ranges.len().saturating_sub(index));
                    let mut resumed = range.clone();
                    if let Some(resumed_object) = resumed.as_object_mut() {
                        resumed_object.insert("startLine".to_string(), json!(next_line));
                        resumed_object.remove("start_line");
                        resumed_object.insert("endLine".to_string(), json!(end));
                        resumed_object.remove("end_line");
                    }
                    remaining.push(resumed);
                    remaining.extend(ranges[index + 1..].iter().cloned());
                    continuation_ranges = Some(remaining);
                    break;
                }
            }
            Err(error) => results.push(json!({
                "index": index,
                "path": path,
                "ok": false,
                "error": crate::tool_loop::typed_error_payload(&error).unwrap_or_else(|| json!({"code":"read_failed","rawError":error,"retryable":true}))
            })),
        }
    }

    let truncated = continuation_ranges.is_some();
    let all_ok = results.iter().all(|result| result.get("ok") == Some(&Value::Bool(true)));
    let mut result = json!({
        "status": if all_ok && !truncated { "success" } else { "partial" },
        "results": results,
        "aggregateContentBytes": aggregate_content_bytes,
        "aggregateContentByteLimit": MAX_READ_FILE_BYTES,
        "aggregateLines": aggregate_lines,
        "aggregateLineLimit": MAX_READ_FILE_LINES,
        "truncated": truncated,
    });
    if let Some(continuation_ranges) = continuation_ranges {
        result["nextRequest"] = crate::tool_evidence::bounded_next_request(
            "multi_range_read",
            json!({"ranges": continuation_ranges}),
        );
    }
    Ok(result)
}

fn multi_range_read<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    let result = multi_range_read_result(paths, args, metadata)?;
    if let Some(results) = result.get("results").and_then(Value::as_array) {
        for item in results {
            let Some(nested) = item.get("result") else {
                continue;
            };
            if let Some(coverage) = result_coverage(nested) {
                emit_incomplete_coverage(app, paths, metadata, "multi_range_read", &coverage, true);
            }
        }
    }
    Ok(result)
}

fn context_search<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    context_search_impl(paths, args, metadata, |path, pattern| {
        let search_args = BTreeMap::from([
            ("path".to_string(), json!(path)),
            ("keyword".to_string(), json!(pattern)),
        ]);
        search_files(app, paths, &search_args, metadata)
    })
}

const MAX_CONTEXT_SEARCH_MATCHES: usize = 50;
const MAX_CONTEXT_SEARCH_QUERY_BYTES: usize = MAX_READ_FILE_BYTES;
const MAX_CONTEXT_SEARCH_QUERY_LINES: usize = MAX_READ_FILE_LINES;
const MAX_CONTEXT_SEARCH_AGGREGATE_BYTES: usize = MAX_READ_FILE_BYTES * 2;
const MAX_CONTEXT_SEARCH_AGGREGATE_LINES: usize = MAX_READ_FILE_LINES * 2;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ContextSearchUsage {
    bytes: usize,
    lines: usize,
}

fn context_search_entry_bytes(value: &Value) -> usize {
    serde_json::to_vec(value).map(|bytes| bytes.len()).unwrap_or(usize::MAX)
}

fn bound_nested_context_search_result(
    mut result: Value,
    max_bytes: usize,
    max_lines: usize,
) -> (Value, ContextSearchUsage, Option<usize>) {
    let Some(matches) = result.get_mut("matches").and_then(Value::as_array_mut) else {
        return (result, ContextSearchUsage::default(), None);
    };
    let original = std::mem::take(matches);
    let original_len = original.len();
    let mut kept = Vec::with_capacity(original_len);
    let mut usage = ContextSearchUsage::default();
    let mut first_omitted = None;
    for (index, entry) in original.into_iter().enumerate() {
        let entry_bytes = context_search_entry_bytes(&entry);
        if usage.lines >= max_lines || usage.bytes.saturating_add(entry_bytes) > max_bytes {
            first_omitted = Some(index);
            break;
        }
        usage.bytes = usage.bytes.saturating_add(entry_bytes);
        usage.lines += 1;
        kept.push(entry);
    }
    *matches = kept;
    if let Some(first_omitted) = first_omitted {
        result["contextSearchPresentation"] = json!({
            "complete": false,
            "firstOmittedMatchIndex": first_omitted,
            "omittedMatches": original_len.saturating_sub(first_omitted),
            "reason": "context_search presentation budget reached; additional nested search matches may exist",
        });
    }
    (result, usage, first_omitted)
}

fn context_search_impl<F>(
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
    mut directory_search: F,
) -> Result<Value, String>
where
    F: FnMut(&Path, &str) -> Result<Value, String>,
{
    let queries = args
        .get("queries")
        .and_then(Value::as_array)
        .ok_or_else(|| "context_search requires a queries array".to_string())?;
    if queries.is_empty() || queries.len() > 64 {
        return Err("context_search queries must contain between 1 and 64 entries".to_string());
    }
    let root = metadata_working_root(paths, metadata);
    let mut results = Vec::with_capacity(queries.len());
    let mut aggregate_usage = ContextSearchUsage::default();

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

        let remaining_bytes = MAX_CONTEXT_SEARCH_AGGREGATE_BYTES.saturating_sub(aggregate_usage.bytes);
        let remaining_lines = MAX_CONTEXT_SEARCH_AGGREGATE_LINES.saturating_sub(aggregate_usage.lines);
        if remaining_bytes == 0 || remaining_lines == 0 {
            results.push(json!({
                "index": index,
                "path": raw_path,
                "ok": true,
                "complete": false,
                "searched": false,
                "matches": [],
                "incomplete": {
                    "code": "aggregate_budget_exhausted",
                    "reason": "context_search aggregate evidence budget was exhausted before this query could be searched/presented",
                    "suggestedAction": "rerun context_search with this query alone or in a narrower batch",
                    "query": query,
                },
            }));
            continue;
        }
        let query_byte_limit = remaining_bytes.min(MAX_CONTEXT_SEARCH_QUERY_BYTES);
        let query_line_limit = remaining_lines.min(MAX_CONTEXT_SEARCH_QUERY_LINES);

        if path.is_file() {
            let identity = crate::tool_loop::file_identity(&path).map_err(|error| error.to_string())?;
            let cache_args = BTreeMap::from([
                ("path".to_string(), json!(path.to_string_lossy())),
                ("pattern".to_string(), json!(pattern)),
                ("contextLines".to_string(), json!(context)),
                ("boundedResultVersion".to_string(), json!(1)),
                ("maxEvidenceBytes".to_string(), json!(query_byte_limit)),
                ("maxEvidenceLines".to_string(), json!(query_line_limit)),
            ]);
            let cache_key =
                file_cache_key("context_search", paths, &cache_args, &path, &identity, metadata, None);
            if let Some((value, cache)) =
                crate::tool_loop::cache_lookup(&cache_key, &tool_loop_session_key(metadata))
            {
                crate::tool_loop::record_cache_hit(&tool_loop_session_key(metadata));
                let mut cached = value;
                cached["index"] = json!(index);
                aggregate_usage.bytes = aggregate_usage.bytes.saturating_add(
                    cached.get("evidenceBytes").and_then(Value::as_u64).unwrap_or(0) as usize,
                );
                aggregate_usage.lines = aggregate_usage.lines.saturating_add(
                    cached.get("evidenceLines").and_then(Value::as_u64).unwrap_or(0) as usize,
                );
                results.push(crate::tool_loop::value_with_cache_metadata(cached, cache));
                continue;
            }

            match fs::read_to_string(&path) {
                Ok(content) => {
                    let matcher = regex::Regex::new(pattern).ok();
                    let lines = content.lines().collect::<Vec<_>>();
                    let content_start = content.as_ptr() as usize;
                    let mut matches = Vec::new();
                    let mut usage = ContextSearchUsage::default();
                    let mut incomplete_reasons = Vec::new();
                    let mut next_match_line = None;

                    for (line_index, line) in lines.iter().enumerate() {
                        let matched = matcher
                            .as_ref()
                            .map(|regex| regex.is_match(line))
                            .unwrap_or_else(|| line.contains(pattern));
                        if !matched {
                            continue;
                        }
                        if matches.len() >= MAX_CONTEXT_SEARCH_MATCHES {
                            next_match_line = Some(line_index + 1);
                            incomplete_reasons.push(json!({
                                "code": "match_limit",
                                "reason": format!("Only {MAX_CONTEXT_SEARCH_MATCHES} matches are returned for one file query"),
                                "nextMatchLine": line_index + 1,
                                "suggestedAction": "narrow the pattern or read around nextMatchLine before narrowing further",
                            }));
                            break;
                        }

                        let start = line_index.saturating_sub(context);
                        let requested_end = (line_index + context + 1).min(lines.len());
                        let bounded_lines = lines[start..requested_end].iter().map(|source_line| {
                            let source_byte = (source_line.as_ptr() as usize).saturating_sub(content_start) as u64;
                            bounded_line_from_str(source_line, source_byte)
                        });
                        let window = bound_text_window(
                            bounded_lines,
                            start + 1,
                            MAX_READ_FILE_LINES,
                            MAX_READ_FILE_BYTES,
                        );
                        let returned_end = window
                            .returned_lines
                            .checked_sub(1)
                            .map(|offset| start + 1 + offset);
                        let match_complete = window.next_line.is_none() && window.shortened_lines == 0;
                        let mut match_result = json!({
                            "line": line_index + 1,
                            "startLine": start + 1,
                            "endLine": returned_end,
                            "content": window.content,
                            "complete": match_complete,
                        });
                        if !match_complete {
                            let mut continuations = Vec::new();
                            if let Some(next_line) = window.next_line {
                                continuations.push(json!({
                                    "tool": "read_file_range",
                                    "arguments": {
                                        "path": path.to_string_lossy(),
                                        "startLine": next_line,
                                        "endLine": requested_end,
                                    },
                                }));
                            }
                            if let Some(resume_byte) = window.first_shortened_resume_byte {
                                continuations.push(json!({
                                    "tool": "read_large_file_range",
                                    "arguments": {
                                        "path": path.to_string_lossy(),
                                        "startByte": resume_byte,
                                        "endByte": resume_byte.saturating_add(MAX_READ_FILE_BYTES as u64),
                                    },
                                }));
                            }
                            match_result["incomplete"] = json!({
                                "requestedEndLine": requested_end,
                                "nextLine": window.next_line,
                                "shortenedLines": window.shortened_lines,
                                "firstShortenedLine": window.first_shortened_line,
                                "omittedBytesInShortenedLines": window.omitted_bytes_in_lines,
                                "continuations": continuations,
                            });
                        }

                        let entry_bytes = context_search_entry_bytes(&match_result);
                        let entry_lines = window.returned_lines;
                        if usage.bytes.saturating_add(entry_bytes) > query_byte_limit
                            || usage.lines.saturating_add(entry_lines) > query_line_limit
                        {
                            next_match_line = Some(line_index + 1);
                            incomplete_reasons.push(json!({
                                "code": if query_byte_limit < MAX_CONTEXT_SEARCH_QUERY_BYTES || query_line_limit < MAX_CONTEXT_SEARCH_QUERY_LINES { "aggregate_budget" } else { "query_budget" },
                                "reason": "The next complete match window would exceed the remaining context_search evidence budget",
                                "nextMatchLine": line_index + 1,
                                "suggestedAction": "rerun this query alone, narrow the pattern, or read around nextMatchLine",
                            }));
                            break;
                        }
                        usage.bytes = usage.bytes.saturating_add(entry_bytes);
                        usage.lines = usage.lines.saturating_add(entry_lines);
                        if !match_complete {
                            incomplete_reasons.push(json!({
                                "code": "context_omitted",
                                "reason": "At least one returned match window omitted source text; use that match's structured continuation",
                                "line": line_index + 1,
                            }));
                        }
                        matches.push(match_result);
                    }

                    let complete = incomplete_reasons.is_empty();
                    let mut result = json!({
                        "index": index,
                        "path": path,
                        "ok": true,
                        "complete": complete,
                        "searched": true,
                        "identity": identity,
                        "matches": matches,
                        "evidenceBytes": usage.bytes,
                        "evidenceLines": usage.lines,
                        "limits": {
                            "matchLimit": MAX_CONTEXT_SEARCH_MATCHES,
                            "perMatchByteLimit": MAX_READ_FILE_BYTES,
                            "perLineCharacterLimit": MAX_READ_FILE_LINE_CHARS,
                            "queryByteLimit": query_byte_limit,
                            "queryLineLimit": query_line_limit,
                        },
                    });
                    if !complete {
                        result["incomplete"] = json!({
                            "reasons": incomplete_reasons,
                            "nextMatchLine": next_match_line,
                            "warning": "Omitted matches/context may exist; this result does not prove later matching evidence is absent",
                        });
                    }
                    let cache = crate::tool_loop::cache_store(&cache_key, &result, metadata.attempt_id.clone());
                    aggregate_usage.bytes = aggregate_usage.bytes.saturating_add(usage.bytes);
                    aggregate_usage.lines = aggregate_usage.lines.saturating_add(usage.lines);
                    results.push(crate::tool_loop::value_with_cache_metadata(result, cache));
                }
                Err(error) => results.push(json!({"index":index,"path":path,"ok":false,"error":{"code":"read_failed","rawError":error.to_string(),"retryable":true}})),
            }
        } else {
            match directory_search(&path, pattern) {
                Ok(result) => {
                    let search_complete = result
                        .get("coverage")
                        .and_then(|coverage| coverage.get("complete"))
                        .and_then(Value::as_bool)
                        .unwrap_or(true);
                    let (result, usage, presentation_omitted) = bound_nested_context_search_result(
                        result,
                        query_byte_limit,
                        query_line_limit,
                    );
                    let complete = search_complete && presentation_omitted.is_none();
                    aggregate_usage.bytes = aggregate_usage.bytes.saturating_add(usage.bytes);
                    aggregate_usage.lines = aggregate_usage.lines.saturating_add(usage.lines);
                    let mut wrapped = json!({
                        "index": index,
                        "path": raw_path,
                        "ok": true,
                        "complete": complete,
                        "searched": true,
                        "result": result,
                        "evidenceBytes": usage.bytes,
                        "evidenceLines": usage.lines,
                    });
                    if !complete {
                        wrapped["incomplete"] = json!({
                            "searchComplete": search_complete,
                            "presentationComplete": presentation_omitted.is_none(),
                            "firstOmittedMatchIndex": presentation_omitted,
                            "suggestedAction": "use nextCursor when the nested search supplies one, otherwise narrow path/pattern and rerun context_search",
                            "warning": "Omitted matches may exist; this result does not prove the pattern is absent",
                        });
                    }
                    results.push(wrapped);
                }
                Err(error) => results.push(json!({"index":index,"path":raw_path,"ok":false,"error":{"code":"search_failed","rawError":error,"retryable":true}})),
            }
        }
    }

    let complete = results.iter().all(|result| {
        result.get("ok") == Some(&Value::Bool(true))
            && result.get("complete").and_then(Value::as_bool).unwrap_or(true)
    });
    Ok(json!({
        "status": if complete { "success" } else { "partial" },
        "complete": complete,
        "evidenceBytes": aggregate_usage.bytes,
        "evidenceLines": aggregate_usage.lines,
        "limits": {
            "perMatchByteLimit": MAX_READ_FILE_BYTES,
            "perLineCharacterLimit": MAX_READ_FILE_LINE_CHARS,
            "perQueryByteLimit": MAX_CONTEXT_SEARCH_QUERY_BYTES,
            "perQueryLineLimit": MAX_CONTEXT_SEARCH_QUERY_LINES,
            "aggregateByteLimit": MAX_CONTEXT_SEARCH_AGGREGATE_BYTES,
            "aggregateLineLimit": MAX_CONTEXT_SEARCH_AGGREGATE_LINES,
        },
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
    let tool_name = if chunked { "write_file_chunked" } else { "write_file" };
    let source_session = tool_execution_source_session(metadata);
    let path = crate::tool_loop::resolve_for_mutation_with(
        &root,
        &raw_path,
        &crate::tool_loop::MutationGateContext {
            tool_name,
            source_session: &source_session,
            authorization: metadata.outside_path_authorization.as_ref(),
            allow_additional_writable_roots:
                additional_writable_roots_allowed_for_mutation(paths, metadata)?,
        },
    )
        .map_err(|error| error.to_string())?;
    let content = string_arg(args, "content")?;
    let expected_base = args
        .get("expectedBase")
        .or_else(|| args.get("expected_base"))
        .cloned()
        .map(serde_json::from_value::<crate::tool_loop::FileBaseIdentity>)
        .transpose()
        .map_err(|error| format!("invalid expectedBase: {error}"))?;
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
    let operation = if chunked {
        format!("{tool_name}:{}", mode.as_deref().unwrap_or("unknown"))
    } else {
        tool_name.to_string()
    };
    let provenance = mediated_write_provenance_context(paths, tool_name, operation, metadata)?;
    let transaction_store = paths.cache.join("tool-loop").join("transactions");
    let commit = crate::tool_loop::commit_file_bytes_with_hook(
        &transaction_store,
        &path,
        replacement,
        expected_base.as_ref(),
        |evidence| persist_mediated_write_provenance(paths, provenance.as_ref(), evidence),
    )
    .map_err(|error| error.to_string())?;
    let validation_bookkeeping_error = crate::tool_loop::invalidate_validation_after_mutation(
        paths,
        &root,
        tool_name,
    )
    .err();
    let new_content = fs::read_to_string(&path).unwrap_or_else(|_| content.clone());
    let semantics = crate::tool_semantics::file_edit_view(
        &path.to_string_lossy(),
        old_content.as_deref(),
        &new_content,
    );
    let mut output = json!({
        "path": path,
        // Whether this call brought the file into existence, rather than
        // changing one that was already there. A produced artifact and an edit
        // to work in progress are different events, and only the caller can
        // tell them apart from here.
        "created": old_content.is_none(),
        "transactionId": commit.transaction_id,
        "bytesWritten": content.len(),
        "before": commit.before,
        "after": commit.after,
        "lineEnding": crate::tool_loop::detect_line_ending(&new_content),
        crate::tool_semantics::SEMANTICS_RESULT_KEY: semantics,
    });
    if let Some(error) = validation_bookkeeping_error {
        attach_validation_bookkeeping_warning(&mut output, &error);
    }
    Ok(output)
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
    let provenance = mediated_write_provenance_context(
        paths,
        "edit_file",
        "edit_file".to_string(),
        metadata,
    )?;
    let source_session = tool_execution_source_session(metadata);
    let transaction_store = paths.cache.join("tool-loop").join("transactions");
    let commit = crate::tool_loop::apply_file_patches_with_hook(
        &root,
        &transaction_store,
        vec![patch],
        crate::tool_loop::MutationGateContext {
            tool_name: "edit_file",
            source_session: &source_session,
            authorization: metadata.outside_path_authorization.as_ref(),
            allow_additional_writable_roots:
                additional_writable_roots_allowed_for_mutation(paths, metadata)?,
        },
        |evidence| persist_mediated_write_provenance(paths, provenance.as_ref(), evidence),
    )
    .map_err(|error| error.to_string())?;
    let validation_bookkeeping_error = crate::tool_loop::invalidate_validation_after_mutation(
        paths,
        &root,
        "edit_file",
    )
    .err();
    let result = commit.files.into_iter().next().expect("one prepared edit result");
    let updated = fs::read_to_string(&path).map_err(|e| format!("read updated file: {e}"))?;
    let semantics = crate::tool_semantics::file_edit_view(
        &path.to_string_lossy(),
        Some(&content),
        &updated,
    );
    let mut output = json!({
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
    });
    if let Some(error) = validation_bookkeeping_error {
        attach_validation_bookkeeping_warning(&mut output, &error);
    }
    Ok(output)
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
    let provenance = mediated_write_provenance_context(
        paths,
        "apply_patch",
        "apply_patch".to_string(),
        metadata,
    )?;
    let source_session = tool_execution_source_session(metadata);
    let transaction_store = paths.cache.join("tool-loop").join("transactions");
    let commit = crate::tool_loop::apply_file_patches_with_hook(
        &root,
        &transaction_store,
        patches,
        crate::tool_loop::MutationGateContext {
            tool_name: "apply_patch",
            source_session: &source_session,
            authorization: metadata.outside_path_authorization.as_ref(),
            allow_additional_writable_roots:
                additional_writable_roots_allowed_for_mutation(paths, metadata)?,
        },
        |evidence| persist_mediated_write_provenance(paths, provenance.as_ref(), evidence),
    )
    .map_err(|error| error.to_string())?;
    let validation_bookkeeping_error =
        crate::tool_loop::invalidate_validation_after_mutation(paths, &root, "apply_patch").err();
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
    if let Some(error) = validation_bookkeeping_error {
        attach_validation_bookkeeping_warning(&mut output, &error);
    }
    Ok(output)
}

/// Binding invariant (mutation truthfulness): if the durable mutation
/// happened, the tool result must never report the mutation as failed because
/// SECONDARY validation bookkeeping failed afterward. The committed result
/// stays successful; the bookkeeping failure is surfaced as a model-visible
/// warning, and the prior validation evidence is never claimed current.
fn attach_validation_bookkeeping_warning(
    output: &mut Value,
    error: &crate::tool_loop::ToolLoopError,
) {
    if let Some(object) = output.as_object_mut() {
        object.insert(
            "validationBookkeeping".to_string(),
            json!({
                "stale": true,
                "warning": "The mutation was committed successfully, but post-mutation validation bookkeeping failed. Treat all prior validation evidence for this workspace as stale/unknown; do not assume any earlier validation pass is still current.",
                "rawError": error.to_string(),
            }),
        );
    }
}

async fn validate_project_tool(
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    // Validation spawns repository-controlled programs. Like run_command, it
    // therefore requires an authoritative execution owner before validation
    // planning/cache lookup can ever reach a subprocess path.
    let execution_owner = execution_owner_session_id(metadata)?;
    crate::worker_execution::check_worker_command_allowed(paths, &execution_owner)?;
    let request = serde_json::from_value::<crate::tool_loop::ValidateProjectRequest>(
        serde_json::to_value(args).unwrap_or(Value::Null),
    )
    .map_err(|error| format!("invalid validate_project request: {error}"))?;
    crate::tool_loop::validate_project(
        paths,
        &metadata_working_root(paths, metadata),
        request,
        &execution_owner,
        metadata.attempt_id.clone(),
    )
    .await
    .map_err(|error| error.to_string())
}

/// What one `read_file` may return.
///
/// `MAX_READ_BYTES` (1 MB) refuses a file outright, which is a cliff: it fires
/// at roughly 250k tokens against a 258k usable window, so every read below it
/// looked equally safe and a 279 KB source file quietly cost 71k tokens. These
/// are the slope. A capped read is bounded at about 12k tokens, so twenty of
/// them still fit where one unbounded read did not.
///
/// The long-line cap matters separately: a minified bundle or an embedded data
/// URI is a handful of lines and megabytes of content, so a line count alone
/// bounds nothing.
const MAX_READ_FILE_LINES: usize = 2_000;
const MAX_READ_FILE_BYTES: usize = 50_000;
const MAX_READ_FILE_LINE_CHARS: usize = 2_000;

/// One authoritative model-facing text window. It admits whole line entries
/// until the shared line/byte ceilings are reached and shortens overlong lines
/// in place with the established visible marker.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BoundedTextWindow {
    content: String,
    returned_lines: usize,
    next_line: Option<usize>,
    next_source_byte: Option<u64>,
    shortened_lines: usize,
    first_shortened_line: Option<usize>,
    first_shortened_resume_byte: Option<u64>,
    omitted_bytes_in_lines: usize,
}

fn bounded_line_from_str(line: &str, source_byte: u64) -> crate::flint::search::BoundedLine {
    if line.chars().count() > MAX_READ_FILE_LINE_CHARS {
        let kept: String = line.chars().take(MAX_READ_FILE_LINE_CHARS).collect();
        crate::flint::search::BoundedLine(
            kept.clone(),
            source_byte,
            Some(source_byte.saturating_add(kept.len() as u64)),
            line.len().saturating_sub(kept.len()),
        )
    } else {
        crate::flint::search::BoundedLine(line.to_string(), source_byte, None, 0)
    }
}

fn bound_text_window<I>(
    lines: I,
    start_line: usize,
    max_lines: usize,
    max_bytes: usize,
) -> BoundedTextWindow
where
    I: IntoIterator<Item = crate::flint::search::BoundedLine>,
{
    let mut content = String::new();
    let mut returned_lines = 0usize;
    let mut shortened_lines = 0usize;
    let mut first_shortened_line = None;
    let mut first_shortened_resume_byte = None;
    let mut omitted_bytes_in_lines = 0usize;
    let mut next_line = None;
    let mut next_source_byte = None;

    for (
        offset,
        crate::flint::search::BoundedLine(
            line,
            source_byte,
            shortened_resume_byte,
            omitted_bytes,
        ),
    ) in lines.into_iter().enumerate()
    {
        let line_number = start_line + offset;
        if returned_lines >= max_lines {
            next_line = Some(line_number);
            next_source_byte = Some(source_byte);
            break;
        }

        let rendered = if shortened_resume_byte.is_some() {
            format!("{line}… [line truncated at {MAX_READ_FILE_LINE_CHARS} characters]")
        } else {
            line.clone()
        };
        let separator_bytes = usize::from(!content.is_empty());
        if content.len().saturating_add(separator_bytes).saturating_add(rendered.len()) > max_bytes {
            next_line = Some(line_number);
            next_source_byte = Some(source_byte);
            break;
        }

        if !content.is_empty() {
            content.push('\n');
        }
        content.push_str(&rendered);
        returned_lines += 1;
        if let Some(resume_byte) = shortened_resume_byte {
            shortened_lines += 1;
            omitted_bytes_in_lines += omitted_bytes;
            if first_shortened_line.is_none() {
                first_shortened_line = Some(line_number);
                first_shortened_resume_byte = Some(resume_byte);
            }
        }
    }

    BoundedTextWindow {
        content,
        returned_lines,
        next_line,
        next_source_byte,
        shortened_lines,
        first_shortened_line,
        first_shortened_resume_byte,
        omitted_bytes_in_lines,
    }
}

fn direct_line_range_with_offsets(
    path: &Path,
    start: usize,
    end: usize,
) -> Result<(Vec<crate::flint::search::BoundedLine>, usize), String> {
    let file = fs::File::open(path).map_err(|error| format!("read file: {error}"))?;
    let mut reader = std::io::BufReader::new(file);
    crate::flint::search::read_line_range_from_reader(
        &mut reader,
        start,
        end,
        MAX_READ_FILE_LINE_CHARS,
    )
    .map_err(|error| format!("read file: {error}"))
}

/// Structured truncation state for one capped `read_file` call. Distinguishes
/// whole omitted lines from shortened returned lines so continuation stays exact.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CappedReadTruncation {
    /// 1-based line number of the first line NOT returned, when whole later
    /// lines were omitted (MAX_READ_FILE_LINES / MAX_READ_FILE_BYTES). `None`
    /// when every line was returned.
    next_line: Option<usize>,
    /// How many of the returned lines were shortened in place because a
    /// single line exceeded MAX_READ_FILE_LINE_CHARS.
    shortened_lines: usize,
    /// 1-based number of the first shortened line, for reviewer-facing text.
    first_shortened_line: Option<usize>,
    /// Byte offset where the first shortened line can resume through the
    /// explicit byte-range reader.
    first_shortened_resume_byte: Option<u64>,
    /// Exact source bytes omitted inside returned lines by in-place
    /// shortening (original line bytes minus kept bytes; the inline marker is
    /// annotation, not source, and is excluded).
    omitted_bytes_in_lines: usize,
    /// Exact source bytes belonging to whole lines that were never returned
    /// (0 when `next_line` is None).
    omitted_bytes_in_omitted_lines: usize,
    /// Total lines in the source (matches `full.lines().count()`).
    total_lines: usize,
}

fn shortened_line_continuation_skip(
    path: &Path,
    file_size: u64,
    shortened_lines: usize,
    resume_byte: Option<u64>,
) -> Option<ToolSkip> {
    let resume_byte = resume_byte?;
    Some(ToolSkip {
        path: path.to_string_lossy().to_string(),
        reason: format!(
            "{shortened_lines} returned line(s) exceeded the {MAX_READ_FILE_LINE_CHARS}-character per-line limit and were shortened in place"
        ),
        size_bytes: Some(file_size),
        limit_bytes: None,
        actionable_next_tool: Some("read_large_file_range".to_string()),
        suggested_args: Some(json!({
            "path": path.to_string_lossy().to_string(),
            "startByte": resume_byte,
            "endByte": resume_byte.saturating_add(MAX_READ_FILE_BYTES as u64),
        })),
    })
}

impl CappedReadTruncation {
    fn none(total_lines: usize) -> Self {
        Self {
            next_line: None,
            shortened_lines: 0,
            first_shortened_line: None,
            first_shortened_resume_byte: None,
            omitted_bytes_in_lines: 0,
            omitted_bytes_in_omitted_lines: 0,
            total_lines,
        }
    }

    /// True when ANY part of the source failed to reach the returned content —
    /// whole omitted lines OR shortened returned lines. Only a false here may
    /// claim complete coverage.
    fn is_truncated(&self) -> bool {
        self.next_line.is_some() || self.shortened_lines > 0
    }
}

fn cap_read_file_content(full: &str) -> (String, CappedReadTruncation) {
    // Byte-exact when nothing needs capping. Rebuilding from `lines()` drops the
    // distinction between a file that ends in a newline and one that does not,
    // and `read_file` is a round-trip identity for the edit tools — a body that
    // gains a byte is a body that fails its own base check.
    let total_lines = full.lines().count();
    if full.len() <= MAX_READ_FILE_BYTES
        && total_lines <= MAX_READ_FILE_LINES
        && full
            .lines()
            .all(|line| line.chars().count() <= MAX_READ_FILE_LINE_CHARS)
    {
        return (full.to_string(), CappedReadTruncation::none(total_lines));
    }

    let mut source_offset = 0usize;
    let mut lines = Vec::with_capacity(total_lines);
    for line in full.lines() {
        let line_start = source_offset;
        lines.push(bounded_line_from_str(line, line_start as u64));
        source_offset += line.len();
        let rest = &full[source_offset..];
        if rest.starts_with("\r\n") {
            source_offset += 2;
        } else if rest.starts_with('\n') {
            source_offset += 1;
        }
    }
    let window = bound_text_window(lines, 1, MAX_READ_FILE_LINES, MAX_READ_FILE_BYTES);
    let omitted_bytes_in_omitted_lines = window
        .next_source_byte
        .map(|offset| full.len().saturating_sub(offset as usize))
        .unwrap_or(0);
    (
        window.content,
        CappedReadTruncation {
            next_line: window.next_line,
            shortened_lines: window.shortened_lines,
            first_shortened_line: window.first_shortened_line,
            first_shortened_resume_byte: window.first_shortened_resume_byte,
            omitted_bytes_in_lines: window.omitted_bytes_in_lines,
            omitted_bytes_in_omitted_lines,
            total_lines,
        },
    )
}

/// A listing entry the model can size up before it commits to reading.
///
/// `read_file`'s own guidance is "use when the whole file is genuinely needed,
/// the file is small enough" — and nothing told the agent how big anything was.
/// Listings returned name and isDirectory; search returned a path and a
/// 240-character preview; the only place a byte count appeared was inside the
/// rejection you get *after* spending the read. So the size judgement the
/// instruction asks for was one the tools made impossible, and the agent
/// guessed: across one day, 82 whole-file reads against 103 ranged ones.
///
/// A wrong guess is not a small cost. `read_file` refuses only above 1 MB,
/// which is roughly 250k tokens against a 258k usable window — so a legal read
/// can take 97% of the context, and a 279 KB source file quietly takes 71k.
///
/// One `metadata` call per entry, bounded by the same 200-entry cap the listing
/// already has.
fn sized_entry(parent: &Path, name: &str, is_dir: bool) -> Value {
    let mut entry = json!({ "name": name, "isDirectory": is_dir });
    if !is_dir {
        if let Ok(size) = fs::metadata(parent.join(name)).map(|metadata| metadata.len()) {
            entry["sizeBytes"] = json!(size);
        }
    }
    entry
}

fn list_directory(args: &BTreeMap<String, Value>) -> Result<Value, String> {
    let path = resolve_path(&string_arg(args, "path")?)?;
    let entries = if native_tool_lowering_enabled() {
        // Lowered: one broker, one containment path, and sorted output where
        // the direct call returned filesystem order.
        let host = crate::flint::host::StandaloneHost::new();
        let excluded: Vec<String> = IGNORED_DIRECTORY_NAMES
            .iter()
            .map(|name| (*name).to_string())
            .collect();
        crate::flint::search::list_directory(&host, &path, &excluded, 200)
            .map_err(|error| error.message)?
            .into_iter()
            .map(|(name, is_dir)| sized_entry(&path, &name, is_dir))
            .collect::<Vec<_>>()
    } else {
        fs::read_dir(&path)
            .map_err(|error| format!("read dir: {error}"))?
            .filter_map(Result::ok)
            .filter(|entry| {
                !entry.file_type().map(|t| t.is_dir()).unwrap_or(false)
                    || !ignored_directory_name(&entry.file_name().to_string_lossy())
            })
            .take(200)
            .map(|entry| {
                sized_entry(
                    &path,
                    &entry.file_name().to_string_lossy(),
                    entry.file_type().map(|t| t.is_dir()).unwrap_or(false),
                )
            })
            .collect::<Vec<_>>()
    };
    let mut result = json!({ "path": path, "entries": entries });
    if let Some(equivalent) = flint_equivalent("list_directory", args) {
        result["flintEquivalent"] = json!(equivalent);
    }
    Ok(result)
}

/// SEARCH-UNIFY-002 kill switch. Lowering routes the native file tools through
/// Flint's I/O broker instead of calling the filesystem directly. It is on by
/// default; `CODE_DWELLER_NATIVE_TOOL_LOWERING=0` restores the direct path
/// without a rebuild, because changing the execution path of the application's
/// most-used tools deserves a way back that does not require one.
fn native_tool_lowering_enabled() -> bool {
    !matches!(
        std::env::var("CODE_DWELLER_NATIVE_TOOL_LOWERING")
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str(),
        "0" | "off" | "false"
    )
}

/// The Flint command a lowered tool call is equivalent to. Returned on the
/// result so the model learns the canonical shell form of what it just did:
/// the redirect layer used to say "don't use the shell, use this tool", which
/// blocks; this teaches, which converges.
fn flint_equivalent(tool: &str, args: &BTreeMap<String, Value>) -> Option<String> {
    // A single Flint command cannot preserve multi_range_read's per-range
    // labels, independent paths, and partial-success result semantics.
    if tool == "multi_range_read" {
        return None;
    }
    let path = args.get("path").and_then(Value::as_str)?;
    Some(match tool {
        "list_directory" => format!("ls -la {path}"),
        "read_file" => format!("cat {path}"),
        "read_file_range" => {
            let start = args.get("startLine").and_then(Value::as_f64).unwrap_or(1.0) as usize;
            let end = args.get("endLine").and_then(Value::as_f64).unwrap_or(1.0) as usize;
            format!("sed -n '{start},{end}p' {path}")
        }
        "read_around_match" => {
            let line = args.get("line").and_then(Value::as_f64)? as usize;
            let before = args.get("before").and_then(Value::as_f64).unwrap_or(0.0) as usize;
            let after = args.get("after").and_then(Value::as_f64).unwrap_or(0.0) as usize;
            let start = line.saturating_sub(before).max(1);
            let end = line.saturating_add(after);
            format!("sed -n '{start},{end}p' {path}")
        }
        "search_files" => {
            let keyword = args.get("keyword").and_then(Value::as_str).unwrap_or("");
            format!("grep -rn '{keyword}' {path}")
        }
        _ => return None,
    })
}

fn ignored_directory_name(name: &str) -> bool {
    IGNORED_DIRECTORY_NAMES.contains(&name)
}

const SEARCH_FILES_REPRESENTATIVE_CURSOR_PREFIX: &str = "sfair1:";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchFilesRepresentativeAfter {
    offset: usize,
    rank: String,
    path: String,
    line: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchFilesRepresentativeCursor {
    segment_start: Option<String>,
    after: Option<SearchFilesRepresentativeAfter>,
}

fn decode_search_files_representative_cursor(
    raw: &str,
) -> Result<Option<SearchFilesRepresentativeCursor>, String> {
    let Some(encoded) = raw.strip_prefix(SEARCH_FILES_REPRESENTATIVE_CURSOR_PREFIX) else {
        return Ok(None);
    };
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(encoded)
        .map_err(|error| format!("invalid_cursor: malformed search_files representative cursor: {error}"))?;
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|error| format!("invalid_cursor: malformed search_files representative cursor: {error}"))
}

fn encode_search_files_representative_cursor(
    segment_start: Option<&crate::flint::search::SearchCursor>,
    after: Option<&crate::flint::search::FairSearchCursor>,
) -> Result<String, String> {
    use base64::Engine as _;
    let state = SearchFilesRepresentativeCursor {
        segment_start: segment_start.map(crate::flint::search::SearchCursor::encode),
        after: after.map(|cursor| SearchFilesRepresentativeAfter {
            offset: cursor.offset,
            rank: cursor.rank.to_string(),
            path: cursor.path.clone(),
            line: cursor.line,
        }),
    };
    let bytes = serde_json::to_vec(&state)
        .map_err(|error| format!("search_files cursor encoding failed: {error}"))?;
    Ok(format!(
        "{SEARCH_FILES_REPRESENTATIVE_CURSOR_PREFIX}{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    ))
}

const SEARCH_FILES_PATH_REPRESENTATIVE_CURSOR_PREFIX: &str = "sfpath1:";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchFilesPathRepresentativeCursor {
    segment_start: Option<String>,
    offset: usize,
}

fn decode_search_files_path_representative_cursor(
    raw: &str,
) -> Result<Option<SearchFilesPathRepresentativeCursor>, String> {
    let Some(encoded) = raw.strip_prefix(SEARCH_FILES_PATH_REPRESENTATIVE_CURSOR_PREFIX) else {
        return Ok(None);
    };
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(encoded)
        .map_err(|error| format!("invalid_cursor: malformed search_files paths cursor: {error}"))?;
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|error| format!("invalid_cursor: malformed search_files paths cursor: {error}"))
}

fn encode_search_files_path_representative_cursor(
    segment_start: Option<&crate::flint::search::SearchCursor>,
    offset: usize,
) -> Result<String, String> {
    use base64::Engine as _;
    let state = SearchFilesPathRepresentativeCursor {
        segment_start: segment_start.map(crate::flint::search::SearchCursor::encode),
        offset,
    };
    let bytes = serde_json::to_vec(&state)
        .map_err(|error| format!("search_files paths cursor encoding failed: {error}"))?;
    Ok(format!(
        "{SEARCH_FILES_PATH_REPRESENTATIVE_CURSOR_PREFIX}{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    ))
}

fn search_files_path_branch(root_display: &str, target_display: &str) -> String {
    let root = root_display.replace('\\', "/");
    let target = target_display.replace('\\', "/");
    let root = root.trim_end_matches('/');
    let relative = target
        .strip_prefix(root)
        .unwrap_or(&target)
        .trim_start_matches('/');
    relative
        .split('/')
        .next()
        .filter(|component| !component.is_empty())
        .unwrap_or(&target)
        .to_string()
}

fn representative_path_indices(
    root_display: &str,
    candidates: &[(String, Vec<usize>)],
) -> Vec<usize> {
    let mut branches = BTreeMap::<String, Vec<usize>>::new();
    for (index, (path, _)) in candidates.iter().enumerate() {
        branches
            .entry(search_files_path_branch(root_display, path))
            .or_default()
            .push(index);
    }
    let rounds = branches.values().map(Vec::len).max().unwrap_or(0);
    let mut ordered = Vec::with_capacity(candidates.len());
    for round in 0..rounds {
        for branch in branches.values() {
            if let Some(index) = branch.get(round) {
                ordered.push(*index);
            }
        }
    }
    ordered
}

/// SEARCH-UNIFY-001: `search_files` runs on Flint's matcher.
///
/// It previously had its own walk, which loaded each file whole (so anything
/// over 1 MB went unsearched) and matched with `str::contains` while the tool
/// description promised regex. Both produced empty results indistinguishable
/// from a true absence — measured across all execution logs, 761 searches
/// answered "nothing found" from a walk that had not finished.
///
/// The observable contract is unchanged: same arguments, same JSON shape. What
/// changes is that the answers are now true.
fn search_files_result(
    _paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    _metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    let raw_path = string_arg(args, "path")?;
    let root = resolve_path(&raw_path)?;
    let keyword = string_arg(args, "keyword")?;
    let literal = args
        .get("literal")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mode = match args.get("mode").and_then(Value::as_str).unwrap_or("matches") {
        "matches" => crate::flint::search::SearchMode::Matches,
        "count" => crate::flint::search::SearchMode::Count,
        "paths" => crate::flint::search::SearchMode::Paths,
        other => {
            return Err(format!(
                "invalid_mode: {other:?}. Use \"matches\" (default), \"count\", or \"paths\"."
            ))
        }
    };

    // An uncompilable pattern is an error, never a silent downgrade to
    // substring matching: the model must know its pattern was not used.
    let pattern = crate::flint::search::compile(&keyword, literal, false).map_err(|error| {
        format!(
            "invalid_pattern: {error}. Fix the expression, or pass literal: true to match this text verbatim."
        )
    })?;

    // The pure-std host: this is a read inside an already-resolved root, and
    // a drift tripwire asserts its containment semantics match `path_safety`.
    let host = crate::flint::host::StandaloneHost::new();
    let caps = crate::flint::search::SearchCaps {
        max_matches: 100,
        match_cap_is_presentation_only: true,
        max_files: MAX_SEARCH_FILES_SCANNED,
        max_bytes: MAX_SEARCH_BYTES_WALKED,
    };
    let excluded: Vec<String> = IGNORED_DIRECTORY_NAMES
        .iter()
        .map(|name| (*name).to_string())
        .collect();
    let display = root.to_string_lossy().to_string();
    // A placeholder on a first call is not a corrupted resume token; see
    // `interpret_cursor`. Refusing the former burned two calls in the first
    // real tool loop after paging shipped.
    use crate::flint::search::{CursorArgument, FairSearchCursor, SearchCursor, SearchPresentation};
    let mut cursor_note = None;
    let mut fair_after: Option<FairSearchCursor> = None;
    let mut path_offset = 0usize;
    let raw_cursor = args.get("cursor").and_then(Value::as_str);
    let resume = if let Some(raw) = raw_cursor {
        if let Some(state) = decode_search_files_representative_cursor(raw)? {
            if mode != crate::flint::search::SearchMode::Matches {
                return Err("invalid_cursor: a representative search_files cursor is valid only in matches mode".to_string());
            }
            fair_after = state
                .after
                .map(|after| -> Result<FairSearchCursor, String> {
                    Ok(FairSearchCursor {
                        offset: after.offset,
                        rank: after
                            .rank
                            .parse::<u128>()
                            .map_err(|error| format!("invalid_cursor: invalid representative rank: {error}"))?,
                        path: after.path,
                        line: after.line,
                    })
                })
                .transpose()?;
            state
                .segment_start
                .map(|cursor| {
                    SearchCursor::decode(&cursor).ok_or_else(|| {
                        "invalid_cursor: malformed representative acquisition position".to_string()
                    })
                })
                .transpose()?
        } else if let Some(state) = decode_search_files_path_representative_cursor(raw)? {
            if mode != crate::flint::search::SearchMode::Paths {
                return Err("invalid_cursor: a representative search_files paths cursor is valid only in paths mode".to_string());
            }
            path_offset = state.offset;
            state
                .segment_start
                .map(|cursor| {
                    SearchCursor::decode(&cursor).ok_or_else(|| {
                        "invalid_cursor: malformed representative paths acquisition position".to_string()
                    })
                })
                .transpose()?
        } else {
            match crate::flint::search::interpret_cursor(Some(raw)) {
                CursorArgument::None => None,
                CursorArgument::Resume(cursor) => Some(cursor),
                CursorArgument::Ignored(note) => {
                    cursor_note = Some(note);
                    None
                }
            }
        }
    } else {
        None
    };
    let presentation = if mode == crate::flint::search::SearchMode::Matches {
        SearchPresentation::Representative { after: fair_after.as_ref() }
    } else {
        SearchPresentation::Canonical
    };
    let report = crate::flint::search::search_tree(
        &host,
        &root,
        &display,
        &pattern,
        &excluded,
        &caps,
        resume.as_ref(),
        0,
        mode,
        presentation,
    )
    .map_err(|error| error.message)?;

    use crate::flint::search::{SearchMode, SkipClass};
    let path_representative = mode == SearchMode::Paths
        && (path_offset > 0 || report.match_lines.len() > caps.max_matches);
    let path_order = if mode == SearchMode::Paths {
        if path_representative {
            representative_path_indices(&display, &report.match_lines)
        } else {
            (0..report.match_lines.len()).collect()
        }
    } else {
        Vec::new()
    };
    if path_offset > path_order.len() {
        return Err(format!(
            "invalid_cursor: search_files paths offset {path_offset} exceeds {} acquired paths",
            path_order.len()
        ));
    }
    let path_end = path_offset
        .saturating_add(caps.max_matches)
        .min(path_order.len());
    let path_presentation_truncated = mode == SearchMode::Paths && path_end < path_order.len();
    let presentation_truncated = if mode == SearchMode::Paths {
        path_presentation_truncated
    } else {
        report.presentation_truncated
    };

    // Count and paths exist so a caller can ask a cheap question cheaply: how
    // big is this, and where should I look. Neither pays for line bodies.
    let matches = match mode {
        SearchMode::Count => Vec::new(),
        // This is the other surface a file is discovered on, and it used to hand
        // back a bare path: nothing to judge the cost of opening it, and nothing
        // to open it *at*. So the only move it left was reading the whole file.
        //
        // The hit already knows both. Paths mode asks the matcher for one match
        // per file, so `line` is the first one — which makes a ranged read the
        // obvious next call instead of a whole-file read, and does it by the
        // shape of the answer rather than by another rule in the prompt.
        //
        // Matches mode already carries `line`, and returns many hits per file,
        // so a size repeated on each would add noise without adding an answer.
        SearchMode::Paths => path_order[path_offset..path_end]
            .iter()
            .map(|index| {
                let (path, lines) = &report.match_lines[*index];
                let mut entry = json!({ "path": path });
                if let Ok(size) = fs::metadata(path).map(|metadata| metadata.len()) {
                    entry["sizeBytes"] = json!(size);
                }
                entry["matchLines"] = json!(lines);
                entry
            })
            .collect::<Vec<_>>(),
        SearchMode::Matches => report
            .hits
            .iter()
            .map(|hit| {
                json!({
                    "path": hit.display,
                    "line": hit.line,
                    "preview": hit.text.chars().take(240).collect::<String>(),
                })
            })
            .collect::<Vec<_>>(),
    };

    let withheld = report.skipped(SkipClass::MightMatch);
    let non_text = report.skipped(SkipClass::CannotMatch);
    let complete = report.complete();
    let coverage = build_tool_coverage_result(
        true,
        complete,
        Some(json!({
            "scannedFiles": report.scanned_files,
            // Only files that could have held a match count against coverage.
            // Counting skipped images as coverage loss is what made this flag
            // fire on the majority of searches and be ignored by everything.
            "skippedFiles": withheld,
            "skippedNonTextFiles": non_text,
            "skippedUnreadableFiles": withheld,
            "walkedBytes": report.walked_bytes,
            "maxScannedFiles": MAX_SEARCH_FILES_SCANNED,
            "maxWalkedBytes": MAX_SEARCH_BYTES_WALKED,
            "truncatedResult": report.truncated || presentation_truncated,
            "acquisitionTruncated": report.truncated,
            "presentationTruncated": presentation_truncated,
            "presentationMode": if mode == SearchMode::Matches && (fair_after.is_some() || report.presentation_truncated) {
                "representative"
            } else if mode == SearchMode::Paths && path_representative {
                "representative"
            } else {
                "canonical"
            },
            "acquiredMatches": report.total_matches,
            "matchMode": if literal { "literal" } else { "regex" },
        })),
        report
            .skips
            .iter()
            .map(|skip| ToolSkip {
                path: skip.path.clone(),
                reason: skip.reason.clone(),
                size_bytes: skip.size_bytes,
                limit_bytes: None,
                actionable_next_tool: None,
                suggested_args: None,
            })
            .collect(),
        None,
    );

    let visible_count = matches.len();
    let mut result = json!({
        "path": root,
        "keyword": keyword,
        "matches": matches,
        "coverage": coverage,
    });
    if let Some(note) = cursor_note {
        result["cursorIgnored"] = json!(note);
    }
    if let Some(equivalent) = flint_equivalent("search_files", args) {
        result["flintEquivalent"] = json!(equivalent);
    }
    match mode {
        SearchMode::Count => {
            result["total"] = json!(report.total_matches);
            result["filesWithMatches"] = json!(report.scanned_files);
        }
        SearchMode::Paths => result["total"] = json!(report.total_matches),
        SearchMode::Matches => {}
    }
    // Representative pages are not canonical lexical prefixes, so their
    // cursors keep presentation progress separate from acquisition progress.
    let next_cursor = if mode == SearchMode::Matches {
        if let Some(cursor) = report.next_fair_cursor.as_ref() {
            Some(encode_search_files_representative_cursor(
                resume.as_ref(),
                Some(cursor),
            )?)
        } else if report.truncated {
            report
                .next_cursor
                .as_ref()
                .map(|cursor| encode_search_files_representative_cursor(Some(cursor), None))
                .transpose()?
        } else {
            None
        }
    } else if mode == SearchMode::Paths {
        if path_presentation_truncated {
            Some(encode_search_files_path_representative_cursor(
                resume.as_ref(),
                path_end,
            )?)
        } else if report.truncated {
            report
                .next_cursor
                .as_ref()
                .map(|cursor| encode_search_files_path_representative_cursor(Some(cursor), 0))
                .transpose()?
        } else {
            None
        }
    } else {
        report.next_cursor.as_ref().map(SearchCursor::encode)
    };
    if let Some(cursor) = next_cursor {
        result["nextCursor"] = json!(cursor);
    }
    if !complete {
        let reason = if report.truncated {
            let limit = if report.scanned_files >= MAX_SEARCH_FILES_SCANNED {
                "maximum files scanned"
            } else if report.walked_bytes >= MAX_SEARCH_BYTES_WALKED {
                "maximum bytes walked"
            } else {
                "an acquisition safety bound"
            };
            format!(
                "Acquisition stopped at {limit} after {} files and {} bytes; {} visible matches returned.",
                report.scanned_files,
                report.walked_bytes,
                visible_count
            )
        } else {
            format!("{withheld} file(s) could not be read.")
        };
        let next = if result.get("nextCursor").and_then(Value::as_str).is_some() {
            "Pass `cursor` from nextCursor to continue from here."
        } else {
            "Narrow `path` and search again."
        };
        result["incompleteSearch"] = json!(format!(
            "{reason} This result does NOT prove the pattern is absent. {next}"
        ));
    }
    Ok(result)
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

/// SEARCH-UNIFY-001: a thin caller over the shared matcher.
///
/// This tool exists because `search_files` could not read a file bigger than
/// 1 MB. Streaming removed that limit, so the only thing left that is genuinely
/// its own is the context-lines presentation. It keeps its arguments and output
/// shape, and it no longer keeps its own literal-substring matcher — which was
/// the last place where two searches of the same file could disagree.
async fn search_large_file_result(
    _paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    _metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    let path = resolve_path(&string_arg(args, "path")?)?;
    let keyword = string_arg(args, "keyword")?;
    let literal = args.get("literal").and_then(Value::as_bool).unwrap_or(false);
    // Models emit these as JSON numbers, which serde may hand back as floats.
    // Reading only as_u64 would silently ignore `10.0` and use the default --
    // the same shape of defect this whole change is about.
    let number = |key: &str| -> Option<f64> { args.get(key).and_then(Value::as_f64) };
    let context_lines = number("contextLines").unwrap_or(2.0).clamp(0.0, 10.0) as usize;
    let max_matches = number("maxMatches").unwrap_or(100.0).clamp(1.0, 500.0) as usize;

    let pattern = crate::flint::search::compile(&keyword, literal, false).map_err(|error| {
        format!(
            "invalid_pattern: {error}. Fix the expression, or pass literal: true to match this text verbatim."
        )
    })?;
    let host = crate::flint::host::StandaloneHost::new();
    let caps = crate::flint::search::SearchCaps {
        max_matches,
        match_cap_is_presentation_only: false,
        max_files: 1,
        max_bytes: u64::MAX,
    };
    use crate::flint::search::CursorArgument;
    let mut cursor_note = None;
    let resume = match crate::flint::search::interpret_cursor(
        args.get("cursor").and_then(Value::as_str),
    ) {
        CursorArgument::None => None,
        CursorArgument::Resume(cursor) => Some(cursor),
        CursorArgument::Ignored(note) => {
            cursor_note = Some(note);
            None
        }
    };
    let display = path.to_string_lossy().to_string();
    let report = crate::flint::search::search_tree(
        &host,
        &path,
        &display,
        &pattern,
        &[],
        &caps,
        resume.as_ref(),
        context_lines,
        crate::flint::search::SearchMode::Matches,
        crate::flint::search::SearchPresentation::Canonical,
    )
    .map_err(|error| error.message)?;

    let matches = report
        .hits
        .iter()
        .map(|hit| {
            json!({
                "line": hit.line,
                "preview": hit.text.chars().take(240).collect::<String>(),
                "contextBefore": hit.before,
                "contextAfter": hit.after,
            })
        })
        .collect::<Vec<_>>();

    use crate::flint::search::SkipClass;
    let complete = report.complete();
    let coverage = build_tool_coverage_result(
        true,
        complete,
        Some(json!({
            "scannedFiles": report.scanned_files,
            "skippedFiles": report.skipped(SkipClass::MightMatch),
            "skippedNonTextFiles": report.skipped(SkipClass::CannotMatch),
            "walkedBytes": report.walked_bytes,
            "maxMatches": max_matches,
            "truncatedResult": report.truncated,
            "matchMode": if literal { "literal" } else { "regex" },
        })),
        report
            .skips
            .iter()
            .map(|skip| ToolSkip {
                path: skip.path.clone(),
                reason: skip.reason.clone(),
                size_bytes: skip.size_bytes,
                limit_bytes: None,
                actionable_next_tool: None,
                suggested_args: None,
            })
            .collect(),
        None,
    );

    let mut result = json!({
        "path": path,
        "keyword": keyword,
        "matches": matches,
        "coverage": coverage,
    });
    if let Some(note) = cursor_note {
        result["cursorIgnored"] = json!(note);
    }
    if let Some(cursor) = &report.next_cursor {
        result["nextCursor"] = json!(cursor.encode());
    }
    if !complete {
        result["incompleteSearch"] = json!(format!(
            "Stopped after {} matches. This result does NOT prove the pattern is absent. Pass `cursor` from nextCursor to continue.",
            report.hits.len()
        ));
    }
    Ok(result)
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

        let mut result = json!({
            "path": path,
            "startByte": start_byte,
            "endByte": start_byte + n as u64,
            "content": content,
            "coverage": coverage,
        });
        let next_request = (!complete).then(|| {
            crate::tool_evidence::bounded_next_request(
                "read_large_file_range",
                json!({"path": path, "startByte": start_byte + n as u64, "endByte": start_byte + n as u64 + max_bytes}),
            )
        });
        let evidence = crate::tool_evidence::EvidenceView::range(
            evidence_reference(
                _metadata,
                crate::tool_evidence::EvidenceSourceKind::Repository,
                Some(path.to_string_lossy().to_string()),
            ),
            "read_large_file_range",
            path.to_string_lossy().to_string(),
            Value::String(result["content"].as_str().unwrap_or_default().to_string()),
            crate::tool_evidence::EvidenceCoverage::byte_range(
                fs::metadata(&path).ok().map(|metadata| metadata.len()),
                Some(n as u64),
                start_byte,
                start_byte + n as u64,
            ),
            next_request,
        )
        .with_content_type("text/plain")
        .with_source_identity(source_identity_for_path(&path).unwrap_or_default());
        attach_evidence_view(&mut result, evidence);
        return Ok(result);
    }

    let start_line = args
        .get("startLine")
        .and_then(Value::as_f64)
        .unwrap_or(1.0)
        .max(1.0) as usize;
    let requested_end_line = args
        .get("endLine")
        .and_then(Value::as_f64)
        .unwrap_or((start_line + 99) as f64)
        .max(start_line as f64) as usize;

    let max_lines = 1000usize;
    let requested_len = requested_end_line - start_line + 1;
    let line_limit_hit = requested_len > max_lines;
    let bounded_end = start_line.saturating_add(requested_len.min(max_lines)).saturating_sub(1);
    let (lines, total_lines) = direct_line_range_with_offsets(&path, start_line, bounded_end)?;
    let window = bound_text_window(lines, start_line, MAX_READ_FILE_LINES, MAX_READ_FILE_BYTES);
    let line_limit_start = start_line.saturating_add(max_lines);
    let line_limit_next = (line_limit_hit && total_lines >= line_limit_start).then_some(line_limit_start);
    let next_line = window.next_line.or(line_limit_next);
    let shortened = window.shortened_lines > 0;
    let complete = next_line.is_none() && !shortened;
    let actual_end = window
        .returned_lines
        .checked_sub(1)
        .map(|offset| start_line.saturating_add(offset));

    let mut skips = Vec::new();
    if let Some(next_line) = next_line {
        skips.push(ToolSkip {
            path: path.to_string_lossy().to_string(),
            reason: "Line range capped by the shared bounded text window".to_string(),
            size_bytes: fs::metadata(&path).ok().map(|m| m.len()),
            limit_bytes: Some(MAX_READ_FILE_BYTES as u64),
            actionable_next_tool: Some("read_large_file_range".to_string()),
            suggested_args: Some(json!({
                "path": path.to_string_lossy().to_string(),
                "startLine": next_line,
                "endLine": requested_end_line,
            })),
        });
    }
    if let Some(resume_byte) = window.first_shortened_resume_byte {
        skips.push(ToolSkip {
            path: path.to_string_lossy().to_string(),
            reason: format!(
                "{} returned line(s) exceeded the {MAX_READ_FILE_LINE_CHARS}-character per-line limit and were shortened in place",
                window.shortened_lines
            ),
            size_bytes: fs::metadata(&path).ok().map(|m| m.len()),
            limit_bytes: None,
            actionable_next_tool: Some("read_large_file_range".to_string()),
            suggested_args: Some(json!({
                "path": path.to_string_lossy().to_string(),
                "startByte": resume_byte,
                "endByte": resume_byte.saturating_add(MAX_READ_FILE_BYTES as u64),
            })),
        });
    }
    let coverage = build_tool_coverage_result(
        true,
        complete,
        Some(json!({
            "startLine": start_line,
            "endLine": actual_end,
            "linesRead": window.returned_lines,
            "totalLinesEstimated": total_lines,
        })),
        skips,
        (!complete).then_some("Line range was bounded; continue with the supplied request instead of treating the returned end as EOF"),
    );

    let mut result = json!({
        "path": path,
        "startLine": start_line,
        "endLine": actual_end,
        "content": window.content,
        "coverage": coverage,
    });
    let next_request = next_line.map(|next_line| {
        crate::tool_evidence::bounded_next_request(
            "read_large_file_range",
            json!({"path": path, "startLine": next_line, "endLine": requested_end_line}),
        )
    });
    let evidence = crate::tool_evidence::EvidenceView::range(
        evidence_reference(
            _metadata,
            crate::tool_evidence::EvidenceSourceKind::Repository,
            Some(path.to_string_lossy().to_string()),
        ),
        "read_large_file_range",
        path.to_string_lossy().to_string(),
        Value::String(result["content"].as_str().unwrap_or_default().to_string()),
        crate::tool_evidence::EvidenceCoverage {
            source_complete: false,
            selection_complete: complete,
            source_bytes: fs::metadata(&path).ok().map(|metadata| metadata.len()),
            returned_bytes: result["content"].as_str().map(|content| content.len() as u64),
            start_line: Some(start_line as u64),
            end_line: actual_end.map(|line| line as u64),
            total_lines: Some(total_lines as u64),
            ..Default::default()
        },
        next_request,
    )
    .with_content_type("text/plain")
    .with_source_identity(source_identity_for_path(&path).unwrap_or_default());
    attach_evidence_view(&mut result, evidence);
    Ok(result)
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

fn read_json_with_metadata(
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    let path = resolve_path(&string_arg(args, "path")?)?;
    let source_bytes = fs::read(&path).map_err(|error| format!("read json: {error}"))?;
    let source_len = source_bytes.len() as u64;
    let source_identity = crate::tool_loop::file_identity(&path).map_err(|error| error.to_string())?;
    let value = serde_json::from_slice::<Value>(&source_bytes)
        .map_err(|error| format!("parse json: {error}"))?;
    let query = args
        .get("path_query")
        .or_else(|| args.get("pathQuery"))
        .or_else(|| args.get("query"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|query| !query.is_empty());
    let max_bytes = args
        .get("maxBytes")
        .or_else(|| args.get("max_bytes"))
        .and_then(Value::as_u64)
        .unwrap_or(MAX_JSON_PAGE_BYTES as u64)
        .min(MAX_JSON_PAGE_BYTES as u64)
        .max(MIN_JSON_PAGE_BYTES as u64) as usize;
    let max_items = args
        .get("maxItems")
        .or_else(|| args.get("max_items"))
        .and_then(Value::as_u64)
        .map(|value| value.min(10_000) as usize);
    let cursor = args
        .get("cursor")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let source = path.to_string_lossy().to_string();
    let reference = evidence_reference(
        metadata,
        crate::tool_evidence::EvidenceSourceKind::Repository,
        Some(source.clone()),
    );
    let identity = crate::tool_evidence::EvidenceSourceIdentity {
        sha256: source_identity.sha256.clone(),
        byte_length: source_identity.byte_length,
        modified_at: source_identity.modified_at.clone(),
    };

    let Some(query) = query else {
        let serialized = serde_json::to_vec(&value)
            .map_err(|error| format!("serialize json: {error}"))?;
        if serialized.len() <= max_bytes && cursor == 0 && max_items.is_none() {
            let mut result = json!({
                "value": value,
                "sourceBytes": source_len,
                "identity": source_identity,
            });
            let view = crate::tool_evidence::EvidenceView::exact(
                reference,
                "read_json",
                source,
                value,
                crate::tool_evidence::EvidenceCoverage::complete(Some(source_len), None, None),
            )
            .with_content_type("application/json")
            .with_source_identity(identity);
            attach_evidence_view(&mut result, view);
            return Ok(result);
        }

        let suggested_query = match &value {
            Value::Object(map) => map.keys().next().cloned().unwrap_or_default(),
            Value::Array(_) => "[0:100]".to_string(),
            _ => String::new(),
        };
        let summary = format!(
            "Generated structural summary for JSON document ({source_len} bytes); complete source content was omitted. Request a bounded pathQuery for a subtree."
        );
        let next_request = (!suggested_query.is_empty()).then(|| {
            crate::tool_evidence::bounded_next_request(
                "read_json",
                json!({"path": path, "pathQuery": suggested_query, "maxBytes": max_bytes}),
            )
        });
        let mut result = json!({
            "found": true,
            "sourceBytes": source_len,
            "identity": source_identity,
            "summary": summary,
        });
        if let Some(next) = next_request.clone() {
            result["nextRequest"] = next;
        }
        let view = crate::tool_evidence::EvidenceView::summary(
            reference,
            "read_json",
            source,
            summary,
            crate::tool_evidence::EvidenceCoverage {
                source_complete: false,
                selection_complete: false,
                source_bytes: Some(source_len),
                returned_bytes: Some(0),
                ..Default::default()
            },
            next_request,
        )
        .with_content_type("application/json")
        .with_source_identity(identity);
        attach_evidence_view(&mut result, view);
        return Ok(result);
    };

    let Some(selected) = json_path_query_owned(&value, query) else {
        return Ok(json!({
            "found": false,
            "error": {
                "code": "json_path_not_found",
                "message": format!("JSON path '{query}' was not found"),
                "query": query,
            }
        }));
    };
    let (selected, item_limit_hit) = apply_json_max_items(selected, max_items);
    let serialized = serde_json::to_vec(&selected)
        .map_err(|error| format!("serialize json: {error}"))?;
    let total_selected_bytes = serialized.len();
    // Page boundaries are snapped to character boundaries. Serialized JSON is
    // valid UTF-8, so an arbitrary byte split would cut a multi-byte character
    // in half and `from_utf8_lossy` would silently rewrite it as U+FFFD —
    // corrupting exact content that is supposed to be quotable as source.
    let start = floor_char_boundary(&serialized, cursor);
    let end = advance_page_end(&serialized, start, max_bytes);
    let paged = start > 0 || end < total_selected_bytes;
    let page = String::from_utf8_lossy(&serialized[start..end]).to_string();
    let coverage = if paged {
        crate::tool_evidence::EvidenceCoverage::byte_range(
            Some(source_len),
            Some((end - start) as u64),
            start as u64,
            end as u64,
        )
        .with_next_cursor(end.to_string())
    } else {
        crate::tool_evidence::EvidenceCoverage::selected(query, Some(total_selected_bytes as u64))
    };
    let next_request = (end < total_selected_bytes).then(|| {
        crate::tool_evidence::bounded_next_request(
            "read_json",
            json!({"path": path, "pathQuery": query, "maxBytes": max_bytes, "cursor": end}),
        )
    });
    let mut result = if paged {
        json!({
            "found": true,
            "pathQuery": query,
            "content": page,
            "sourceBytes": source_len,
            "selectedBytes": total_selected_bytes,
            "offset": start,
            "returnedBytes": end - start,
            "identity": source_identity,
        })
    } else {
        json!({
            "found": true,
            "pathQuery": query,
            "value": selected,
            "sourceBytes": source_len,
            "selectedBytes": total_selected_bytes,
            "identity": source_identity,
        })
    };
    if let Some(next) = next_request.clone() {
        result["nextRequest"] = next;
    }
    if item_limit_hit {
        result["selectionLimited"] = json!(true);
    }
    let view = if paged {
        crate::tool_evidence::EvidenceView::range(
            reference,
            "read_json",
            source,
            Value::String(page),
            coverage,
            next_request,
        )
    } else {
        crate::tool_evidence::EvidenceView::exact(
            reference,
            "read_json",
            source,
            result.get("value").cloned().unwrap_or(Value::Null),
            coverage,
        )
    }
    .with_content_type("application/json")
    .with_source_identity(identity);
    attach_evidence_view(&mut result, view);
    Ok(result)
}

/// Snap a byte offset down to the nearest UTF-8 character boundary, clamped to
/// the buffer. `str::floor_char_boundary` is still unstable.
fn floor_char_boundary(bytes: &[u8], index: usize) -> usize {
    let mut index = index.min(bytes.len());
    while index > 0 && index < bytes.len() && (bytes[index] & 0b1100_0000) == 0b1000_0000 {
        index -= 1;
    }
    index
}

/// The end of a page that starts at `start`: at most `max_bytes`, snapped to a
/// character boundary, and always past `start` while content remains — a page
/// that returns its own cursor would loop forever.
fn advance_page_end(bytes: &[u8], start: usize, max_bytes: usize) -> usize {
    if start >= bytes.len() {
        return bytes.len();
    }
    let end = floor_char_boundary(bytes, start.saturating_add(max_bytes));
    if end > start {
        return end;
    }
    let mut end = start + 1;
    while end < bytes.len() && (bytes[end] & 0b1100_0000) == 0b1000_0000 {
        end += 1;
    }
    end
}

fn json_path_query_owned(value: &Value, query: &str) -> Option<Value> {
    let mut current = value.clone();
    for segment in query.split('.') {
        if segment.is_empty() {
            return None;
        }
        let (name, bracket) = match segment.split_once('[') {
            Some((name, bracket)) => (name, Some(bracket)),
            None => (segment, None),
        };
        if !name.is_empty() {
            current = match current {
                Value::Object(map) => map.get(name)?.clone(),
                Value::Array(items) => items.get(name.parse::<usize>().ok()?)?.clone(),
                _ => return None,
            };
        }
        let Some(bracket) = bracket else { continue };
        let selector = bracket.strip_suffix(']')?;
        let items = current.as_array()?;
        current = if let Some((start, end)) = selector.split_once(':') {
            let start = start.parse::<usize>().ok()?;
            let end = end.parse::<usize>().ok()?;
            Value::Array(items.get(start.min(items.len())..end.min(items.len()))?.to_vec())
        } else {
            items.get(selector.parse::<usize>().ok()?)?.clone()
        };
    }
    Some(current)
}

fn apply_json_max_items(value: Value, max_items: Option<usize>) -> (Value, bool) {
    let Some(max_items) = max_items else { return (value, false); };
    match value {
        Value::Array(items) => {
            let limited = items.len() > max_items;
            (Value::Array(items.into_iter().take(max_items).collect()), limited)
        }
        Value::Object(map) => {
            let limited = map.len() > max_items;
            (Value::Object(map.into_iter().take(max_items).collect()), limited)
        }
        other => (other, false),
    }
}



/// §6.2 retrieval: exposes the same durable execution-log store the UI already
/// reads via `execution_tool_call_detail` to the model, addressed by
/// `toolCallId`. This is the substrate the evidence index (§6.1) and citation
/// enforcement (§6.5) depend on — without it, an index entry or a citation
/// tag is an address with nothing behind it. Available at every continuity
/// tier, including Off: it is wired into `TOOL_NAMES`/`DEFAULT_CHAT_TOOL_NAMES`
/// unconditionally, with no `continuityTier` gate anywhere in this path.
///
/// A bare "not found" must never read, to the model, as "this call never
/// happened" (§6.2 invariant) — so failure is reported as a structured
/// `found: false` result carrying a `reason` distinguishing: `not_found`
/// (unknown in the retained window — may never have existed), `expired`
/// (known to have run, but aged out of durable retention), `incomplete`
/// (the call started and never completed), and `out_of_range` (a valid,
/// completed record exists, but the requested character range/offset falls
/// outside it). None of these collapse to the others.
const READ_TOOL_OUTPUT_MAX_CHARS: usize = 20_000;

fn read_command_job(
    app: &AppHandle,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    let handle = args
        .get("handle")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "read_command_job requires a non-empty handle".to_string())?;
    let cursor = args
        .get("cursor")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let stdout_cursor = args.get("stdoutCursor").and_then(Value::as_u64);
    let stderr_cursor = args.get("stderrCursor").and_then(Value::as_u64);
    let session_id = metadata
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "read_command_job requires the owning sessionId".to_string())?;
    let request_id = metadata
        .request_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "read_command_job requires the owning requestId".to_string())?;
    let state = app
        .try_state::<crate::background_commands::BackgroundCommandState>()
        .ok_or_else(|| "background command registry unavailable".to_string())?;
    let stream_cursors = stdout_cursor.zip(stderr_cursor);
    let snapshot = state.snapshot(handle, cursor, session_id, request_id, stream_cursors)?;
    serde_json::to_value(snapshot).map_err(|error| format!("serialize command output: {error}"))
}

fn stop_command_job(
    app: &AppHandle,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    let handle = args
        .get("handle")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "stop_command_job requires a non-empty handle".to_string())?;
    let session_id = metadata
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "stop_command_job requires the owning sessionId".to_string())?;
    let request_id = metadata
        .request_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "stop_command_job requires the owning requestId".to_string())?;
    let state = app
        .try_state::<crate::background_commands::BackgroundCommandState>()
        .ok_or_else(|| "background command registry unavailable".to_string())?;
    cancel_background_command_owned(state.inner(), handle, session_id, request_id)
}

fn cancel_background_command_owned(
    state: &crate::background_commands::BackgroundCommandState,
    handle: &str,
    session_id: &str,
    request_id: &str,
) -> Result<Value, String> {
    if !state.cancel_owned(handle, session_id, request_id) {
        return Err("background command handle was not found for this session/request or is already terminal".to_string());
    }
    Ok(json!({
        "jobId": handle,
        "handle": handle,
        "sessionId": session_id,
        "requestId": request_id,
        "status": "cancellation_requested",
    }))
}

fn read_tool_output(
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
) -> Result<Value, String> {
    let tool_call_id = args
        .get("toolCallId")
        .or_else(|| args.get("tool_call_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "read_tool_output requires a toolCallId".to_string())?;

    let offset = args
        .get("offset")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let requested_limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map(|value| (value as usize).min(READ_TOOL_OUTPUT_MAX_CHARS))
        .unwrap_or(READ_TOOL_OUTPUT_MAX_CHARS);

    let evidence_reference = crate::tool_evidence::EvidenceReference::tool_output(tool_call_id);
    let source = format!("durable tool output {tool_call_id}");
    let lookup = crate::execution_stream::lookup_tool_call_evidence(paths, tool_call_id)?;
    match lookup {
        crate::execution_stream::ToolCallLookup::NotFoundInWindow => {
            let detail = "No record of this toolCallId exists in the retained execution logs. This does not necessarily mean the call never happened — only that no retained evidence was found.";
            let mut response = json!({
                "toolCallId": tool_call_id,
                "found": false,
                "reason": "not_found",
                "detail": detail,
            });
            attach_evidence_view(
                &mut response,
                crate::tool_evidence::EvidenceView::error(
                    evidence_reference,
                    "read_tool_output",
                    source,
                    crate::tool_evidence::EvidenceErrorKind::UnknownReference,
                    detail,
                ),
            );
            Ok(response)
        }
        crate::execution_stream::ToolCallLookup::Incomplete => {
            let detail = "This tool call started but no completion record was ever logged (transport failure, crash, or still in flight). There is no output to return.";
            let mut response = json!({
                "toolCallId": tool_call_id,
                "found": false,
                "reason": "incomplete",
                "detail": detail,
            });
            attach_evidence_view(
                &mut response,
                crate::tool_evidence::EvidenceView::error(
                    evidence_reference,
                    "read_tool_output",
                    source,
                    crate::tool_evidence::EvidenceErrorKind::Incomplete,
                    detail,
                ),
            );
            Ok(response)
        }
        crate::execution_stream::ToolCallLookup::Found(record) => {
            // New records wrap the exact ToolExecutionResult in `result` so
            // provenance/view history can be additive. Legacy toolExecuted
            // records remain readable by treating the outer record as the
            // durable value.
            let durable_value = record.get("result").unwrap_or(&record);
            let full_text = serde_json::to_string_pretty(durable_value)
                .unwrap_or_else(|_| durable_value.to_string());
            let total_len = full_text.chars().count();
            if offset >= total_len && total_len > 0 {
                let detail = format!(
                    "Requested offset {offset} is beyond the recorded output length ({total_len} chars)."
                );
                let mut response = json!({
                    "toolCallId": tool_call_id,
                    "found": true,
                    "reason": "out_of_range",
                    "detail": detail,
                    "totalChars": total_len,
                });
                attach_evidence_view(
                    &mut response,
                    crate::tool_evidence::EvidenceView::error(
                        evidence_reference,
                        "read_tool_output",
                        source,
                        crate::tool_evidence::EvidenceErrorKind::OutOfRange,
                        detail,
                    ),
                );
                return Ok(response);
            }

            let chars: Vec<char> = full_text.chars().collect();
            let end = (offset + requested_limit).min(chars.len());
            let slice: String = chars[offset..end].iter().collect();
            let truncated = end < chars.len();
            let char_to_byte = |character_offset: usize| {
                full_text
                    .char_indices()
                    .nth(character_offset)
                    .map(|(byte_offset, _)| byte_offset)
                    .unwrap_or(full_text.len()) as u64
            };
            let start_byte = char_to_byte(offset);
            let end_byte = char_to_byte(end);
            let mut response = json!({
                "toolCallId": tool_call_id,
                "found": true,
                "output": slice,
                "offset": offset,
                "returnedChars": slice.chars().count(),
                "totalChars": total_len,
                "truncated": truncated,
                "nextOffset": if truncated { Some(end) } else { None },
            });
            let next_request = truncated.then(|| {
                crate::tool_evidence::bounded_next_request(
                    "read_tool_output",
                    json!({
                        "toolCallId": tool_call_id,
                        "offset": end,
                        "limit": requested_limit,
                    }),
                )
            });
            let view = if offset == 0 && !truncated {
                crate::tool_evidence::EvidenceView::exact(
                    evidence_reference,
                    "read_tool_output",
                    source,
                    Value::String(full_text.clone()),
                    crate::tool_evidence::EvidenceCoverage::complete(
                        Some(full_text.len() as u64),
                        None,
                        None,
                    ),
                )
            } else {
                let mut coverage = crate::tool_evidence::EvidenceCoverage::byte_range(
                    Some(full_text.len() as u64),
                    Some(slice.len() as u64),
                    start_byte,
                    end_byte,
                );
                coverage.selection_complete = !truncated;
                coverage.next_cursor = truncated.then(|| end.to_string());
                coverage.truncation = truncated.then(|| crate::tool_evidence::EvidenceTruncation {
                    original_bytes: Some(full_text.len() as u64),
                    returned_bytes: Some(slice.len() as u64),
                    omitted_bytes: Some(full_text.len().saturating_sub(slice.len()) as u64),
                    original_lines: Some(full_text.lines().count() as u64),
                    returned_lines: Some(slice.lines().count() as u64),
                    omitted_lines: None,
                    reason: Some(crate::tool_evidence::EvidenceOmissionReason::ResultBudget),
                    ..Default::default()
                });
                crate::tool_evidence::EvidenceView::range(
                    evidence_reference,
                    "read_tool_output",
                    source,
                    Value::String(slice.clone()),
                    coverage,
                    next_request,
                )
            }
            .with_content_type("application/json");
            attach_evidence_view(&mut response, view);
            Ok(response)
        }
    }
}

/// Internal progress-only tools that never touch the filesystem or network and
/// carry no completion criteria. They run directly, bypassing the permission
/// classification/broker path entirely (see the run-tool dispatcher), so no
/// permissionRequested/permissionGranted event is ever emitted for them.
fn is_internal_progress_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "plan_task_update" | "plan_resume_validate" | "runtime_doctor_report"
    )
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
    if !matches!(status, "in_progress" | "done" | "blocked" | "error") {
        return Err(format!(
            "plan_task_update status must be \"in_progress\", \"done\", \"blocked\", or \"error\", got \"{status}\""
        ));
    }
    Ok((task_id.to_string(), status.to_string()))
}

fn plan_resume_validate(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    let summary = args
        .get("summary")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "plan_resume_validate requires a non-empty summary".to_string())?;
    let request_id = metadata
        .request_id
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| "plan_resume_validate requires a backend request id".to_string())?;
    let plan_id_arg = args
        .get("planId")
        .or_else(|| args.get("plan_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let plan_id = app
        .try_state::<crate::plan_gate::PlanTaskRegistry>()
        .and_then(|registry| registry.resolve_plan_id(plan_id_arg).ok())
        .ok_or_else(|| "plan_resume_validate has no active plan checklist".to_string())?;
    let workspace_root = crate::code_mode::active_workspace_root(app, paths, metadata.session_id.as_deref())
        .map_err(command_error_message)?;
    let expected_touched_paths = crate::plan_gate::load_interruption_checkpoint(paths, &plan_id)
        .map(|checkpoint| {
            checkpoint
                .workspace
                .touched_files
                .into_iter()
                .map(|file| file.path)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let workspace = crate::plan_gate::capture_workspace_identity_for_paths(
        &workspace_root,
        &expected_touched_paths,
    );
    let validation = crate::plan_gate::persist_plan_resume_validation(
        paths,
        &plan_id,
        request_id,
        workspace,
        summary,
    )?;
    let record = crate::plan_gate::load_plan_record(paths, &plan_id);
    let _ = emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::PlanResumeValidated,
            payload: json!({
                "sessionId": record.as_ref().and_then(|record| record.session_id.clone()),
                "planId": plan_id,
                "requestId": request_id,
                "runId": validation.run_id,
                "revision": record.as_ref().map(|record| record.revision),
                "validation": "verified",
                "evidenceRefs": validation.evidence_refs,
                "summary": validation.summary,
                "lifecycleStatus": "implementing",
            }),
        },
    )
    .map_err(|error| format!("{error:?}"))?;
    Ok(json!({
        "ok": true,
        "planId": plan_id,
        "validation": "verified",
        "lifecycleStatus": "implementing",
        "evidenceRefs": validation.evidence_refs,
    }))
}

/// PLAN-GATE-001: mark plan task(s) in_progress/done during the Implementing
/// phase. Permission-free — its progress events drive the Plan Tasks panel and
/// its checklist position is persisted so a later resume does not redo work.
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
    if crate::plan_gate::load_plan_record(paths, &plan_id)
        .is_some_and(|record| record.status == "verifying_resume")
    {
        return Err(
            "plan_task_update is unavailable during workspace drift verification; call plan_resume_validate after the read-only pass"
                .to_string(),
        );
    }
    let request_id = task_registry.request_id(&plan_id);
    let tasks = task_registry.apply_updates(&plan_id, &updates)?;
    // Checklist position is durable: this is what lets a restart resume at the
    // next unfinished task instead of redoing the plan from the top.
    if let Err(error) = crate::plan_gate::persist_plan_tasks(paths, &plan_id, &tasks) {
        eprintln!("[PlanGate] plan checklist persist failed: {error}");
    }
    let persisted_record = crate::plan_gate::load_plan_record(paths, &plan_id);

    for (task_id, status) in &updates {
        let _ = emit_execution_event(
            app,
            paths,
            &ExecutionEvent {
                event_type: ExecutionEventType::PlanTaskUpdated,
                payload: json!({
                    "sessionId": persisted_record.as_ref().and_then(|record| record.session_id.clone()),
                    "planId": &plan_id,
                    "requestId": &request_id,
                    "taskId": task_id,
                    "revision": persisted_record.as_ref().map(|record| record.revision),
                    "tasks": persisted_record.as_ref().map(|record| record.tasks.clone()),
                    "status": status,
                    "currentTaskId": persisted_record.as_ref().and_then(|record| record.current_task_id.clone()),
                    "title": persisted_record.as_ref().map(|record| record.title.clone()),
                    "artifactPath": persisted_record.as_ref().map(|record| record.artifact_path.clone()),
                    "lifecycleStatus": persisted_record.as_ref().map(|record| record.status.as_str()),
                }),
            },
        );
    }
    if persisted_record
        .as_ref()
        .is_some_and(|record| record.status == "complete")
    {
        let _ = emit_execution_event(
            app,
            paths,
            &ExecutionEvent {
                event_type: ExecutionEventType::PlanCompleted,
                payload: json!({
                    "sessionId": persisted_record.as_ref().and_then(|record| record.session_id.clone()),
                    "planId": &plan_id,
                    "requestId": &request_id,
                    "revision": persisted_record.as_ref().map(|record| record.revision),
                    "tasks": persisted_record.as_ref().map(|record| record.tasks.clone()),
                    "currentTaskId": persisted_record.as_ref().and_then(|record| record.current_task_id.clone()),
                    "title": persisted_record.as_ref().map(|record| record.title.clone()),
                    "artifactPath": persisted_record.as_ref().map(|record| record.artifact_path.clone()),
                    "lifecycleStatus": "complete",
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
        .filter(|task| !task.status.is_done())
        .map(|task| json!({ "taskId": task.id, "label": task.label, "status": task.status }))
        .collect();
    Ok(json!({ "ok": true, "planId": plan_id, "updates": applied, "remainingTasks": remaining }))
}

/// The evidence-boundary rules every tool result obeys.
///
/// Stated ONCE, in the system prompt, rather than appended to all 37 tool
/// descriptions. It never said anything tool-specific - the same ~600
/// characters rode on every entry - so the wire cost was ~5,300 tokens on
/// EVERY request (41% of the whole tool block: ~2% of a 272k window, ~16% of
/// a 32k one) to repeat one paragraph 37 times.
///
/// Hoisting it is a transport change, not a semantic one. The model is told
/// exactly the same thing, in the place that describes results in general
/// rather than in 37 places pretending to describe a particular tool.
/// `with_tool_evidence_contract` in `inference` is the single injection
/// point, and it fires whenever a request carries tools - so chat,
/// delegated runs and automation all keep it.
pub(crate) const TOOL_EVIDENCE_CONTRACT: &str = "Evidence contract for every tool result: \
the exact tool result remains durable and addressable by toolCallId, but the result placed in \
active model context may be an explicitly labelled EvidenceView. Exact means complete source or \
complete requested selection; Range is exact only for its declared byte/line range; Summary and \
Index are generated metadata with no source content; Omitted and Error are not evidence of source \
absence. Do not claim facts outside declared coverage. Keep generated notes and annotations \
separate from source content, and use nextRequest or read_tool_output for bounded continuation.";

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

/// Most tools are identified to the model by name plus their argument
/// descriptions. A tool whose *side effects* are not inferable from its name
/// needs to say so here, because this string is what a model reads when it
/// decides whether calling it is appropriate.
fn tool_description(name: &str) -> String {
    match name {
        "ask_user" => "Ask the user a question with 2-3 concrete choices when you hit genuine ambiguity or a conflict you cannot resolve yourself (which implementation, replace or preserve, which database, whether to request authority for something you need). The app always shows a free-text Other option too. An answer resolves the question; it never grants permission by itself - if you asked the user to authorize a blocked operation, retry that exact operation and the permission flow will ask them to approve it.".to_string(),
        "run_command" => "Run a command in Flint, the deterministic batch shell (a bounded Bash/POSIX-style dialect, not full Bash). It supports the shell composition and expansion forms documented in the `command` schema. Pipelines are batch-only and do not stream, so `| head` cannot stop a long-running process. Use disposition=background for anything that may not exit on its own, then poll read_command_job and stop it with stop_command_job. Use run_process_check and http_request to verify a background server.".to_string(),
        "read_command_job" | "read_command_output" => "Read incremental output and terminal status for a background run_command job. Jobs require the exact owning session and request; pass nextStdoutCursor and nextStderrCursor from the prior response to continue polling.".to_string(),
        "stop_command_job" => "Request cancellation of a background run_command job. Only the exact owning session and request may stop it; the terminal status is delivered asynchronously.".to_string(),
        "wait_agent" => "Block this turn until a watched delegated run reaches a meaningful state: ready for review, failed, asking you a question, needing a permission approval, or ending (stopped/taken over/accepted). Continued silence means the run is still working and never wakes the wait; on timeout you get current statuses and can call again or move on. Use it when you have nothing productive left to do but need results - never poll list_agents in a loop.".to_string(),
        // image-generation spec §5: disclosure is part of the feature, not
        // documentation. The natural assumption is that image generation
        // belongs to ChatGPT *models*, so calling it from a local model would
        // be impossible rather than merely remote. A model reasoning that way
        // would present a remote capability as local.
        "create_image" => format!(
            "Generate an image from a text prompt and show it in the conversation. {}",
            crate::image_generation::EGRESS_DISCLOSURE
        ),
        _ => format!("Code Dweller tool: {name}"),
    }
}

fn tool_definition(name: &str) -> ToolDefinition {
    let (required, properties, level, network) = match name {
        "cave_tools_search" => (
            vec!["family"],
            vec![(
                "family",
                "string",
                r#"Tool family to expose for this run. Must be exactly one of: "browser", "debug", "web_search", or "verification". Use verification to expose project validation from the repository's optional manifest."#,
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
                (
                    "maxBytes",
                    "number",
                    "Optional maximum diff bytes returned in this page. The hard cap is 64 KiB. Large all/folder scopes return file metadata and require a file-scoped request for exact content.",
                ),
                (
                    "cursor",
                    "string",
                    "Optional cursor returned by a file-scoped page. Pass it unchanged to retrieve the next exact diff range; do not construct one by hand.",
                ),
            ],
            "low",
            false,
        ),
        // `watch_file`/`watch_directory` used to share this row. They take a `path`
        // too, but their return value is a comparable snapshot rather than content,
        // and that is the whole contract — so they carry their own descriptions.
        "read_file" | "list_directory" => {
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
                "One to 64 bounded contextual text-search queries: { path?, pattern, contextLines? }. Patterns are regular expressions (Rust regex syntax) against files and directories alike; an invalid expression is an error, never a literal fallback. Omitting path searches the working root. This is not semantic symbol inspection.",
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
                    "Required when the target exists: { sha256, byteLength, modifiedAt? } identity returned by an actual read of this file. A mismatch fails with stale_base before mutation. Omit this field entirely when creating a new file — never invent or guess an identity, and never carry one over from a previous call; supplying it for a target that does not exist fails with base_target_missing.",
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
                    "Required current file identity for every operation on an existing file, including each append or finish. Omit it entirely when the target is missing — the start call always creates it, and supplying an invented or carried-over identity for a missing target fails with base_target_missing.",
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

Use Flint's bounded Bash/POSIX-style dialect (not full Bash). Supported shell composition includes pipelines (batch-only; output is not streamed), `&&`, `||`, `;`, `!`, `<`, `>`, `>>`, `2>`, `2>&1`, and `&>`. Supported quoting and expansion includes single/double quotes, backslash escapes, `$VAR`, `${VAR}`, `${VAR:-default}`, `${VAR:=default}`, `${VAR:+alternate}`, `${#VAR}`, `$?` (last status), `$(command)`, `$((arithmetic))`, and `*`/`?` globs.

Flint first-party shell commands/coreutils include `cd`, `pwd`, `echo`, `printf`, `test`, `export`, `unset`, `ls`, `cat`, `mkdir`, `rm`, `cp`, `mv`, `touch`, `head`, `tail`, `wc`, `sort`, `uniq`, `grep`, `sed`, `awk`, and `find`. `grep` supports recursive/contextual matching (`-A`, `-B`, `-C`) and file filters such as `--include`; `sed` supports address ranges, selection/printing, and substitutions; `awk` supports stateful rules with `BEGIN`/`END`, variables/assignments, arithmetic, comparisons, and printing; `find` supports boolean expressions and path, time, and size predicates. Other manifested developer tools include `git`, `cargo`, `rustc`, `bun`, `node`, `python`, and `rg` when installed.

Unsupported shell control flow, functions, arrays, here-documents, process substitution, `eval`, and advanced parameter patterns return a structured error; rewrite with supported syntax or separate tool calls. Never emit PowerShell or CMD syntax."#,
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
                (
                    "disposition",
                    "string",
                    r#"Optional execution disposition: "foreground" (the default) waits for completion with a 30-second backstop, or "background" returns a session/request-owned job handle immediately. Use background for long-lived commands and poll read_command_job."#,
                ),
                (
                    "background",
                    "boolean",
                    r#"Deprecated compatibility alias for disposition="background". Prefer disposition. When true, return immediately with a session/request-owned job handle and poll it with read_command_job."#,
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
                    "Capture failed mandatory command fingerprints as task-start baseline evidence for later deterministic pre-existing-failure comparison. Only meaningful before the workspace has been edited, since a baseline describes the pre-task state: once this lineage has any mutation the flag is ignored and the current state is validated instead. Omit it when resuming or validating work already in progress.",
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
                    "Regular expression (Rust regex syntax) searched across all files under path. Returns matching file paths and line numbers. An invalid expression is an error, never a literal fallback — pass literal: true to match the text verbatim.",
                ),
                (
                    "literal",
                    "boolean",
                    "Optional. Match `keyword` as verbatim text instead of a regular expression.",
                ),
                (
                    "cursor",
                    "string",
                    "Optional. Pass the `nextCursor` from a truncated result to continue from where it stopped. Do not construct one by hand.",
                ),
                (
                    "mode",
                    "string",
                    "Optional. \"matches\" (default) returns matching lines; \"count\" returns only the total, reading every file; \"paths\" returns only the files that contain a match. Use count or paths to size a search before paying context for line bodies.",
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
        "watch_file" => (
            vec!["path"],
            vec![(
                "path",
                "string",
                "File to snapshot, absolute or relative to the project root.\nReturns size, modification time, and a sha256 digest of the contents.\nThis does not notify you of changes: call it again later and compare `digest`.\nA rewrite with identical bytes keeps the same digest even though the timestamp moves.\nReturns exists:false rather than an error when the path is absent.",
            )],
            "low",
            false,
        ),
        "watch_directory" => (
            vec!["path"],
            vec![(
                "path",
                "string",
                "Directory to snapshot, absolute or relative to the project root.\nReturns its immediate entries with sizes and modification times, plus `entriesDigest` over the whole listing.\nThis does not notify you of changes: call it again later and compare `entriesDigest` to detect an add, remove, rename, or resize.\nNot recursive. Returns exists:false rather than an error when the path is absent.",
            )],
            "low",
            false,
        ),
        "run_process_check" => (
            vec!["name"],
            vec![(
                "name",
                "string",
                "Executable filename as it appears in the process list, e.g. llama-server.exe or node.exe.\nThe .exe suffix is optional - node and node.exe both match - and matching is case-insensitive.\nReturns running:true/false, count, the first pid, and a matches array with every pid sharing that name.\nRead matches, not pid, when several copies can be running: a dev loop routinely has more than one node.exe.\nFor richer process inspection, use run_command.",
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
                    "Absolute or workspace-relative path to a .json file. The file is parsed locally, but the model-facing response is bounded. Use pathQuery for a subtree and maxBytes/maxItems/cursor for deterministic pages; a summary or index is not evidence that omitted fields are absent.",
                ),
                (
                    "path_query",
                    "string",
                    "Optional dot-notation query for a subtree within the parsed JSON value, such as scripts.build or dependencies.react. A selected subtree may be complete for the query while remaining partial for the source document.",
                ),
                (
                    "maxBytes",
                    "number",
                    "Optional maximum serialized bytes for this page. The tool applies its hard safety cap and returns a Range view with a continuation when more selected data remains.",
                ),
                (
                    "maxItems",
                    "number",
                    "Optional maximum array/object items in the selected JSON value. The response labels a limited selection; it does not imply omitted items are absent.",
                ),
                (
                    "cursor",
                    "number",
                    "Optional byte cursor for a previously selected JSON value. Use the returned nextRequest rather than guessing offsets.",
                ),
            ],
            "low",
            false,
        ),
        "delegate_agent" => (
            vec!["soul", "objective", "profile", "requires"],
            vec![
                (
                    "soul",
                    "string",
                    "Which configured Subagent soul runs the work: CODING, WRITER, RESEARCH, GENERALIST, or BROWSER. Use GENERALIST for a broad repository task; default is accepted as its alias. The run gets that soul's prompt and tool scope.",
                ),
                (
                    "objective",
                    "string",
                    "What this run must accomplish, stated so it can be worked on without seeing this conversation. It becomes the run's first message.",
                ),
                (
                    "profile",
                    "string",
                    "Required least-authority profile: inspect (project read/search, no writes/commands), artifact (project read/search plus permitted the_cave artifact writes), edit (permitted file mutation, no commands/validation), execute (permitted mutation plus commands/validation), or full (legacy maximum beneath the user's configured ceiling; avoid for new work unless the task truly needs it). Profiles only remove authority.",
                ),
                (
                    "requires",
                    "array",
                    "Required semantic capabilities for this objective. Every entry must be one of project_read, project_search, artifact_write_cave, source_write, command_execute, validation_execute, web_search, browser_control, or debug_control. Pass [] only when the task truly requires no tool authority. Delegation fails before a child is spawned when the selected soul/profile/user configuration cannot satisfy this list.",
                ),
                (
                    "isolation",
                    "string",
                    r#"Optional workspace placement request for THIS delegation only. Omit it to follow the session's placement policy. The only accepted value is "required": the run gets a private child workspace derived from your effective workspace, and the delegation visibly fails (required_isolation_unavailable) when that workspace cannot be prepared. Requesting isolation grants no extra tools, scope, permissions, or resources, and it does not change the session's policy or any other run. Any other value — "shared", "disabled", a path, or an unknown string — is rejected."#,
                ),
            ],
            "medium",
            false,
        ),
        "request_agent_capability_transition" => (
            vec!["run_id", "profile", "requires"],
            vec![
                (
                    "run_id",
                    "string",
                    "Existing delegated run to change. The same run/session/transcript is preserved.",
                ),
                (
                    "profile",
                    "string",
                    "New explicit least-authority profile: inspect, artifact, edit, execute, or full. Widening is validated against the run's bound target, current soul manifest, and product matrix; it never happens implicitly.",
                ),
                (
                    "requires",
                    "array",
                    "Semantic capabilities required after the transition. Entries use the same vocabulary as delegate_agent: project_read, project_search, artifact_write_cave, source_write, command_execute, validation_execute, web_search, browser_control, or debug_control.",
                ),
            ],
            "medium",
            false,
        ),
        "list_agents" => (Vec::new(), Vec::new(), "low", false),
        "read_agent" => (
            vec!["run_id"],
            vec![(
                "run_id",
                "string",
                "The run to read. Returns its status and its full conversation.",
            )],
            "low",
            false,
        ),
        "message_agent" => (
            vec!["run_id", "message"],
            vec![
                ("run_id", "string", "The run to message."),
                (
                    "message",
                    "string",
                    "Default way to redirect or inform a running worker; does not cancel inference. Guidance is durable. For a paused worker, resumes the SAME run and workspace with a new request.",
                ),
                (
                    "correction",
                    "boolean",
                    "True when this is review feedback to fix. The round number is stamped by the system, not by you.",
                ),
            ],
            "medium",
            false,
        ),
        "message_session" => (
            vec!["target", "message"],
            vec![
                (
                    "target",
                    "string",
                    "Exact persisted Main Agent handle such as CAVEMAN 2, full Subagent path such as CAVEMAN 2 · CODING 3, or exact immutable session id. One leading @ is accepted for human-readable handles.",
                ),
                (
                    "message",
                    "string",
                    "Message to deliver durably to that exact agent session. Routing uses the resolved immutable session id; the visible handle is provenance only.",
                ),
            ],
            "medium",
            false,
        ),
        "accept_agent" => (
            vec!["run_id"],
            vec![(
                "run_id",
                "string",
                "The run whose work you are accepting. Only after you have actually inspected it.",
            )],
            "medium",
            false,
        ),
        "stop_agent" => (
            vec!["run_id"],
            vec![(
                "run_id",
                "string",
                "Pause current inference without ending the run. Use message_agent for ordinary guidance. Stop first only when inference must not continue before new guidance; a subsequent message_agent resumes the SAME run. Transcript and workspace are preserved.",
            )],
            "medium",
            false,
        ),
        "takeover_agent" => (
            vec!["run_id"],
            vec![(
                "run_id",
                "string",
                "Permanently end worker autonomy and transfer custody of its workspace/work to Main. Supports paused and failed workers; continue the work yourself.",
            )],
            "medium",
            false,
        ),
        "wait_agent" => (
            vec![],
            vec![
                (
                    "run_ids",
                    "array",
                    "Optional run ids to wait for. Defaults to every run this session delegated.",
                ),
                (
                    "timeout_ms",
                    "number",
                    "How long to block before returning current statuses so you can wait again or move on. Clamped 10000-600000; default 120000.",
                ),
            ],
            "medium",
            false,
        ),
        "read_tool_output" => (
            vec!["toolCallId"],
            vec![
                (
                    "toolCallId",
                    "string",
                    "The exact toolCallId (short tag or full id) shown in a past evidence index entry or citation tag. It addresses the exact durable result; this call returns only a bounded EvidenceView projection of that result.",
                ),
                (
                    "offset",
                    "number",
                    "Character offset to resume from, for durable output too large to return in one call. The returned representation is a Range view and includes coverage; do not treat an omitted range as absent from the source.",
                ),
                (
                    "limit",
                    "number",
                    "Maximum characters to return in this call. Defaults to and is capped at 20000. Use the returned nextOffset/nextRequest to continue. Unknown, expired, incomplete, and out-of-range records remain distinct Error/Omitted states.",
                ),
            ],
            "low",
            false,
        ),
        "read_command_job" | "read_command_output" => (
            vec!["handle"],
            vec![
                (
                    "handle",
                    "string",
                    "Opaque job handle returned by run_command with disposition=background. It is scoped to the exact owning session and request.",
                ),
                (
                    "cursor",
                    "number",
                    "Compatibility cursor. Omit to read from the beginning of the retained window; prefer the stream-specific cursors below.",
                ),
                (
                    "stdoutCursor",
                    "number",
                    "Optional stdout byte cursor returned as nextStdoutCursor by the previous poll.",
                ),
                (
                    "stderrCursor",
                    "number",
                    "Optional stderr byte cursor returned as nextStderrCursor by the previous poll.",
                ),
            ],
            "low",
            false,
        ),
        "stop_command_job" => (
            vec!["handle"],
            vec![(
                "handle",
                "string",
                "Opaque job handle returned by run_command with disposition=background. Only the exact owner session/request may stop it.",
            )],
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
        "browser_open_local" => (
            vec!["path"],
            vec![(
                "path",
                "string",
                "Absolute path to a local HTML file to open in the Code Dweller browser.\nUse this instead of browser_navigate for anything on this machine: file:// is refused, and this is the only way local content becomes a page.\nCode Dweller serves the file's folder read-only over its own loopback endpoint, so the page's relative assets - stylesheets, scripts, images, fonts - load normally as long as they sit inside that folder.\nA file inside the current project opens immediately. A file outside it asks the user for permission first, and this call waits for the answer.\nThe browser panel opens by itself if it is not already open.\nAfter opening, call browser_snapshot for refs before interacting.",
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
"scroll" - scroll the element by a signed pixel delta (pass delta);
"hover" - move the pointer over the element without clicking;
"key" - dispatch a key press (pass key).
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
        "ask_user" => (
            vec!["question", "choices"],
            vec![
                (
                    "question",
                    "string",
                    "The question for the user, stated concretely enough that each choice is self-explanatory.",
                ),
                (
                    "choices",
                    "array",
                    r#"Exactly 2-3 short answer choices. The app automatically appends a free-text "Other" option the user can always answer with; you cannot remove or rename it."#,
                ),
            ],
            "low",
            false,
        ),
        "plan_resume_validate" => (
            vec!["summary"],
            vec![
                (
                    "planId",
                    "string",
                    "Optional interrupted plan id. Usually omitted when this is the active resumed plan.",
                ),
                (
                    "summary",
                    "string",
                    "Concise account of the read-only verification performed and any partial work found.",
                ),
            ],
            "low",
            false,
        ),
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
        // The schema is GENERATED from the measured provider surface, never
        // hand-written (image-generation spec §5). A hand-written schema
        // offering `size` would look reasonable, match the public Images API,
        // and be a fabrication: the provider accepts that key, discards it, and
        // the model would go on to describe the image it asked for rather than
        // the one it got.
        "create_image" => {
            let mut properties = vec![(
                "prompt",
                "string",
                "What to generate, in plain language. Describe the subject, style, and composition.",
            )];
            properties.extend(crate::image_generation::model_facing_tool_properties());
            (vec!["prompt"], properties, "medium", true)
        }
        _ => (Vec::new(), Vec::new(), "low", false),
    };
    let requires_permission = !matches!(
        name,
        "knowledge_search"
            | "knowledge_query"
            | "knowledge_get_registry"
            | "list_agents"
            | "read_agent"
            | "read_tool_output"
            | "read_command_job"
            | "read_command_output"
            | "stop_command_job"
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
        description: tool_description(name),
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
                            items: if key == "choices" && name == "ask_user" {
                                Some(ToolArrayItems {
                                    property_type: "string".to_string(),
                                })
                            } else {
                                None
                            },
                            min_items: (key == "choices" && name == "ask_user").then_some(2),
                            max_items: (key == "choices" && name == "ask_user").then_some(3),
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

#[derive(Debug)]
enum TaggedToolIntent {
    None,
    Complete(NativeToolCallInput),
    Malformed(ToolFormatError),
}

fn strip_markdown_code_fences(content: &str) -> String {
    let mut result = Vec::new();
    let mut inside_fence = false;
    for line in content.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            inside_fence = !inside_fence;
            continue;
        }
        if !inside_fence {
            result.push(line);
        }
    }
    result.join("\n")
}

/// True when text carries tool-call tag markup anywhere in it — a whole call, or
/// only the closing half of one.
///
/// The half-a-call case is the one that matters. An open model that resumes
/// mid-call after a tool failure emits just the tail —
/// `…</parameter><parameter=mode>…</parameter></function></tool_call>` — with no
/// opening `<tool_call>` or `<function=` anywhere, so the function name it wanted
/// never arrives and no extractor can rebuild the call. Detecting the fragment is
/// therefore not a step toward recovering it; it is the only way the turn can be
/// corrected instead of ending silently with nothing.
pub(crate) fn carries_tool_call_markup(text: &str) -> bool {
    let lower = strip_markdown_code_fences(text).to_ascii_lowercase();
    STRAY_TOOL_CALL_OPEN_TAGS
        .iter()
        .any(|tag| lower.contains(tag))
        || lower.contains("</tool_code>")
        || lower.contains("</tool_call>")
        || lower.contains("<function")
        || lower.contains("</function>")
        || lower.contains("<parameter")
        || lower.contains("</parameter>")
}

fn classify_tagged_tool_intent(content: &str) -> TaggedToolIntent {
    let unfenced = strip_markdown_code_fences(content);

    if let Some(call) = detect_tag_wrapped_native_call(&unfenced) {
        return TaggedToolIntent::Complete(call);
    }

    if carries_tool_call_markup(content) {
        return TaggedToolIntent::Malformed(format_error(
            "malformed_tagged_tool_call",
            "Detected tagged tool-call markup, but the structure or arguments were incomplete or malformed.",
            None,
        ));
    }

    TaggedToolIntent::None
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
    // image-generation spec §6.2: the tool row names the provider and the fact
    // that a request left the machine. A generated image must never be the only
    // evidence that a prompt was transmitted.
    if tool_name == "create_image" {
        let prompt = args
            .get("prompt")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .chars()
            .take(80)
            .collect::<String>();
        return Some(format!("ChatGPT (network) · {prompt}"));
    }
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
        .unwrap_or_else(|| "default".to_string())
}

pub(crate) fn string_arg(args: &BTreeMap<String, Value>, key: &str) -> Result<String, String> {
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

/// The evidence contract is stated once, not 37 times.
///
/// It carried no tool-specific information — the identical ~600 characters
/// rode on every entry in the default chat tool set — so it cost ~5,300 tokens
/// on every request to repeat one paragraph. These pin the shape that made it
/// cheap: nothing tool-specific left behind in a description, and the sentence
/// itself still reaching the model.
#[cfg(test)]
mod tool_evidence_contract_tests {
    use super::*;

    /// A tool description must not point the model at a tool the same caller
    /// cannot reach.
    ///
    /// `run_command`'s description says to start long-lived work with
    /// `disposition=background` and then poll `read_command_job`, stop it with
    /// `stop_command_job`, and verify it with `run_process_check` /
    /// `http_request`. Four of those five were in `TOOL_NAMES` and in no
    /// exposure list, so the main agent read an instruction it could not
    /// follow: the call was refused by `ensure_scoped_tool_allowed`, and a
    /// background server could be started but never checked.
    ///
    /// Cross-references between descriptions are worth having — they are how
    /// the model learns a workflow rather than a list of verbs — so this pins
    /// the condition that makes them safe rather than banning them.
    /// Every tool a caller can reach has something to execute it.
    ///
    /// `wait_agent` was in the catalog, in the default chat set, carried a
    /// schema and a bespoke description telling the model exactly when to use
    /// it, and `execute_agent_tool` had handled it since it was written — but
    /// the dispatcher's match arm listed the other seven agent tools and not
    /// this one. Calling it answered "No executor implemented for wait_agent".
    ///
    /// A source contract because `run_tool` is one large async match over
    /// managed state that cannot be constructed in a unit test; what is
    /// checkable, and what was actually wrong, is whether the name appears in
    /// the dispatch at all.
    #[test]
    fn every_reachable_tool_has_an_executor_arm() {
        let source = include_str!("tools.rs");
        // The dispatch surface is two functions: `run_allowed_tool_parts`
        // executes a few tools itself (`run_command` needs containment
        // evaluation before anything runs) and delegates the rest to
        // `run_tool`'s match. A tool is reachable-and-executable if it is
        // named in either.
        let region = |from: &str, to: &str| -> String {
            let start = source.find(from).unwrap_or_else(|| panic!("missing: {from}"));
            let end = source[start..].find(to).unwrap_or_else(|| panic!("missing: {to}"));
            source[start..start + end].to_string()
        };
        let dispatch = region(
            "async fn run_tool(",
            "_ => Err(format!(\"No executor implemented for",
        ) + &region(
            "async fn run_allowed_tool_parts(",
            "let run = run_tool(",
        )
        // The browser arm dispatches by guard — `name if agent::handles(name)`
        // — so the names it executes are spelled out there, not here. They used
        // to appear in this file too, in the headless fallback arm that has
        // since been deleted along with the engine behind it; without this the
        // contract would read that deletion as thirteen tools losing their
        // executor rather than one arm losing its duplicate.
        + include_str!("browser_pane/agent.rs");
        let mut reachable: Vec<&str> = DEFAULT_CHAT_TOOL_NAMES.to_vec();
        for family in ["browser", "debug", "web_search", "verification"] {
            reachable.extend(cave_tool_family_names(family).unwrap_or(&[]));
        }
        let missing: Vec<&str> = reachable
            .into_iter()
            .filter(|name| !dispatch.contains(&format!("\"{name}\"")))
            .collect();
        assert!(
            missing.is_empty(),
            "reachable tools with no executor arm: {missing:?}",
        );
    }

    #[test]
    fn a_default_tool_description_never_names_an_unreachable_tool() {
        let default_set: std::collections::HashSet<&str> =
            DEFAULT_CHAT_TOOL_NAMES.iter().copied().collect();
        let mut broken: Vec<String> = Vec::new();
        for name in DEFAULT_CHAT_TOOL_NAMES {
            let description = tool_description(name);
            for candidate in TOOL_NAMES {
                if *candidate == *name || default_set.contains(candidate) {
                    continue;
                }
                // Whole-word match: `read_file` must not fire on
                // `read_file_range`.
                let named = description
                    .match_indices(candidate)
                    .any(|(at, hit)| {
                        let before = description[..at].chars().next_back();
                        let after = description[at + hit.len()..].chars().next();
                        let boundary = |c: Option<char>| {
                            !c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
                        };
                        boundary(before) && boundary(after)
                    });
                if named {
                    broken.push(format!("{name} points at {candidate}"));
                }
            }
        }
        assert!(
            broken.is_empty(),
            "a default tool's description names a tool outside the default set: {broken:?}",
        );
    }

    #[test]
    fn no_tool_description_repeats_the_evidence_contract() {
        let offenders: Vec<&str> = TOOL_NAMES
            .iter()
            .copied()
            .filter(|name| {
                let description = tool_description(name);
                description.contains("Evidence contract")
                    || description.contains("EvidenceView")
                    || description.contains("bounded continuation")
            })
            .collect();
        assert!(
            offenders.is_empty(),
            "these descriptions still carry the hoisted paragraph: {offenders:?}",
        );
    }

    #[test]
    fn the_contract_still_says_what_it_always_said() {
        // Hoisting moved the sentence; it did not weaken it. Every clause the
        // per-tool copy carried has to survive, or this became a token saving
        // that quietly dropped a rule the model was relying on.
        for clause in [
            "durable and addressable by toolCallId",
            "explicitly labelled EvidenceView",
            "Range is exact only for its declared byte/line range",
            "Summary and Index are generated metadata with no source content",
            "Omitted and Error are not evidence of source absence",
            "Do not claim facts outside declared coverage",
            "nextRequest or read_tool_output for bounded continuation",
        ] {
            assert!(
                TOOL_EVIDENCE_CONTRACT.contains(clause),
                "the hoisted contract dropped: {clause}",
            );
        }
    }

    /// What the change is worth, asserted rather than claimed.
    #[test]
    fn hoisting_removes_the_repeated_paragraph_from_every_default_tool() {
        let per_tool_cost = TOOL_EVIDENCE_CONTRACT.chars().count();
        let repeats = DEFAULT_CHAT_TOOL_NAMES.len();
        // What the old shape sent on every request: one paragraph, once per
        // tool, at the app's standing 4-chars-per-token estimate.
        let saved_chars = per_tool_cost * repeats;
        let saved_tokens = saved_chars.div_ceil(4);
        assert!(
            saved_tokens > 4_000,
            "expected the hoist to be worth thousands of tokens per request, got {saved_tokens}",
        );
        // And what it costs now: exactly one copy, whatever the tool count.
        let hoisted_tokens = per_tool_cost.div_ceil(4);
        assert!(hoisted_tokens * repeats > saved_tokens - hoisted_tokens);
        assert_eq!(
            hoisted_tokens,
            TOOL_EVIDENCE_CONTRACT.chars().count().div_ceil(4),
            "the hoisted cost is one copy and does not scale with the tool count",
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::RunStatus;
    use sha2::Digest;

    /// A fully prepared isolated worker: real repo, real run, real private
    /// checkout with a provisioned containment identity — the same shape the
    /// strict validation tests in tool_loop use.
    fn strict_authority_worker_fixture(
        label: &str,
    ) -> (tempfile::TempDir, CodeDwellerPaths, String) {
        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .output()
                .unwrap();
            assert!(output.status.success(), "git {args:?} failed");
        };
        git(&["init", "--initial-branch", "main"]);
        git(&["config", "user.email", "t@e.test"]);
        git(&["config", "user.name", "t"]);
        std::fs::write(repo.join("App.ts"), "x\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-m", "initial"]);

        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            label.to_string(),
            temp.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        crate::soul_defaults::ensure_seeded(&paths).unwrap();

        let parent = format!("sess-{label}-parent");
        crate::sessions::ensure_session(&paths, &parent, "Parent").unwrap();
        crate::sessions::set_session_workspace_root_raw(
            &paths,
            &parent,
            Some(repo.to_string_lossy().to_string()),
        )
        .unwrap();
        let binding = crate::workspace_assignment::bind_session_for_project_operation(
            &paths,
            &parent,
            None,
            crate::workspace_assignment::ProjectOperation::Delegation,
        )
        .unwrap()
        .unwrap();

        let target =
            crate::worker_workspace::resolve_run_target_binding(&repo.to_string_lossy(), None)
                .unwrap();
        let manifest = crate::soul_registry::strict_manifest_snapshot(&paths, "CODING").unwrap();
        let authority = crate::sessions::RunCreationAuthority {
            lease: crate::sessions::RunCapabilityLease {
                schema_version: crate::sessions::RUN_CAPABILITY_LEASE_SCHEMA_VERSION,
                revision: 1,
                requested_profile: "execute".to_string(),
                requested_requirements: vec!["validation_execute".to_string()],
                spawn_tool_ceiling: vec!["validate_project".to_string()],
                authority_summary: vec![
                    "project_read".to_string(),
                    "command_execute".to_string(),
                    "validation_execute".to_string(),
                ],
                workspace_requirement: crate::sessions::RunWorkspaceRequirement::Isolated,
                matrix_fingerprint: crate::soul_capability_matrix::capability_matrix_fingerprint(
                    "CODING",
                )
                .unwrap(),
                manifest_fingerprint_at_revision: manifest.fingerprint,
                pending_artifact_ref: String::new(),
                created_at: crate::worker_workspace::now_stamp_public(),
            },
            target,
        };
        let created = crate::sessions::create_run_session_with_authority(
            &paths,
            &parent,
            "CODING",
            "worker authority fixture",
            Some(authority),
        )
        .unwrap();
        let run_id = created.session_id().to_string();
        let target = crate::sessions::read_agent_run(&paths, &run_id)
            .unwrap()
            .unwrap()
            .target_binding
            .unwrap();
        let crate::worker_workspace::RunWorkspaceRouting::Isolated(checkout) =
            crate::worker_workspace::prepare_for_run_bound(
                &paths,
                &parent,
                &run_id,
                "CODING",
                "CODING 1",
                "worker authority fixture",
                &target,
                crate::sessions::RunWorkspaceRequirement::Isolated,
            )
            .unwrap()
        else {
            panic!("an isolated lease must prepare a private checkout");
        };
        let _ = checkout;
        let capability_revision = crate::sessions::read_agent_run(&paths, &run_id)
            .unwrap()
            .unwrap()
            .capability_lease
            .as_ref()
            .unwrap()
            .revision;
        crate::workspace_assignment::record_delegation_assignment(
            &paths,
            &run_id,
            &binding,
            crate::workspace_assignment::DelegationIsolationRequest::Omitted,
            &target,
            crate::sessions::RunWorkspaceRequirement::Isolated,
            capability_revision,
        )
        .unwrap();
        (temp, paths, run_id)
    }

    fn shared_authority_fixture(
        label: &str,
    ) -> (tempfile::TempDir, CodeDwellerPaths, String, String) {
        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .args(args)
                .current_dir(&repo)
                .output()
                .unwrap();
            assert!(output.status.success(), "git {args:?} failed");
        };
        git(&["init", "--initial-branch", "main"]);
        git(&["config", "user.email", "t@e.test"]);
        git(&["config", "user.name", "t"]);
        std::fs::write(repo.join("App.ts"), "x\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-m", "initial"]);

        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            label.to_string(),
            temp.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        let parent = format!("sess-{label}-parent");
        crate::sessions::ensure_session(&paths, &parent, "Parent").unwrap();
        crate::sessions::set_session_workspace_root_raw(
            &paths,
            &parent,
            Some(repo.to_string_lossy().to_string()),
        )
        .unwrap();
        crate::workspace_assignment::update_session_workspace_policy(
            &paths,
            &parent,
            1,
            false,
            false,
        )
        .unwrap();
        let binding = crate::workspace_assignment::bind_session_for_project_operation(
            &paths,
            &parent,
            None,
            crate::workspace_assignment::ProjectOperation::Delegation,
        )
        .unwrap()
        .unwrap();
        let target =
            crate::worker_workspace::resolve_run_target_binding(&repo.to_string_lossy(), None)
                .unwrap();
        let lease = crate::sessions::RunCapabilityLease {
            schema_version: crate::sessions::RUN_CAPABILITY_LEASE_SCHEMA_VERSION,
            revision: 1,
            requested_profile: "execute".to_string(),
            requested_requirements: vec!["command_execute".to_string()],
            spawn_tool_ceiling: vec!["run_command".to_string()],
            authority_summary: vec!["project_read".to_string(), "command_execute".to_string()],
            workspace_requirement: crate::sessions::RunWorkspaceRequirement::SharedProjectReadWrite,
            matrix_fingerprint: "f3-shared".to_string(),
            manifest_fingerprint_at_revision: "f3-shared".to_string(),
            pending_artifact_ref: String::new(),
            created_at: crate::worker_workspace::now_stamp_public(),
        };
        let run_id = crate::sessions::create_run_session_with_authority(
            &paths,
            &parent,
            "CODING",
            "shared authority fixture",
            Some(crate::sessions::RunCreationAuthority {
                target: target.clone(),
                lease: lease.clone(),
            }),
        )
        .unwrap()
        .session_id()
        .to_string();
        crate::workspace_assignment::record_delegation_assignment(
            &paths,
            &run_id,
            &binding,
            crate::workspace_assignment::DelegationIsolationRequest::Omitted,
            &target,
            crate::sessions::RunWorkspaceRequirement::SharedProjectReadWrite,
            lease.revision,
        )
        .unwrap();
        (temp, paths, parent, run_id)
    }

    #[test]
    fn flint_authority_fails_closed_for_known_worker_without_trusted_execution() {
        let (_temp, paths, run_id) = strict_authority_worker_fixture("auth-missing");
        let metadata = ToolExecutionMetadata {
            session_id: Some(run_id),
            ..Default::default()
        };
        let error = flint_worker_execution_authority_checked(
            &paths,
            &BTreeMap::new(),
            &metadata,
            crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
        )
        .expect_err("a known worker without trusted execution authority must fail closed");
        assert_eq!(error, crate::worker_execution::WORKER_EXECUTION_AUTHORITY_BLOCKED);
    }

    #[test]
    fn flint_authority_fails_closed_on_mismatched_trusted_source_session() {
        let (_temp, paths, run_id) = strict_authority_worker_fixture("auth-mismatch");
        let metadata = ToolExecutionMetadata {
            session_id: Some(run_id),
            trusted_execution: Some(TrustedToolExecutionContext::new(
                Some("sess-someone-else".to_string()),
                "call-1",
            )),
            ..Default::default()
        };
        let error = flint_worker_execution_authority_checked(
            &paths,
            &BTreeMap::new(),
            &metadata,
            crate::worker_execution::WorkerExecutionRoute::BackgroundFlint,
        )
        .expect_err("a worker whose trusted authority names another session must fail closed");
        assert_eq!(error, crate::worker_execution::WORKER_EXECUTION_AUTHORITY_BLOCKED);
    }

    #[test]
    fn flint_authority_admits_worker_with_matching_trusted_source_session() {
        let (_temp, paths, run_id) = strict_authority_worker_fixture("auth-match");
        let metadata = ToolExecutionMetadata {
            session_id: Some(run_id.clone()),
            trusted_execution: Some(TrustedToolExecutionContext::new(
                Some(run_id.clone()),
                "call-1",
            )),
            ..Default::default()
        };
        let derived = flint_worker_execution_authority_checked(
            &paths,
            &BTreeMap::new(),
            &metadata,
            crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
        )
        .expect("matching trusted authority must bind");
        let (bound_session, authority) =
            derived.expect("a worker launch must carry strict authority");
        assert_eq!(bound_session, run_id);
        assert_eq!(
            authority.route,
            crate::worker_execution::WorkerExecutionRoute::ForegroundFlint
        );
    }

    #[cfg(windows)]
    #[test]
    fn assigned_background_flint_registry_cancels_only_the_exact_owned_process() {
        if !crate::worker_execution::strict_execution_admitted(
            crate::worker_execution::host_containment_assessment(),
        ) {
            return;
        }
        // Canonical route needs the provisioned backend; without it the
        // launch refuses fail-closed before BackgroundOwned transfer.
        if !crate::sandbox_account::canonical_launch_state_available_for_test() {
            eprintln!("F3SKIP background_registry: no provisioned sandbox account in this environment");
            return;
        }

        let (_temp, paths, parent, run_id) = shared_authority_fixture("background-real");
        crate::sandbox_account::mirror_canonical_launch_state_for_test(&paths.data_root)
            .expect("mirror canonical sandbox launch binding into background Flint fixture");
        let request_id = "request-background-real".to_string();
        let metadata = ToolExecutionMetadata {
            session_id: Some(run_id.clone()),
            request_id: Some(request_id.clone()),
            trusted_execution: Some(TrustedToolExecutionContext::new(
                Some(run_id.clone()),
                "call-background-real",
            )),
            ..Default::default()
        };
        let mut args = BTreeMap::new();
        args.insert("command".to_string(), json!("ping 127.0.0.1 -n 30 -w 1000"));
        args.insert("disposition".to_string(), json!("background"));
        let mut authority = flint_worker_execution_authority_checked(
            &paths,
            &args,
            &metadata,
            crate::worker_execution::WorkerExecutionRoute::BackgroundFlint,
        )
        .unwrap();
        let state = crate::background_commands::BackgroundCommandState::default();
        let registration = register_background_flint_execution(&state, &metadata, &mut authority)
            .unwrap_or_else(|_| panic!("background Flint registration must succeed"));
        let handle = registration.handle.clone();
        assert_eq!(registration.session_id, run_id);
        assert_eq!(registration.request_id, request_id);
        let (_, authority) = authority.expect("assigned shared child must carry strict authority");
        assert_eq!(authority.background_handle.as_deref(), Some(handle.as_str()));

        let system_root = std::env::var_os("SystemRoot").expect("Windows SystemRoot");
        let ping = PathBuf::from(system_root).join("System32").join("ping.exe");
        assert!(ping.is_file());
        let bytes = std::fs::read(&ping).unwrap();
        let mut hasher = sha2::Sha256::new();
        hasher.update(&bytes);
        let ping_sha256 = format!("{:x}", hasher.finalize());
        let assignment =
            crate::workspace_assignment::resolve_execution_assignment(&paths, &run_id).unwrap();

        let cancel_observer = registration.sink.clone();
        let cancel_check: crate::agent_subprocess::CancelCheck =
            Arc::new(move || cancel_observer.cancelled());
        let output_observer = registration.sink.clone();
        let output_sink: crate::agent_subprocess::OutputSink = Arc::new(move |stdout, bytes| {
            if stdout {
                output_observer.stdout(bytes);
            } else {
                output_observer.stderr(bytes);
            }
        });
        let worker_paths = paths.clone();
        let worker_run = run_id.clone();
        let worker_root = PathBuf::from(&assignment.effective_root);
        let worker = std::thread::spawn(move || {
            crate::flint_host::spawn_assigned_external_program(
                &worker_paths,
                &worker_run,
                &authority,
                ping,
                &ping_sha256,
                vec![
                    "127.0.0.1".to_string(),
                    "-n".to_string(),
                    "30".to_string(),
                    "-w".to_string(),
                    "1000".to_string(),
                ],
                worker_root,
                Vec::new(),
                Box::new(std::io::empty()),
                Some(std::time::Duration::from_secs(40)),
                Some(cancel_check),
                Some(output_sink),
            )
        });

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let background_owner = loop {
            let root = crate::worker_execution::execution_owners_root(&paths);
            let found = std::fs::read_dir(&root).ok().and_then(|entries| {
                entries.flatten().find_map(|entry| {
                    if entry.path().extension().and_then(|value| value.to_str()) != Some("json") {
                        return None;
                    }
                    let bytes = std::fs::read(entry.path()).ok()?;
                    let owner: crate::worker_execution::DurableExecutionOwner =
                        serde_json::from_slice(&bytes).ok()?;
                    if owner.permit.admission.run_session_id == run_id
                        && matches!(
                            owner.state,
                            crate::worker_execution::ExecutionOwnershipState::BackgroundOwned { .. }
                        )
                    {
                        Some(owner)
                    } else {
                        None
                    }
                })
            });
            if let Some(owner) = found {
                break owner;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "production background registration never transferred the real process to BackgroundOwned"
            );
            std::thread::sleep(std::time::Duration::from_millis(25));
        };
        assert_eq!(background_owner.permit.admission.process_owner, run_id);
        match &background_owner.state {
            crate::worker_execution::ExecutionOwnershipState::BackgroundOwned { lease, .. } => {
                assert_eq!(lease.owner_id, background_owner.owner_id);
                assert_eq!(lease.background_handle, handle);
            }
            other => panic!("expected BackgroundOwned, got {other:?}"),
        }

        assert!(
            cancel_background_command_owned(&state, &handle, &parent, &request_id).is_err(),
            "Main may not cancel a child-owned background handle"
        );
        assert!(!state.is_cancel_requested(&handle));
        cancel_background_command_owned(&state, &handle, &run_id, &request_id).unwrap();
        assert!(state.is_cancel_requested(&handle));

        let output = worker.join().unwrap().unwrap();
        assert_eq!(output.exit_code, Some(137));
        state.finish(
            &handle,
            crate::background_commands::BackgroundCommandStatus::Cancelled,
            output.exit_code,
            output.native_exit_code.map(|code| code as i32),
        );
        let snapshot = state
            .snapshot(&handle, 0, &run_id, &request_id, None)
            .unwrap();
        assert_eq!(snapshot.status, "cancelled");
        let finalized = crate::worker_execution::load_execution_owner(
            &paths,
            &background_owner.owner_id,
        )
        .unwrap();
        assert!(matches!(
            finalized.state,
            crate::worker_execution::ExecutionOwnershipState::Finalized {
                kind: crate::worker_execution::ExecutionFinalizationKind::ProcessExited,
                background_lease: Some(_),
                ..
            }
        ));
    }

    #[test]
    fn unassigned_compatibility_stays_explicit_but_assigned_main_uses_generalized_authority() {
        let temp = tempfile::TempDir::new().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "auth-plain".to_string(),
            temp.path().join("source"),
        );
        paths.ensure_directories().unwrap();

        // No session id and no backend-stamped trusted owner is unknown
        // authority. F3 must refuse before Flint can choose the ordinary host.
        let metadata = ToolExecutionMetadata::default();
        let error = flint_worker_execution_authority_checked(
            &paths,
            &BTreeMap::new(),
            &metadata,
            crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
        )
        .unwrap_err();
        assert!(error.starts_with("execution_assignment_unavailable"), "{error}");

        // A named but unknown owner is NOT compatibility. F3 requires typed
        // refusal instead of treating missing assignment state as a weaker
        // ordinary-host lane.
        let metadata = ToolExecutionMetadata {
            session_id: Some("sess-not-a-worker".to_string()),
            ..Default::default()
        };
        let error = flint_worker_execution_authority_checked(
            &paths,
            &BTreeMap::new(),
            &metadata,
            crate::worker_execution::WorkerExecutionRoute::BackgroundFlint,
        )
        .unwrap_err();
        assert!(error.starts_with("execution_assignment_unavailable"), "{error}");

        // Naming the same unknown owner in trusted metadata does not make that
        // identity authoritative either.
        let metadata = ToolExecutionMetadata {
            session_id: Some("sess-not-a-worker".to_string()),
            trusted_execution: Some(TrustedToolExecutionContext::new(
                Some("sess-not-a-worker".to_string()),
                "call-1",
            )),
            ..Default::default()
        };
        let error = flint_worker_execution_authority_checked(
            &paths,
            &BTreeMap::new(),
            &metadata,
            crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
        )
        .unwrap_err();
        assert!(error.starts_with("execution_assignment_unavailable"), "{error}");

        let (_temp, assigned_paths, main, _shared) = shared_authority_fixture("auth-main-assigned");
        let assigned_main = ToolExecutionMetadata {
            session_id: Some(main.clone()),
            trusted_execution: Some(TrustedToolExecutionContext::new(
                Some(main.clone()),
                "call-main",
            )),
            ..Default::default()
        };
        let derived = flint_worker_execution_authority_checked(
            &assigned_paths,
            &BTreeMap::new(),
            &assigned_main,
            crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
        )
        .unwrap()
        .expect("an assigned Main session uses generalized strict execution authority");
        assert_eq!(derived.0, main);
    }

    #[test]
    fn shared_child_identity_cannot_hide_behind_a_weaker_envelope() {
        let (_temp, paths, _parent, shared) = shared_authority_fixture("auth-shared-smuggle");
        let metadata = ToolExecutionMetadata {
            session_id: Some("sess-unassigned-envelope".to_string()),
            trusted_execution: Some(TrustedToolExecutionContext::new(
                Some(shared),
                "call-shared-smuggle",
            )),
            ..Default::default()
        };
        let error = flint_worker_execution_authority_checked(
            &paths,
            &BTreeMap::new(),
            &metadata,
            crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
        )
        .unwrap_err();
        assert_eq!(error, crate::worker_execution::WORKER_EXECUTION_AUTHORITY_BLOCKED);
    }

    #[test]
    fn assigned_identity_in_trusted_or_binding_metadata_cannot_reach_powershell() {
        let (_temp, paths, _parent, shared) = shared_authority_fixture("powershell-shared-smuggle");
        let trusted_only = ToolExecutionMetadata {
            trusted_execution: Some(TrustedToolExecutionContext::new(
                Some(shared.clone()),
                "call-powershell-trusted",
            )),
            ..Default::default()
        };
        assert_eq!(
            ensure_powershell_route_available(&paths, &trusted_only).unwrap_err(),
            crate::worker_execution::AGENT_WORKER_POWERSHELL_INCOMPATIBLE
        );

        let binding_only = ToolExecutionMetadata {
            binding_id: Some(shared),
            ..Default::default()
        };
        assert_eq!(
            ensure_powershell_route_available(&paths, &binding_only).unwrap_err(),
            crate::worker_execution::AGENT_WORKER_POWERSHELL_INCOMPATIBLE
        );
    }

    #[test]
    fn durable_unassigned_flint_owner_cannot_downgrade_to_default_host() {
        let temp = tempfile::TempDir::new().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "auth-unassigned-durable".to_string(),
            temp.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        let session_id = "sess-durable-unassigned";
        crate::sessions::ensure_session(&paths, session_id, "Unassigned").unwrap();
        let metadata = ToolExecutionMetadata {
            session_id: Some(session_id.to_string()),
            trusted_execution: Some(TrustedToolExecutionContext::new(
                Some(session_id.to_string()),
                "call-unassigned",
            )),
            ..Default::default()
        };
        let error = flint_worker_execution_authority_checked(
            &paths,
            &BTreeMap::new(),
            &metadata,
            crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
        )
        .unwrap_err();
        assert!(error.starts_with("execution_assignment_unavailable"), "{error}");
    }

    #[test]
    fn worker_identity_in_a_trusted_field_cannot_hide_behind_a_non_worker_envelope() {
        let (_temp, paths, run_id) = strict_authority_worker_fixture("auth-smuggle");
        // The durable session identity presents as an ordinary non-worker
        // session, while the backend-stamped trusted source names a real
        // isolated worker. Splitting the identity across fields must fail
        // closed, never drop the call to the ordinary parent-token lane.
        let metadata = ToolExecutionMetadata {
            session_id: Some("sess-not-a-worker".to_string()),
            trusted_execution: Some(TrustedToolExecutionContext::new(
                Some(run_id.clone()),
                "call-1",
            )),
            ..Default::default()
        };
        let error = flint_worker_execution_authority_checked(
            &paths,
            &BTreeMap::new(),
            &metadata,
            crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
        )
        .expect_err("a worker identity behind a non-worker envelope must fail closed");
        assert_eq!(error, crate::worker_execution::WORKER_EXECUTION_AUTHORITY_BLOCKED);
        let _ = run_id;
    }

    #[test]
    fn direct_argv_route_fails_closed_for_worker_even_when_provenance_drifts() {
        let (_temp, paths, run_id) = strict_authority_worker_fixture("argv-route");
        let trusted_origin = ToolExecutionMetadata {
            session_id: Some(run_id.clone()),
            origin: Some(ActionOrigin::UserApprovedBroker),
            ..Default::default()
        };
        assert_eq!(metadata_origin(&trusted_origin), ActionOrigin::UserApprovedBroker);
        assert!(!crate::agent_subprocess::provenance_for_origin(metadata_origin(&trusted_origin))
            .is_agent_raw_shell());
        assert_eq!(
            ensure_direct_argv_route_available(&paths, &trusted_origin),
            Err(crate::worker_execution::WORKER_DIRECT_ARGV_UNAVAILABLE.to_string())
        );

        // The backend-stamped identity is also sufficient to identify the
        // worker. Omitting the wire-visible session id must not open a side
        // door to the direct foreground/background argv launchers.
        let trusted_source_only = ToolExecutionMetadata {
            origin: Some(ActionOrigin::UserApprovedBroker),
            trusted_execution: Some(TrustedToolExecutionContext::new(
                Some(run_id.clone()),
                "call-argv-route",
            )),
            ..Default::default()
        };
        assert_eq!(
            ensure_direct_argv_route_available(&paths, &trusted_source_only),
            Err(crate::worker_execution::WORKER_DIRECT_ARGV_UNAVAILABLE.to_string())
        );

        let binding_only = ToolExecutionMetadata {
            origin: Some(ActionOrigin::UserApprovedBroker),
            binding_id: Some(run_id),
            ..Default::default()
        };
        assert_eq!(
            ensure_direct_argv_route_available(&paths, &binding_only),
            Err(crate::worker_execution::WORKER_DIRECT_ARGV_UNAVAILABLE.to_string())
        );
    }

    #[test]
    fn worker_authority_refusal_is_typed_as_execution_blocked() {
        let parts = agent_subprocess_error_tool_result_parts(
            crate::agent_subprocess::AgentSubprocessError::Runtime(
                crate::worker_execution::WORKER_EXECUTION_AUTHORITY_BLOCKED.to_string(),
            ),
        );
        assert_eq!(parts.error_kind.as_deref(), Some("execution-blocked"));
        assert_eq!(parts.recoverable, Some(false));
    }

    #[test]
    fn worker_direct_argv_refusal_is_typed_and_names_the_unsupported_route() {
        let parts = agent_subprocess_error_tool_result_parts(
            crate::agent_subprocess::AgentSubprocessError::Runtime(
                crate::worker_execution::WORKER_DIRECT_ARGV_UNAVAILABLE.to_string(),
            ),
        );
        assert_eq!(parts.error_kind.as_deref(), Some("execution-blocked"));
        assert_eq!(parts.recoverable, Some(false));
        assert!(
            parts
                .error
                .as_deref()
                .is_some_and(|message| message.contains("direct argv")),
            "the refusal must describe the actual unsupported route"
        );
    }

    #[test]
    fn containment_block_is_classified_as_execution_blocked_not_runtime_failure() {
        let parts = agent_subprocess_error_tool_result_parts(
            crate::agent_subprocess::AgentSubprocessError::Runtime(
                crate::worker_execution::containment_blocked_message(),
            ),
        );

        assert_eq!(parts.error_kind.as_deref(), Some("execution-blocked"));
        assert_eq!(parts.recoverable, Some(false));
        assert!(
            parts
                .error
                .as_deref()
                .is_some_and(|message| message.contains("strict containment is unavailable"))
        );
    }

    #[test]
    fn worker_powershell_refusal_is_typed_recoverable_and_names_the_limitation() {
        let parts = agent_subprocess_error_tool_result_parts(
            crate::agent_subprocess::AgentSubprocessError::Runtime(
                crate::worker_execution::AGENT_WORKER_POWERSHELL_INCOMPATIBLE.to_string(),
            ),
        );
        assert_eq!(
            parts.error_kind.as_deref(),
            Some("worker-powershell-incompatible")
        );
        assert_eq!(parts.recoverable, Some(true));
        assert!(
            parts
                .error
                .as_deref()
                .is_some_and(|message| message.contains("80070005"))
        );
    }

    #[test]
    fn agent_powershell_fallback_refusal_is_recoverable_but_runtime_failures_stay_terminal() {
        let fallback = agent_subprocess_error_tool_result_parts(
            crate::agent_subprocess::AgentSubprocessError::Runtime(
                "PowerShell is an explicit fallback lane and requires a user-selected verbatim-shell action; Flint never falls through automatically".to_string(),
            ),
        );
        assert_eq!(
            fallback.error_kind.as_deref(),
            Some("shell-fallback-rejected")
        );
        assert_eq!(fallback.recoverable, Some(true));

        let runtime = agent_subprocess_error_tool_result_parts(
            crate::agent_subprocess::AgentSubprocessError::Runtime(
                "actual subprocess runtime failure".to_string(),
            ),
        );
        assert_eq!(runtime.error_kind.as_deref(), Some("os-runtime-failure"));
        assert_eq!(runtime.recoverable, Some(false));
    }

    fn oracle_paths(label: &str) -> crate::paths::CodeDwellerPaths {
        let root = tempfile::tempdir().unwrap();
        // Leak the tempdir on purpose: session writes must outlive the paths
        // for the duration of the test process. Tests are short-lived.
        let root = root.into_path();
        crate::paths::CodeDwellerPaths::from_roots(
            root.join("data"),
            label.to_string(),
            root.join("source"),
        )
    }

    fn delegated_run(paths: &crate::paths::CodeDwellerPaths, parent: &str) -> String {
        crate::sessions::ensure_session(paths, parent, "Parent").unwrap();
        let run = crate::sessions::create_legacy_run_session_fixture(paths, parent, "CODING", "objective").unwrap();
        let run_session_id = run.session_id().to_string();
        crate::sessions::mark_run_working(paths, &run_session_id, "request-1", "answer-1").unwrap();
        run_session_id
    }

    fn leased_test_run(
        paths: &crate::paths::CodeDwellerPaths,
        parent_label: &str,
        soul_id: &str,
        workspace_root: &Path,
        spawn_tool_ceiling: &[&str],
        authority_summary: &[&str],
    ) -> String {
        paths.ensure_directories().unwrap();
        std::fs::create_dir_all(workspace_root).unwrap();
        crate::soul_defaults::ensure_seeded(paths).unwrap();
        let parent = format!("sess-{}", Uuid::new_v4());
        crate::sessions::ensure_session(paths, &parent, &format!("Parent {parent_label}")).unwrap();
        let manifest = crate::soul_registry::strict_manifest_snapshot(paths, soul_id).unwrap();
        let authority = crate::sessions::RunCreationAuthority {
            target: crate::sessions::RunTargetBinding {
                schema_version: crate::sessions::RUN_TARGET_BINDING_SCHEMA_VERSION,
                effective_workspace_root: workspace_root.to_string_lossy().to_string(),
                repository_root: None,
                selected_relative_scope: None,
                project_id: None,
            },
            lease: crate::sessions::RunCapabilityLease {
                schema_version: crate::sessions::RUN_CAPABILITY_LEASE_SCHEMA_VERSION,
                revision: 1,
                requested_profile: if authority_summary.contains(&"artifact_write_cave") {
                    "artifact".to_string()
                } else {
                    "inspect".to_string()
                },
                requested_requirements: authority_summary
                    .iter()
                    .map(|value| (*value).to_string())
                    .collect(),
                spawn_tool_ceiling: spawn_tool_ceiling
                    .iter()
                    .map(|value| (*value).to_string())
                    .collect(),
                authority_summary: authority_summary
                    .iter()
                    .map(|value| (*value).to_string())
                    .collect(),
                workspace_requirement: crate::sessions::RunWorkspaceRequirement::SharedProjectReadOnly,
                matrix_fingerprint: crate::soul_capability_matrix::capability_matrix_fingerprint(soul_id)
                    .unwrap(),
                manifest_fingerprint_at_revision: manifest.fingerprint,
                pending_artifact_ref: String::new(),
                created_at: chrono::Local::now().to_rfc3339(),
            },
        };
        crate::sessions::create_run_session_with_authority(
            paths,
            &parent,
            soul_id,
            "leased test objective",
            Some(authority),
        )
        .unwrap()
        .session_id()
        .to_string()
    }

    fn trusted_run_metadata(run_session_id: &str) -> ToolExecutionMetadata {
        let mut metadata = ToolExecutionMetadata::default();
        metadata.trusted_execution = Some(TrustedToolExecutionContext::new(
            Some(run_session_id.to_string()),
            "tool-call-test",
        ));
        metadata
    }

    fn normalized_test_call(name: &str) -> NormalizedToolCall {
        NormalizedToolCall {
            id: format!("call-{name}"),
            name: name.to_string(),
            arguments: BTreeMap::new(),
            source: ToolTransportSource::Native,
            raw: None,
            repair: None,
        }
    }

    #[test]
    fn durable_run_tool_gate_cannot_call_outside_persisted_lease() {
        let paths = oracle_paths("p65-lease-ceiling");
        let workspace = paths.source_root.join("workspace");
        let run_id = leased_test_run(
            &paths,
            "parent-p65-lease",
            "CODING",
            &workspace,
            &["read_file"],
            &["project_read"],
        );
        let metadata = trusted_run_metadata(&run_id);

        ensure_durable_run_tool_allowed(&paths, &normalized_test_call("read_file"), &metadata)
            .expect("leased tool remains admitted");
        let error = ensure_durable_run_tool_allowed(
            &paths,
            &normalized_test_call("run_command"),
            &metadata,
        )
        .expect_err("soul authority cannot widen the persisted run lease");
        assert!(error.contains("outside the delegated run capability lease"));
    }

    #[test]
    fn durable_run_tool_gate_rejects_forged_wire_run_identity() {
        let paths = oracle_paths("p65-forged-run-identity");
        let workspace = paths.source_root.join("workspace");
        let run_id = leased_test_run(
            &paths,
            "parent-p65-forged",
            "CODING",
            &workspace,
            &["read_file"],
            &["project_read"],
        );
        let call = normalized_test_call("run_command");

        for claim in ["session_id", "binding_id"] {
            let mut forged = ToolExecutionMetadata::default();
            forged.allowed_tools = Some(vec!["run_command".to_string()]);
            if claim == "session_id" {
                forged.session_id = Some(run_id.clone());
            } else {
                forged.binding_id = Some(run_id.clone());
            }
            let error = ensure_durable_run_tool_allowed(&paths, &call, &forged)
                .expect_err("wire-visible run identity must not impersonate durable authority");
            assert!(error.contains("requires trusted backend source identity"));
        }
    }

    #[test]
    fn durable_run_tool_gate_treats_empty_current_grant_as_zero_authority() {
        let paths = oracle_paths("p65-empty-current-grant");
        let workspace = paths.source_root.join("workspace");
        let run_id = leased_test_run(
            &paths,
            "parent-p65-empty",
            "CODING",
            &workspace,
            &["read_file"],
            &["project_read"],
        );

        let manifest_path = crate::soul_defaults::manifest_path(&paths.souls, "CODING");
        let mut manifest = crate::soul_defaults::read_manifest(&manifest_path, "CODING").unwrap();
        manifest.tools.clear();
        crate::soul_defaults::write_manifest(&manifest_path, &manifest).unwrap();

        let error = ensure_durable_run_tool_allowed(
            &paths,
            &normalized_test_call("read_file"),
            &trusted_run_metadata(&run_id),
        )
        .expect_err("an empty current manifest grant must remain zero authority");
        assert!(error.contains("revoked by the current soul manifest"));
    }

    #[test]
    fn shared_artifact_write_routes_to_pending_store_and_refuses_escape() {
        let paths = oracle_paths("p65-shared-artifact-routing");
        let workspace = paths.source_root.join("workspace");
        let cave = workspace.join("the_cave");
        std::fs::create_dir_all(&cave).unwrap();
        let parent_target = cave.join("report.md");
        std::fs::write(&parent_target, "parent checkout stays unchanged\n").unwrap();

        let run_id = leased_test_run(
            &paths,
            "parent-p65-artifact",
            "WRITER",
            &workspace,
            &["write_file"],
            &["artifact_write_cave"],
        );
        let metadata = trusted_run_metadata(&run_id);
        let args = BTreeMap::from([
            (
                "path".to_string(),
                Value::String(parent_target.to_string_lossy().to_string()),
            ),
            (
                "content".to_string(),
                Value::String("private worker draft\n".to_string()),
            ),
        ]);

        let (routed, pending_root) = delegated_artifact_execution_args(
            &paths,
            "write_file",
            &args,
            &metadata,
        )
        .expect("shared artifact routing succeeds")
        .expect("shared artifact write is redirected");
        let routed_path = PathBuf::from(routed["path"].as_str().unwrap());
        assert!(routed_path.starts_with(&pending_root));
        assert_eq!(routed_path, pending_root.join("report.md"));

        let execution_metadata = delegated_artifact_execution_metadata(&metadata, &pending_root);
        write_file(&paths, &routed, false, &execution_metadata)
            .expect("backend-routed pending artifact write succeeds");
        assert_eq!(
            std::fs::read_to_string(&parent_target).unwrap(),
            "parent checkout stays unchanged\n"
        );
        assert_eq!(
            std::fs::read_to_string(&routed_path).unwrap(),
            "private worker draft\n"
        );

        let escape = BTreeMap::from([
            (
                "path".to_string(),
                Value::String(
                    workspace
                        .join("the_cave")
                        .join("..")
                        .join("escape.md")
                        .to_string_lossy()
                        .to_string(),
                ),
            ),
            ("content".to_string(), Value::String("escape".to_string())),
        ]);
        let error = delegated_artifact_execution_args(
            &paths,
            "write_file",
            &escape,
            &metadata,
        )
        .expect_err("cave-relative parent traversal must be rejected");
        assert!(error.contains("invalid cave-relative artifact path"));
    }

    /// B2: a run-owned permission attention record carries the trusted
    /// identity tuple - owner stays the RUN session, parent/run-id/display
    /// name ride along as routing metadata, target is the agents surface.
    #[test]
    fn permission_attention_record_carries_run_identity() {
        let paths = oracle_paths("b2-attention-run");
        let parent = "sess-b2-parent";
        let run_session_id = delegated_run(&paths, parent);

        let record = permission_attention_record(
            &paths,
            &run_session_id,
            "toolperm-123",
            Some("req-9"),
            "search_files",
            "read-only tool",
        );

        // Ownership did not move.
        assert_eq!(record.owner.session_id, run_session_id);
        // The bogus run_id = request_id usage is gone: the run id is the
        // delegated run session itself, and the parent rides beside it.
        assert_eq!(record.owner.run_id.as_deref(), Some(run_session_id.as_str()));
        assert_eq!(record.owner.subagent_id.as_deref(), Some(run_session_id.as_str()));
        assert_eq!(record.owner.parent_session_id.as_deref(), Some(parent));
        // Labeled with the run's display name, not a raw session id.
        assert!(record.title.starts_with("CODING"), "{}", record.title);
        assert!(record.title.contains("needs approval"), "{}", record.title);
        assert!(record.target_panel.as_deref() == Some("agents"));
    }

    /// B2: a permission raised by an ordinary (non-run) session keeps the
    /// chat-targeted shape - no run identity is fabricated.
    #[test]
    fn permission_attention_record_for_plain_session_stays_chat_shaped() {
        let paths = oracle_paths("b2-attention-chat");
        let session = "sess-b2-plain";
        crate::sessions::ensure_session(&paths, session, "Parent").unwrap();

        let record = permission_attention_record(
            &paths,
            session,
            "toolperm-456",
            None,
            "run_command",
            "mutating",
        );

        assert_eq!(record.owner.session_id, session);
        assert_eq!(record.owner.run_id, None);
        assert_eq!(record.owner.parent_session_id, None);
        assert_eq!(record.title, "Permission required");
        assert_eq!(record.target_panel.as_deref(), Some("chat"));
        assert_eq!(record.owner.request_id.as_deref(), Some("toolperm-456"));
    }

    /// B2: resolution clears the attention record - allow, deny, timeout,
    /// and cancellation all funnel through the same resolve call, so a stale
    /// "needs approval" item can never outlive its pending permission.
    #[test]
    fn permission_attention_resolves_with_the_prompt() {
        let paths = oracle_paths("b2-attention-resolve");
        let parent = "sess-b2-resolve-parent";
        let run_session_id = delegated_run(&paths, parent);
        let record = permission_attention_record(
            &paths,
            &run_session_id,
            "toolperm-789",
            None,
            "search_files",
            "read-only tool",
        );
        session_attention::append_attention(&paths, record).unwrap();
        assert!(!crate::session_attention::list_unread_attention(
            &paths,
            &run_session_id
        )
        .unwrap()
        .is_empty());

        let resolved = session_attention::resolve_attention_with_record(
            &paths,
            &run_session_id,
            &permission_attention_id("toolperm-789"),
        )
        .unwrap()
        .expect("the prompt's attention record resolves");
        assert!(resolved.resolved_at.is_some());
        assert!(crate::session_attention::list_unread_attention(
            &paths,
            &run_session_id
        )
        .unwrap()
        .is_empty());
    }

    /// B2 guard: the attention record for a paused run still resolves as a
    /// run-owned record - the identity comes
    /// from the durable run record, not from live status. Pinned because a
    /// future "only for Working runs" shortcut would silently strand the
    /// routing metadata.
    #[test]
    fn permission_attention_identity_survives_paused_run_status() {
        let paths = oracle_paths("b2-attention-paused");
        let parent = "sess-b2-paused-parent";
        let run_session_id = delegated_run(&paths, parent);
        crate::sessions::set_run_status(&paths, &run_session_id, RunStatus::Stopped).unwrap();

        let record = permission_attention_record(
            &paths,
            &run_session_id,
            "toolperm-999",
            None,
            "search_files",
            "read-only tool",
        );
        assert_eq!(record.owner.run_id.as_deref(), Some(run_session_id.as_str()));
        assert_eq!(record.owner.parent_session_id.as_deref(), Some(parent));
    }


    /// image-generation spec §5. The registry entry is where the seam actually
    /// pays off, so it is checked here rather than only inside the module: the
    /// schema is generated from the measured provider surface, and the
    /// description carries the egress disclosure a model reads when deciding
    /// whether to call the tool. A `size` parameter appearing here would mean
    /// the model can request a geometry the provider silently discards.
    #[test]
    fn create_image_is_registered_with_a_generated_schema_and_its_disclosure() {
        let definition = registry()
            .into_iter()
            .find(|tool| tool.name == "create_image")
            .expect("create_image is in the tool registry");
        assert!(definition.requires_permission);
        assert!(definition.requires_network_check);
        assert_eq!(definition.input_schema.required, vec!["prompt".to_string()]);
        assert!(definition.description.contains("ChatGPT"));
        assert!(definition.description.contains("subscription"));
        let properties = &definition.input_schema.properties;
        assert!(properties.contains_key("prompt"));
        assert!(properties.contains_key("output_format"));
        for absent in ["size", "quality", "aspect_ratio", "width", "height", "moderation"] {
            assert!(
                !properties.contains_key(absent),
                "{absent} must not be offered to the model"
            );
        }
    }

    /// §6.2 — the row names the provider and the fact that a request left the
    /// machine, so a local-model session cannot present the egress as local.
    #[test]
    fn create_image_row_target_discloses_the_network_hop() {
        let args = BTreeMap::from([(
            "prompt".to_string(),
            Value::from("a lighthouse in fog"),
        )]);
        let target = tool_target("create_image", &args).expect("a target");
        assert!(target.contains("ChatGPT"));
        assert!(target.contains("network"));
        assert!(target.contains("lighthouse"));
    }

    // ToolLoop Reliability and Efficiency Spec §11.2 — the partial-timing
    // side-channel round-trips whatever stages were reached, and draining it
    // (success or error path) leaves no residue for the next call reusing
    // the same id.
    #[test]
    fn partial_tool_timing_round_trips_and_drains() {
        let id = format!("test-tool-call:{}", Uuid::new_v4());
        assert!(take_partial_tool_timing(&id).is_none());

        stash_partial_tool_timing(&id, |t| t.normalized_at = Some("t0".to_string()));
        stash_partial_tool_timing(&id, |t| t.queued_at = Some("t1".to_string()));
        // Deliberately no started_at stash — simulates an error that occurred
        // between queueing and dispatch, which is the exact gap this fix targets.

        let snapshot = take_partial_tool_timing(&id).expect("partial timing was stashed");
        assert_eq!(snapshot.normalized_at.as_deref(), Some("t0"));
        assert_eq!(snapshot.queued_at.as_deref(), Some("t1"));
        assert_eq!(snapshot.started_at, None);

        // Drained: a second take (e.g. success path double-cleanup) finds nothing.
        assert!(take_partial_tool_timing(&id).is_none());
    }

    use crate::paths::CodeDwellerPaths;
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
    fn flint_resource_interruption_is_typed_separately_from_execution_failure() {
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        let error = crate::flint::FlintError::runtime(
            crate::flint::FlintErrorCode::ExecutionFailed,
            format!(
                "{} worker storage growth reached the monitored pause threshold",
                crate::worker_execution::WORKER_RESOURCE_INTERRUPTED_PREFIX
            ),
        );
        let parts = flint_error_tool_result_parts(error, &vault);

        assert_eq!(parts.permission, "resource-interrupted");
        assert_eq!(parts.error_kind.as_deref(), Some("worker-resource-interrupted"));
        assert_eq!(parts.recoverable, Some(true));
        assert_eq!(terminal_tool_status(&parts), "blocked");
        assert_eq!(
            structured_failure_cause(&parts, "blocked"),
            "resource_interrupted"
        );
        let output = parts.output.as_ref().expect("typed output");
        assert_eq!(output["resourceInterruption"], json!(true));
        assert!(output["resourceReason"]
            .as_str()
            .is_some_and(|reason| reason.contains("storage growth")));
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
    fn resume_verification_tools_are_read_only_and_exclude_plan_mutation() {
        let allowed = crate::tools::resume_verification_tool_names();
        assert!(allowed.contains(&"read_file".to_string()));
        assert!(allowed.contains(&"git_diff".to_string()));
        assert!(allowed.contains(&"validate_project".to_string()));
        for mutation in [
            "write_file",
            "write_file_chunked",
            "edit_file",
            "apply_patch",
            "plan_task_update",
            "knowledge_write",
        ] {
            assert!(!allowed.iter().any(|name| name == mutation), "{mutation}");
        }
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
    fn agent_run_tools_are_registered_for_default_parent_chat() {
        for tool_name in [
            "delegate_agent",
            "list_agents",
            "read_agent",
            "message_agent",
            "accept_agent",
            "stop_agent",
            "takeover_agent",
        ] {
            assert!(TOOL_NAMES.contains(&tool_name));
            assert!(DEFAULT_CHAT_TOOL_NAMES.contains(&tool_name));
        }
    }

    #[test]
    fn delegate_agent_isolation_field_contract() {
        // F2 (§4.5): the optional per-delegation isolation field is
        // model-visible, string-typed, and NOT required — omission follows
        // session policy. The description names the only accepted value and
        // the typed failure outcome.
        let definition = tool_definition("delegate_agent");
        assert!(
            !definition
                .input_schema
                .required
                .iter()
                .any(|required| required == "isolation"),
            "isolation must be optional: omission is the session default"
        );
        let isolation = &definition.input_schema.properties["isolation"];
        assert_eq!(isolation.property_type, "string");
        assert!(isolation.description.contains("\"required\""));
        assert!(isolation.description.contains("required_isolation_unavailable"));
        assert!(isolation.description.contains("grants no extra"));
    }

    #[test]
    fn message_session_is_registered_only_for_default_main_chat_with_exact_schema() {
        assert!(TOOL_NAMES.contains(&"message_session"));
        assert!(DEFAULT_CHAT_TOOL_NAMES.contains(&"message_session"));
        for soul in crate::soul_capability_matrix::SOUL_CAPABILITY_MATRIX {
            assert!(
                !crate::soul_capability_matrix::all_permitted_tools(soul.id)
                    .contains(&"message_session"),
                "{} must not inherit cross-session Main Agent messaging",
                soul.id
            );
        }
        let definition = tool_definition("message_session");
        assert_eq!(
            definition.input_schema.required,
            vec!["target".to_string(), "message".to_string()]
        );
        assert_eq!(definition.input_schema.properties["target"].property_type, "string");
        assert_eq!(definition.input_schema.properties["message"].property_type, "string");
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
            assistant_reasoning_this_turn: None,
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
            assistant_reasoning_this_turn: None,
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
            assistant_reasoning_this_turn: None,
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
            assistant_reasoning_this_turn: None,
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
            assistant_reasoning_this_turn: None,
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
            assistant_reasoning_this_turn: None,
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
            assistant_reasoning_this_turn: None,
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
    fn reasoning_stream_closing_tag_only_incident_returns_format_error() {
        let reasoning = "Let me continue walking the chain. Next file is 94c60072.txt.\n\
                         The chain continues. Let me keep going - hop 25.\n\
                         Let me continue the chain traversal. Next file is c63fb7a7.txt.\n\
                         </parameter>\n\
                         </function>\n\
                         </tool_call>";
        let result = collect_tool_calls(CollectToolCallsInput {
            native_tool_calls: Vec::new(),
            assistant_content_this_turn: String::new(),
            assistant_reasoning_this_turn: Some(reasoning.to_string()),
            tools_enabled: true,
            current_tool_nonce: Some("nonce-1".to_string()),
            model_tool_transport_policy: ToolTransportPolicy::NativeOrEnvelope,
            repair_failed_tool_intent: true,
            responses_path: false,
        })
        .unwrap();

        assert!(result.tool_calls.is_empty());
        assert!(result.format_error.is_some());
        assert!(result.corrective_feedback.is_some());
        assert_eq!(result.source, "none");
    }

    #[test]
    fn reasoning_stream_complete_tool_call_extracts_with_reasoning_source() {
        let reasoning = "Thinking... <tool_call>{\"name\":\"read_file\",\"arguments\":{\"path\":\"Cargo.toml\"}}</tool_call>";
        let result = collect_tool_calls(CollectToolCallsInput {
            native_tool_calls: Vec::new(),
            assistant_content_this_turn: String::new(),
            assistant_reasoning_this_turn: Some(reasoning.to_string()),
            tools_enabled: true,
            current_tool_nonce: Some("nonce-1".to_string()),
            model_tool_transport_policy: ToolTransportPolicy::NativeOrEnvelope,
            repair_failed_tool_intent: true,
            responses_path: false,
        })
        .unwrap();

        assert_eq!(result.tool_calls.len(), 1);
        assert_eq!(result.tool_calls[0].source, ToolTransportSource::Reasoning);
        assert_eq!(result.source, "reasoning");
        assert_eq!(result.diagnostics.arbitration_result, "reasoning-extracted");
    }

    // A resumed call carries only its closing half: no <tool_call>, no
    // <function=, so the tool name never arrives and nothing can be rebuilt.
    // Detection is what lets the turn be corrected instead of ending silently.
    #[test]
    fn tool_call_markup_is_detected_from_the_closing_half_alone() {
        let stranded = "renderer.setAnimationLoop(animate);\n}\n\n</parameter>\n<parameter=mode>\nappend\n</parameter>\n<parameter=path>\nE:\\the_cave\\solar.html\n</parameter>\n</function>\n</tool_call>";
        assert!(!stranded.contains("<tool_call>"));
        assert!(!stranded.contains("<function="));
        assert!(carries_tool_call_markup(stranded));

        assert!(carries_tool_call_markup(
            "<tool_call>{\"name\":\"read_file\",\"arguments\":{}}</tool_call>"
        ));
        // Ordinary reasoning prose stays clean.
        assert!(!carries_tool_call_markup(
            "I should call read_file next, then compare the two parameter lists."
        ));
    }

    #[test]
    fn visible_final_answer_blocks_reasoning_tool_execution() {
        let reasoning = "<tool_call>{\"name\":\"read_file\",\"arguments\":{\"path\":\"Cargo.toml\"}}</tool_call>";
        let result = collect_tool_calls(CollectToolCallsInput {
            native_tool_calls: Vec::new(),
            assistant_content_this_turn: "Here is the final answer to your question.".to_string(),
            assistant_reasoning_this_turn: Some(reasoning.to_string()),
            tools_enabled: true,
            current_tool_nonce: Some("nonce-1".to_string()),
            model_tool_transport_policy: ToolTransportPolicy::NativeOrEnvelope,
            repair_failed_tool_intent: true,
            responses_path: false,
        })
        .unwrap();

        assert!(result.tool_calls.is_empty());
        assert_eq!(result.source, "none");
    }

    #[test]
    fn reasoning_false_positive_suite_prose_and_code_blocks_do_not_trigger_tools() {
        let reasoning = "Let me continue walking the chain.\n\
                         Here is an example tool call:\n\
                         ```json\n\
                         {\"name\": \"read_file\", \"arguments\": {\"path\": \"Cargo.toml\"}}\n\
                         ```\n\
                         I will now evaluate the result.";
        let result = collect_tool_calls(CollectToolCallsInput {
            native_tool_calls: Vec::new(),
            assistant_content_this_turn: String::new(),
            assistant_reasoning_this_turn: Some(reasoning.to_string()),
            tools_enabled: true,
            current_tool_nonce: Some("nonce-1".to_string()),
            model_tool_transport_policy: ToolTransportPolicy::NativeOrEnvelope,
            repair_failed_tool_intent: true,
            responses_path: false,
        })
        .unwrap();

        assert!(result.tool_calls.is_empty());
        assert!(result.format_error.is_none());
        assert_eq!(result.source, "none");
    }

    #[test]
    fn nameless_json_in_reasoning_is_a_normal_zero_tool_answer() {
        let reasoning = r#"I am composing the review verdict:
{"decision":"reject","blockerType":"quality_defect","rejectionClass":"requirements_gap"}"#;
        let result = collect_tool_calls(CollectToolCallsInput {
            native_tool_calls: Vec::new(),
            assistant_content_this_turn: String::new(),
            assistant_reasoning_this_turn: Some(reasoning.to_string()),
            tools_enabled: true,
            current_tool_nonce: Some("nonce-1".to_string()),
            model_tool_transport_policy: ToolTransportPolicy::NativeOrEnvelope,
            repair_failed_tool_intent: true,
            responses_path: false,
        })
        .unwrap();

        assert!(result.tool_calls.is_empty());
        assert!(result.format_error.is_none());
        assert!(result.corrective_feedback.is_none());
        assert_eq!(result.source, "none");
        assert_eq!(result.diagnostics.arbitration_result, "none");
    }

    #[test]
    fn reasoning_stream_function_prose_pseudo_call_returns_format_error() {
        let reasoning = "read_file(path=\"c63fb7a7.txt\")";
        let result = collect_tool_calls(CollectToolCallsInput {
            native_tool_calls: Vec::new(),
            assistant_content_this_turn: String::new(),
            assistant_reasoning_this_turn: Some(reasoning.to_string()),
            tools_enabled: true,
            current_tool_nonce: Some("nonce-1".to_string()),
            model_tool_transport_policy: ToolTransportPolicy::NativeOrEnvelope,
            repair_failed_tool_intent: true,
            responses_path: false,
        })
        .unwrap();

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
            Some("read_file")
        );
        assert!(result.corrective_feedback.is_some());
        assert!(result.diagnostics.rejected_pseudo_call_text_detected);
        assert_eq!(result.source, "none");
    }

    #[test]
    fn reasoning_stream_fenced_xml_example_does_not_trigger_format_error() {
        let reasoning = "The model should produce:\n```xml\n<function name=\"read_file\">\n```";
        let result = collect_tool_calls(CollectToolCallsInput {
            native_tool_calls: Vec::new(),
            assistant_content_this_turn: String::new(),
            assistant_reasoning_this_turn: Some(reasoning.to_string()),
            tools_enabled: true,
            current_tool_nonce: Some("nonce-1".to_string()),
            model_tool_transport_policy: ToolTransportPolicy::NativeOrEnvelope,
            repair_failed_tool_intent: true,
            responses_path: false,
        })
        .unwrap();

        assert!(result.tool_calls.is_empty());
        assert!(result.format_error.is_none());
        assert_eq!(result.source, "none");
    }

    #[test]
    fn reasoning_stream_complete_fenced_tool_call_does_not_execute() {
        let reasoning = "Example:\n\
                         ```xml\n\
                         <tool_call>{\"name\":\"read_file\",\"arguments\":{\"path\":\"Cargo.toml\"}}</tool_call>\n\
                         ```";
        let result = collect_tool_calls(CollectToolCallsInput {
            native_tool_calls: Vec::new(),
            assistant_content_this_turn: String::new(),
            assistant_reasoning_this_turn: Some(reasoning.to_string()),
            tools_enabled: true,
            current_tool_nonce: Some("nonce-1".to_string()),
            model_tool_transport_policy: ToolTransportPolicy::NativeOrEnvelope,
            repair_failed_tool_intent: true,
            responses_path: false,
        })
        .unwrap();

        assert!(result.tool_calls.is_empty());
        assert!(result.format_error.is_none());
        assert_eq!(result.source, "none");
    }

    #[test]
    fn reasoning_stream_respects_transport_policy_native_only() {
        let reasoning = envelope(
            "nonce-1",
            r#"[{"name":"read_file","arguments":{"path":"Cargo.toml"}}]"#,
        );
        let result = collect_tool_calls(CollectToolCallsInput {
            native_tool_calls: Vec::new(),
            assistant_content_this_turn: String::new(),
            assistant_reasoning_this_turn: Some(reasoning),
            tools_enabled: true,
            current_tool_nonce: Some("nonce-1".to_string()),
            model_tool_transport_policy: ToolTransportPolicy::Native,
            repair_failed_tool_intent: false,
            responses_path: false,
        })
        .unwrap();

        assert!(result.tool_calls.is_empty());
        assert_eq!(result.source, "none");
    }

    #[test]
    fn reasoning_stream_respects_transport_policy_envelope_only() {
        let reasoning = "<tool_code>{\"name\":\"read_file\",\"arguments\":{\"path\":\"Cargo.toml\"}}</tool_call>";
        let result = collect_tool_calls(CollectToolCallsInput {
            native_tool_calls: Vec::new(),
            assistant_content_this_turn: String::new(),
            assistant_reasoning_this_turn: Some(reasoning.to_string()),
            tools_enabled: true,
            current_tool_nonce: Some("nonce-1".to_string()),
            model_tool_transport_policy: ToolTransportPolicy::TextEnvelope,
            repair_failed_tool_intent: false,
            responses_path: false,
        })
        .unwrap();

        assert!(result.tool_calls.is_empty());
        assert_eq!(result.source, "none");
    }

    #[test]
    fn reasoning_stream_respects_responses_path() {
        let reasoning = envelope(
            "nonce-1",
            r#"[{"name":"read_file","arguments":{"path":"Cargo.toml"}}]"#,
        );
        let result = collect_tool_calls(CollectToolCallsInput {
            native_tool_calls: Vec::new(),
            assistant_content_this_turn: String::new(),
            assistant_reasoning_this_turn: Some(reasoning),
            tools_enabled: true,
            current_tool_nonce: Some("nonce-1".to_string()),
            model_tool_transport_policy: ToolTransportPolicy::NativeOrEnvelope,
            repair_failed_tool_intent: false,
            responses_path: true,
        })
        .unwrap();

        assert!(result.tool_calls.is_empty());
        assert_eq!(result.source, "none");
    }

    #[test]
    fn reasoning_stream_nonce_policy_matrix() {
        // 1. Valid nonce -> Extracts cleanly with Reasoning source
        let valid_env = envelope(
            "nonce-1",
            r#"[{"name":"read_file","arguments":{"path":"Cargo.toml"}}]"#,
        );
        let valid_res = collect_tool_calls(CollectToolCallsInput {
            native_tool_calls: Vec::new(),
            assistant_content_this_turn: String::new(),
            assistant_reasoning_this_turn: Some(valid_env),
            tools_enabled: true,
            current_tool_nonce: Some("nonce-1".to_string()),
            model_tool_transport_policy: ToolTransportPolicy::NativeOrEnvelope,
            repair_failed_tool_intent: false,
            responses_path: false,
        })
        .unwrap();
        assert_eq!(valid_res.tool_calls.len(), 1);
        assert_eq!(valid_res.tool_calls[0].source, ToolTransportSource::Reasoning);
        assert_eq!(valid_res.source, "reasoning");

        // 2. Missing nonce -> Format error
        let missing_nonce_res = collect_tool_calls(CollectToolCallsInput {
            native_tool_calls: Vec::new(),
            assistant_content_this_turn: String::new(),
            assistant_reasoning_this_turn: Some(envelope(
                "nonce-1",
                r#"[{"name":"read_file","arguments":{"path":"Cargo.toml"}}]"#,
            )),
            tools_enabled: true,
            current_tool_nonce: None,
            model_tool_transport_policy: ToolTransportPolicy::NativeOrEnvelope,
            repair_failed_tool_intent: false,
            responses_path: false,
        })
        .unwrap();
        assert!(missing_nonce_res.tool_calls.is_empty());
        assert_eq!(
            missing_nonce_res.format_error.as_ref().map(|e| e.reason.as_str()),
            Some("missing_nonce")
        );

        // 3. Incorrect/stale nonce -> Format error
        let stale_nonce_res = collect_tool_calls(CollectToolCallsInput {
            native_tool_calls: Vec::new(),
            assistant_content_this_turn: String::new(),
            assistant_reasoning_this_turn: Some(envelope(
                "old-nonce",
                r#"[{"name":"read_file","arguments":{"path":"Cargo.toml"}}]"#,
            )),
            tools_enabled: true,
            current_tool_nonce: Some("nonce-1".to_string()),
            model_tool_transport_policy: ToolTransportPolicy::NativeOrEnvelope,
            repair_failed_tool_intent: false,
            responses_path: false,
        })
        .unwrap();
        assert!(stale_nonce_res.tool_calls.is_empty());
        assert_eq!(
            stale_nonce_res.format_error.as_ref().map(|e| e.reason.as_str()),
            Some("stale_nonce")
        );
    }

    #[test]
    fn loose_function_prose_does_not_execute_or_repair_in_normal_turn() {
        let result = collect_tool_calls(CollectToolCallsInput {
            native_tool_calls: Vec::new(),
            assistant_content_this_turn: r#"search_files(path="src", keyword="Tool")"#.to_string(),
            assistant_reasoning_this_turn: None,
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
            assistant_reasoning_this_turn: None,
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
    fn rejected_native_batch_records_the_names_the_model_sent() {
        // A batch rejected for an unrecognized name leaves `normalized_tool_names`
        // empty, because normalization returns before producing any. The
        // diagnostic must still say which names were tried — otherwise the log
        // records that *a* name was unknown while withholding the one fact
        // needed to act on it.
        let result = collect_tool_calls(CollectToolCallsInput {
            native_tool_calls: vec![
                NativeToolCallInput {
                    id: Some("call_1".to_string()),
                    call_type: Some("function".to_string()),
                    function: Some(NativeFunctionCall {
                        name: Some("Read".to_string()),
                        arguments: Some(r#"{"path":"Cargo.toml"}"#.to_string()),
                    }),
                },
                NativeToolCallInput {
                    id: Some("call_2".to_string()),
                    call_type: Some("function".to_string()),
                    function: Some(NativeFunctionCall {
                        name: Some("Bash".to_string()),
                        arguments: Some(r#"{"command":"ls"}"#.to_string()),
                    }),
                },
            ],
            assistant_content_this_turn: "I'll read the spec.".to_string(),
            assistant_reasoning_this_turn: None,
            tools_enabled: true,
            current_tool_nonce: None,
            model_tool_transport_policy: ToolTransportPolicy::Native,
            repair_failed_tool_intent: false,
            responses_path: false,
        })
        .unwrap();

        assert_eq!(result.source, "none");
        assert!(result.tool_calls.is_empty());
        assert_eq!(
            result.format_error.as_ref().map(|e| e.reason.as_str()),
            Some("unknown_tool")
        );
        assert!(result.diagnostics.normalized_tool_names.is_empty());
        assert_eq!(
            result.diagnostics.rejected_tool_names,
            vec!["Read".to_string(), "Bash".to_string()]
        );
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
            assistant_reasoning_this_turn: None,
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
            assistant_reasoning_this_turn: None,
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
                assistant_reasoning_this_turn: None,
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
        assert!(error.contains("outside the active tool scope"));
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

        let mut process = std::process::Command::new("powershell.exe");
        crate::windows_spawn::mark_no_window(&mut process);
        let process_output = process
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
            Some("CODING"),
            "search_files",
            &skips,
            true,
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
            required_permissions: Vec::new(),
            protected_boundary: true,
            hard_deny: true,
            is_read: false,
            resolved_paths: Vec::new(),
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
    fn missing_target_next_step_says_drop_expected_base_not_reread() {
        let mut stale = parts_with("allowed", false);
        stale.error_kind = Some("stale_base".to_string());
        let stale_step = structured_failure_next_step(&stale, "failed");
        assert!(stale_step.contains("Reread the file"));

        let mut missing = parts_with("allowed", false);
        missing.error_kind = Some("base_target_missing".to_string());
        let missing_step = structured_failure_next_step(&missing, "failed");
        // Rereading a file that was never there is unactionable; the model has
        // to be told the only retry that can succeed.
        assert!(missing_step.contains("expectedBase omitted"));
        assert!(!missing_step.contains("Reread the file"));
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

    #[test]
    fn run_command_schema_describes_flint_without_claiming_full_bash() {
        let definition = tool_definition("run_command");
        let command = &definition
            .input_schema
            .properties
            .get("command")
            .expect("run_command has a command property")
            .description;
        for phrase in [
            "bounded Bash/POSIX-style dialect",
            "not full Bash",
            "pipelines",
            "`&&`",
            "`||`",
            "`2>&1`",
            "$?",
            "$(command)",
            "$((arithmetic))",
            "first-party shell commands/coreutils",
            "contextual",
            "`--include`",
            "address ranges",
            "selection/printing",
            "substitutions",
            "stateful rules",
            "`BEGIN`/`END`",
            "arithmetic",
            "boolean expressions",
            "path, time, and size predicates",
        ] {
            assert!(command.contains(phrase), "schema omits Flint capability: {phrase}");
        }
        assert!(!command.contains("Bash/POSIX-shaped subset"));
        assert!(!command.contains("simple awk field printing"));
        assert!(!command.contains("grep -I"));
        assert!(tool_description("run_command").contains("not full Bash"));
    }

    #[test]
    fn flint_equivalents_cover_single_ranges_but_not_multi_range_reads() {
        let around = BTreeMap::from([
            ("path".to_string(), json!("src/tools.rs")),
            ("line".to_string(), json!(10)),
            ("before".to_string(), json!(2)),
            ("after".to_string(), json!(3)),
        ]);
        assert_eq!(
            flint_equivalent("read_around_match", &around),
            Some("sed -n '8,13p' src/tools.rs".to_string())
        );

        let no_context = BTreeMap::from([
            ("path".to_string(), json!("src/tools.rs")),
            ("line".to_string(), json!(10)),
        ]);
        assert_eq!(
            flint_equivalent("read_around_match", &no_context),
            Some("sed -n '10,10p' src/tools.rs".to_string())
        );

        let multiple = BTreeMap::from([(
            "ranges".to_string(),
            json!([
                { "path": "src/a.rs", "startLine": 1, "endLine": 2 },
                { "path": "src/b.rs", "startLine": 5, "endLine": 7 }
            ]),
        )]);
        assert_eq!(flint_equivalent("multi_range_read", &multiple), None);
    }

    #[test]
    fn classifier_payload_refinement_trigger_is_exceptional_and_mode_aware() {
        let paths = oracle_paths("run-refinement-trigger");
        let analyze = |command: &str| {
            crate::flint::analyze_command_semantics(command, &paths.source_root).unwrap()
        };

        for command in ["cargo test", "git status", "rustc main.rs"] {
            let semantics = analyze(command);
            assert!(
                payload_refinement_candidate_for_policy(
                    &semantics,
                    AutonomousMode::Autonomous,
                    None,
                    false,
                )
                .is_none(),
                "known Run must not pre-read: {command}"
            );
        }

        let conservative = analyze("python script.py");
        assert!(
            payload_refinement_candidate_for_policy(
                &conservative,
                AutonomousMode::Autonomous,
                Some("unresolved-execution-effects"),
                false,
            )
            .is_none(),
            "inspection that cannot discharge residual uncertainty must not run"
        );

        let isolated = analyze("python -I -S script.py");
        assert!(
            payload_refinement_candidate_for_policy(
                &isolated,
                AutonomousMode::Autonomous,
                Some("unresolved-execution-effects"),
                false,
            )
            .is_some(),
            "Autonomous may use narrow residual refinement"
        );
        for mode in [AutonomousMode::Manual, AutonomousMode::Fafo] {
            assert!(
                payload_refinement_candidate_for_policy(
                    &isolated,
                    mode,
                    Some("unresolved-execution-effects"),
                    false,
                )
                .is_none(),
                "mode must not pay payload pre-read overhead: {mode:?}"
            );
        }
        assert!(
            payload_refinement_candidate_for_policy(
                &isolated,
                AutonomousMode::Autonomous,
                Some("unresolved-execution-effects"),
                true,
            )
            .is_none(),
            "background Flint currently cannot consume the prepared TOCTOU binding"
        );
        for protected in ["builtin:code_dweller_config", "custom:locked"] {
            assert!(
                payload_refinement_candidate_for_policy(
                    &isolated,
                    AutonomousMode::Autonomous,
                    Some(protected),
                    false,
                )
                .is_none(),
                "protected location must win before classifier pre-read: {protected}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn classifier_payload_identity_guard_rejects_junctions_into_protected_locations() {
        let temp = tempfile::tempdir().unwrap();
        let paths = crate::paths::CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            temp.path().join("source"),
        );
        fs::create_dir_all(&paths.source_root).unwrap();
        fs::create_dir_all(&paths.config).unwrap();
        fs::write(paths.config.join("script.py"), b"pass\n").unwrap();
        let builtin_alias = paths.source_root.join("config-alias");
        let mut builtin_command = std::process::Command::new("cmd");
        crate::windows_spawn::mark_no_window(&mut builtin_command);
        let builtin_status = builtin_command
            .args([
                "/c",
                "mklink",
                "/J",
                builtin_alias.to_string_lossy().as_ref(),
                paths.config.to_string_lossy().as_ref(),
            ])
            .status()
            .unwrap();
        assert!(builtin_status.success(), "test junction must be created");

        let custom_target = paths.source_root.join("custom-protected");
        fs::create_dir_all(&custom_target).unwrap();
        fs::write(custom_target.join("script.py"), b"pass\n").unwrap();
        let custom_alias = paths.source_root.join("custom-alias");
        let mut custom_command = std::process::Command::new("cmd");
        crate::windows_spawn::mark_no_window(&mut custom_command);
        let custom_status = custom_command
            .args([
                "/c",
                "mklink",
                "/J",
                custom_alias.to_string_lossy().as_ref(),
                custom_target.to_string_lossy().as_ref(),
            ])
            .status()
            .unwrap();
        assert!(custom_status.success(), "test junction must be created");
        let protected = protected_policy::ProtectedPolicyConfig {
            custom: vec![protected_policy::CustomProtectedEntry {
                id: "custom-script-root".to_string(),
                path: custom_target.to_string_lossy().to_string(),
                kind: protected_policy::CustomKind::Folder,
                policy: protected_policy::ProtectedPolicy::Prompt,
            }],
            ..Default::default()
        };
        let host = crate::flint::host::StandaloneHost::new();

        assert!(payload_inspection_is_protected_location(
            &builtin_alias.join("script.py"),
            &paths,
            &protected,
            &host,
        ));
        assert!(payload_inspection_is_protected_location(
            &custom_alias.join("script.py"),
            &paths,
            &protected,
            &host,
        ));
    }
    #[test]
    fn classifier_payload_read_is_hard_bounded() {
        let temp = tempfile::tempdir().unwrap();
        let payload = temp.path().join("script.py");
        fs::write(&payload, b"pass\n").unwrap();
        assert_eq!(
            read_classifier_payload_bounded(&payload).unwrap(),
            Some(b"pass\n".to_vec())
        );

        fs::write(
            &payload,
            vec![b'#'; MAX_CLASSIFIER_PAYLOAD_REFINEMENT_BYTES as usize + 1],
        )
        .unwrap();
        assert!(read_classifier_payload_bounded(&payload).unwrap().is_none());
    }

    #[test]
    fn classifier_refinement_only_changes_authority_when_bound_to_inspected_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let config = temp.path().join("config");
        let executable = temp.path().join("python-test.exe");
        let payload = temp.path().join("script.py");
        fs::create_dir_all(&config).unwrap();
        fs::write(&executable, b"fake-python-v1").unwrap();
        fs::write(&payload, b"pass\n").unwrap();
        fs::write(
            config.join("flint-capabilities.json"),
            serde_json::to_vec_pretty(&json!({
                "version": 1,
                "commands": {
                    "python": {
                        "executable": executable,
                        "argumentEncoding": "windows-native",
                        "sha256": format!("{:x}", sha2::Sha256::digest(b"fake-python-v1"))
                    }
                },
                "denied": {}
            }))
            .unwrap(),
        )
        .unwrap();

        let host = crate::flint::host::StandaloneHost::new();
        let prepared = crate::flint::preflight(
            "python -I -S script.py",
            &config,
            &host,
        )
        .unwrap();
        let policy_paths = crate::paths::CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            temp.path().to_path_buf(),
        );
        let protected_config = protected_policy::ProtectedPolicyConfig::default();
        let (prepared, refined) = try_refine_prepared_flint_command(
            prepared,
            "python -I -S script.py",
            temp.path(),
            AutonomousMode::Autonomous,
            Some("unresolved-execution-effects"),
            false,
            &policy_paths,
            &protected_config,
            &host,
        );
        let refined = refined.expect("proven-inert payload should discharge residual review");
        assert!(!refined.residual_effects);
        assert!(!refined.local_read, "classifier inspection is not ordinary Read authority");

        fs::write(&payload, b"import os\n").unwrap();
        let error = crate::flint::execute_prepared(prepared, temp.path(), &[], &host, None, None)
            .unwrap_err();
        assert_eq!(error.code, crate::flint::FlintErrorCode::PolicyDenied);
        assert!(error.message.contains("payload changed"));
    }
    #[test]
    fn run_command_background_detection_covers_both_wire_forms() {
        let foreground = BTreeMap::from([("disposition".to_string(), json!("foreground"))]);
        let background = BTreeMap::from([("disposition".to_string(), json!("background"))]);
        let legacy = BTreeMap::from([("background".to_string(), json!(true))]);
        assert!(!run_command_requests_background(&foreground));
        assert!(run_command_requests_background(&background));
        assert!(run_command_requests_background(&legacy));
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

    /// REDIRECT-FLIP-001: a classified shell command is executed and recorded,
    /// not refused. The classification survives because "which shell command
    /// maps to which native tool" is demand signal the corpus miner cannot see;
    /// what is gone is the refusal that used to ride on it.
    #[test]
    fn a_classified_command_is_telemetry_now_not_a_refusal() {
        let redirect = sample_redirect();
        let payload = redirect_event_payload(
            "Get-ChildItem .",
            &redirect,
            "executed",
            &ToolExecutionMetadata::default(),
        );
        assert_eq!(payload["decision"], "executed");
        assert_eq!(payload["useTool"], "list_directory");
        assert_eq!(payload["originalCommand"], "Get-ChildItem .");
    }

    #[test]
    fn redirect_event_payload_uses_exact_decision_and_correlation_fields() {
        let metadata = ToolExecutionMetadata {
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
    fn redirect_candidate_audit_scope_prefers_request_then_unscoped() {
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
    }

    #[test]
    fn task_bound_tool_call_started_carries_non_null_host_message_id() {
        // Agentic/Code: the worker reads task.host_message_id (persisted at chat
        // launch) into metadata. The emitted payload must carry it.
        let metadata = ToolExecutionMetadata {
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
    fn custom_always_deny_folder_config(folder: &Path) -> protected_policy::ProtectedPolicyConfig {
        protected_policy::ProtectedPolicyConfig {
            builtins: BTreeMap::new(),
            custom: vec![protected_policy::CustomProtectedEntry {
                id: "locked".to_string(),
                path: folder.to_string_lossy().to_string(),
                kind: protected_policy::CustomKind::Folder,
                policy: protected_policy::ProtectedPolicy::AlwaysDeny,
            }],
        }
    }

    fn custom_path_routing(
        paths: &CodeDwellerPaths,
        tool_name: &str,
        args: &BTreeMap<String, Value>,
        config: &protected_policy::ProtectedPolicyConfig,
    ) -> protected_policy::PolicyRouting {
        let classified = classify_action_for_tool(tool_name, args, paths);
        protected_policy::route_action(
            &classified,
            tool_name,
            args,
            AutonomousMode::Autonomous,
            ActionOrigin::AgentSubprocess,
            config,
            paths,
            PolicyDecision::Allow,
        )
    }

    #[test]
    fn custom_always_deny_folder_blocks_write_and_edit_file() {
        let paths = oracle_paths("custom-deny-write-edit");
        let folder = paths.source_root.join("locked");
        let config = custom_always_deny_folder_config(&folder);
        let args = BTreeMap::from([(
            "path".to_string(),
            json!(folder.join("note.txt").to_string_lossy()),
        )]);

        for tool_name in ["write_file", "edit_file"] {
            let routing = custom_path_routing(&paths, tool_name, &args, &config);
            assert_eq!(routing.policy_decision, PolicyDecision::Deny, "{tool_name}");
            assert_eq!(
                routing.matched_boundary.as_deref(),
                Some("custom:locked"),
                "{tool_name}"
            );
        }
    }

    #[test]
    fn custom_always_deny_folder_blocks_apply_patch_when_any_patch_targets_it() {
        let paths = oracle_paths("custom-deny-patch");
        let allowed = paths.source_root.join("allowed");
        let locked = paths.source_root.join("locked");
        let config = protected_policy::ProtectedPolicyConfig {
            builtins: BTreeMap::new(),
            custom: vec![
                protected_policy::CustomProtectedEntry {
                    id: "allowed".to_string(),
                    path: allowed.to_string_lossy().to_string(),
                    kind: protected_policy::CustomKind::Folder,
                    policy: protected_policy::ProtectedPolicy::AlwaysAllow,
                },
                protected_policy::CustomProtectedEntry {
                    id: "locked".to_string(),
                    path: locked.to_string_lossy().to_string(),
                    kind: protected_policy::CustomKind::Folder,
                    policy: protected_policy::ProtectedPolicy::AlwaysDeny,
                },
            ],
        };
        let args = BTreeMap::from([(
            "patches".to_string(),
            json!([
                {"path": allowed.join("ordinary.txt").to_string_lossy()},
                {"path": locked.join("blocked.txt").to_string_lossy()}
            ]),
        )]);

        let routing = custom_path_routing(&paths, "apply_patch", &args, &config);

        assert_eq!(routing.policy_decision, PolicyDecision::Deny);
        assert_eq!(routing.matched_boundary.as_deref(), Some("custom:locked"));
    }

    #[test]
    fn custom_always_deny_folder_blocks_flint_shell_mutation() {
        let paths = oracle_paths("custom-deny-flint");
        let folder = paths.source_root.join("locked");
        let config = custom_always_deny_folder_config(&folder);
        let target = folder.join("blocked.txt");
        let args = BTreeMap::from([(
            "command".to_string(),
            json!(format!("echo blocked > {}", target.to_string_lossy())),
        )]);

        let routing = custom_path_routing(&paths, "run_command", &args, &config);

        assert_eq!(routing.policy_decision, PolicyDecision::Deny);
        assert_eq!(routing.matched_boundary.as_deref(), Some("custom:locked"));
    }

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

    #[test]
    fn wire_session_metadata_cannot_forge_message_session_source_or_dedupe_identity() {
        let request: ToolExecuteRequest = serde_json::from_value(json!({
            "call": {
                "id": "canonical-call-id",
                "name": "message_session",
                "arguments": {
                    "target": "CAVEMAN 2",
                    "message": "forged handoff"
                },
                "source": "native"
            },
            "metadata": {
                "sessionId": "sess-victim-main",
                "toolCallId": "wire-forged-tool-id"
            }
        }))
        .expect("forged wire request still deserializes");
        let metadata = request.metadata.as_ref().expect("metadata present");
        assert_eq!(metadata.session_id.as_deref(), Some("sess-victim-main"));
        assert_eq!(metadata.tool_call_id.as_deref(), Some("wire-forged-tool-id"));

        let direct_ipc = TrustedToolExecutionContext::new(None, &request.call.id);
        let error = direct_ipc
            .message_session_identity()
            .expect_err("direct IPC has no trusted runtime source");
        assert!(error.contains("trusted runtime source"), "{error}");

        let runtime = TrustedToolExecutionContext::new(
            Some("sess-real-main".to_string()),
            &request.call.id,
        );
        let (source_session_id, canonical_tool_call_id) = runtime
            .message_session_identity()
            .expect("backend runtime context is authoritative");
        assert_eq!(source_session_id, "sess-real-main");
        assert_eq!(canonical_tool_call_id, "canonical-call-id");
        assert_ne!(canonical_tool_call_id, metadata.tool_call_id.as_deref().unwrap());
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

        // SEARCH-UNIFY-001 inverted this test, and the inversion is the point.
        //
        // Before: the 1 MB file was skipped unread and the binary counted as
        // coverage loss, so this search reported `complete: false` — a verdict
        // that fired on 59% of real searches and was consequently ignored.
        //
        // Now: the oversized file is streamed and its match returned, the
        // binary is skipped as content a text pattern could not have matched,
        // and the answer is honestly complete.
        assert_eq!(coverage.complete, true);
        assert!(result.get("incompleteSearch").is_none());

        let matches = result.get("matches").unwrap().as_array().unwrap();
        assert!(
            matches
                .iter()
                .any(|m| m.get("path").unwrap().as_str().unwrap().contains("large.txt")),
            "the oversized file must be searched, not skipped: {matches:?}"
        );
        assert!(matches
            .iter()
            .any(|m| m.get("path").unwrap().as_str().unwrap().contains("small.txt")));

        // The binary is still recorded — visible, just not counted against
        // completeness.
        assert!(coverage.skips.iter().any(|s| s.reason.contains("Binary")));
        let cov_info = coverage.coverage.unwrap();
        assert_eq!(cov_info.get("skippedFiles").unwrap().as_i64().unwrap(), 0);
        assert_eq!(
            cov_info
                .get("skippedNonTextFiles")
                .unwrap()
                .as_i64()
                .unwrap(),
            1
        );
        assert_eq!(
            cov_info.get("matchMode").unwrap().as_str().unwrap(),
            "regex"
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

    /// SEARCH-UNIFY-001: the caps moved onto the shared matcher's `SearchCaps`
    /// and the walk is Flint's. What still has to hold is that `search_files`
    /// passes the ignore list explicitly — the matcher deliberately skips
    /// nothing on its own, so that it cannot silently disagree with the
    /// reference implementation the oracle diffs against.
    /// Paging is what makes an exhaustive audit possible. Before this, a
    /// pattern with more matches than the cap could not be fully enumerated by
    /// any sequence of calls — the only move was to guess a narrower path.
    #[test]
    fn search_files_pages_through_more_matches_than_one_call_returns() {
        let root = std::env::temp_dir().join(format!("cd-search-page-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.clone());
        paths.ensure_directories().unwrap();
        // 250 matches spread over 5 files, against a 100-match page.
        for file in 0..5 {
            let body = (0..50)
                .map(|line| format!("needle {file}-{line}"))
                .collect::<Vec<_>>()
                .join("\n");
            fs::write(root.join(format!("f{file}.txt")), body).unwrap();
        }

        let mut args = BTreeMap::new();
        args.insert("path".to_string(), json!(root.to_string_lossy()));
        args.insert("keyword".to_string(), json!("needle"));
        let metadata = ToolExecutionMetadata::default();

        let mut seen: Vec<String> = Vec::new();
        let mut pages = 0;
        loop {
            let result = search_files_result(&paths, &args, &metadata).unwrap();
            for hit in result.get("matches").unwrap().as_array().unwrap() {
                seen.push(format!(
                    "{}#{}",
                    hit.get("path").unwrap().as_str().unwrap(),
                    hit.get("line").unwrap().as_u64().unwrap()
                ));
            }
            pages += 1;
            assert!(pages < 10, "pagination failed to terminate");
            match result.get("nextCursor").and_then(Value::as_str) {
                Some(cursor) => {
                    args.insert("cursor".to_string(), json!(cursor));
                }
                None => break,
            }
        }

        assert!(pages > 1, "250 matches must not fit in one page");
        assert_eq!(seen.len(), 250, "every match is reachable across pages");
        let unique: std::collections::BTreeSet<_> = seen.iter().collect();
        assert_eq!(unique.len(), 250, "no match is returned twice across pages");

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn search_files_acquires_later_directories_after_the_first_page_is_full() {
        let root = std::env::temp_dir().join(format!("cd-search-acquire-{}", Uuid::new_v4()));
        fs::create_dir_all(root.join("a-early")).unwrap();
        fs::create_dir_all(root.join("z-late")).unwrap();
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.clone());
        paths.ensure_directories().unwrap();

        let early = (0..150)
            .map(|line| format!("needle early-{line:03}"))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(root.join("a-early").join("dense.txt"), early).unwrap();
        fs::write(
            root.join("z-late").join("distinct.txt"),
            "needle LATE_ACQUISITION_SENTINEL\n",
        )
        .unwrap();

        let mut args = BTreeMap::new();
        args.insert("path".to_string(), json!(root.to_string_lossy()));
        args.insert("keyword".to_string(), json!("needle"));
        let metadata = ToolExecutionMetadata::default();

        let first = search_files_result(&paths, &args, &metadata).unwrap();
        assert_eq!(first["matches"].as_array().unwrap().len(), 100);
        assert_eq!(first["coverage"]["complete"], true);
        assert_eq!(first["coverage"]["coverage"]["scannedFiles"], 2);
        assert_eq!(first["coverage"]["coverage"]["acquisitionTruncated"], false);
        assert_eq!(first["coverage"]["coverage"]["presentationTruncated"], true);
        assert!(first.get("incompleteSearch").is_none());
        assert!(first.get("nextCursor").and_then(Value::as_str).is_some());

        let mut saw_late = first["matches"].as_array().unwrap().iter().any(|hit| {
            hit["preview"]
                .as_str()
                .is_some_and(|preview| preview.contains("LATE_ACQUISITION_SENTINEL"))
        });
        assert!(saw_late, "representative presentation must expose later acquired evidence on page one");
        let mut cursor = first.get("nextCursor").and_then(Value::as_str).map(str::to_string);
        while let Some(next) = cursor {
            args.insert("cursor".to_string(), json!(next));
            let page = search_files_result(&paths, &args, &metadata).unwrap();
            saw_late |= page["matches"].as_array().unwrap().iter().any(|hit| {
                hit["preview"]
                    .as_str()
                    .is_some_and(|preview| preview.contains("LATE_ACQUISITION_SENTINEL"))
            });
            cursor = page.get("nextCursor").and_then(Value::as_str).map(str::to_string);
        }

        assert!(saw_late, "the later directory must remain reachable through paging");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn search_files_first_page_is_representative_and_every_match_remains_recoverable() {
        let root = std::env::temp_dir().join(format!("cd-search-fair-{}", Uuid::new_v4()));
        for branch in ["a-early", "b-middle", "m-other", "z-late"] {
            fs::create_dir_all(root.join(branch)).unwrap();
        }
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.clone());
        paths.ensure_directories().unwrap();

        let dense = (0..180)
            .map(|line| format!("needle EARLY_DENSE_{line:03}"))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(root.join("a-early").join("dense.txt"), dense).unwrap();
        fs::write(root.join("b-middle").join("middle.txt"), "needle MIDDLE_SENTINEL\n").unwrap();
        fs::write(root.join("m-other").join("other.txt"), "needle OTHER_SENTINEL\n").unwrap();
        fs::write(root.join("z-late").join("late.txt"), "needle LATE_SENTINEL\n").unwrap();

        let mut args = BTreeMap::new();
        args.insert("path".to_string(), json!(root.to_string_lossy()));
        args.insert("keyword".to_string(), json!("needle"));
        let metadata = ToolExecutionMetadata::default();

        let first = search_files_result(&paths, &args, &metadata).unwrap();
        let first_again = search_files_result(&paths, &args, &metadata).unwrap();
        let first_matches = first["matches"].as_array().unwrap();
        assert_eq!(first_matches.len(), 100);
        assert_eq!(first_matches, first_again["matches"].as_array().unwrap());
        assert_eq!(first["coverage"]["complete"], true);
        assert_eq!(first["coverage"]["coverage"]["acquisitionTruncated"], false);
        assert_eq!(first["coverage"]["coverage"]["presentationTruncated"], true);
        assert_eq!(first["coverage"]["coverage"]["presentationMode"], "representative");
        assert_eq!(first["coverage"]["coverage"]["acquiredMatches"], 183);
        assert!(first.get("incompleteSearch").is_none());

        let first_paths = first_matches
            .iter()
            .map(|hit| hit["path"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert!(first_paths.iter().any(|path| path.contains("a-early/dense.txt")));
        assert!(first_paths.iter().any(|path| path.contains("b-middle/middle.txt")));
        assert!(first_paths.iter().any(|path| path.contains("m-other/other.txt")));
        assert!(first_paths.iter().any(|path| path.contains("z-late/late.txt")));
        assert!(
            first_paths.iter().filter(|path| path.contains("a-early/dense.txt")).count() < 100,
            "the dense early file must not monopolize page one"
        );

        let first_dense_lines = first_matches
            .iter()
            .filter(|hit| hit["path"].as_str().unwrap().contains("a-early/dense.txt"))
            .map(|hit| hit["line"].as_u64().unwrap())
            .collect::<std::collections::BTreeSet<_>>();
        let omitted_early_line = (1..=180u64)
            .find(|line| !first_dense_lines.contains(line))
            .expect("a dense-file hit must be omitted from the representative first page");

        let mut seen = std::collections::BTreeSet::new();
        let mut saw_late = false;
        let mut saw_omitted_early = false;
        let mut page = first;
        let mut pages = 0usize;
        loop {
            let matches = page["matches"].as_array().unwrap();
            assert!(matches.len() <= 100);
            for hit in matches {
                let path = hit["path"].as_str().unwrap();
                let line = hit["line"].as_u64().unwrap();
                let identity = format!("{path}#{line}");
                assert!(seen.insert(identity), "paging returned a duplicate hit");
                saw_late |= hit["preview"].as_str().unwrap().contains("LATE_SENTINEL");
                saw_omitted_early |= path.contains("a-early/dense.txt") && line == omitted_early_line;
            }
            pages += 1;
            assert!(pages < 10, "representative paging failed to terminate");
            let Some(cursor) = page.get("nextCursor").and_then(Value::as_str) else {
                break;
            };
            args.insert("cursor".to_string(), json!(cursor));
            page = search_files_result(&paths, &args, &metadata).unwrap();
        }

        assert_eq!(seen.len(), 183, "every canonical match must remain reachable");
        assert!(saw_late, "the late sentinel must remain reachable");
        assert!(saw_omitted_early, "an early dense-file hit omitted on page one must remain reachable");

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn search_files_paths_first_page_is_representative_and_every_path_remains_recoverable() {
        let root = std::env::temp_dir().join(format!("cd-search-paths-fair-{}", Uuid::new_v4()));
        for branch in ["a-early", "b-middle", "m-other", "z-late"] {
            fs::create_dir_all(root.join(branch)).unwrap();
        }
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.clone());
        paths.ensure_directories().unwrap();

        for file in 0..150 {
            fs::write(
                root.join("a-early").join(format!("early-{file:03}.txt")),
                format!("needle EARLY_{file:03}\n"),
            )
            .unwrap();
        }
        fs::write(root.join("b-middle").join("middle.txt"), "needle MIDDLE_SENTINEL\n").unwrap();
        fs::write(root.join("m-other").join("other.txt"), "needle OTHER_SENTINEL\n").unwrap();
        fs::write(root.join("z-late").join("late.txt"), "needle LATE_SENTINEL\n").unwrap();

        let mut args = BTreeMap::new();
        args.insert("path".to_string(), json!(root.to_string_lossy()));
        args.insert("keyword".to_string(), json!("needle"));
        args.insert("mode".to_string(), json!("paths"));
        let metadata = ToolExecutionMetadata::default();

        let first = search_files_result(&paths, &args, &metadata).unwrap();
        let first_again = search_files_result(&paths, &args, &metadata).unwrap();
        let first_matches = first["matches"].as_array().unwrap();
        assert_eq!(first_matches.len(), 100);
        assert_eq!(first_matches, first_again["matches"].as_array().unwrap());
        assert_eq!(first["coverage"]["complete"], true);
        assert_eq!(first["coverage"]["coverage"]["acquisitionTruncated"], false);
        assert_eq!(first["coverage"]["coverage"]["presentationTruncated"], true);
        assert_eq!(first["coverage"]["coverage"]["presentationMode"], "representative");

        let first_paths = first_matches
            .iter()
            .map(|entry| entry["path"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert!(first_paths.iter().any(|path| path.contains("a-early/")));
        assert!(first_paths.iter().any(|path| path.contains("b-middle/middle.txt")));
        assert!(first_paths.iter().any(|path| path.contains("m-other/other.txt")));
        assert!(first_paths.iter().any(|path| path.contains("z-late/late.txt")));
        assert!(
            first_paths.iter().filter(|path| path.contains("a-early/")).count() < 100,
            "the early branch must not monopolize the first paths page"
        );

        let omitted_early = root
            .join("a-early")
            .join("early-149.txt")
            .to_string_lossy()
            .replace('\\', "/");
        assert!(
            !first_paths.iter().any(|path| *path == omitted_early),
            "the fixture must leave an early path for continuation coverage"
        );

        let mut seen = std::collections::BTreeSet::new();
        let mut saw_late = false;
        let mut saw_omitted_early = false;
        let mut page = first;
        let mut pages = 0usize;
        loop {
            let matches = page["matches"].as_array().unwrap();
            assert!(matches.len() <= 100);
            for entry in matches {
                let path = entry["path"].as_str().unwrap();
                assert!(seen.insert(path.to_string()), "paging returned a duplicate path");
                saw_late |= path.contains("z-late/late.txt");
                saw_omitted_early |= path == omitted_early;
            }
            pages += 1;
            assert!(pages < 10, "representative path paging failed to terminate");
            let Some(cursor) = page.get("nextCursor").and_then(Value::as_str) else {
                break;
            };
            args.insert("cursor".to_string(), json!(cursor));
            page = search_files_result(&paths, &args, &metadata).unwrap();
        }

        assert_eq!(seen.len(), 153, "every acquired matching path must remain reachable");
        assert!(saw_late, "the late sentinel path must remain reachable");
        assert!(saw_omitted_early, "an early path omitted on page one must remain reachable");

        fs::remove_dir_all(&root).unwrap();
    }

    /// A caller that wants to know the size of a problem should not have to
    /// pay for the answer to a different question. `count` reads every file
    /// and returns no bodies; `paths` says where to look.
    #[test]
    fn search_files_count_and_paths_answer_without_returning_line_bodies() {
        let root = std::env::temp_dir().join(format!("cd-search-mode-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.clone());
        paths.ensure_directories().unwrap();
        for file in 0..5 {
            let body = (0..50)
                .map(|line| format!("needle {file}-{line}"))
                .collect::<Vec<_>>()
                .join("\n");
            fs::write(root.join(format!("f{file}.txt")), body).unwrap();
        }
        let metadata = ToolExecutionMetadata::default();
        let base = |mode: &str| {
            let mut args = BTreeMap::new();
            args.insert("path".to_string(), json!(root.to_string_lossy()));
            args.insert("keyword".to_string(), json!("needle"));
            args.insert("mode".to_string(), json!(mode));
            args
        };

        // Count sees past the 100-match page cap: a total that stopped early
        // would not be a total.
        let counted = search_files_result(&paths, &base("count"), &metadata).unwrap();
        assert_eq!(counted.get("total").unwrap().as_u64().unwrap(), 250);
        assert!(counted.get("matches").unwrap().as_array().unwrap().is_empty());
        assert!(counted.get("nextCursor").is_none());

        let listed = search_files_result(&paths, &base("paths"), &metadata).unwrap();
        let entries = listed.get("matches").unwrap().as_array().unwrap();
        assert_eq!(entries.len(), 5, "one entry per matching file");
        assert!(
            entries.iter().all(|entry| entry.get("line").is_none()),
            "paths mode must not carry line bodies"
        );
        // A line *number* is not a body, and it is the difference between
        // "here is a file" and "here is where to look in it". With the size
        // beside it, the cheap next call — a ranged read — is the one the
        // answer already describes.
        assert!(
            entries.iter().all(|entry| entry
                .get("matchLines")
                .and_then(Value::as_array)
                .is_some_and(|lines| lines.len() > 1)),
            "paths mode says where every match is, not just the first: {entries:?}"
        );
        assert!(
            entries
                .iter()
                .all(|entry| entry.get("sizeBytes").and_then(Value::as_u64).is_some()),
            "paths mode says what a whole-file read would cost: {entries:?}"
        );
        assert!(
            entries.iter().all(|entry| entry.get("preview").is_none()),
            "still no bodies"
        );

        let bad = search_files_result(&paths, &base("sideways"), &metadata)
            .expect_err("an unknown mode is an error, not a silent default");
        assert!(bad.contains("invalid_mode"), "got: {bad}");

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn search_files_rejects_a_cursor_it_did_not_issue() {
        // Restarting at page one on a bad cursor would loop forever and read
        // as "no more matches" — the same false-negative shape as the rest.
        let root = std::env::temp_dir().join(format!("cd-search-cursor-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.clone());
        paths.ensure_directories().unwrap();
        fs::write(root.join("a.txt"), "needle\n").unwrap();

        let mut args = BTreeMap::new();
        args.insert("path".to_string(), json!(root.to_string_lossy()));
        args.insert("keyword".to_string(), json!("needle"));
        // A placeholder on a first call must not burn the call. This exact
        // failure cost two of the first three tool calls in the first real loop
        // after paging shipped: the model filled the optional field with "" and
        // then ".", and both were refused.
        for placeholder in ["", "   ", ".", "null", "none", "not-a-cursor"] {
            args.insert("cursor".to_string(), json!(placeholder));
            let result = search_files_result(&paths, &args, &ToolExecutionMetadata::default())
                .unwrap_or_else(|error| panic!("placeholder {placeholder:?} refused: {error}"));
            assert_eq!(
                result.get("matches").unwrap().as_array().unwrap().len(),
                1,
                "placeholder {placeholder:?} must search from the beginning"
            );
            // Silently ignoring it would be the same disease. Say so.
            if !placeholder.trim().is_empty() {
                assert!(
                    result.get("cursorIgnored").is_some(),
                    "placeholder {placeholder:?} must be reported, not swallowed"
                );
            }
        }

        // A real cursor still resumes, including one whose path has since moved:
        // any <digits>:<path> is a position in the sorted walk, so there is no
        // separate "corrupt cursor" case left to refuse.
        args.insert("cursor".to_string(), json!("1:zzz-past-the-end.txt"));
        let resumed = search_files_result(&paths, &args, &ToolExecutionMetadata::default())
            .expect("a well-formed cursor must resume, not error");
        assert!(resumed.get("cursorIgnored").is_none());

        fs::remove_dir_all(&root).unwrap();
    }

    /// SEARCH-UNIFY-002. Lowering must be invisible in the contract and
    /// reversible in the field: both paths answer identically, and the kill
    /// switch restores the direct one without a rebuild.
    #[test]
    fn lowered_and_direct_list_directory_agree_and_the_switch_works() {
        let root = std::env::temp_dir().join(format!("cd-lower-ls-{}", Uuid::new_v4()));
        fs::create_dir_all(root.join("node_modules")).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("b.txt"), "b").unwrap();
        fs::write(root.join("a.txt"), "a").unwrap();

        let mut args = BTreeMap::new();
        args.insert("path".to_string(), json!(root.to_string_lossy()));

        let lowered = list_directory(&args).unwrap();
        std::env::set_var("CODE_DWELLER_NATIVE_TOOL_LOWERING", "0");
        let direct = list_directory(&args).unwrap();
        std::env::remove_var("CODE_DWELLER_NATIVE_TOOL_LOWERING");

        let names = |value: &Value| {
            let mut out = value
                .get("entries")
                .unwrap()
                .as_array()
                .unwrap()
                .iter()
                .map(|entry| entry.get("name").unwrap().as_str().unwrap().to_string())
                .collect::<Vec<_>>();
            out.sort();
            out
        };
        assert_eq!(names(&lowered), names(&direct));
        assert_eq!(names(&lowered), vec!["a.txt", "b.txt", "src"]);

        // `read_file` says to use it when "the file is small enough", so the
        // listing has to answer that. Both branches, or the agent's answer
        // depends on which one ran.
        let entry = |value: &Value, want: &str| {
            value
                .get("entries")
                .unwrap()
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry.get("name").unwrap().as_str() == Some(want))
                .cloned()
                .unwrap()
        };
        for listing in [&lowered, &direct] {
            assert_eq!(entry(listing, "a.txt").get("sizeBytes"), Some(&json!(1)));
            // A directory has no size worth reporting, and a number there would
            // read as "this is cheap to open".
            assert!(entry(listing, "src").get("sizeBytes").is_none());
        }

        // The canonical shell form of what just ran, so the model converges on
        // it instead of being told not to use the shell.
        assert_eq!(
            lowered.get("flintEquivalent").unwrap().as_str().unwrap(),
            format!("ls -la {}", root.to_string_lossy())
        );

        fs::remove_dir_all(&root).unwrap();
    }

    /// The last native file tool to move. Content must be byte-identical
    /// through both paths — including trailing newlines and CRLF, which a
    /// line-based reimplementation would quietly normalize away.
    #[test]
    fn lowered_read_file_returns_bytes_identical_to_the_direct_read() {
        let root = std::env::temp_dir().join(format!("cd-lower-read-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.clone());
        paths.ensure_directories().unwrap();

        for (name, body) in [
            ("plain.txt", "alpha\nbeta\n"),
            ("no-trailing.txt", "alpha\nbeta"),
            ("crlf.txt", "alpha\r\nbeta\r\n"),
            ("empty.txt", ""),
        ] {
            let file = root.join(name);
            fs::write(&file, body).unwrap();
            let mut args = BTreeMap::new();
            args.insert("path".to_string(), json!(file.to_string_lossy()));
            // Distinct metadata per read so the file-identity cache cannot
            // serve the lowered answer back as the direct one.
            let lowered = read_file_result(
                &paths,
                &args,
                &ToolExecutionMetadata {
                    attempt_id: Some(format!("lowered-{name}")),
                    ..ToolExecutionMetadata::default()
                },
            )
            .unwrap();
            std::env::set_var("CODE_DWELLER_NATIVE_TOOL_LOWERING", "0");
            let direct = read_file_result(
                &paths,
                &args,
                &ToolExecutionMetadata {
                    attempt_id: Some(format!("direct-{name}")),
                    ..ToolExecutionMetadata::default()
                },
            )
            .unwrap();
            std::env::remove_var("CODE_DWELLER_NATIVE_TOOL_LOWERING");

            assert_eq!(
                lowered.get("content").unwrap().as_str().unwrap(),
                direct.get("content").unwrap().as_str().unwrap(),
                "content differed for {name}"
            );
            assert_eq!(
                lowered.get("originalContentBytes").unwrap().as_u64().unwrap(),
                direct.get("originalContentBytes").unwrap().as_u64().unwrap(),
                "size differed for {name}"
            );
            assert_eq!(
                lowered.get("content").unwrap().as_str().unwrap(),
                body,
                "round trip lost bytes for {name}"
            );
        }

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn lowered_read_file_range_streams_the_same_lines_as_the_direct_read() {
        let root = std::env::temp_dir().join(format!("cd-lower-range-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.clone());
        paths.ensure_directories().unwrap();
        let file = root.join("big.txt");
        let body = (1..=5000)
            .map(|line| format!("line {line}"))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(&file, body).unwrap();

        let mut args = BTreeMap::new();
        args.insert("path".to_string(), json!(file.to_string_lossy()));
        args.insert("startLine".to_string(), json!(4000.0));
        args.insert("endLine".to_string(), json!(4003.0));
        let metadata = ToolExecutionMetadata::default();

        let lowered = read_file_range_result(&paths, &args, &metadata).unwrap();
        std::env::set_var("CODE_DWELLER_NATIVE_TOOL_LOWERING", "0");
        // A different range dodges the file-identity cache, which would
        // otherwise return the lowered answer and prove nothing.
        let mut direct_args = args.clone();
        direct_args.insert("startLine".to_string(), json!(4000.0));
        direct_args.insert("endLine".to_string(), json!(4003.0));
        let direct = read_file_range_result(&paths, &direct_args, &metadata).unwrap();
        std::env::remove_var("CODE_DWELLER_NATIVE_TOOL_LOWERING");

        let content = |value: &Value| value.get("content").unwrap().as_str().unwrap().to_string();
        assert!(content(&lowered).contains("line 4000"));
        assert!(content(&lowered).contains("line 4003"));
        assert!(!content(&lowered).contains("line 3999"));
        assert_eq!(content(&lowered), content(&direct));
        assert_eq!(
            lowered.get("totalLines").unwrap().as_u64().unwrap(),
            direct.get("totalLines").unwrap().as_u64().unwrap()
        );

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn streaming_range_identity_matches_the_existing_file_identity() {
        let root = std::env::temp_dir().join(format!("cd-range-identity-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let file = root.join("identity.txt");
        fs::write(&file, "one\ntwo\nthree\n").unwrap();

        let expected = crate::tool_loop::file_identity(&file).unwrap();
        let actual = streaming_file_identity(&file).unwrap();
        assert_eq!(actual, expected);

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn direct_range_scanner_does_not_retain_a_whole_giant_line() {
        let root = std::env::temp_dir().join(format!("cd-range-stream-cap-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let file = root.join("giant-line.txt");
        fs::write(&file, format!("{}\nafter\n", "x".repeat(100_000))).unwrap();

        let (lines, total_lines) = direct_line_range_with_offsets(&file, 1, 1).unwrap();
        assert_eq!(total_lines, 2);
        assert_eq!(lines.len(), 1);
        assert!(
            lines[0].0.chars().count() <= MAX_READ_FILE_LINE_CHARS,
            "scanner retained {} characters before the shared window",
            lines[0].0.chars().count()
        );

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn read_file_range_uses_shared_bounds_for_deep_giant_and_wide_windows() {
        let root = std::env::temp_dir().join(format!("cd-range-bounds-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.clone());
        paths.ensure_directories().unwrap();
        let file = root.join("deep.txt");
        let mut body = (1..4_000).map(|line| format!("prefix {line}")).collect::<Vec<_>>().join("\n");
        body.push('\n');
        body.push_str(&"x".repeat(20_000));
        for line in 4_001..=4_100 {
            body.push('\n');
            body.push_str(&format!("{line}-{}", "y".repeat(1_000)));
        }
        fs::write(&file, &body).unwrap();

        let args = BTreeMap::from([
            ("path".to_string(), json!(file.to_string_lossy())),
            ("startLine".to_string(), json!(4_000.0)),
            ("endLine".to_string(), json!(4_100.0)),
        ]);
        let result = read_file_range_result(&paths, &args, &ToolExecutionMetadata::default()).unwrap();
        let content = result["content"].as_str().unwrap();

        assert!(content.len() <= MAX_READ_FILE_BYTES, "{} bytes", content.len());
        assert!(content.contains("[line truncated at 2000 characters]"));
        assert!(!content.contains(&"x".repeat(MAX_READ_FILE_LINE_CHARS + 1)));
        assert_eq!(result["coverage"]["complete"], false);
        assert_eq!(result["nextRequest"]["toolName"], "read_file_range");
        assert!(result["nextRequest"]["arguments"]["startLine"].as_u64().unwrap() > 4_000);
        let shortened_skip = result["coverage"]["skips"]
            .as_array()
            .unwrap()
            .iter()
            .find(|skip| skip["actionableNextTool"] == "read_large_file_range")
            .expect("shortened line must expose a byte-range continuation");
        assert!(shortened_skip["suggestedArgs"].get("startByte").is_some());
        assert!(
            shortened_skip.get("limitBytes").is_none() || shortened_skip["limitBytes"].is_null(),
            "a character ceiling must not be reported as a byte limit"
        );

        fs::remove_dir_all(&root).unwrap();
    }

    #[tokio::test]
    async fn read_large_file_line_mode_uses_shared_text_bounds() {
        let root = std::env::temp_dir().join(format!("cd-large-line-bounds-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.clone());
        paths.ensure_directories().unwrap();
        let file = root.join("large-lines.txt");
        let mut body = "z".repeat(4_000);
        for line in 2..=200 {
            body.push('\n');
            body.push_str(&format!("{line:04}-{}", "q".repeat(1_000)));
        }
        fs::write(&file, &body).unwrap();

        let args = BTreeMap::from([
            ("path".to_string(), json!(file.to_string_lossy())),
            ("startLine".to_string(), json!(1.0)),
            ("endLine".to_string(), json!(200.0)),
        ]);
        let result = read_large_file_range_result(&paths, &args, &ToolExecutionMetadata::default()).await.unwrap();
        let content = result["content"].as_str().unwrap();

        assert!(content.len() <= MAX_READ_FILE_BYTES, "{} bytes", content.len());
        assert!(content.contains("[line truncated at 2000 characters]"));
        assert!(!content.contains(&"z".repeat(MAX_READ_FILE_LINE_CHARS + 1)));
        assert_eq!(result["coverage"]["complete"], false);
        assert_eq!(result["nextRequest"]["toolName"], "read_large_file_range");
        assert!(result["nextRequest"]["arguments"]["startLine"].as_u64().unwrap() > 1);

        let small = root.join("small-lines.txt");
        fs::write(&small, "alpha\nbeta\ngamma").unwrap();
        let small_args = BTreeMap::from([
            ("path".to_string(), json!(small.to_string_lossy())),
            ("startLine".to_string(), json!(1.0)),
            ("endLine".to_string(), json!(2.0)),
        ]);
        let small_result = read_large_file_range_result(&paths, &small_args, &ToolExecutionMetadata::default()).await.unwrap();
        assert_eq!(small_result["content"], "alpha\nbeta");
        assert_eq!(small_result["coverage"]["complete"], true);
        assert!(small_result.get("nextRequest").is_none() || small_result["nextRequest"].is_null());

        fs::remove_dir_all(&root).unwrap();
    }

    #[tokio::test]
    async fn ranged_reads_do_not_offer_line_continuations_past_eof() {
        let root = std::env::temp_dir().join(format!("cd-range-eof-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.clone());
        paths.ensure_directories().unwrap();
        let file = root.join("short-range.txt");
        let body = (1..=100).map(|line| format!("line {line}")).collect::<Vec<_>>().join("\n");
        fs::write(&file, body).unwrap();
        let metadata = ToolExecutionMetadata::default();

        let args = BTreeMap::from([
            ("path".to_string(), json!(file.to_string_lossy())),
            ("startLine".to_string(), json!(1.0)),
            ("endLine".to_string(), json!(500.0)),
        ]);
        let range = read_file_range_result(&paths, &args, &metadata).unwrap();
        assert!(range.get("nextRequest").is_none() || range["nextRequest"].is_null());

        let large_args = BTreeMap::from([
            ("path".to_string(), json!(file.to_string_lossy())),
            ("startLine".to_string(), json!(1.0)),
            ("endLine".to_string(), json!(2_000.0)),
        ]);
        let large = read_large_file_range_result(&paths, &large_args, &metadata).await.unwrap();
        assert!(large.get("nextRequest").is_none() || large["nextRequest"].is_null());

        fs::remove_dir_all(&root).unwrap();
    }

    #[tokio::test]
    async fn ranged_read_evidence_marks_bounded_selections_incomplete_and_empty_ranges_cleanly() {
        let root = std::env::temp_dir().join(format!("cd-range-evidence-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.clone());
        paths.ensure_directories().unwrap();
        let file = root.join("range-evidence.txt");
        let body = (1..=500).map(|line| format!("line {line}" )).collect::<Vec<_>>().join("\n");
        fs::write(&file, body).unwrap();
        let metadata = ToolExecutionMetadata::default();

        let capped_args = BTreeMap::from([
            ("path".to_string(), json!(file.to_string_lossy())),
            ("startLine".to_string(), json!(1.0)),
            ("endLine".to_string(), json!(500.0)),
        ]);
        let capped = read_file_range_result(&paths, &capped_args, &metadata).unwrap();
        assert_eq!(capped["nextRequest"]["arguments"]["startLine"], 251);
        assert_eq!(capped["evidenceView"]["coverage"]["selectionComplete"], false);

        let wide = root.join("wide-lines.txt");
        let wide_body = (1..=100)
            .map(|line| format!("{line:03}-{}", "w".repeat(1_000)))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(&wide, wide_body).unwrap();
        let wide_args = BTreeMap::from([
            ("path".to_string(), json!(wide.to_string_lossy())),
            ("startLine".to_string(), json!(1.0)),
            ("endLine".to_string(), json!(100.0)),
        ]);
        let wide_result = read_large_file_range_result(&paths, &wide_args, &metadata).await.unwrap();
        assert_eq!(wide_result["coverage"]["complete"], false);
        assert_eq!(wide_result["evidenceView"]["coverage"]["selectionComplete"], false);

        let empty_args = BTreeMap::from([
            ("path".to_string(), json!(file.to_string_lossy())),
            ("startLine".to_string(), json!(1_000.0)),
            ("endLine".to_string(), json!(1_100.0)),
        ]);
        let empty = read_file_range_result(&paths, &empty_args, &metadata).unwrap();
        assert_eq!(empty["coverage"]["coverage"]["linesRead"], 0);
        assert!(empty["endLine"].is_null());
        assert!(empty["evidenceView"]["coverage"]["endLine"].is_null());

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn multi_range_read_bounds_each_range_and_the_combined_content() {
        let root = std::env::temp_dir().join(format!("cd-multi-range-bounds-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.clone());
        paths.ensure_directories().unwrap();

        let first = root.join("first.txt");
        let mut first_body = "g".repeat(4_000);
        for line in 2..=22 {
            first_body.push('\n');
            first_body.push_str(&format!("{line:03}-{}", "a".repeat(1_000)));
        }
        fs::write(&first, first_body).unwrap();

        let second = root.join("second.txt");
        let second_body = (1..=45)
            .map(|line| format!("{line:03}-{}", "b".repeat(1_000)))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(&second, second_body).unwrap();

        let args = BTreeMap::from([(
            "ranges".to_string(),
            json!([
                {"path":"first.txt","startLine":1,"endLine":22},
                {"path":"second.txt","startLine":1,"endLine":45}
            ]),
        )]);
        let result = multi_range_read_result(&paths, &args, &ToolExecutionMetadata::default()).unwrap();
        let results = result["results"].as_array().unwrap();
        let total_content_bytes = results
            .iter()
            .filter(|item| item["ok"] == true)
            .map(|item| item["result"]["content"].as_str().unwrap().len())
            .sum::<usize>();

        assert!(total_content_bytes <= MAX_READ_FILE_BYTES, "{} bytes", total_content_bytes);
        assert_eq!(result["aggregateContentByteLimit"], MAX_READ_FILE_BYTES);
        assert_eq!(result["aggregateContentBytes"], total_content_bytes);
        assert_eq!(result["truncated"], true);
        assert_eq!(result["status"], "partial");
        assert!(results[0]["result"]["content"].as_str().unwrap().contains("[line truncated at 2000 characters]"));
        assert!(results.iter().all(|item| {
            !item["ok"].as_bool().unwrap_or(false)
                || item["result"]["content"].as_str().unwrap().len() <= MAX_READ_FILE_BYTES
        }));
        assert_eq!(result["nextRequest"]["toolName"], "multi_range_read");
        let continuation = result["nextRequest"]["arguments"]["ranges"].as_array().unwrap();
        assert!(!continuation.is_empty());
        assert_eq!(continuation[0]["path"], "second.txt");
        assert!(continuation[0]["startLine"].as_u64().unwrap() > 1);

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn multi_range_read_continues_normal_range_caps_and_enforces_global_line_budget() {
        let root = std::env::temp_dir().join(format!("cd-multi-range-lines-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.clone());
        paths.ensure_directories().unwrap();
        let metadata = ToolExecutionMetadata::default();

        let capped = root.join("capped.txt");
        fs::write(
            &capped,
            (1..=500).map(|line| format!("line {line}" )).collect::<Vec<_>>().join("\n"),
        )
        .unwrap();
        let capped_args = BTreeMap::from([(
            "ranges".to_string(),
            json!([{"path":"capped.txt","startLine":1,"endLine":500}]),
        )]);
        let capped_result = multi_range_read_result(&paths, &capped_args, &metadata).unwrap();
        assert_eq!(capped_result["status"], "partial");
        assert_eq!(capped_result["truncated"], true);
        assert_eq!(
            capped_result["nextRequest"]["arguments"]["ranges"][0]["startLine"],
            251
        );

        let mut ranges = Vec::new();
        for index in 0..10 {
            let name = format!("batch-{index}.txt");
            fs::write(root.join(&name), vec!["x"; 250].join("\n")).unwrap();
            ranges.push(json!({"path":name,"startLine":1,"endLine":250}));
        }
        let line_args = BTreeMap::from([("ranges".to_string(), Value::Array(ranges))]);
        let line_result = multi_range_read_result(&paths, &line_args, &metadata).unwrap();
        let returned_lines = line_result["results"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|item| item["result"]["coverage"]["coverage"]["linesRead"].as_u64())
            .sum::<u64>();
        assert!(returned_lines <= MAX_READ_FILE_LINES as u64, "returned {returned_lines} lines");
        assert_eq!(line_result["aggregateLineLimit"], MAX_READ_FILE_LINES);
        assert_eq!(line_result["aggregateLines"], returned_lines);
        assert_eq!(line_result["status"], "partial");
        assert_eq!(line_result["truncated"], true);
        assert_eq!(line_result["nextRequest"]["arguments"]["ranges"][0]["path"], "batch-8.txt");

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn search_files_still_prunes_the_directories_it_always_pruned() {
        assert!(IGNORED_DIRECTORY_NAMES.contains(&"binaries"));
        assert!(IGNORED_DIRECTORY_NAMES.contains(&"vendor"));
        assert!(IGNORED_DIRECTORY_NAMES.contains(&"node_modules"));
    }

    #[test]
    fn search_files_reports_an_uncompilable_pattern_instead_of_matching_literally() {
        // The old walk fell back to substring matching, so a broken pattern
        // returned zero matches — indistinguishable from a true absence.
        let error = crate::flint::search::compile("foo(", false, false)
            .err()
            .expect("unbalanced parenthesis must not compile");
        assert!(!error.to_string().is_empty());
        // literal: true is the explicit way to ask for the old behaviour.
        let literal = crate::flint::search::compile("foo(", true, false)
            .expect("literal mode escapes the pattern");
        assert!(literal.is_match("call foo( here"));
        assert!(!literal.is_match("call foo here"));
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

        let metadata = ToolExecutionMetadata::default();
        let mut full_args = BTreeMap::new();
        full_args.insert("path".to_string(), json!(manifest.to_string_lossy()));
        let full = read_json_with_metadata(&full_args, &metadata).unwrap();
        assert_eq!(full["value"], source);

        let mut query_args = full_args.clone();
        query_args.insert("path_query".to_string(), json!("scripts.build"));
        let queried = read_json_with_metadata(&query_args, &metadata).unwrap();
        assert_eq!(queried["value"], json!("bun run tauri build"));
        assert!(queried.to_string().len() < full.to_string().len());

        query_args.insert("path_query".to_string(), json!("scripts.missing"));
        let missing = read_json_with_metadata(&query_args, &metadata).unwrap();
        assert_eq!(missing["found"], false);
        assert_eq!(missing["error"]["code"], "json_path_not_found");
        assert!(missing.get("value").is_none());

        fs::remove_dir_all(&root).unwrap();
    }

    /// Bounded paging must not corrupt the exact content it returns. A page cut
    /// at an arbitrary byte lands inside a multi-byte character and
    /// `from_utf8_lossy` rewrites it as U+FFFD — a silent edit to text the
    /// model is told it may quote as source.
    #[test]
    fn read_json_pages_never_split_a_multibyte_character() {
        let root = std::env::temp_dir().join(format!("cd-json-utf8-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let file_path = root.join("unicode.json");
        // Three-byte characters, so almost every byte offset is mid-character.
        let text = "日".repeat(4_000);
        fs::write(
            &file_path,
            serde_json::to_vec(&json!({ "note": text })).unwrap(),
        )
        .unwrap();

        let metadata = ToolExecutionMetadata::default();
        let mut assembled = String::new();
        let mut cursor = 0_u64;
        for _ in 0..64 {
            let mut args = BTreeMap::new();
            args.insert("path".to_string(), json!(file_path.to_string_lossy()));
            args.insert("pathQuery".to_string(), json!("note"));
            args.insert("maxBytes".to_string(), json!(1_000));
            args.insert("cursor".to_string(), json!(cursor));
            let page = read_json_with_metadata(&args, &metadata).unwrap();
            let content = page["content"].as_str().unwrap();
            assert!(
                !content.contains('\u{FFFD}'),
                "page at cursor {cursor} corrupted a multi-byte character"
            );
            assembled.push_str(content);
            let Some(next) = page["nextRequest"]["arguments"]["cursor"].as_u64() else {
                break;
            };
            assert!(next > cursor, "continuation cursor must advance");
            cursor = next;
        }

        assert_eq!(assembled, serde_json::to_string(&json!(text)).unwrap());
        fs::remove_dir_all(&root).unwrap();
    }

    /// `maxBytes: 0` used to produce `end == start`: an empty page whose
    /// continuation handed back the cursor it was given, forever.
    #[test]
    fn read_json_zero_byte_page_still_advances() {
        let root = std::env::temp_dir().join(format!("cd-json-zero-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let file_path = root.join("big.json");
        fs::write(
            &file_path,
            serde_json::to_vec(&json!({ "note": "x".repeat(2_000) })).unwrap(),
        )
        .unwrap();

        let metadata = ToolExecutionMetadata::default();
        let mut args = BTreeMap::new();
        args.insert("path".to_string(), json!(file_path.to_string_lossy()));
        args.insert("pathQuery".to_string(), json!("note"));
        args.insert("maxBytes".to_string(), json!(0));
        args.insert("cursor".to_string(), json!(0));

        let page = read_json_with_metadata(&args, &metadata).unwrap();
        let returned = page["returnedBytes"].as_u64().unwrap();
        let next = page["nextRequest"]["arguments"]["cursor"]
            .as_u64()
            .expect("a bounded page must offer a continuation");

        assert!(returned > 0, "a page must carry content");
        assert!(next > 0, "the continuation cursor must advance past 0");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn page_boundaries_snap_to_characters_and_always_advance() {
        let bytes = "aé日".as_bytes();
        assert_eq!(floor_char_boundary(bytes, 0), 0);
        assert_eq!(floor_char_boundary(bytes, 1), 1);
        // Byte 2 is the continuation of 'é' (bytes 1..3).
        assert_eq!(floor_char_boundary(bytes, 2), 1);
        assert_eq!(floor_char_boundary(bytes, 3), 3);
        assert_eq!(floor_char_boundary(bytes, 99), bytes.len());

        // A budget smaller than the next character still consumes it whole.
        assert_eq!(advance_page_end(bytes, 1, 1), 3);
        assert_eq!(advance_page_end(bytes, 3, 0), bytes.len());
        assert_eq!(advance_page_end(bytes, bytes.len(), 10), bytes.len());
    }

    /// A capped read has to say so, and say where to resume. Silence here is the
    /// dangerous shape: a body that stops at line 2,000 reads as a file that
    /// ends at line 2,000.
    #[test]
    fn read_file_caps_its_output_and_hands_back_the_continuation() {
        let root = std::env::temp_dir().join(format!("cd-read-cap-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.clone());
        paths.ensure_directories().unwrap();

        let long = root.join("long.txt");
        let body = (1..=2_500).map(|n| format!("line {n}")).collect::<Vec<_>>().join("\n");
        fs::write(&long, &body).unwrap();
        let mut args = BTreeMap::new();
        args.insert("path".to_string(), json!(long.to_string_lossy()));
        let result = read_file_result(&paths, &args, &ToolExecutionMetadata::default()).unwrap();

        let content = result.get("content").unwrap().as_str().unwrap();
        assert_eq!(content.lines().count(), MAX_READ_FILE_LINES);
        assert!(content.contains("line 2000"));
        assert!(!content.contains("line 2001"));

        let coverage: ToolCoverageResult =
            serde_json::from_value(result.get("coverage").unwrap().clone()).unwrap();
        assert!(!coverage.complete, "a capped read is not complete coverage");
        let skip = coverage.skips.first().expect("a capped read names what it left");
        assert_eq!(skip.actionable_next_tool.as_deref(), Some("read_file_range"));
        // The next call is computed, not described — a continuation the model
        // has to derive is one it will derive by rereading the whole file.
        assert_eq!(
            skip.suggested_args.as_ref().unwrap().get("startLine").unwrap(),
            &json!(2_001)
        );

        // A file that fits is untouched by any of this.
        let short = root.join("short.txt");
        fs::write(&short, "one\ntwo\n").unwrap();
        let mut short_args = BTreeMap::new();
        short_args.insert("path".to_string(), json!(short.to_string_lossy()));
        let short_result =
            read_file_result(&paths, &short_args, &ToolExecutionMetadata::default()).unwrap();
        let short_coverage: ToolCoverageResult =
            serde_json::from_value(short_result.get("coverage").unwrap().clone()).unwrap();
        assert!(short_coverage.complete);

        // One enormous line is megabytes in two lines, so a line count alone
        // bounds nothing. It is trimmed in place rather than dropped.
        let wide = root.join("wide.txt");
        fs::write(&wide, format!("{}\nafter\n", "x".repeat(9_000))).unwrap();
        let mut wide_args = BTreeMap::new();
        wide_args.insert("path".to_string(), json!(wide.to_string_lossy()));
        let wide_result =
            read_file_result(&paths, &wide_args, &ToolExecutionMetadata::default()).unwrap();
        let wide_content = wide_result.get("content").unwrap().as_str().unwrap();
        assert!(wide_content.contains("[line truncated at"));
        assert!(wide_content.contains("after"), "a trimmed line does not eat the next one");

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn read_file_obeys_the_exact_shared_aggregate_byte_budget() {
        let root = std::env::temp_dir().join(format!("cd-read-byte-budget-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.clone());
        paths.ensure_directories().unwrap();
        let file = root.join("moderately-wide.txt");
        let body = (1..=100)
            .map(|line| format!("{line:03}-{}", "x".repeat(1_900)))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(&file, body).unwrap();
        let args = BTreeMap::from([("path".to_string(), json!(file.to_string_lossy()))]);

        let result = read_file_result(&paths, &args, &ToolExecutionMetadata::default()).unwrap();
        let content = result["content"].as_str().unwrap();
        assert!(content.len() <= MAX_READ_FILE_BYTES, "{} bytes", content.len());
        assert_eq!(result["coverage"]["complete"], false);
        assert_eq!(result["nextRequest"]["toolName"], "read_file_range");

        fs::remove_dir_all(&root).unwrap();
    }

    /// A complete read is Exact evidence — complete source coverage, full
    /// provenance envelope attached and validated.
    #[test]
    fn read_file_complete_file_attaches_exact_evidence() {
        let root = std::env::temp_dir().join(format!("cd-read-exact-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.clone());
        paths.ensure_directories().unwrap();

        let small = root.join("small.txt");
        fs::write(&small, "one\ntwo\nthree\n").unwrap();
        let mut args = BTreeMap::new();
        args.insert("path".to_string(), json!(small.to_string_lossy()));
        let result = read_file_result(&paths, &args, &ToolExecutionMetadata::default()).unwrap();

        // attach_evidence_view only keeps views that pass validation, so the
        // envelope's presence proves it was valid.
        let view = result.get("evidenceView").expect("a complete read keeps its provenance envelope");
        assert_eq!(view["viewKind"], "exact");
        assert_eq!(view["toolName"], "read_file");
        assert_eq!(view["coverage"]["sourceComplete"], true);
        assert_eq!(view["coverage"]["selectionComplete"], true);
        assert_eq!(view["content"], "one\ntwo\nthree\n");
        assert_eq!(view["reference"]["sourceKind"], "repository");
        // A complete read carries no truncation metadata to misread.
        assert!(view["coverage"].get("truncation").is_none_or(|value| value.is_null()));
        assert_eq!(view["coverage"]["totalLines"], 3);

        fs::remove_dir_all(&root).unwrap();
    }

    /// A capped read must NOT present itself as Exact — that label fails
    /// validation and got the whole envelope dropped. It is a range: the exact
    /// first N lines, with a continuation naming the unread remainder.
    #[test]
    fn read_file_line_capped_file_attaches_range_evidence_with_continuation() {
        let root = std::env::temp_dir().join(format!("cd-read-rangelines-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.clone());
        paths.ensure_directories().unwrap();

        let long = root.join("long.txt");
        let body = (1..=2_500).map(|n| format!("line {n}")).collect::<Vec<_>>().join("\n");
        fs::write(&long, &body).unwrap();
        let mut args = BTreeMap::new();
        args.insert("path".to_string(), json!(long.to_string_lossy()));
        let result = read_file_result(&paths, &args, &ToolExecutionMetadata::default()).unwrap();
        let content = result["content"].as_str().unwrap();
        assert_eq!(content.lines().count(), MAX_READ_FILE_LINES);

        let view = result
            .get("evidenceView")
            .expect("a capped read must retain its provenance envelope, not drop it");
        // Range semantics, not a mislabeled Exact: validation rejects an
        // exact view that covers neither the whole source nor a complete
        // selection, and that rejection dropped the envelope entirely.
        assert_eq!(view["viewKind"], "range");
        assert_eq!(view["coverage"]["sourceComplete"], false);
        assert_eq!(view["coverage"]["selectionComplete"], true);
        assert_eq!(view["coverage"]["totalLines"], 2_500);
        assert_eq!(view["coverage"]["startLine"], 1);
        assert_eq!(view["coverage"]["endLine"], 2_000);
        assert_eq!(view["coverage"]["truncation"]["originalLines"], 2_500);
        assert_eq!(view["coverage"]["truncation"]["returnedLines"], 2_000);
        assert_eq!(view["coverage"]["truncation"]["omittedLines"], 500);
        // Every omitted byte is accounted for: the whole lines after the cut.
        // "line 2001" occurs exactly once, so its offset is the cut point.
        let cut = body.find("line 2001").unwrap();
        assert_eq!(
            view["coverage"]["truncation"]["omittedBytes"],
            json!((body.len() - cut) as u64)
        );
        // The continuation is preserved and machine-usable: resume exactly
        // where the cap stopped.
        assert_eq!(view["nextRequest"]["toolName"], "read_file_range");
        assert_eq!(view["nextRequest"]["arguments"]["startLine"], 2_001);
        assert_eq!(view["nextRequest"]["arguments"]["endLine"], 4_000);
        // The additive top-level projection carries the continuation too.
        assert_eq!(result["nextRequest"]["toolName"], "read_file_range");
        // A reviewer can tell the source was incomplete without parsing.
        assert!(view["summary"].as_str().unwrap().contains("unread"));

        fs::remove_dir_all(&root).unwrap();
    }

    /// A single overlong line — under the line-count and byte caps — is
    /// shortened in place and the read finishes with no unread lines. That is
    /// STILL truncation: the returned content differs from the source, so the
    /// evidence must not claim Exact/complete coverage. The whole line range
    /// is present, so the truthful shape is a range view with an incomplete
    /// selection and zero omitted lines, and the omitted characters are
    /// counted in the truncation metadata.
    #[test]
    fn read_file_shortened_line_is_not_exact_evidence() {
        let root = std::env::temp_dir().join(format!("cd-read-shortline-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.clone());
        paths.ensure_directories().unwrap();

        // 3,000-char line (> MAX_READ_FILE_LINE_CHARS), 2 lines, ~3 KB — no
        // whole-line cap can be what stopped this read.
        let body = format!("{}\nafter\n", "x".repeat(3_000));
        let wide = root.join("one-wide-line.txt");
        fs::write(&wide, &body).unwrap();
        let mut args = BTreeMap::new();
        args.insert("path".to_string(), json!(wide.to_string_lossy()));
        let result = read_file_result(&paths, &args, &ToolExecutionMetadata::default()).unwrap();
        let content = result["content"].as_str().unwrap();
        // Content-level behavior is unchanged: the line is trimmed in place
        // with its marker and the next line survives.
        assert!(content.contains("[line truncated at"));
        assert!(content.contains("after"));

        let view = result
            .get("evidenceView")
            .expect("a shortened-line read retains its provenance envelope");
        assert_ne!(view["viewKind"], "exact", "a shortened line is not complete source");
        assert_eq!(view["viewKind"], "range");
        assert_eq!(view["coverage"]["sourceComplete"], false);
        assert_eq!(view["coverage"]["selectionComplete"], false);
        assert_eq!(view["coverage"]["totalLines"], 2);
        assert_eq!(view["coverage"]["startLine"], 1);
        assert_eq!(view["coverage"]["endLine"], 2);
        assert_eq!(view["coverage"]["truncation"]["omittedLines"], 0);
        assert_eq!(view["coverage"]["truncation"]["originalLines"], 2);
        assert_eq!(view["coverage"]["truncation"]["returnedLines"], 2);
        // Exactly the characters the marker replaced: 3,000 kept down to 2,000.
        assert_eq!(view["coverage"]["truncation"]["omittedBytes"], 1_000);
        // No line resume position exists for an in-line cut: there is no
        // unread line to continue from.
        assert!(view.get("nextRequest").is_none() || view["nextRequest"].is_null());
        assert!(view["summary"].as_str().unwrap().contains("shortened"));

        // The legacy coverage flag must agree with the evidence view — a read
        // that lost characters is not complete coverage.
        let coverage: ToolCoverageResult =
            serde_json::from_value(result["coverage"].clone()).unwrap();
        assert!(!coverage.complete);
        let skip = coverage.skips.first().expect("the shortening is named");
        assert!(skip.reason.contains("shortened"));
        assert_eq!(skip.actionable_next_tool.as_deref(), Some("read_large_file_range"));
        assert!(skip.suggested_args.as_ref().unwrap().get("startByte").is_some());

        fs::remove_dir_all(&root).unwrap();
    }

    /// An overlong line inside a read that ALSO stops at the line-count cap:
    /// the metadata must report both modes, the selection must not claim
    /// completeness, and the read_file_range continuation for the first
    /// unread line must survive.
    #[test]
    fn read_file_shortened_line_plus_line_cap_reports_both_truncations() {
        let root = std::env::temp_dir().join(format!("cd-read-both-caps-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.clone());
        paths.ensure_directories().unwrap();

        // Line 1 is overlong; lines 2..=2500 are short. ~26 KB total, so the
        // byte cap never fires — the read stops at the 2,000-line cap with a
        // shortened line inside the returned range.
        let mut body = format!("{}\n", "x".repeat(3_000));
        body.push_str(
            &(2..=2_500)
                .map(|n| format!("line {n}"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        let both = root.join("wide-then-long.txt");
        fs::write(&both, &body).unwrap();
        let mut args = BTreeMap::new();
        args.insert("path".to_string(), json!(both.to_string_lossy()));
        let result = read_file_result(&paths, &args, &ToolExecutionMetadata::default()).unwrap();
        let content = result["content"].as_str().unwrap();
        assert_eq!(content.lines().count(), MAX_READ_FILE_LINES);
        assert!(content.contains("[line truncated at"));
        assert!(!content.contains("line 2001"));

        let view = result
            .get("evidenceView")
            .expect("a doubly truncated read retains its provenance envelope");
        assert_eq!(view["viewKind"], "range");
        assert_eq!(view["coverage"]["sourceComplete"], false);
        // The returned range contains a shortened line, so the selection is
        // NOT complete even though every returned line number is present.
        assert_eq!(view["coverage"]["selectionComplete"], false);
        assert_eq!(view["coverage"]["totalLines"], 2_500);
        assert_eq!(view["coverage"]["startLine"], 1);
        assert_eq!(view["coverage"]["endLine"], 2_000);
        assert_eq!(view["coverage"]["truncation"]["originalLines"], 2_500);
        assert_eq!(view["coverage"]["truncation"]["returnedLines"], 2_000);
        assert_eq!(view["coverage"]["truncation"]["omittedLines"], 500);
        // Both modes in one exact number: 1,000 characters cut from line 1
        // plus every byte of the 500 unread lines.
        let cut = body.find("line 2001").unwrap();
        assert_eq!(
            view["coverage"]["truncation"]["omittedBytes"],
            json!((1_000u64 + (body.len() - cut) as u64))
        );
        // The whole-line continuation is preserved despite the shortened line.
        assert_eq!(view["nextRequest"]["toolName"], "read_file_range");
        assert_eq!(view["nextRequest"]["arguments"]["startLine"], 2_001);
        // The summary names both facts.
        let summary = view["summary"].as_str().unwrap();
        assert!(summary.contains("shortened"), "{summary}");
        assert!(summary.contains("unread"), "{summary}");

        fs::remove_dir_all(&root).unwrap();
    }

    /// The byte cap produces the same honest range evidence — the returned
    /// range ends at the last fully returned line, and the continuation
    /// starts on the next one.
    #[test]
    fn read_file_byte_capped_file_attaches_range_evidence_with_continuation() {
        let root = std::env::temp_dir().join(format!("cd-read-rangebytes-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.clone());
        paths.ensure_directories().unwrap();

        // ~1,500 lines x 41 bytes ≈ 61.5 KB > the 50 KB read_file cap, while
        // the line count stays under the 2,000-line cap — only the byte cap
        // can be what stopped the read.
        let wide = root.join("wide-body.txt");
        let body = (1..=1_500).map(|n| format!("{n:04}-{}", "x".repeat(36))).collect::<Vec<_>>().join("\n");
        assert!(body.len() > MAX_READ_FILE_BYTES);
        fs::write(&wide, &body).unwrap();
        let mut args = BTreeMap::new();
        args.insert("path".to_string(), json!(wide.to_string_lossy()));
        let result = read_file_result(&paths, &args, &ToolExecutionMetadata::default()).unwrap();
        let content = result["content"].as_str().unwrap();
        let returned_lines = content.lines().count() as u64;
        assert!(returned_lines < 1_500, "byte cap must have stopped the read early");

        let view = result
            .get("evidenceView")
            .expect("a byte-capped read retains its provenance envelope");
        assert_eq!(view["viewKind"], "range");
        assert_eq!(view["coverage"]["sourceComplete"], false);
        assert_eq!(view["coverage"]["selectionComplete"], true);
        assert_eq!(view["coverage"]["endLine"], returned_lines);
        assert_eq!(view["coverage"]["truncation"]["returnedLines"], returned_lines);
        assert_eq!(
            view["coverage"]["truncation"]["omittedLines"],
            json!(1_500u64 - returned_lines)
        );
        assert_eq!(
            view["nextRequest"]["arguments"]["startLine"],
            json!(returned_lines + 1)
        );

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
        // The oversize notice is Code Dweller prose, not a listing of the
        // file's structure, so it must present as a Summary and must not
        // occupy a source-derived content field.
        assert_eq!(result["evidenceView"]["viewKind"], "summary");
        assert!(result["evidenceView"]["content"].is_null());
        assert!(result["evidenceView"]["summary"]
            .as_str()
            .unwrap()
            .contains("exceeds the read_file limit"));
    }

    /// A generated structural description of an oversized JSON document is a
    /// Summary, not an Index: nothing in it enumerates the document, so the
    /// model must not read it as a complete listing of what the file holds.
    #[test]
    fn oversized_read_json_returns_a_summary_view_with_no_source_content() {
        let root = std::env::temp_dir().join(format!("cd-read-json-summary-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        let file_path = root.join("huge.json");
        let payload = json!({ "packages": vec!["x".repeat(64); 20_000] });
        fs::write(&file_path, serde_json::to_vec(&payload).unwrap()).unwrap();

        let args = BTreeMap::from([("path".to_string(), json!(file_path.to_string_lossy()))]);
        let result =
            read_json_with_metadata(&args, &ToolExecutionMetadata::default()).unwrap();

        assert_eq!(result["evidenceView"]["viewKind"], "summary");
        assert!(result["evidenceView"]["content"].is_null());
        assert!(result["evidenceView"]["summary"]
            .as_str()
            .unwrap()
            .contains("structural summary"));
        assert_eq!(result["evidenceView"]["coverage"]["sourceComplete"], false);
        // A summary is never evidence that the omitted content is absent.
        assert!(result["nextRequest"]["arguments"]["pathQuery"].is_string());

        fs::remove_dir_all(&root).unwrap();
    }

    /// Scanning visible text for a bare JSON tool call is a fallback for
    /// transports that cannot carry a structured call. On a native/responses
    /// route a tool call never arrives that way, so the scan can only produce
    /// false positives — and it did, against a run's structured answer, which is
    /// required to start with `{`.
    #[test]
    fn native_transports_do_not_guess_tool_calls_out_of_visible_text() {
        let verdict = r#"{"verdict":{"decision":"accept"},"artifact":{"approval":"approved"}}"#;
        let native = collect_tool_calls(CollectToolCallsInput {
            native_tool_calls: Vec::new(),
            assistant_content_this_turn: verdict.to_string(),
            assistant_reasoning_this_turn: None,
            tools_enabled: true,
            current_tool_nonce: None,
            model_tool_transport_policy: ToolTransportPolicy::Native,
            repair_failed_tool_intent: false,
            responses_path: true,
        })
        .unwrap();
        assert!(
            native.format_error.is_none(),
            "a native-transport answer must not be read as a malformed tool call: {:?}",
            native.format_error.map(|error| error.reason)
        );
        assert!(native.tool_calls.is_empty());

        // A text-envelope transport keeps the fallback, and a nameless object
        // there is still not a malformed call — it is simply not a call.
        let envelope = collect_tool_calls(CollectToolCallsInput {
            native_tool_calls: Vec::new(),
            assistant_content_this_turn: verdict.to_string(),
            assistant_reasoning_this_turn: None,
            tools_enabled: true,
            current_tool_nonce: None,
            model_tool_transport_policy: ToolTransportPolicy::TextEnvelope,
            repair_failed_tool_intent: false,
            responses_path: false,
        })
        .unwrap();
        assert!(envelope.format_error.is_none());
    }

    /// The 8k string cap is a display/serialization bound and must stay on the
    /// display copy. On the model's copy it silently broke two contracts:
    /// `read_file` deliberately does not refuse under `MAX_READ_BYTES`, so a
    /// 118 KB file is a complete read. Anything between 8 KB and 1 MB instead
    /// reached the model as a head fragment wearing a "[truncated]" marker,
    /// which is how an audit reported a complete spec as ending mid-sentence.
    #[test]
    fn the_display_cap_does_not_reach_the_models_copy() {
        let whole_file = "x".repeat(114_086);
        let output = json!({ "content": whole_file.clone(), "originalContentChars": 114_086 });

        // Display copy: bounded, and it says how much it dropped.
        let displayed = truncate_tool_output_value(output.clone());
        let shown = displayed.get("content").and_then(Value::as_str).unwrap();
        assert!(shown.len() < whole_file.len());
        assert!(shown.ends_with("...[truncated 106086 chars]"));

        // Model copy: untouched. A read the tool did not refuse arrives whole.
        let for_model = output.get("content").and_then(Value::as_str).unwrap();
        assert_eq!(for_model.len(), 114_086);
        assert!(!for_model.contains("[truncated"));
    }

    /// A screenshot's base64 is one long string, so the same cap silently
    /// corrupted every image handed to a vision model — 8,000 characters of PNG
    /// followed by a truncation marker.
    #[test]
    fn a_screenshot_payload_survives_the_model_path_intact() {
        let png = "iVBORw0KGgo".repeat(4_000);
        let output = json!({ "pngBase64": png.clone() });

        assert!(
            truncate_tool_output_value(output.clone())
                .get("pngBase64")
                .and_then(Value::as_str)
                .unwrap()
                .contains("[truncated"),
            "the display copy is still bounded"
        );
        assert_eq!(
            output.get("pngBase64").and_then(Value::as_str).unwrap().len(),
            png.len(),
            "the model/vision copy must be byte-exact or the PNG will not decode"
        );
    }


    /// A caller that sets no run attempt leaves the field
    /// absent, which is what keeps its reads out of the worker's trail.
    #[test]
    fn observation_actor_omits_the_attempt_when_there_is_no_task_attempt() {
        let metadata = ToolExecutionMetadata {
            agent_id: Some("CODING".to_string()),
            attempt_id: Some("attempt:some-repair-id".to_string()),
            ..ToolExecutionMetadata::default()
        };
        let mut observation = json!({ "type": "tool_executed", "toolName": "git_status" });
        stamp_observation_actor(&mut observation, &metadata);

        assert!(observation.get("actorAttemptId").is_none());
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
    fn task_observation_keeps_evidence_view_address_and_coverage_only() {
        let args = BTreeMap::from([("path".to_string(), json!("src/data.json"))]);
        let source_body = "raw-source-marker ".repeat(2_000);
        let obs = build_tool_observation(
            "read_file_range",
            "call-view-1",
            &args,
            true,
            Some(json!({
                "content": source_body,
                "evidenceView": {
                    "viewKind": "range",
                    "source": "src/data.json",
                    "coverage": {
                        "sourceComplete": false,
                        "selectionComplete": true,
                        "sourceBytes": 1_500_000,
                        "startByte": 20,
                        "endByteExclusive": 80,
                    },
                },
            })),
            None,
            "2026-08-01T01:00:00Z",
        );

        assert!(obs.get("output").is_none());
        assert_eq!(obs["evidenceView"]["viewKind"], "range");
        assert_eq!(obs["evidenceView"]["source"], "src/data.json");
        assert_eq!(obs["evidenceView"]["coverage"]["selectionComplete"], true);
        assert!(obs.to_string().len() < source_body.len());
    }

    #[test]
    fn large_git_diff_evidence_view_is_a_bounded_range() {
        let diff_body = "x".repeat(1024);
        let diff = crate::code_mode::WorkspaceGitDiff {
            scope_kind: "file".to_string(),
            path: Some("metadata-offline.json".to_string()),
            diff: diff_body.clone(),
            file_index: Vec::new(),
            total_bytes: Some(2_048),
            returned_bytes: diff_body.len() as u64,
            next_cursor: Some("1024".to_string()),
            complete: false,
        };
        let metadata = ToolExecutionMetadata {
            tool_call_id: Some("call-git-index".to_string()),
            ..ToolExecutionMetadata::default()
        };
        let mut result = serde_json::to_value(&diff).unwrap();
        attach_git_diff_evidence_view(&mut result, &diff, &metadata, Some(1024), None);

        assert_eq!(result["evidenceView"]["viewKind"], "range");
        assert_eq!(result["evidenceView"]["toolCallId"], "call-git-index");
        assert_eq!(result["evidenceView"]["coverage"]["nextCursor"], "1024");
        assert_eq!(result["evidenceView"]["content"], diff_body);
    }

    #[test]
    fn large_git_diff_index_evidence_points_to_a_file_page() {
        let diff = crate::code_mode::WorkspaceGitDiff {
            scope_kind: "all".to_string(),
            path: None,
            diff: String::new(),
            file_index: vec![crate::code_mode::WorkspaceGitDiffFile {
                path: "metadata-offline.json".to_string(),
                old_path: None,
                new_path: Some("metadata-offline.json".to_string()),
                status: "added".to_string(),
                added_lines: 1,
                removed_lines: 0,
                size_bytes: Some(1_000_000),
                diff_bytes: None,
                identity: None,
                summary: "added file: 1000000 bytes; +1 -0 lines".to_string(),
                body_omitted: true,
                content_available: false,
                content_complete: false,
            }],
            total_bytes: None,
            returned_bytes: 0,
            next_cursor: None,
            complete: false,
        };
        let metadata = ToolExecutionMetadata {
            tool_call_id: Some("call-git-index".to_string()),
            ..ToolExecutionMetadata::default()
        };
        let mut result = serde_json::to_value(&diff).unwrap();
        attach_git_diff_evidence_view(&mut result, &diff, &metadata, Some(1024), None);

        assert_eq!(result["evidenceView"]["viewKind"], "index");
        assert_eq!(result["fileIndex"][0]["path"], "metadata-offline.json");
        assert_eq!(
            result["evidenceView"]["nextRequest"]["arguments"]["scope"]["kind"],
            "file"
        );
        assert_eq!(
            result["evidenceView"]["nextRequest"]["arguments"]["scope"]["path"],
            "metadata-offline.json"
        );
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
    fn git_push_standing_grants_remain_exact_command_scoped() {
        let paths = grant_key_paths();
        let scope = format!("protected:{}", crate::permission_registry::EXTERNAL_IRREVERSIBLE);
        let push = permission_grant_key("run_command", &run_command_args("git push"), &scope, &paths);
        let push_main = permission_grant_key(
            "run_command",
            &run_command_args("git push origin main"),
            &scope,
            &paths,
        );
        let push_force = permission_grant_key(
            "run_command",
            &run_command_args("git push --force"),
            &scope,
            &paths,
        );

        assert_ne!(push, push_main);
        assert_ne!(push, push_force);
        assert_ne!(push_main, push_force);
        assert_ne!(push, crate::permission_registry::NETWORK_ACCESS);
        assert_ne!(push_main, crate::permission_registry::NETWORK_ACCESS);
        assert_ne!(push_force, crate::permission_registry::NETWORK_ACCESS);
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

        assert_eq!(classified.user_facing_title, "Search / list local state");
        assert_eq!(classified.action_class, crate::permission_registry::SEARCH_LIST);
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
            crate::permission_registry::SEARCH_LIST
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
            assert_eq!(classified.action_class, crate::permission_registry::SEARCH_LIST);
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
        let mut running = parts_with("granted", true);
        running.output = Some(json!({
            "background": true,
            "handle": "cmd-test",
            "status": "running"
        }));
        assert_eq!(terminal_tool_status(&running), "running");
        assert_eq!(immutable_execution_status(&running), "running");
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
            semantics_view: None,
        };

        assert!(payload.output_preview.len() <= 512);
        assert!(payload.output_preview.starts_with("output: "));
    }

    // §6.2 retrieval: read_tool_output must expose the SAME durable execution
    // log the UI already reads via execution_tool_call_detail, at every tier
    // (it carries no continuityTier gate), and must distinguish failure modes
    // rather than returning a bare miss.
    #[test]
    fn normal_tool_completion_emits_authoritative_tool_executed_event() {
        let parts = parts_with("allowed", true);
        let display_parts = parts.clone();
        let metadata = ToolExecutionMetadata {
            request_id: Some("request-1".to_string()),
            host_message_id: Some("assistant-1".to_string()),
            session_id: Some("session-1".to_string()),
            attempt_id: Some("attempt-1".to_string()),
            ..ToolExecutionMetadata::default()
        };
        let arguments = BTreeMap::new();
        let event = build_tool_executed_event(ToolExecutedEventInput {
            tool_name: "read_file",
            tool_call_id: "call-1",
            parts: &parts,
            metadata: &metadata,
            origin_label: "agent",
            timestamp: "2026-08-20T12:00:00Z",
            target_view: json!({ "summary": "Read file" }),
            call_arguments: &arguments,
            display_parts: &display_parts,
            semantics_view: Some(json!({ "kind": "fileEdit" })),
            display_structured_failure: None,
            repair_group_id: None,
            repairs_tool_call_id: None,
            repaired_by_tool_call_id: None,
        });

        let encoded = serde_json::to_value(event).unwrap();
        assert_eq!(encoded["type"], "toolExecuted");
        assert_eq!(encoded["toolCallId"], "call-1");
        assert_eq!(encoded["status"], "success");
        assert_eq!(encoded["requestId"], "request-1");
        assert_eq!(encoded["hostMessageId"], "assistant-1");
        assert_eq!(encoded["targetView"]["summary"], "Read file");
        assert_eq!(encoded["semanticsView"]["kind"], "fileEdit");
    }

    fn read_tool_output_paths(tag: &str) -> CodeDwellerPaths {
        let root = std::env::temp_dir().join(format!("cd-readtooloutput-{tag}-{}", Uuid::new_v4()));
        fs::create_dir_all(root.join("logs")).unwrap();
        CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.join("src"))
    }

    #[test]
    fn read_tool_output_is_registered_unconditionally_in_the_default_tool_set() {
        // The floor per spec §6.4: available at every continuity tier,
        // including Off, and not gated anywhere by continuityTier.
        assert!(TOOL_NAMES.contains(&"read_tool_output"));
        assert!(DEFAULT_CHAT_TOOL_NAMES.contains(&"read_tool_output"));
        let definition = tool_definition("read_tool_output");
        assert_eq!(definition.name, "read_tool_output");
        assert!(definition.input_schema.required.contains(&"toolCallId".to_string()));
    }

    #[test]
    fn read_tool_output_requires_a_tool_call_id() {
        let paths = read_tool_output_paths("missing-id");
        let args = BTreeMap::new();
        let result = read_tool_output(&paths, &args);
        assert!(result.is_err());
    }

    #[test]
    fn read_tool_output_returns_the_full_recorded_output() {
        let paths = read_tool_output_paths("found");
        crate::execution_stream::append_daily_log_line(
            &paths,
            &json!({ "type": "toolExecuted", "toolCallId": "call-42", "output": "the full body" }),
        )
        .unwrap();
        let mut args = BTreeMap::new();
        args.insert("toolCallId".to_string(), json!("call-42"));
        let result = read_tool_output(&paths, &args).unwrap();
        assert_eq!(result["found"], true);
        assert!(result["output"].as_str().unwrap().contains("the full body"));
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn read_tool_output_distinguishes_not_found_from_incomplete_and_expired() {
        let paths = read_tool_output_paths("taxonomy");
        crate::execution_stream::append_daily_log_line(
            &paths,
            &json!({ "type": "toolCallStarted", "toolCallId": "call-started-only" }),
        )
        .unwrap();

        let mut unknown_args = BTreeMap::new();
        unknown_args.insert("toolCallId".to_string(), json!("call-never-existed"));
        let unknown = read_tool_output(&paths, &unknown_args).unwrap();
        assert_eq!(unknown["found"], false);
        assert_eq!(unknown["reason"], "not_found");

        let mut incomplete_args = BTreeMap::new();
        incomplete_args.insert("toolCallId".to_string(), json!("call-started-only"));
        let incomplete = read_tool_output(&paths, &incomplete_args).unwrap();
        assert_eq!(incomplete["found"], false);
        assert_eq!(incomplete["reason"], "incomplete");

        // "not_found" and "incomplete" are distinct reason strings — a bare
        // miss never collapses the two, per the spec's core invariant.
        assert_ne!(unknown["reason"], incomplete["reason"]);
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn read_tool_output_supports_bounded_continuation_via_offset() {
        let paths = read_tool_output_paths("pagination");
        let big_output = "x".repeat(30_000);
        crate::execution_stream::append_daily_log_line(
            &paths,
            &json!({ "type": "toolExecuted", "toolCallId": "call-big", "output": big_output }),
        )
        .unwrap();

        let mut args = BTreeMap::new();
        args.insert("toolCallId".to_string(), json!("call-big"));
        let first = read_tool_output(&paths, &args).unwrap();
        assert_eq!(first["found"], true);
        assert_eq!(first["truncated"], true);
        let next_offset = first["nextOffset"].as_u64().expect("nextOffset present when truncated");

        args.insert("offset".to_string(), json!(next_offset));
        let second = read_tool_output(&paths, &args).unwrap();
        assert_eq!(second["found"], true);
        assert!(second["offset"].as_u64().unwrap() >= next_offset);
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    fn context_search_test_paths(root: &Path) -> CodeDwellerPaths {
        let paths = CodeDwellerPaths::from_roots(root.to_path_buf(), "context-search-test".to_string(), root.to_path_buf());
        paths.ensure_directories().unwrap();
        paths
    }

    #[test]
    fn context_search_giant_matching_line_uses_shared_per_line_bound_and_continuation() {
        let root = tempfile::tempdir().unwrap();
        let paths = context_search_test_paths(root.path());
        let file = root.path().join("giant.txt");
        fs::write(&file, format!("before\nneedle{}\nafter\n", "x".repeat(100_000))).unwrap();
        let args = BTreeMap::from([(
            "queries".to_string(),
            json!([{"path":"giant.txt","pattern":"needle","contextLines":1}]),
        )]);

        let result = context_search_impl(
            &paths,
            &args,
            &ToolExecutionMetadata::default(),
            |_, _| Err("unexpected directory search".to_string()),
        )
        .unwrap();
        let query = &result["results"][0];
        let matched = &query["matches"][0];
        let content = matched["content"].as_str().unwrap();

        assert!(content.contains("before\nneedle"));
        assert!(content.contains("[line truncated at 2000 characters]"));
        assert!(!content.contains(&"x".repeat(MAX_READ_FILE_LINE_CHARS + 1)));
        assert!(content.ends_with("\nafter"));
        assert_eq!(matched["complete"], false);
        assert_eq!(query["complete"], false);
        assert_eq!(result["complete"], false);
        assert!(matched["incomplete"]["continuations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|continuation| continuation["tool"] == "read_large_file_range"));
        assert!(matched["incomplete"]["firstShortenedLine"].as_u64().is_some());
    }

    #[test]
    fn context_search_one_dense_query_is_bounded_and_reports_omitted_matches() {
        let root = tempfile::tempdir().unwrap();
        let paths = context_search_test_paths(root.path());
        let file = root.path().join("dense.txt");
        let body = (0..100)
            .map(|index| format!("needle-{index:03}-{}", "x".repeat(1_800)))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(&file, body).unwrap();
        let args = BTreeMap::from([(
            "queries".to_string(),
            json!([{"path":"dense.txt","pattern":"needle","contextLines":0}]),
        )]);

        let result = context_search_impl(
            &paths,
            &args,
            &ToolExecutionMetadata::default(),
            |_, _| Err("unexpected directory search".to_string()),
        )
        .unwrap();
        let query = &result["results"][0];

        assert!(query["evidenceBytes"].as_u64().unwrap() <= MAX_CONTEXT_SEARCH_QUERY_BYTES as u64);
        assert!(query["evidenceLines"].as_u64().unwrap() <= MAX_CONTEXT_SEARCH_QUERY_LINES as u64);
        assert!(query["matches"].as_array().unwrap().len() < MAX_CONTEXT_SEARCH_MATCHES);
        assert_eq!(query["complete"], false);
        assert!(query["incomplete"]["nextMatchLine"].as_u64().is_some());
        assert!(query["incomplete"]["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reason| reason["code"] == "query_budget"));
    }

    #[test]
    fn context_search_aggregate_budget_bounds_many_queries_and_marks_later_evidence_incomplete() {
        let root = tempfile::tempdir().unwrap();
        let paths = context_search_test_paths(root.path());
        let file = root.path().join("dense.txt");
        let body = (0..100)
            .map(|index| format!("needle-{index:03}-{}", "x".repeat(1_800)))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(&file, body).unwrap();
        let queries = (0..4)
            .map(|_| json!({"path":"dense.txt","pattern":"needle","contextLines":0}))
            .collect::<Vec<_>>();
        let args = BTreeMap::from([("queries".to_string(), json!(queries))]);

        let result = context_search_impl(
            &paths,
            &args,
            &ToolExecutionMetadata::default(),
            |_, _| Err("unexpected directory search".to_string()),
        )
        .unwrap();

        assert!(result["evidenceBytes"].as_u64().unwrap() <= MAX_CONTEXT_SEARCH_AGGREGATE_BYTES as u64);
        assert!(result["evidenceLines"].as_u64().unwrap() <= MAX_CONTEXT_SEARCH_AGGREGATE_LINES as u64);
        assert_eq!(result["complete"], false);
        assert_eq!(result["status"], "partial");
        assert_eq!(result["results"].as_array().unwrap().len(), 4);
        assert!(result["results"].as_array().unwrap()[2..]
            .iter()
            .any(|query| query["complete"] == false));
    }

    #[test]
    fn context_search_dense_first_query_cannot_starve_a_later_small_query() {
        let root = tempfile::tempdir().unwrap();
        let paths = context_search_test_paths(root.path());
        let dense = root.path().join("dense.txt");
        let dense_body = (0..100)
            .map(|index| format!("needle-{index:03}-{}", "x".repeat(1_800)))
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(&dense, dense_body).unwrap();
        fs::write(root.path().join("small.txt"), "alpha\nneedle beta\ngamma\n").unwrap();
        let args = BTreeMap::from([(
            "queries".to_string(),
            json!([
                {"path":"dense.txt","pattern":"needle","contextLines":0},
                {"path":"small.txt","pattern":"needle","contextLines":1}
            ]),
        )]);

        let result = context_search_impl(
            &paths,
            &args,
            &ToolExecutionMetadata::default(),
            |_, _| Err("unexpected directory search".to_string()),
        )
        .unwrap();
        let later = &result["results"][1];

        assert!(result["results"][0]["evidenceBytes"].as_u64().unwrap() <= MAX_CONTEXT_SEARCH_QUERY_BYTES as u64);
        assert_eq!(later["complete"], true);
        assert_eq!(later["matches"][0]["content"], "alpha\nneedle beta\ngamma");
    }

    #[test]
    fn context_search_small_query_preserves_exact_useful_content() {
        let root = tempfile::tempdir().unwrap();
        let paths = context_search_test_paths(root.path());
        fs::write(root.path().join("small.txt"), "alpha\nneedle beta\ngamma\n").unwrap();
        let args = BTreeMap::from([(
            "queries".to_string(),
            json!([{"path":"small.txt","pattern":"needle","contextLines":1}]),
        )]);

        let result = context_search_impl(
            &paths,
            &args,
            &ToolExecutionMetadata::default(),
            |_, _| Err("unexpected directory search".to_string()),
        )
        .unwrap();

        assert_eq!(result["status"], "success");
        assert_eq!(result["complete"], true);
        assert_eq!(result["results"][0]["complete"], true);
        assert_eq!(result["results"][0]["matches"][0]["line"], 2);
        assert_eq!(result["results"][0]["matches"][0]["startLine"], 1);
        assert_eq!(result["results"][0]["matches"][0]["endLine"], 3);
        assert_eq!(result["results"][0]["matches"][0]["content"], "alpha\nneedle beta\ngamma");
    }

    #[test]
    fn context_search_malformed_and_failed_siblings_keep_partial_success() {
        let root = tempfile::tempdir().unwrap();
        let paths = context_search_test_paths(root.path());
        fs::write(root.path().join("small.txt"), "needle\n").unwrap();
        let args = BTreeMap::from([(
            "queries".to_string(),
            json!([
                {"path":"small.txt","pattern":"needle","contextLines":0},
                42,
                {"path":".","pattern":"boom","contextLines":0}
            ]),
        )]);

        let result = context_search_impl(
            &paths,
            &args,
            &ToolExecutionMetadata::default(),
            |_, _| Err("synthetic directory failure".to_string()),
        )
        .unwrap();

        assert_eq!(result["status"], "partial");
        assert_eq!(result["results"][0]["ok"], true);
        assert_eq!(result["results"][0]["matches"][0]["content"], "needle");
        assert_eq!(result["results"][1]["error"]["code"], "invalid_query");
        assert_eq!(result["results"][2]["error"]["code"], "search_failed");
    }

    #[test]
    fn context_search_directory_query_bounds_nested_matches_and_preserves_search_incompleteness() {
        let root = tempfile::tempdir().unwrap();
        let paths = context_search_test_paths(root.path());
        let args = BTreeMap::from([(
            "queries".to_string(),
            json!([{"path":".","pattern":"needle","contextLines":0}]),
        )]);
        let nested_match_count = 40usize;

        let result = context_search_impl(
            &paths,
            &args,
            &ToolExecutionMetadata::default(),
            |_, pattern| {
                assert_eq!(pattern, "needle");
                Ok(json!({
                    "path": ".",
                    "keyword": "needle",
                    "matches": (0..nested_match_count)
                        .map(|index| json!({
                            "path": format!("file-{index:02}.txt"),
                            "line": index + 1,
                            "preview": format!("needle-{index:02}-{}", "x".repeat(2_000)),
                        }))
                        .collect::<Vec<_>>(),
                    "coverage": {
                        "ok": true,
                        "complete": false,
                    },
                    "nextCursor": "37:later-file.txt",
                }))
            },
        )
        .unwrap();

        let query = &result["results"][0];
        let nested = &query["result"];
        let matches = nested["matches"].as_array().unwrap();
        let first_omitted = nested["contextSearchPresentation"]["firstOmittedMatchIndex"]
            .as_u64()
            .unwrap() as usize;

        assert!(matches.len() < nested_match_count);
        assert_eq!(matches.len(), first_omitted);
        assert_eq!(nested["contextSearchPresentation"]["complete"], false);
        assert_eq!(
            nested["contextSearchPresentation"]["omittedMatches"],
            nested_match_count - first_omitted
        );
        for (index, entry) in matches.iter().enumerate() {
            assert_eq!(entry["line"], index + 1);
            assert!(entry["preview"].as_str().unwrap().ends_with(&"x".repeat(2_000)));
        }
        assert_eq!(nested["coverage"]["complete"], false);
        assert_eq!(nested["nextCursor"], "37:later-file.txt");
        assert_eq!(query["complete"], false);
        assert_eq!(query["incomplete"]["searchComplete"], false);
        assert_eq!(query["incomplete"]["presentationComplete"], false);
        assert_eq!(query["incomplete"]["firstOmittedMatchIndex"], first_omitted);
        assert_eq!(result["complete"], false);
        assert_eq!(result["status"], "partial");
    }
    #[test]
    fn background_command_contract_is_registered_and_session_scoped() {
        assert!(TOOL_NAMES.contains(&"read_command_job"));
        assert!(TOOL_NAMES.contains(&"read_command_output"));
        assert!(TOOL_NAMES.contains(&"stop_command_job"));
        assert!(DEFAULT_CHAT_TOOL_NAMES.contains(&"read_command_job"));
        assert!(DEFAULT_CHAT_TOOL_NAMES.contains(&"read_command_output"));
        assert!(DEFAULT_CHAT_TOOL_NAMES.contains(&"stop_command_job"));
        let run = tool_definition("run_command");
        assert_eq!(
            run.input_schema
                .properties
                .get("disposition")
                .map(|property| property.property_type.as_str()),
            Some("string")
        );
        assert!(!run.input_schema.required.contains(&"disposition".to_string()));
        let read = tool_definition("read_command_job");
        assert_eq!(read.input_schema.required, vec!["handle".to_string()]);
        assert_eq!(
            read.input_schema
                .properties
                .get("stdoutCursor")
                .map(|property| property.property_type.as_str()),
            Some("number")
        );
        assert!(!read.requires_permission);
        assert!(!tool_definition("stop_command_job").requires_permission);
        assert!(tool_description("run_command").contains("Pipelines are batch-only and do not stream"));
    }

}

// ---------------------------------------------------------------------------
// Tool coverage reporting. Lived in the agentic types with the plan vocabulary;
// what it describes is which tools a pass actually reached, which is a property
// of the tool loop and nothing to do with a plan.
// ---------------------------------------------------------------------------

/// A file/path a retrieval tool could not fully cover, with an actionable
/// follow-up. Consumed by the coverage/evidence work in a later slice.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolSkip {
    pub path: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actionable_next_tool: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_args: Option<Value>,
}

/// Honest coverage semantics for a retrieval tool result. `complete:false` plus
/// `skips` signal that absence is not proof. Schema only in Slice A.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCoverageResult {
    pub ok: bool,
    pub complete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coverage: Option<Value>,
    #[serde(default)]
    pub skips: Vec<ToolSkip>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic: Option<String>,
}
