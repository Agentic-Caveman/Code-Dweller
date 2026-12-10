use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Write},
    sync::{Mutex, OnceLock},
};
use tauri::Emitter;
use uuid::Uuid;

pub const EXECUTION_EVENT_NAME: &str = "execution-event";
pub const RUNTIME_EVENT_SCHEMA_VERSION: u32 = 1;
pub const MAX_PROVENANCE_PREVIEW_CHARS: usize = 512;

// A model failure after a visible token or an initiated tool call cannot
// safely be replayed as a fresh request. The model may have made progress or
// a tool may have mutated external state. Pulse fallback consumes this marker
// and fails closed until a resumable checkpoint is available.
fn scheduled_tool_activity() -> &'static Mutex<HashMap<String, bool>> {
    static STARTED: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();
    STARTED.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn register_scheduled_request_tool_activity(request_id: &str) {
    scheduled_tool_activity().lock().unwrap().insert(request_id.to_string(), false);
}

pub(crate) fn note_scheduled_model_progress(request_id: &str) {
    let mut tracked = scheduled_tool_activity().lock().unwrap();
    if let Some(active) = tracked.get_mut(request_id) {
        *active = true;
    }
}

pub(crate) fn take_scheduled_tool_activity(request_id: &str) -> bool {
    scheduled_tool_activity().lock().unwrap().remove(request_id).unwrap_or(false)
}

// ---------------------------------------------------------------------------
// Per-run monotonic sequence (TIMELINE-ORDER-001)
//
// Timeline-relevant events are produced on two channels — inference tokens
// (`inference-token`) and execution events (`execution-event`) — which the OS
// can deliver to the webview out of cross-channel order. A backend-owned,
// per-run (keyed by request_id) monotonically increasing `seq` is stamped on
// every such event so the frontend assembler can restore the true production
// order per run, rather than relying on arrival timing.
// ---------------------------------------------------------------------------

fn run_seq_table() -> &'static Mutex<HashMap<String, u64>> {
    static TABLE: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Next sequence number for a run. Contiguous (1, 2, 3, …) per run id so the
/// frontend can drain in order; shared by token and execution-event emission so
/// both streams occupy one ordered space per run.
pub fn next_run_seq(run_id: &str) -> u64 {
    let mut table = run_seq_table().lock().unwrap();
    let counter = table.entry(run_id.to_string()).or_insert(0);
    *counter += 1;
    *counter
}

/// Drop a finished run's counter so the table does not grow unbounded.
pub fn clear_run_seq(run_id: &str) {
    run_seq_table().lock().unwrap().remove(run_id);
}

// ---------------------------------------------------------------------------
// Run → session correlation (LOGS-SESSION-001)
//
// Log lines historically carried requestId/runId but no session identity, which
// made the Runtime Logs workspace unable to answer "what happened in this
// chat?". Inference registers request_id → session_id at run start, and every
// line written through the emit paths below is stamped with `sessionId` before
// it reaches disk or the webview. The registry is bounded FIFO: entries beyond
// the cap are evicted oldest-first, which is safe because a run only emits
// while it is recent.
// ---------------------------------------------------------------------------

const RUN_SESSION_CAP: usize = 1024;

struct RunSessionRegistry {
    by_run: HashMap<String, String>,
    order: std::collections::VecDeque<String>,
}

fn run_session_registry() -> &'static Mutex<RunSessionRegistry> {
    static REGISTRY: OnceLock<Mutex<RunSessionRegistry>> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        Mutex::new(RunSessionRegistry {
            by_run: HashMap::new(),
            order: std::collections::VecDeque::new(),
        })
    })
}

/// Bind a run/request id to the chat session it belongs to, so every log line
/// emitted for that run carries `sessionId`.
pub fn register_run_session(run_or_request_id: &str, session_id: &str) {
    if run_or_request_id.trim().is_empty() || session_id.trim().is_empty() {
        return;
    }
    let mut registry = run_session_registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if registry.by_run.get(run_or_request_id).map(String::as_str) == Some(session_id) {
        return;
    }
    if registry.by_run.len() >= RUN_SESSION_CAP {
        if let Some(oldest) = registry.order.pop_front() {
            registry.by_run.remove(&oldest);
        }
    }
    registry
        .by_run
        .insert(run_or_request_id.to_string(), session_id.to_string());
    registry.order.push_back(run_or_request_id.to_string());
}

/// Resolve the session for an event value by trying every correlation id the
/// two log-line families carry. `hostRequestId` first: permission-broker lines
/// reuse `requestId` for the permission id, so host correlation must win.
fn registered_session_for(value: &Value) -> Option<String> {
    let candidates = [
        value.get("hostRequestId"),
        value.get("requestId"),
        value.get("runId"),
        value
            .get("correlationIds")
            .and_then(|ids| ids.get("requestId")),
        value.get("payload").and_then(|p| p.get("requestId")),
        value.get("payload").and_then(|p| p.get("runId")),
    ];
    let registry = run_session_registry()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    candidates
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .find_map(|id| registry.by_run.get(id).cloned())
}


/// Stamp `sessionId` onto an event value (idempotent: an existing non-empty
/// stamp is kept). Applied before both disk append and webview emit.
///
/// Two sources, in order: the run registry, which knows the session for an
/// in-flight request; then the task's own durable owner. The second exists
/// because 167 event payloads name a task and carry no request id at all —
/// including the failure toasts a reader is most likely to act on. A task id
/// with no session sends them to a per-session board they have to guess.
/// Give every event a time and a name of its own.
///
/// Neither was stamped anywhere, so 41% of the events on disk have no
/// timestamp at all — including every `errorOccurred`, every `modelLoaded`,
/// every `toolEvidenceRecorded`. Runtime Logs renders those rows as `--:--`,
/// which is not a formatting bug: there is nothing to format.
///
/// The identity matters as much. Errors are written to two files — the daily
/// execution log and `errors.log` — so the index saw each one twice and, with
/// no `eventId` to key on, minted a synthetic id from the file and line. Two
/// files, two ids, two rows for one event. `events.event_id` is already a
/// PRIMARY KEY written with INSERT OR REPLACE, so a real id makes that
/// collapse on its own.
///
/// Both are only filled in when absent: an emitter that already knows its own
/// time or id keeps it.
fn stamp_identity(value: &mut Value) {
    let Some(object) = value.as_object_mut() else {
        return;
    };
    let missing = |object: &serde_json::Map<String, Value>, key: &str| {
        !object
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|existing| !existing.trim().is_empty())
    };
    if missing(object, "timestamp") {
        object.insert(
            "timestamp".to_string(),
            Value::String(chrono::Local::now().to_rfc3339()),
        );
    }
    if missing(object, "eventId") {
        object.insert("eventId".to_string(), Value::String(next_event_id()));
    }
}

/// A per-process monotonic counter behind the clock, so two events emitted
/// inside the same millisecond still differ.
fn next_event_id() -> String {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let ordinal = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!(
        "evt-{}-{ordinal}",
        chrono::Local::now().timestamp_nanos_opt().unwrap_or_default()
    )
}

fn stamp_session_id(value: &mut Value) {
    let Some(object) = value.as_object_mut() else {
        return;
    };
    let already_stamped = object
        .get("sessionId")
        .and_then(Value::as_str)
        .map(|existing| !existing.trim().is_empty())
        .unwrap_or(false);
    if already_stamped {
        return;
    }
    let resolved = registered_session_for(value);
    if let Some(session_id) = resolved {
        if let Some(object) = value.as_object_mut() {
            object.insert("sessionId".to_string(), Value::String(session_id));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RuntimeEventType {
    VisibleText,
    Reasoning,
    ToolNarration,
    ToolCallCandidate,
    ToolCallFinal,
    ToolResult,
    MalformedToolCall,
    StructuredCorrection,
    PermissionRequired,
    PermissionResolved,
    ToolRepairStarted,
    ToolRepairResolved,
    CompactionNotice,
    RuntimeNormalized,
    AssistantFinalized,
    RunStatusChanged,
    RequestFinalized,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeEventSource {
    Model,
    Provider,
    Parser,
    Runtime,
    Tool,
    PermissionBroker,
    ProtectedPolicy,
    Compactor,
    Finalizer,
    User,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeEventVisibility {
    Chat,
    Timeline,
    Debug,
    ProvenanceOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeCorrelation {
    pub request_id: String,
    pub run_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finalization_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProvenanceTrigger {
    ParserBoundary,
    RuntimeNormalization,
    ToolRepair,
    PermissionPrompt,
    Finalization,
    Compaction,
    ToolTranscriptIntegrity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProvenanceDecision {
    PassedThrough,
    Normalized,
    Suppressed,
    Routed,
    Repaired,
    Escalated,
    Finalized,
    LoggedOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProvenanceSourceComponent {
    Parser,
    Runtime,
    ToolExecutor,
    PermissionBroker,
    ProtectedPolicy,
    Compactor,
    Finalizer,
    TranscriptValidator,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RedactionState {
    NotNeeded,
    Redacted,
    ReferenceOnly,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotAppInterventionReason {
    PassThrough,
    RuntimeStatus,
    PermissionPrompt,
    ToolResult,
    UserAuthored,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProvenanceEnvelope {
    pub provenance_id: String,
    pub request_id: String,
    pub run_id: String,
    pub sequence: u64,
    pub trigger: ProvenanceTrigger,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_input_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_input_ref: Option<String>,
    pub decision: ProvenanceDecision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed_reason: Option<String>,
    pub source_component: ProvenanceSourceComponent,
    pub correlation_ids: BTreeMap<String, String>,
    pub redaction_state: RedactionState,
}

impl ProvenanceEnvelope {
    pub fn app_intervention(
        request_id: impl Into<String>,
        run_id: impl Into<String>,
        sequence: u64,
        trigger: ProvenanceTrigger,
        decision: ProvenanceDecision,
        source_component: ProvenanceSourceComponent,
    ) -> Self {
        Self {
            provenance_id: format!("prov-{}", Uuid::new_v4()),
            request_id: request_id.into(),
            run_id: run_id.into(),
            sequence,
            trigger,
            raw_input_preview: None,
            raw_input_ref: None,
            decision,
            output_preview: None,
            output_ref: None,
            allowed_reason: None,
            source_component,
            correlation_ids: BTreeMap::new(),
            redaction_state: RedactionState::Unknown,
        }
    }

    pub fn capped_preview(label: &str, value: &str) -> String {
        let label = label.trim();
        let prefix = if label.is_empty() {
            String::new()
        } else {
            format!("{label}: ")
        };
        let available = MAX_PROVENANCE_PREVIEW_CHARS.saturating_sub(prefix.len());
        let mut preview = String::new();
        for ch in value.chars().take(available) {
            preview.push(ch);
        }
        format!("{prefix}{preview}")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum RuntimeEventProvenance {
    Envelope(ProvenanceEnvelope),
    NotAppIntervention { reason: NotAppInterventionReason },
}

impl RuntimeEventProvenance {
    pub fn not_app_intervention(reason: NotAppInterventionReason) -> Self {
        Self::NotAppIntervention { reason }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeEvent {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    pub event_id: String,
    pub event_type: RuntimeEventType,
    pub timestamp: String,
    pub request_id: String,
    pub run_id: String,
    #[serde(rename = "seq", alias = "sequence")]
    pub sequence: u64,
    pub source: RuntimeEventSource,
    pub visibility: RuntimeEventVisibility,
    pub payload: Value,
    pub provenance: RuntimeEventProvenance,
}

impl RuntimeEvent {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        event_id: impl Into<String>,
        event_type: RuntimeEventType,
        request_id: impl Into<String>,
        run_id: impl Into<String>,
        sequence: u64,
        source: RuntimeEventSource,
        visibility: RuntimeEventVisibility,
        payload: Value,
        provenance: RuntimeEventProvenance,
    ) -> Self {
        Self {
            schema_version: RUNTIME_EVENT_SCHEMA_VERSION,
            event_id: event_id.into(),
            event_type,
            timestamp: Local::now().to_rfc3339(),
            request_id: request_id.into(),
            run_id: run_id.into(),
            sequence,
            source,
            visibility,
            payload,
            provenance,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RuntimeEventBuilder {
    request_id: String,
    run_id: String,
    next_sequence: u64,
}

impl RuntimeEventBuilder {
    pub fn new(request_id: impl Into<String>, run_id: impl Into<String>) -> Self {
        Self {
            request_id: request_id.into(),
            run_id: run_id.into(),
            next_sequence: 0,
        }
    }

    pub fn event(
        &mut self,
        event_type: RuntimeEventType,
        source: RuntimeEventSource,
        visibility: RuntimeEventVisibility,
        payload: Value,
        provenance: RuntimeEventProvenance,
    ) -> RuntimeEvent {
        self.next_sequence = next_run_seq(&self.run_id);
        RuntimeEvent::new(
            format!("event-{}", Uuid::new_v4()),
            event_type,
            self.request_id.clone(),
            self.run_id.clone(),
            self.next_sequence,
            source,
            visibility,
            payload,
            provenance,
        )
    }

    pub fn request_id(&self) -> &str {
        &self.request_id
    }

    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    pub fn next_sequence_preview(&self) -> u64 {
        self.next_sequence + 1
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentIntentSource {
    AgentStated,
    Missing,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionAttributionPayload {
    pub request_id: String,
    pub run_id: String,
    pub tool_call_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_id: Option<String>,
    pub agent_intent_source: AgentIntentSource,
    pub agent_intent_text: String,
    pub agent_intent_available: bool,
    pub app_assessment_text: String,
    pub policy_decision: String,
    pub protected_boundary: bool,
    pub action_class: String,
    pub risk_scope: String,
    pub requested_grant_scope: String,
    pub fallback_used: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classifier_trace_ref: Option<String>,
    pub correlation: RuntimeCorrelation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
}

impl PermissionAttributionPayload {
    pub fn new(
        request_id: impl Into<String>,
        run_id: impl Into<String>,
        tool_call_id: impl Into<String>,
        candidate_id: Option<&str>,
        agent_intent_text: Option<&str>,
        app_assessment_text: impl Into<String>,
        policy_decision: impl Into<String>,
        protected_boundary: bool,
        action_class: impl Into<String>,
        risk_scope: impl Into<String>,
        requested_grant_scope: impl Into<String>,
        correlation: RuntimeCorrelation,
    ) -> Self {
        let agent_intent_text = agent_intent_text
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let agent_intent_available = agent_intent_text.is_some();
        Self {
            request_id: request_id.into(),
            run_id: run_id.into(),
            tool_call_id: tool_call_id.into(),
            candidate_id: candidate_id.map(str::to_string),
            agent_intent_source: if agent_intent_available {
                AgentIntentSource::AgentStated
            } else {
                AgentIntentSource::Missing
            },
            agent_intent_text: agent_intent_text
                .unwrap_or("No agent-stated intent available.")
                .to_string(),
            agent_intent_available,
            app_assessment_text: app_assessment_text.into(),
            policy_decision: policy_decision.into(),
            protected_boundary,
            action_class: action_class.into(),
            risk_scope: risk_scope.into(),
            requested_grant_scope: requested_grant_scope.into(),
            fallback_used: !agent_intent_available,
            fallback_reason: if agent_intent_available {
                None
            } else {
                Some("missing_agent_stated_intent".to_string())
            },
            classifier_trace_ref: None,
            correlation,
            decision: None,
        }
    }
}

pub fn current_provenance_log_path(paths: &CodeDwellerPaths) -> std::path::PathBuf {
    paths.logs.join("provenance").join(format!(
        "provenance-{}.jsonl",
        Local::now().format("%Y-%m-%d")
    ))
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn append_provenance_record(
    paths: &CodeDwellerPaths,
    event: &RuntimeEvent,
) -> CommandResult<()> {
    if !is_durable_provenance_event(event) {
        return Ok(());
    }
    let mut value = serde_json::to_value(event)
        .map_err(|error| CommandError::SerializationFailed(error.to_string()))?;
    stamp_session_id(&mut value);
    append_provenance_value(paths, &value)
}

fn append_provenance_value(paths: &CodeDwellerPaths, value: &Value) -> CommandResult<()> {
    let path = current_provenance_log_path(paths);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            CommandError::ExecutionLogWriteFailed(format!("provenance log mkdir: {error}"))
        })?;
    }
    append_json_line(&path, value, "provenance log")
}

pub fn emit_runtime_event<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    paths: &CodeDwellerPaths,
    event: &RuntimeEvent,
) -> CommandResult<()> {
    let mut value = serde_json::to_value(event)
        .map_err(|error| CommandError::SerializationFailed(error.to_string()))?;
    stamp_identity(&mut value);
    stamp_session_id(&mut value);
    if is_durable_runtime_event(event) {
        append_daily_log_line(paths, &value)?;
    }
    if is_durable_provenance_event(event) {
        append_provenance_value(paths, &value)?;
    }
    // Durable/logged runtime truth is authoritative. A closed, reloading, or
    // temporarily unavailable webview is only a presentation failure and must
    // never turn successfully persisted worker execution into a failed action.
    if let Err(error) = app.emit(EXECUTION_EVENT_NAME, &value) {
        eprintln!("[execution-stream] renderer event delivery failed after durable record: {error}");
    }
    Ok(())
}

fn is_low_value_stream_runtime_event(event_type: RuntimeEventType) -> bool {
    matches!(
        event_type,
        RuntimeEventType::VisibleText
            | RuntimeEventType::Reasoning
            | RuntimeEventType::RuntimeNormalized
    )
}

fn is_durable_runtime_event(event: &RuntimeEvent) -> bool {
    !is_low_value_stream_runtime_event(event.event_type)
}

fn is_durable_provenance_event(event: &RuntimeEvent) -> bool {
    matches!(event.provenance, RuntimeEventProvenance::Envelope(_))
        && !is_low_value_stream_runtime_event(event.event_type)
}

/// The run id an execution event belongs to, used to key its sequence. Permission
/// events keep `requestId` as the modal id, so host correlation wins when present.
fn execution_event_run_id(payload: &Value) -> Option<&str> {
    payload
        .get("hostRequestId")
        .or_else(|| payload.get("requestId"))
        .and_then(Value::as_str)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ExecutionEventType {
    #[serde(rename = "autonomousActionLogged")]
    AutonomousActionLogged,
    #[serde(rename = "autonomousStateChanged")]
    AutonomousStateChanged,
    #[serde(rename = "browserNavigated")]
    BrowserNavigated,
    #[serde(rename = "browserActionBlocked")]
    BrowserActionBlocked,
    #[serde(rename = "browserActionPerformed")]
    BrowserActionPerformed,
    #[serde(rename = "browserScraped")]
    BrowserScraped,
    #[serde(rename = "browserScreenshotCaptured")]
    BrowserScreenshotCaptured,
    #[serde(rename = "browserSearchCompleted")]
    BrowserSearchCompleted,
    #[serde(rename = "browserSnapshotCaptured")]
    BrowserSnapshotCaptured,
    #[serde(rename = "chatPlaintextSecretApproved")]
    ChatPlaintextSecretApproved,
    #[serde(rename = "chatSecretFalsePositiveReviewed")]
    ChatSecretFalsePositiveReviewed,
    #[serde(rename = "codeWritten")]
    CodeWritten,
    #[serde(rename = "commandRan")]
    CommandRan,
    #[serde(rename = "consoleCommandCompleted")]
    ConsoleCommandCompleted,
    #[serde(rename = "consoleCommandSubmitted")]
    ConsoleCommandSubmitted,
    #[serde(rename = "consoleSessionStarted")]
    ConsoleSessionStarted,
    #[serde(rename = "consoleSessionStopped")]
    ConsoleSessionStopped,
    #[serde(rename = "compactCheckpointFallbackInstalled")]
    CompactCheckpointFallbackInstalled,
    #[serde(rename = "compactCheckpointFilesWritten")]
    CompactCheckpointFilesWritten,
    #[serde(rename = "compactCheckpointInstalled")]
    CompactCheckpointInstalled,
    #[serde(rename = "compactCheckpointStarted")]
    CompactCheckpointStarted,
    #[serde(rename = "compactCheckpointValidationFailed")]
    CompactCheckpointValidationFailed,
    #[serde(rename = "compactFired")]
    CompactFired,
    #[serde(rename = "contextPreflightBlocked")]
    ContextPreflightBlocked,
    #[serde(rename = "contextPressureBoundary")]
    ContextPressureBoundary,
    #[serde(rename = "contextOverflowRecovered")]
    ContextOverflowRecovered,
    #[serde(rename = "debugActionPerformed")]
    DebugActionPerformed,
    #[serde(rename = "debugAttached")]
    DebugAttached,
    #[serde(rename = "debugConsoleCaptured")]
    DebugConsoleCaptured,
    #[serde(rename = "debugDetached")]
    DebugDetached,
    #[serde(rename = "debugDomCaptured")]
    DebugDomCaptured,
    #[serde(rename = "debugEvalExecuted")]
    DebugEvalExecuted,
    #[serde(rename = "debugNetworkCaptured")]
    DebugNetworkCaptured,
    #[serde(rename = "debugScreenshotCaptured")]
    DebugScreenshotCaptured,
    #[serde(rename = "errorOccurred")]
    ErrorOccurred,
    #[serde(rename = "hintTriggered")]
    HintTriggered,
    #[serde(rename = "modelLoaded")]
    ModelLoaded,
    /// Auditable model transition. Recorded independently of model-visible
    /// conversation text so a switch never changes the agent's instructions.
    #[serde(rename = "modelSwitched")]
    ModelSwitched,
    #[serde(rename = "modelPlacement")]
    ModelPlacement,
    #[serde(rename = "modelRequestPrepared")]
    ModelRequestPrepared,
    /// A provider aborted a response it had already begun streaming. Diagnostic,
    /// not user-facing: the run's own failure is reported once by the lane that
    /// owns it, and this carries the provider's error code, type and stream
    /// event alongside it. Emitting it as `ErrorOccurred` put two toasts on
    /// screen for one failure.
    #[serde(rename = "subscriptionResponseAborted")]
    SubscriptionResponseAborted,
    #[serde(rename = "subscriptionTransportRetry")]
    SubscriptionTransportRetry,
    /// One bounded recovery decision for a subscription stream that broke
    /// after the response started. Emitted once per interruption decision
    /// (retrying / recovered / exhausted), never per chunk, so a recovered
    /// turn leaves a durable trail distinguishing "transport resumed" from
    /// "turn preserved but failed". Sensitivity: may carry BOUNDED
    /// model-authored fragments (interruptedPass partial content/reasoning/
    /// tool-call arguments, secret-redacted before persistence); request
    /// bodies and auth/transport material are never present.
    #[serde(rename = "subscriptionStreamRecovery")]
    SubscriptionStreamRecovery,
    /// Typed provider-outage recovery on the ordinary chat-completions lane.
    /// Retries the current uncommitted model pass, never completed tool rounds.
    #[serde(rename = "providerPassRecovery")]
    ProviderPassRecovery,
    /// A regenerated model pass re-announced a provider call_id that an
    /// earlier round of the same turn already reached terminal state for. The
    /// committed result is authoritative; the duplicate was suppressed at the
    /// execution boundary and never dispatched. Durable so a post-mortem can
    /// prove exactly which identities were protected.
    #[serde(rename = "subscriptionToolCallDuplicateSuppressed")]
    SubscriptionToolCallDuplicateSuppressed,
    /// A regenerated pass reused a TERMINAL call_id with DIFFERENT semantics
    /// (different tool or arguments). Execution is refused and the recorded
    /// result is never substituted: the pass fails closed. Durable so the
    /// conflict is auditable — this is an execution-safety boundary.
    #[serde(rename = "subscriptionToolCallIdentityConflict")]
    SubscriptionToolCallIdentityConflict,
    #[serde(rename = "modelUnloaded")]
    ModelUnloaded,
    /// An eject that did not kill the process. Distinct from `ModelUnloaded`
    /// because the machine state is the opposite one: a server is still running.
    #[serde(rename = "modelUnloadFailed")]
    ModelUnloadFailed,
    #[serde(rename = "permissionDenied")]
    PermissionDenied,
    #[serde(rename = "permissionGranted")]
    PermissionGranted,
    #[serde(rename = "permissionRequested")]
    PermissionRequested,
    #[serde(rename = "permissionResolved")]
    PermissionResolved,
    #[serde(rename = "permissionTimedOut")]
    PermissionTimedOut,
    #[serde(rename = "permissionStandingRevoked")]
    PermissionStandingRevoked,
    #[serde(rename = "persistenceRequested")]
    PersistenceRequested,
    #[serde(rename = "persistenceResolved")]
    PersistenceResolved,
    /// Frontier Cache and Token Accounting Spec v0.2 §19.2 — bounded summary
    /// of one finalized frontier provider pass, so Runtime Logs shows pass
    /// records without a bespoke viewer; the full record stays in the
    /// per-session ledger file.
    #[serde(rename = "frontierUsageRecorded")]
    FrontierUsageRecorded,
    #[serde(rename = "pulseDeleted")]
    PulseDeleted,
    #[serde(rename = "pulsePaused")]
    PulsePaused,
    #[serde(rename = "pulseRunCompleted")]
    PulseRunCompleted,
    #[serde(rename = "pulseRunFailed")]
    PulseRunFailed,
    #[serde(rename = "pulseScheduled")]
    PulseScheduled,
    #[serde(rename = "pulseRunDelegated")]
    PulseRunDelegated,
    #[serde(rename = "pulseTickDeferred")]
    PulseTickDeferred,
    #[serde(rename = "pulseTickSkipped")]
    PulseTickSkipped,
    #[serde(rename = "pulseTickStarted")]
    PulseTickStarted,
    #[serde(rename = "pulseUpdated")]
    PulseUpdated,
    #[serde(rename = "reasoningStep")]
    ReasoningStep,
    #[serde(rename = "synthesisGateFired")]
    SynthesisGateFired,
    #[serde(rename = "synthesisTurnRejected")]
    SynthesisTurnRejected,
    #[serde(rename = "segmentAnchorCreated")]
    SegmentAnchorCreated,
    #[serde(rename = "anchorChainCarriedThroughCompact")]
    AnchorChainCarriedThroughCompact,
    #[serde(rename = "finalAnswerFromAnchors")]
    FinalAnswerFromAnchors,
    // PLAN-GATE-001: mode-aware plan/artifact workflow lifecycle.
    #[serde(rename = "planArtifactCreated")]
    PlanArtifactCreated,
    #[serde(rename = "planAccepted")]
    PlanAccepted,
    #[serde(rename = "planRejected")]
    PlanRejected,
    #[serde(rename = "planRevisionRequested")]
    PlanRevisionRequested,
    #[serde(rename = "planTaskListCreated")]
    PlanTaskListCreated,
    #[serde(rename = "planTaskUpdated")]
    PlanTaskUpdated,
    #[serde(rename = "planTaskGateBlocked")]
    PlanTaskGateBlocked,
    #[serde(rename = "implementationSummaryCreated")]
    ImplementationSummaryCreated,
    #[serde(rename = "planInterrupted")]
    PlanInterrupted,
    #[serde(rename = "planResumed")]
    PlanResumed,
    #[serde(rename = "planResumeValidated")]
    PlanResumeValidated,
    #[serde(rename = "planCompleted")]
    PlanCompleted,
    #[serde(rename = "planCancelled")]
    PlanCancelled,
    #[serde(rename = "securityRecovery")]
    SecurityRecovery,
    #[serde(rename = "securityTamperDetected")]
    SecurityTamperDetected,
    #[serde(rename = "slashRuntimeEvent")]
    SlashRuntimeEvent,
    #[serde(rename = "snapshotCreated")]
    SnapshotCreated,
    /// One transition in the durable delivery lifecycle: a report queued to a
    /// session inbox, a lease released at request teardown, a wake scheduled
    /// or skipped. The `stage` field carries which.
    #[serde(rename = "runDelivery")]
    RunDelivery,
    #[serde(rename = "steerInjected")]
    SteerInjected,
    /// A durable visible-input boundary rolled the request's Assistant RENDER
    /// segment. Human input still uses the strict PostToolBatch consumer;
    /// lower-authority Agent input still uses the generic pass-boundary
    /// consumer. One inference request may own several Assistant render
    /// segments: everything streamed or executed after consumed visible input
    /// belongs to the new segment, while
    /// `requestId` (request identity) never changes. The payload carries the
    /// prior and new host message ids plus the transcript message ids of the
    /// visible injected items that caused the roll, so the renderer can place the new
    /// segment after them and rebind its stream/tool correlation.
    #[serde(rename = "assistantRenderSegmentRollover")]
    AssistantRenderSegmentRollover,
    #[serde(rename = "steerQueued")]
    SteerQueued,
    #[serde(rename = "subscriptionStatusChanged")]
    SubscriptionStatusChanged,
    #[serde(rename = "runDelegated")]
    RunDelegated,
    #[serde(rename = "tokenCount")]
    TokenCount,
    // Image generation (docs/specs/image-generation.md §6.4). The three
    // progressive states of one generated image: placeholder at the final
    // footprint, then whatever partial frames arrive, then the result.
    #[serde(rename = "imageGenerationStarted")]
    ImageGenerationStarted,
    #[serde(rename = "imageGenerationProgressed")]
    ImageGenerationProgressed,
    #[serde(rename = "imageGenerationCompleted")]
    ImageGenerationCompleted,
    #[serde(rename = "imageGenerationFailed")]
    ImageGenerationFailed,
    #[serde(rename = "toolCallStarted")]
    ToolCallStarted,
    #[serde(rename = "toolCriterionSelfCheck")]
    ToolCriterionSelfCheck,
    #[serde(rename = "toolExecuted")]
    ToolExecuted,
    #[serde(rename = "toolInputRepaired")]
    ToolInputRepaired,
    #[serde(rename = "toolLoopIntervention")]
    ToolLoopIntervention,
    /// The orphaned-narration gate fired and a classifier resolved it. A
    /// `final` verdict here is the signal that the gate is too loose — it is
    /// the metric to watch, so it is recorded whether or not it led to an
    /// intervention.
    #[serde(rename = "orphanedNarrationClassified")]
    OrphanedNarrationClassified,
    #[serde(rename = "toolExecutionDenied")]
    ToolExecutionDenied,
    #[serde(rename = "toolExecutionResumed")]
    ToolExecutionResumed,
    #[serde(rename = "toolRedirected")]
    ToolRedirected,
    #[serde(rename = "toolRedirectCandidateRejected")]
    ToolRedirectCandidateRejected,
    #[serde(rename = "toolRetrievalRedundancyNudge")]
    ToolRetrievalRedundancyNudge,
    #[serde(rename = "toolTransportDiagnostic")]
    ToolTransportDiagnostic,
    #[serde(rename = "toolCoverageIncomplete")]
    ToolCoverageIncomplete,
    #[serde(rename = "toolWorkspaceCheckpointed")]
    ToolWorkspaceCheckpointed,
    #[serde(rename = "toolWorkspaceCheckpointSkipped")]
    ToolWorkspaceCheckpointSkipped,
    #[serde(rename = "sessionCompactionRequired")]
    SessionCompactionRequired,
    #[serde(rename = "skillInvoked")]
    SkillInvoked,
    #[serde(rename = "extensionInstalled")]
    ExtensionInstalled,
    #[serde(rename = "extensionUpdated")]
    ExtensionUpdated,
    #[serde(rename = "extensionUninstalled")]
    ExtensionUninstalled,
    #[serde(rename = "extensionStateChanged")]
    ExtensionStateChanged,
    #[serde(rename = "hookExecuted")]
    HookExecuted,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutionEvent {
    #[serde(rename = "type")]
    pub event_type: ExecutionEventType,
    #[serde(flatten)]
    pub payload: Value,
}

pub fn emit_execution_event<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    paths: &CodeDwellerPaths,
    event: &ExecutionEvent,
) -> CommandResult<()> {
    emit_execution_event_with_command_evidence(app, paths, event, None)
}

/// Extend the existing durable start event without forwarding command text
/// to the renderer, session timeline, or model context.
pub(crate) fn emit_execution_event_with_command_evidence<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    paths: &CodeDwellerPaths,
    event: &ExecutionEvent,
    command_evidence: Option<Value>,
) -> CommandResult<()> {
    if matches!(event.event_type,
        ExecutionEventType::ToolCallStarted
        | ExecutionEventType::ToolExecuted
        | ExecutionEventType::CodeWritten
        | ExecutionEventType::CommandRan
    ) {
        if let Some(request_id) = execution_event_run_id(&event.payload) {
            let mut tracked = scheduled_tool_activity().lock().unwrap();
            if let Some(active) = tracked.get_mut(request_id) {
                *active = true;
            }
        }
    }
    // Stamp the per-run sequence (TIMELINE-ORDER-001) so the frontend can order
    // this event against the inference-token stream for the same run.
    let mut value = serde_json::to_value(event)
        .map_err(|error| CommandError::SerializationFailed(error.to_string()))?;
    if let Some(run_id) = execution_event_run_id(&event.payload).map(str::to_string) {
        if let Some(object) = value.as_object_mut() {
            object.insert("seq".to_string(), Value::from(next_run_seq(&run_id)));
        }
    }
    stamp_identity(&mut value);
    stamp_session_id(&mut value);
    if is_plan_lifecycle_event(event.event_type) {
        stamp_plan_event_envelope(&mut value, event.event_type);
        let event_seq = allocate_plan_event_seq(paths, event.event_type, &value)?;
        if let Some(object) = value.as_object_mut() {
            object.insert("eventSeq".to_string(), Value::from(event_seq));
        }
    }

    if is_durable_execution_event_value(&value) {
        if let Some(evidence) = command_evidence {
            // Only this existing run_command start lifecycle may carry
            // the private evidence extension. Keep value itself unchanged.
            debug_assert_eq!(event.event_type, ExecutionEventType::ToolCallStarted);
            let mut durable = value.clone();
            durable["commandEvidence"] = evidence;
            append_daily_log_line(paths, &durable)?;
        } else {
            append_daily_log_line(paths, &value)?;
        }
    }
    // A compact per-session index avoids rescanning megabytes of unrelated
    // runtime logs whenever a user opens a chat. The daily log remains the
    // independent audit source of truth; this is its reloadable projection.
    if event.event_type == ExecutionEventType::ModelSwitched {
        let session_id = value.get("sessionId").and_then(Value::as_str)
            .ok_or_else(|| CommandError::ExecutionLogWriteFailed("modelSwitched missing sessionId".to_string()))?;
        let _ = crate::sessions::session_path(paths, session_id)?;
        append_json_line(&paths.logs.join(format!("model-switch-{}.jsonl", session_id)), &value, "model switch history")?;
    }
    if event.event_type == ExecutionEventType::ToolExecuted {
        crate::run_evidence::record_command_effect_event(paths, &value).map_err(|error| {
            CommandError::ExecutionLogWriteFailed(format!(
                "update command-effect projection: {error}"
            ))
        })?;
    }

    if matches!(
        event.event_type,
        ExecutionEventType::ToolCallStarted
            | ExecutionEventType::PermissionRequested
            | ExecutionEventType::PermissionGranted
            | ExecutionEventType::PermissionResolved
            | ExecutionEventType::PermissionTimedOut
            | ExecutionEventType::ToolExecutionDenied
            | ExecutionEventType::ToolExecutionResumed
            | ExecutionEventType::ToolExecuted
            | ExecutionEventType::CodeWritten
    ) {
        crate::sessions::checkpoint_run_tool_event(paths, &value)?;
    }

    if event.event_type == ExecutionEventType::ErrorOccurred {
        append_json_line(&paths.logs.join("errors.log"), &value, "errors log")?;
    }

    if let Err(error) = app.emit(EXECUTION_EVENT_NAME, &value) {
        eprintln!("[execution-stream] renderer event delivery failed after durable record: {error}");
    }
    Ok(())
}

/// Record an in-session model transition when the session's Autonomous/FAFO
/// posture waives the interactive model-change dialog. The previous model and
/// permission mode are read from durable session state, not asserted by the
/// renderer. This is provenance only: it grants no new execution authority.
#[tauri::command]
pub fn execution_record_autonomous_model_switch(
    app: tauri::AppHandle,
    paths: tauri::State<'_, CodeDwellerPaths>,
    session_id: String,
    to_model_id: String,
    to_reasoning_effort: Option<String>,
    request_id: String,
) -> CommandResult<bool> {
    if session_id.trim().is_empty() || to_model_id.trim().is_empty() || request_id.trim().is_empty() {
        return Err(CommandError::ExecutionLogWriteFailed("model switch provenance requires session, model and request ids".to_string()));
    }
    let mode = crate::sessions::session_permission_mode(&paths, &session_id)?;
    if mode != "autonomous" && mode != "fafo" {
        return Ok(false);
    }
    let bindings = crate::sessions::stored_session_bindings(&paths, &session_id);
    let Some(from_model_id) = bindings.stamp_model_id.filter(|id| !id.trim().is_empty() && id != &to_model_id) else {
        return Ok(false);
    };
    emit_execution_event(&app, &paths, &ExecutionEvent {
        event_type: ExecutionEventType::ModelSwitched,
        payload: json!({
            "sessionId": session_id,
            "requestId": request_id,
            "executionId": request_id,
            "fromModelId": from_model_id,
            "toModelId": to_model_id,
            "fromReasoningEffort": bindings.caveman_reasoning_effort,
            "toReasoningEffort": to_reasoning_effort,
            "initiator": mode,
            "reason": "in_session_model_change_auto_authorized",
            "timestamp": Local::now().to_rfc3339(),
        }),
    })?;
    Ok(true)
}

/// Session-scoped replay of durable model-transition provenance. This powers
/// the ordinary chat timeline after restart, rather than relying on an event
/// that the frontend might have missed while the app was closed. No model
/// messages or editable session transcript records are added by this query.
#[tauri::command]
pub fn execution_model_switch_history(
    paths: tauri::State<'_, CodeDwellerPaths>,
    session_id: String,
) -> CommandResult<Vec<Value>> {
    model_switch_history_for_paths(paths.inner(), &session_id)
}

fn model_switch_history_for_paths(paths: &CodeDwellerPaths, session_id: &str) -> CommandResult<Vec<Value>> {
    // Validate the requested session identity through the existing session
    // path contract; arbitrary log/search paths are never accepted from UI.
    let _ = crate::sessions::session_path(paths, session_id)?;
    let file = match File::open(paths.logs.join(format!("model-switch-{}.jsonl", session_id))) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(CommandError::ExecutionLogWriteFailed(format!("read model-switch provenance: {error}"))),
    };
    let mut matches = Vec::new();
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        let Ok(value) = serde_json::from_str::<Value>(&line) else { continue; };
        if value.get("type").and_then(Value::as_str) == Some("modelSwitched")
            && value.get("sessionId").and_then(Value::as_str) == Some(session_id)
        {
            matches.push(value);
            if matches.len() > 200 {
                matches.remove(0);
            }
        }
    }
    Ok(matches)
}

#[cfg(test)]
mod model_switch_history_tests {
    use super::*;

    #[test]
    fn model_switch_history_is_session_scoped_durable_and_does_not_scan_daily_logs() {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(root.path().to_path_buf(), "test".to_string(), root.path().to_path_buf());
        fs::create_dir_all(&paths.logs).unwrap();
        let indexed = paths.logs.join("model-switch-sess-primary.jsonl");
        let switch = json!({"type":"modelSwitched", "sessionId":"sess-primary", "fromModelId":"one", "toModelId":"two", "timestamp":"2026-11-08T12:00:00Z"});
        append_json_line(&indexed, &switch, "test switch history").unwrap();
        append_json_line(&paths.logs.join("execution-2026-11-08.log"), &json!({
            "type":"modelSwitched", "sessionId":"sess-other", "toModelId":"ignored"
        }), "unrelated daily log").unwrap();
        let history = model_switch_history_for_paths(&paths, "sess-primary").unwrap();
        assert_eq!(history, vec![switch]);
        assert!(model_switch_history_for_paths(&paths, "sess-other").unwrap().is_empty());
    }
}

/// Allocate the durable sequence before a plan lifecycle event reaches either
/// the execution log or the renderer. Keeping this in a small helper makes the
/// fail-closed contract testable without constructing a Tauri AppHandle.
fn allocate_plan_event_seq(
    paths: &CodeDwellerPaths,
    event_type: ExecutionEventType,
    value: &Value,
) -> CommandResult<u64> {
    let plan_id = value
        .get("planId")
        .and_then(Value::as_str)
        .filter(|plan_id| !plan_id.trim().is_empty())
        .ok_or_else(|| {
            CommandError::ExecutionLogWriteFailed(format!(
                "plan lifecycle event {:?} has no planId",
                event_type
            ))
        })?;
    crate::plan_gate::next_plan_event_seq(paths, plan_id).map_err(|error| {
        CommandError::ExecutionLogWriteFailed(format!(
            "plan event sequence persist failed for {plan_id}: {error}"
        ))
    })
}

/// Every plan event carries a complete, durable envelope even when an older
/// call site only supplied the event-specific fields. The lifecycle status is
/// authoritative for the frontend reducer; the fallback here is only for
/// legacy emitters that predate the envelope.
fn stamp_plan_event_envelope(value: &mut Value, event_type: ExecutionEventType) {
    let Some(object) = value.as_object_mut() else {
        return;
    };
    object
        .entry("emittedAt".to_string())
        .or_insert_with(|| Value::String(Local::now().to_rfc3339()));
    if !object.contains_key("runId") {
        if let Some(run_id) = object
            .get("hostRequestId")
            .or_else(|| object.get("requestId"))
            .and_then(Value::as_str)
        {
            object.insert("runId".to_string(), Value::String(run_id.to_string()));
        }
    }
    if !object.contains_key("lifecycleStatus") {
        let status = match event_type {
            ExecutionEventType::PlanArtifactCreated => {
                if object
                    .get("requiresAcceptance")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    "awaiting_acceptance"
                } else {
                    "auto_accepted"
                }
            }
            ExecutionEventType::PlanAccepted => {
                if object.get("auto").and_then(Value::as_bool).unwrap_or(false) {
                    "auto_accepted"
                } else {
                    "accepted"
                }
            }
            ExecutionEventType::PlanRejected => "rejected",
            ExecutionEventType::PlanRevisionRequested => "awaiting_acceptance",
            ExecutionEventType::PlanTaskListCreated
            | ExecutionEventType::PlanTaskUpdated
            | ExecutionEventType::PlanTaskGateBlocked => "implementing",
            ExecutionEventType::ImplementationSummaryCreated => "complete",
            ExecutionEventType::PlanInterrupted => "interrupted",
            ExecutionEventType::PlanResumed => "implementing",
            ExecutionEventType::PlanResumeValidated => "implementing",
            ExecutionEventType::PlanCompleted => "complete",
            ExecutionEventType::PlanCancelled => "cancelled",
            _ => return,
        };
        object.insert(
            "lifecycleStatus".to_string(),
            Value::String(status.to_string()),
        );
    }
}

/// Persist the exact post-policy tool result without emitting it to the UI or
/// placing it in active model context. The ordinary `toolExecuted` event is a
/// display projection; this record is the durable recovery substrate used by
/// `read_tool_output` and later evidence views.
pub(crate) fn append_durable_tool_evidence(
    paths: &CodeDwellerPaths,
    result: &Value,
    provenance: Value,
) -> CommandResult<()> {
    let tool_call_id = result
        .get("toolCallId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let tool_name = result
        .get("toolName")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let recorded_at = Local::now().to_rfc3339();
    let view_history = result
        .get("output")
        .and_then(Value::as_object)
        .and_then(|output| output.get("evidenceView"))
        .map(|view| {
            json!([{
                "kind": "capture",
                "viewKind": view.get("viewKind"),
                "coverage": view.get("coverage"),
                "source": view.get("source"),
                "capturedAt": recorded_at,
            }])
        })
        .unwrap_or_else(|| json!([]));
    let record = json!({
        "type": "toolEvidenceRecorded",
        "schemaVersion": 1,
        "durable": true,
        "toolCallId": tool_call_id,
        "toolName": tool_name,
        "recordedAt": recorded_at,
        "provenance": provenance,
        "viewHistory": view_history,
        "result": result,
    });
    append_daily_log_line(paths, &record)
}

fn is_plan_lifecycle_event(event_type: ExecutionEventType) -> bool {
    matches!(
        event_type,
        ExecutionEventType::PlanArtifactCreated
            | ExecutionEventType::PlanAccepted
            | ExecutionEventType::PlanRejected
            | ExecutionEventType::PlanRevisionRequested
            | ExecutionEventType::PlanTaskListCreated
            | ExecutionEventType::PlanTaskUpdated
            | ExecutionEventType::PlanTaskGateBlocked
            | ExecutionEventType::ImplementationSummaryCreated
            | ExecutionEventType::PlanInterrupted
            | ExecutionEventType::PlanResumed
            | ExecutionEventType::PlanResumeValidated
            | ExecutionEventType::PlanCompleted
            | ExecutionEventType::PlanCancelled
    )
}


fn is_durable_execution_event_value(value: &Value) -> bool {
    let event_type = value
        .get("type")
        .and_then(Value::as_str)
        .or_else(|| value.get("eventType").and_then(Value::as_str));
    !matches!(
        event_type,
        // The two image-generation events that carry base64 frames are display
        // transport, not evidence: the durable record is the file on disk plus
        // the tool result naming it. Appending megabytes of base64 per image to
        // the daily log would bloat it without adding a single recoverable fact.
        Some(
            "tokenCount"
                | "visibleText"
                | "reasoning"
                | "reasoningStep"
                | "imageGenerationProgressed"
                | "imageGenerationCompleted",
        )
    )
}

/// On-demand recovery of a tool call's full durable evidence from the daily
/// execution logs. The frontend bounds its retained timeline state: rows
/// outside the recent window keep only a lightweight summary plus the
/// `toolCallId` payload reference, and re-fetch the heavy payloads
/// (stdout/stderr, diff bodies, command evidence) here when the user expands
/// an older entry. Scans every retained daily log, newest-first; the returned
/// model-facing view is bounded by the caller, not by an arbitrary file count.
#[tauri::command]
pub fn execution_tool_call_detail(
    paths: tauri::State<'_, CodeDwellerPaths>,
    tool_call_id: String,
) -> CommandResult<Option<Value>> {
    match lookup_tool_call_display_evidence(&paths, &tool_call_id)
        .map_err(|error| CommandError::SerializationFailed(error))?
    {
        ToolCallLookup::Found(value) => Ok(Some(value)),
        _ => Ok(None),
    }
}

/// Human-facing, session-scoped and bounded access to the exact *post-policy*
/// tool output. The chat timeline keeps small summaries, but the user must not
/// lose the original result merely because the display projection was capped.
/// Never use a raw pre-policy record or return a different session's evidence.
#[tauri::command]
pub fn execution_tool_call_output_page(
    paths: tauri::State<'_, CodeDwellerPaths>,
    session_id: String,
    tool_call_id: String,
    offset: usize,
) -> CommandResult<Value> {
    let record = match lookup_tool_call_evidence_for_session(&paths, &tool_call_id, &session_id)
        .map_err(CommandError::SerializationFailed)?
    {
        ToolCallLookup::Found(record) => record,
        ToolCallLookup::Incomplete => return Ok(json!({"found": false, "reason": "incomplete"})),
        ToolCallLookup::NotFoundInWindow => return Ok(json!({"found": false, "reason": "not_found"})),
    };
    retained_tool_output_page(&record, &session_id, offset)
        .map_err(CommandError::SerializationFailed)
}

fn retained_tool_output_page(
    record: &Value,
    session_id: &str,
    offset: usize,
) -> Result<Value, String> {
    const PAGE_CHARS: usize = 64 * 1024;
    // Legacy display-only records do not establish this boundary and must not
    // be used to retrieve purported full output.
    if record.get("type").and_then(Value::as_str) != Some("toolEvidenceRecorded") {
        return Ok(json!({"found": false, "reason": "no_exact_evidence"}));
    }
    let owner = record.pointer("/provenance/sessionId").and_then(Value::as_str);
    if owner != Some(session_id) {
        return Err("tool output does not belong to the requested session".to_string());
    }
    let output = record.pointer("/result/output").unwrap_or(&Value::Null);
    let is_command = record.pointer("/result/toolName").and_then(Value::as_str) == Some("run_command");
    // A command is read as its actual stdout/stderr rather than dumping the
    // wrapper JSON in the output viewer. Other tools retain structured JSON.
    // This remains the exact post-policy output, never a raw subprocess pipe.
    let stdout = if is_command { output.get("stdout").and_then(Value::as_str) } else { None };
    let stderr = if is_command { output.get("stderr").and_then(Value::as_str) } else { None };
    let body = match (stdout, stderr) {
        (Some(stdout), Some(stderr)) if !stdout.is_empty() && !stderr.is_empty() =>
            format!(
                "stdout:\n{stdout}{}stderr:\n{stderr}",
                if stdout.ends_with('\n') { "" } else { "\n" }
            ),
        (Some(stdout), _) if !stdout.is_empty() => stdout.to_string(),
        (_, Some(stderr)) if !stderr.is_empty() => stderr.to_string(),
        _ => if let Some(text) = output.as_str() {
            text.to_string()
        } else {
            serde_json::to_string_pretty(output).map_err(|error| error.to_string())?
        },
    };
    let total = body.chars().count();
    let content: String = body.chars().skip(offset).take(PAGE_CHARS).collect();
    let next = offset.saturating_add(content.chars().count());
    Ok(json!({
        "found": true,
        "content": content,
        "offset": offset,
        "totalChars": total,
        "nextOffset": if next < total { Some(next) } else { None },
    }))
}

/// Distinguishes *why* a tool call's recorded evidence is unavailable, per
/// docs/specs/tool-evidence-provenance-and-continuity.md §6.2: a bare "not
/// found" must never be indistinguishable, to the model, from "this call
/// never happened." Each non-`Found` variant is a distinct, in-band-reportable
/// failure mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolCallLookup {
    /// The full `toolExecuted` record was located and returned.
    Found(Value),
    /// A `toolCallStarted` record exists for this id but no matching
    /// `toolExecuted` completion was ever logged — the call started and
    /// never finished (crash, transport failure, still in flight).
    Incomplete,
    /// No record of this id exists in the searched owner scope and retained logs. The
    /// daily-log backend has no retention index, so it can never claim that a
    /// missing id definitely existed and aged out — only that it is absent.
    NotFoundInWindow,
}

#[derive(Clone, Copy)]
enum ToolCallLookupScope<'a> {
    Global,
    Session(&'a str),
    Attempt {
        session_id: &'a str,
        request_id: &'a str,
        attempt_id: Option<&'a str>,
    },
    Caller {
        session_id: &'a str,
        request_id: Option<&'a str>,
        agent_id: Option<&'a str>,
    },
}

/// Test helper for id-only evidence lookup. Production result reads use
/// the ownership-scoped wrappers below.
#[cfg(test)]
pub(crate) fn lookup_tool_call_evidence(
    paths: &CodeDwellerPaths,
    tool_call_id: &str,
) -> Result<ToolCallLookup, String> {
    lookup_tool_call_evidence_mode(paths, tool_call_id, true, ToolCallLookupScope::Global)
}

/// Shared session-scoped lookup used by the full-output UI and model reader.
pub(crate) fn lookup_tool_call_evidence_for_session(
    paths: &CodeDwellerPaths,
    tool_call_id: &str,
    session_id: &str,
) -> Result<ToolCallLookup, String> {
    let session_id = session_id.trim();
    if session_id.is_empty() {
        return Err("invalid session id".to_string());
    }
    lookup_tool_call_evidence_mode(
        paths,
        tool_call_id,
        true,
        ToolCallLookupScope::Session(session_id),
    )
}

/// Model reads use trusted caller metadata. Main callers can retrieve their
/// session history; workers are additionally tied to their agent or request.
pub(crate) fn lookup_tool_call_evidence_for_caller(
    paths: &CodeDwellerPaths,
    tool_call_id: &str,
    session_id: &str,
    request_id: Option<&str>,
    agent_id: Option<&str>,
) -> Result<ToolCallLookup, String> {
    let session_id = session_id.trim();
    if session_id.is_empty() {
        return Err("invalid session id".to_string());
    }
    lookup_tool_call_evidence_mode(
        paths,
        tool_call_id,
        true,
        ToolCallLookupScope::Caller {
            session_id,
            request_id: request_id.map(str::trim).filter(|value| !value.is_empty()),
            agent_id: agent_id.map(str::trim).filter(|value| !value.is_empty()),
        },
    )
}

/// Managed terminal delivery must not mistake another attempt's receipt,
/// or a display-only record, for durable completion of this attempt.
pub(crate) fn lookup_managed_attempt_evidence(
    paths: &CodeDwellerPaths,
    tool_call_id: &str,
    session_id: &str,
    request_id: &str,
    attempt_id: Option<&str>,
    prefer_exact: bool,
) -> Result<ToolCallLookup, String> {
    if session_id.trim().is_empty() || request_id.trim().is_empty() {
        return Err("managed command evidence requires session and request ids".to_string());
    }
    lookup_tool_call_evidence_mode(
        paths, tool_call_id, prefer_exact,
        ToolCallLookupScope::Attempt {
            session_id, request_id,
            attempt_id: attempt_id.filter(|value| !value.is_empty()),
        },
    )
}

/// Display-only compatibility lookup. It intentionally ignores the exact
/// `toolEvidenceRecorded` line so the UI's existing detail IPC continues to
/// receive its redacted/capped presentation record rather than raw durable
/// payloads.
pub(crate) fn lookup_tool_call_display_evidence(
    paths: &CodeDwellerPaths,
    tool_call_id: &str,
) -> Result<ToolCallLookup, String> {
    lookup_tool_call_evidence_mode(paths, tool_call_id, false, ToolCallLookupScope::Global)
}

/// Durable workspace-relative paths that Code Dweller observed this session family
/// mutate. This is intentionally path evidence only: callers still intersect it
/// with the current Git status before offering a commit, so historical clean
/// paths never re-enter the commit scope.
pub(crate) fn code_written_paths_for_sessions(
    paths: &CodeDwellerPaths,
    session_ids: &BTreeSet<String>,
) -> Result<BTreeSet<String>, String> {
    if session_ids.is_empty() {
        return Ok(BTreeSet::new());
    }
    let entries = match fs::read_dir(&paths.logs) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(BTreeSet::new())
        }
        Err(error) => return Err(format!("read logs dir: {error}")),
    };
    let mut log_files = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("execution-") && name.ends_with(".log"))
        })
        .collect::<Vec<_>>();
    log_files.sort();

    let mut written = BTreeSet::new();
    for path in log_files {
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(_) => continue,
        };
        for line in BufReader::new(file).lines().flatten() {
            // Most retained runtime log records are unrelated, often with
            // large payloads. Only decode JSON containing this event token;
            // the existing parsed type check below is still authoritative.
            if !line.contains("\"codeWritten\"") { continue; }
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if value.get("type").and_then(Value::as_str) != Some("codeWritten") {
                continue;
            }
            let Some(session_id) = value
                .get("sessionId")
                .and_then(Value::as_str)
                .or_else(|| value.get("payload").and_then(|payload| payload.get("sessionId")).and_then(Value::as_str))
            else {
                continue;
            };
            if !session_ids.contains(session_id) {
                continue;
            }
            if value.get("codeModeEvent").and_then(Value::as_str) != Some("codeModeDiffApplied") {
                continue;
            }
            let Some(path) = value
                .get("payload")
                .and_then(|payload| payload.get("path"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|path| !path.is_empty())
            else {
                continue;
            };
            written.insert(path.replace('\\', "/"));
        }
    }
    Ok(written)
}

/// Successful native file mutations, attributed to the backend execution
/// session rather than to an untrusted model-supplied path/description.
/// Historical native worker edits predate CodeWritten's Code Mode projection;
/// their durable toolExecuted evidence is the migration-free provenance.
#[derive(Debug, Clone)]
pub(crate) struct SourceFileEditEvidence {
    pub(crate) session_id: String,
    pub(crate) before_sha256: Option<String>,
    pub(crate) after_sha256: Option<String>,
}

pub(crate) fn source_file_edits_for_workspace(
    paths: &CodeDwellerPaths,
    root: &std::path::Path,
) -> Result<std::collections::BTreeMap<String, Vec<SourceFileEditEvidence>>, String> {
    let entries = match fs::read_dir(&paths.logs) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Default::default()),
        Err(error) => return Err(format!("read execution logs: {error}")),
    };
    let mut logs = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.file_name().and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("execution-") && name.ends_with(".log")))
        .collect::<Vec<_>>();
    logs.sort();
    let root_text = root.to_string_lossy().replace('\\', "/");
    let root_text = root_text.strip_prefix("//?/").unwrap_or(&root_text).trim_end_matches('/');
    let mut edits = std::collections::BTreeMap::<String, Vec<SourceFileEditEvidence>>::new();
    for log in logs {
        let file = File::open(&log).map_err(|error| format!("read {}: {error}", log.display()))?;
        for line in BufReader::new(file).lines() {
            let line = line.map_err(|error| format!("read {}: {error}", log.display()))?;
            if !line.contains("\"type\":\"toolExecuted\"") { continue; }
            if !["\"edit_file\"", "\"write_file\"", "\"write_file_chunked\"", "\"apply_patch\""]
                .iter().any(|name| line.contains(name)) { continue; }
            let Ok(value) = serde_json::from_str::<Value>(&line) else { continue };
            if value.get("type").and_then(Value::as_str) != Some("toolExecuted")
                || value.get("ok").and_then(Value::as_bool) != Some(true)
                || value.get("status").and_then(Value::as_str) != Some("success")
                || !matches!(value.get("toolName").and_then(Value::as_str),
                    Some("edit_file" | "write_file" | "write_file_chunked" | "apply_patch"))
            {
                continue;
            }
            let Some(session_id) = value.get("sessionId").and_then(Value::as_str)
                .filter(|id| !id.trim().is_empty()) else { continue };
            let semantics = value.get("semanticsView");
            let output = value.get("output");
            let raw = semantics.filter(|s| s.get("kind").and_then(Value::as_str) == Some("fileEdit"))
                .and_then(|s| s.get("path").and_then(Value::as_str))
                .or_else(|| output.and_then(|out| out.get("path").and_then(Value::as_str)));
            let Some(raw) = raw else { continue };
            // Only real filesystem paths under the selected project qualify.
            // Never convert a redacted, synthetic, or relative model preview
            // into ownership evidence.
            let clean = raw.replace('\\', "/");
            let clean = clean.strip_prefix("//?/").unwrap_or(&clean);
            let prefix = format!("{root_text}/");
            #[cfg(windows)]
            let inside = clean.to_ascii_lowercase().starts_with(&prefix.to_ascii_lowercase());
            #[cfg(not(windows))]
            let inside = clean.starts_with(&prefix);
            if !inside { continue; }
            let relative = &clean[prefix.len()..];
            if relative.is_empty() || relative.split('/').any(|part| part == "." || part == "..")
                || super::code_mode::path_inside_root(root, relative).is_err()
            {
                continue;
            }
            let fingerprint = |field: &str| -> Option<String> {
                output.and_then(|out| out.get(field))
                    .and_then(|side| side.get("sha256"))
                    .and_then(Value::as_str)
                    .filter(|hash| hash.len() == 64 && hash.bytes().all(|c| c.is_ascii_hexdigit()))
                    .map(|hash| hash.to_ascii_lowercase())
            };
            edits.entry(relative.replace('\\', "/")).or_default().push(SourceFileEditEvidence {
                session_id: session_id.to_string(),
                before_sha256: fingerprint("before"),
                after_sha256: fingerprint("after"),
            });
        }
    }
    Ok(edits)
}

/// Enumerate the durable evidence records for one session.  The run Sources
/// rail consumes this exact store; it does not scrape rendered prose or the
/// transient execution stream.  One latest record is retained per
/// `toolCallId`, matching the existing lookup semantics used by expansion.
pub(crate) fn tool_evidence_for_session(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> Result<Vec<Value>, String> {
    tool_evidence_for_session_inner(paths, session_id, None)
}

/// Enumerate durable tool evidence for one exact request of one session.
///
/// Restart/abandon recovery must never attribute an older turn's evidence to
/// the request currently being retired. Legacy evidence that has no durable
/// request identity is intentionally excluded here: absence of identity is not
/// proof that it belongs to this request.
pub(crate) fn tool_evidence_for_session_request(
    paths: &CodeDwellerPaths,
    session_id: &str,
    request_id: &str,
) -> Result<Vec<Value>, String> {
    let request_id = request_id.trim();
    if request_id.is_empty() {
        return Err("invalid request id".to_string());
    }
    tool_evidence_for_session_inner(paths, session_id, Some(request_id))
}

fn tool_evidence_for_session_inner(
    paths: &CodeDwellerPaths,
    session_id: &str,
    request_id: Option<&str>,
) -> Result<Vec<Value>, String> {
    let session_id = session_id.trim();
    if session_id.is_empty() {
        return Err("invalid session id".to_string());
    }
    let entries = match fs::read_dir(&paths.logs) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("read logs dir: {error}")),
    };
    let mut log_files: Vec<std::path::PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .map(|name| name.starts_with("execution-") && name.ends_with(".log"))
                .unwrap_or(false)
        })
        .collect();
    log_files.sort();
    log_files.reverse();

    let mut records = BTreeMap::new();
    for path in log_files {
        let Ok(file) = File::open(&path) else {
            continue;
        };
        let lines: Vec<String> = BufReader::new(file).lines().flatten().collect();
        for line in lines.into_iter().rev() {
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if value.get("type").and_then(Value::as_str) != Some("toolEvidenceRecorded") {
                continue;
            }
            let belongs = value.get("sessionId").and_then(Value::as_str) == Some(session_id)
                || value
                    .get("provenance")
                    .and_then(|provenance| provenance.get("sessionId"))
                    .and_then(Value::as_str)
                    == Some(session_id)
                || value
                    .get("result")
                    .and_then(|result| result.get("sessionId"))
                    .and_then(Value::as_str)
                    == Some(session_id);
            if !belongs {
                continue;
            }
            if let Some(request_id) = request_id {
                let record_request_id = value
                    .get("provenance")
                    .and_then(|provenance| provenance.get("requestId"))
                    .and_then(Value::as_str)
                    .or_else(|| value.get("requestId").and_then(Value::as_str))
                    .or_else(|| {
                        value
                            .get("result")
                            .and_then(|result| result.get("requestId"))
                            .and_then(Value::as_str)
                    });
                if record_request_id != Some(request_id) {
                    continue;
                }
            }
            let Some(tool_call_id) = value.get("toolCallId").and_then(Value::as_str) else {
                continue;
            };
            records.entry(tool_call_id.to_string()).or_insert(value);
        }
    }
    Ok(records.into_values().collect())
}

fn lookup_tool_call_evidence_mode(
    paths: &CodeDwellerPaths,
    tool_call_id: &str,
    prefer_exact: bool,
    scope: ToolCallLookupScope<'_>,
) -> Result<ToolCallLookup, String> {
    let tool_call_id = tool_call_id.trim();
    if tool_call_id.is_empty() || tool_call_id.len() > 200 {
        return Err("invalid tool call id".to_string());
    }
    let mut log_files: Vec<std::path::PathBuf> = fs::read_dir(&paths.logs)
        .map_err(|error| format!("read logs dir: {error}"))?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .map(|name| name.starts_with("execution-") && name.ends_with(".log"))
                .unwrap_or(false)
        })
        .collect();
    // Filenames embed the date (execution-YYYY-MM-DD.log): lexicographic sort
    // descending is newest-first. Every retained file is searched so evidence
    // retrieval is not limited by an arbitrary number of days.
    log_files.sort();
    log_files.reverse();

    let mut saw_started = false;
    for path in log_files {
        let Ok(file) = File::open(&path) else {
            continue;
        };
        let mut exact_found: Option<Value> = None;
        let mut display_found: Option<Value> = None;
        for line in BufReader::new(file).lines().flatten() {
            if !line.contains(tool_call_id) {
                continue;
            }
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let line_id = value.get("toolCallId").and_then(Value::as_str);
            if line_id != Some(tool_call_id) || !record_matches_lookup_scope(&value, scope) {
                continue;
            }
            match value.get("type").and_then(Value::as_str) {
                Some("toolEvidenceRecorded") => exact_found = Some(value),
                Some("toolExecuted") => display_found = Some(value),
                Some("toolCallStarted") => saw_started = true,
                _ => {}
            }
        }
        if prefer_exact {
            if let Some(value) = exact_found {
                return Ok(ToolCallLookup::Found(value));
            }
        }
        if !prefer_exact || !matches!(scope, ToolCallLookupScope::Attempt { .. }) {
            if let Some(value) = display_found {
                return Ok(ToolCallLookup::Found(value));
            }
        }
    }
    Ok(if saw_started {
        ToolCallLookup::Incomplete
    } else {
        ToolCallLookup::NotFoundInWindow
    })
}

fn record_field<'a>(record: &'a Value, name: &str) -> Option<&'a str> {
    record
        .get("provenance")
        .and_then(|provenance| provenance.get(name))
        .and_then(Value::as_str)
        .or_else(|| record.get(name).and_then(Value::as_str))
        .or_else(|| record.get("result").and_then(|result| result.get(name)).and_then(Value::as_str))
}

fn record_matches_lookup_scope(record: &Value, scope: ToolCallLookupScope<'_>) -> bool {
    match scope {
        ToolCallLookupScope::Global => true,
        ToolCallLookupScope::Session(session_id) => record_field(record, "sessionId") == Some(session_id),
        ToolCallLookupScope::Attempt { session_id, request_id, attempt_id } =>
            record_field(record, "sessionId") == Some(session_id)
                && record_field(record, "requestId") == Some(request_id)
                && record_field(record, "attemptId").filter(|value| !value.is_empty()) == attempt_id,
        ToolCallLookupScope::Caller { session_id, request_id, agent_id } => {
            if record_field(record, "sessionId") != Some(session_id) {
                return false;
            }
            match record_field(record, "agentId") {
                Some(record_agent_id) => Some(record_agent_id) == agent_id,
                None if agent_id.is_none() => true,
                None => request_id.is_some() && record_field(record, "requestId") == request_id,
            }
        }
    }
}

pub fn current_daily_log_path(paths: &CodeDwellerPaths) -> std::path::PathBuf {
    paths
        .logs
        .join(format!("execution-{}.log", Local::now().format("%Y-%m-%d")))
}

// ---------------------------------------------------------------------------
// Cached daily-log writer (PERF-EXECLOG-001)
//
// The execution log used to be reopened (open → write → close) on *every*
// execution event, including the per-streamed-token `tokenCount` event, while
// the inference mutex was held. This caches a single append handle and reuses
// it, so the per-token path costs one `write` rather than open/write/close, and
// the inference guard is now released before this is ever called (see
// `inference::apply_stream_token_accounting`).
//
// THROTTLE/BATCH RULE (explicit): disk lines are written 1:1 with events, in
// production order — no sampling or coalescing. The only batching is the cached
// handle. The live UI token/count IPC events are independent of this path and
// remain fully per-token.
//
// ORDERING: a single writer mutex serializes appends FIFO by acquisition;
// `O_APPEND` keeps each `writeln!` an atomic append even alongside the transient
// append writers in other modules that target the same daily file.
//
// ROTATION: when the local date changes, the prior handle is dropped and a new
// `execution-<date>.log` is opened. SHUTDOWN: every line is written straight to
// the OS (no in-process buffer), so nothing is lost on exit and no explicit
// flush is required.
//
// POISON POLICY: the writer mutex is recovered with `into_inner()` on poison.
// The guarded state is only the target path and an append file handle; a thread
// that panicked mid-write leaves at worst a partial JSON line (which the
// line-delimited reader tolerates), so recovery is safe and prevents one panic
// from disabling all further logging. Write/serialize failures are NOT
// swallowed — they surface as typed `CommandError`s exactly as before.
// ---------------------------------------------------------------------------

struct DailyLogWriter {
    path: std::path::PathBuf,
    file: File,
}

fn execution_log_writer() -> &'static Mutex<Option<DailyLogWriter>> {
    static WRITER: OnceLock<Mutex<Option<DailyLogWriter>>> = OnceLock::new();
    WRITER.get_or_init(|| Mutex::new(None))
}

/// Append one execution-event line to the cached daily log, reopening when the
/// target path changes (date rollover, or a different logs directory). Ordered,
/// and surfaces open/write/serialize failures as typed `CommandError`s (no
/// silent drops).
pub(crate) fn append_daily_log_line(paths: &CodeDwellerPaths, value: &Value) -> CommandResult<()> {
    let target = current_daily_log_path(paths);
    let mut guard = execution_log_writer()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let needs_open = guard.as_ref().map(|w| w.path != target).unwrap_or(true);
    if needs_open {
        // Drop (closing) the previous handle before opening the new target.
        guard.take();
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&target)
            .map_err(|error| {
                CommandError::ExecutionLogWriteFailed(format!("execution log open: {error}"))
            })?;
        *guard = Some(DailyLogWriter { path: target, file });
    }

    let writer = guard
        .as_mut()
        .expect("daily log writer is present after open");
    // The backstop. Three writers reach this funnel without passing an emit
    // path — tool evidence, artifact manifests, and anything added later — and
    // a durable record with no time is not evidence of when anything happened.
    // `stamp_identity` only fills what is missing, so an already-stamped event
    // arrives here and leaves unchanged.
    let mut stamped = value.clone();
    stamp_identity(&mut stamped);
    let line = serde_json::to_string(&stamped)
        .map_err(|error| CommandError::SerializationFailed(error.to_string()))?;
    writeln!(writer.file, "{line}").map_err(|error| {
        CommandError::ExecutionLogWriteFailed(format!("execution log: {error}"))
    })?;
    Ok(())
}

fn append_json_line<T: Serialize>(
    path: &std::path::Path,
    value: &T,
    label: &'static str,
) -> CommandResult<()> {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| CommandError::ExecutionLogWriteFailed(format!("{label}: {error}")))?;
    let line = serde_json::to_string(value)
        .map_err(|error| CommandError::SerializationFailed(error.to_string()))?;
    writeln!(file, "{line}")
        .map_err(|error| CommandError::ExecutionLogWriteFailed(format!("{label}: {error}")))?;
    Ok(())
}

#[cfg(test)]
mod seq_tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    use uuid::Uuid;

    fn ws1_correlation() -> RuntimeCorrelation {
        RuntimeCorrelation {
            request_id: "request-ws1".to_string(),
            run_id: "run-ws1".to_string(),
            tool_call_id: Some("tool-ws1".to_string()),
            permission_id: Some("permission-ws1".to_string()),
            finalization_id: Some("final-ws1".to_string()),
        }
    }

    fn ws1_app_provenance() -> RuntimeEventProvenance {
        RuntimeEventProvenance::Envelope(ProvenanceEnvelope::app_intervention(
            "request-ws1",
            "run-ws1",
            1,
            ProvenanceTrigger::RuntimeNormalization,
            ProvenanceDecision::Normalized,
            ProvenanceSourceComponent::Runtime,
        ))
    }

    #[test]
    fn plan_event_sequence_fails_closed_without_plan_identity() {
        let root = std::env::temp_dir().join(format!("cd-plan-event-seq-{}", Uuid::new_v4()));
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.clone());
        paths.ensure_directories().unwrap();
        let error = allocate_plan_event_seq(
            &paths,
            ExecutionEventType::PlanArtifactCreated,
            &json!({ "type": "planArtifactCreated" }),
        )
        .expect_err("a lifecycle event without a plan id must not be emitted");
        assert!(matches!(error, CommandError::ExecutionLogWriteFailed(message) if message.contains("no planId")));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn plan_event_sequence_fails_closed_when_plan_record_is_missing() {
        let root = std::env::temp_dir().join(format!("cd-plan-event-seq-{}", Uuid::new_v4()));
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.clone());
        paths.ensure_directories().unwrap();
        let error = allocate_plan_event_seq(
            &paths,
            ExecutionEventType::PlanTaskUpdated,
            &json!({ "type": "planTaskUpdated", "planId": "missing-plan" }),
        )
        .expect_err("sequence persistence must fail before a plan event is emitted");
        assert!(matches!(error, CommandError::ExecutionLogWriteFailed(message) if message.contains("sequence persist failed")));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn typed_event_shape_has_required_fields() {
        let kinds = [
            RuntimeEventType::VisibleText,
            RuntimeEventType::Reasoning,
            RuntimeEventType::ToolNarration,
            RuntimeEventType::ToolCallCandidate,
            RuntimeEventType::ToolCallFinal,
            RuntimeEventType::ToolResult,
            RuntimeEventType::MalformedToolCall,
            RuntimeEventType::StructuredCorrection,
            RuntimeEventType::PermissionRequired,
            RuntimeEventType::PermissionResolved,
            RuntimeEventType::ToolRepairStarted,
            RuntimeEventType::ToolRepairResolved,
            RuntimeEventType::CompactionNotice,
            RuntimeEventType::RuntimeNormalized,
            RuntimeEventType::AssistantFinalized,
            RuntimeEventType::RunStatusChanged,
            RuntimeEventType::RequestFinalized,
        ];

        for (index, kind) in kinds.into_iter().enumerate() {
            let event = RuntimeEvent::new(
                format!("event-{index}"),
                kind,
                "request-ws1",
                "run-ws1",
                (index + 1) as u64,
                RuntimeEventSource::Runtime,
                RuntimeEventVisibility::Debug,
                json!({ "index": index }),
                RuntimeEventProvenance::not_app_intervention(NotAppInterventionReason::PassThrough),
            );
            let value = serde_json::to_value(&event).unwrap();
            for field in [
                "eventId",
                "eventType",
                "timestamp",
                "requestId",
                "runId",
                "seq",
                "source",
                "visibility",
                "payload",
                "provenance",
            ] {
                assert!(value.get(field).is_some(), "missing {field} for {kind:?}");
            }
        }
    }

    #[test]
    fn runtime_event_serialization_sequence_compatibility() {
        let event = RuntimeEvent::new(
            "event-seq",
            RuntimeEventType::RunStatusChanged,
            "request-ws1",
            "run-ws1",
            1,
            RuntimeEventSource::Runtime,
            RuntimeEventVisibility::Timeline,
            json!({ "status": "running" }),
            RuntimeEventProvenance::not_app_intervention(NotAppInterventionReason::RuntimeStatus),
        );

        let value = serde_json::to_value(&event).unwrap();
        assert_eq!(value["seq"], 1);
        assert!(value.get("sequence").is_none());

        let legacy = json!({
            "schemaVersion": 1,
            "eventId": "event-seq",
            "eventType": "runStatusChanged",
            "timestamp": "2026-06-26T12:00:00Z",
            "requestId": "request-ws1",
            "runId": "run-ws1",
            "sequence": 7,
            "source": "runtime",
            "visibility": "timeline",
            "payload": { "status": "running" },
            "provenance": { "kind": "not_app_intervention", "reason": "runtime_status" }
        });
        let decoded: RuntimeEvent = serde_json::from_value(legacy).unwrap();
        assert_eq!(decoded.sequence, 7);
    }

    #[test]
    fn provenance_envelope_records_app_intervention() {
        let mut envelope = ProvenanceEnvelope::app_intervention(
            "request-ws1",
            "run-ws1",
            7,
            ProvenanceTrigger::RuntimeNormalization,
            ProvenanceDecision::Normalized,
            ProvenanceSourceComponent::Runtime,
        );
        envelope.raw_input_preview = Some(ProvenanceEnvelope::capped_preview(
            "input",
            &(0..10_000).map(|_| "x").collect::<String>(),
        ));
        envelope.output_preview = Some(ProvenanceEnvelope::capped_preview("output", "normalized"));
        envelope.allowed_reason = Some("normalization is internal display routing".to_string());
        envelope
            .correlation_ids
            .insert("toolCallId".to_string(), "tool-ws1".to_string());
        envelope.redaction_state = RedactionState::Redacted;

        assert_eq!(envelope.trigger, ProvenanceTrigger::RuntimeNormalization);
        assert_eq!(envelope.decision, ProvenanceDecision::Normalized);
        assert_eq!(
            envelope.allowed_reason.as_deref(),
            Some("normalization is internal display routing")
        );
        assert_eq!(
            envelope.source_component,
            ProvenanceSourceComponent::Runtime
        );
        assert_eq!(
            envelope
                .correlation_ids
                .get("toolCallId")
                .map(String::as_str),
            Some("tool-ws1")
        );
        assert_eq!(envelope.redaction_state, RedactionState::Redacted);
        assert!(envelope.raw_input_preview.as_ref().unwrap().len() <= MAX_PROVENANCE_PREVIEW_CHARS);
    }

    #[test]
    fn compaction_notice_carries_provenance_envelope() {
        let seq = next_run_seq("session-compact");
        let mut envelope = ProvenanceEnvelope::app_intervention(
            "session-compact",
            "session-compact",
            seq,
            ProvenanceTrigger::Compaction,
            ProvenanceDecision::Normalized,
            ProvenanceSourceComponent::Compactor,
        );
        envelope.allowed_reason =
            Some("compaction triggered to reduce context pressure".to_string());
        envelope.redaction_state = RedactionState::NotNeeded;

        let event = RuntimeEvent::new(
            "event-compact",
            RuntimeEventType::CompactionNotice,
            "session-compact",
            "session-compact",
            seq,
            RuntimeEventSource::Compactor,
            RuntimeEventVisibility::Timeline,
            json!({
                "trigger": "auto",
                "sessionId": "session-compact",
                "contextBefore": 3000,
                "contextMax": 4096
            }),
            RuntimeEventProvenance::Envelope(envelope),
        );

        let RuntimeEventProvenance::Envelope(actual) = event.provenance else {
            panic!("expected envelope provenance");
        };

        assert_eq!(event.event_type, RuntimeEventType::CompactionNotice);
        assert_eq!(actual.trigger, ProvenanceTrigger::Compaction);
        assert_eq!(actual.decision, ProvenanceDecision::Normalized);
        assert_eq!(
            actual.source_component,
            ProvenanceSourceComponent::Compactor
        );
        assert_eq!(
            actual.allowed_reason.as_deref(),
            Some("compaction triggered to reduce context pressure")
        );
        assert_eq!(actual.redaction_state, RedactionState::NotNeeded);
    }

    #[test]
    fn provenance_log_appends_jsonl_without_rewrite() {
        let unique = Uuid::new_v4();
        let data_root = std::env::temp_dir().join(format!("cd-provenance-{unique}"));
        fs::create_dir_all(data_root.join("logs")).unwrap();
        let paths = CodeDwellerPaths::from_roots(
            data_root.clone(),
            "test".to_string(),
            data_root.join("project"),
        );

        let first = RuntimeEvent::new(
            "event-a",
            RuntimeEventType::ToolResult,
            "request-ws1",
            "run-ws1",
            1,
            RuntimeEventSource::Tool,
            RuntimeEventVisibility::Timeline,
            json!({ "letter": "a" }),
            ws1_app_provenance(),
        );
        let second = RuntimeEvent::new(
            "event-b",
            RuntimeEventType::ToolResult,
            "request-ws1",
            "run-ws1",
            2,
            RuntimeEventSource::Tool,
            RuntimeEventVisibility::Timeline,
            json!({ "letter": "b" }),
            ws1_app_provenance(),
        );

        append_provenance_record(&paths, &first).unwrap();
        let first_line_before = fs::read_to_string(current_provenance_log_path(&paths))
            .unwrap()
            .lines()
            .next()
            .unwrap()
            .to_string();
        append_provenance_record(&paths, &second).unwrap();

        let log = fs::read_to_string(current_provenance_log_path(&paths)).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], first_line_before);
        assert!(lines[0].contains("\"eventId\":\"event-a\""));
        assert!(lines[1].contains("\"eventId\":\"event-b\""));

        let _ = fs::remove_dir_all(data_root);
    }

    #[test]
    fn token_count_events_are_not_durable_by_default() {
        let value = json!({ "type": "tokenCount", "requestId": "run-a", "count": 1 });

        assert!(!is_durable_execution_event_value(&value));
    }

    #[test]
    fn visible_text_chunk_events_are_not_durable_by_default() {
        let event = RuntimeEvent::new(
            "event-visible",
            RuntimeEventType::VisibleText,
            "request-ws1",
            "run-ws1",
            1,
            RuntimeEventSource::Model,
            RuntimeEventVisibility::Chat,
            json!({ "text": "hello" }),
            RuntimeEventProvenance::not_app_intervention(NotAppInterventionReason::PassThrough),
        );

        assert!(!is_durable_runtime_event(&event));
    }

    #[test]
    fn reasoning_chunk_events_are_not_written_to_provenance_per_token() {
        let event = RuntimeEvent::new(
            "event-reasoning",
            RuntimeEventType::Reasoning,
            "request-ws1",
            "run-ws1",
            1,
            RuntimeEventSource::Runtime,
            RuntimeEventVisibility::Debug,
            json!({ "text": "hidden" }),
            ws1_app_provenance(),
        );

        assert!(!is_durable_provenance_event(&event));
    }

    #[test]
    fn durable_policy_keeps_permission_tool_finalization_events() {
        for event_type in [
            RuntimeEventType::PermissionRequired,
            RuntimeEventType::PermissionResolved,
            RuntimeEventType::ToolCallCandidate,
            RuntimeEventType::ToolCallFinal,
            RuntimeEventType::ToolResult,
            RuntimeEventType::StructuredCorrection,
            RuntimeEventType::AssistantFinalized,
        ] {
            let event = RuntimeEvent::new(
                format!("event-{event_type:?}"),
                event_type,
                "request-ws1",
                "run-ws1",
                1,
                RuntimeEventSource::Runtime,
                RuntimeEventVisibility::Timeline,
                json!({ "status": "ok" }),
                RuntimeEventProvenance::not_app_intervention(
                    NotAppInterventionReason::RuntimeStatus,
                ),
            );
            assert!(is_durable_runtime_event(&event), "{event_type:?}");
        }
    }

    #[test]
    fn event_sequence_monotonic_per_run() {
        let mut builder = RuntimeEventBuilder::new("request-ws1", "run-ws1");
        let first = builder.event(
            RuntimeEventType::VisibleText,
            RuntimeEventSource::Model,
            RuntimeEventVisibility::Chat,
            json!({ "text": "hello" }),
            RuntimeEventProvenance::not_app_intervention(NotAppInterventionReason::PassThrough),
        );
        let second = builder.event(
            RuntimeEventType::RunStatusChanged,
            RuntimeEventSource::Runtime,
            RuntimeEventVisibility::Timeline,
            json!({ "status": "running" }),
            RuntimeEventProvenance::not_app_intervention(NotAppInterventionReason::RuntimeStatus),
        );
        let third = builder.event(
            RuntimeEventType::RuntimeNormalized,
            RuntimeEventSource::Runtime,
            RuntimeEventVisibility::ProvenanceOnly,
            json!({ "normalized": true }),
            ws1_app_provenance(),
        );

        assert_eq!(first.sequence, 1);
        assert_eq!(second.sequence, 2);
        assert_eq!(third.sequence, 3);
    }

    #[test]
    fn non_intervention_event_can_mark_provenance_not_app_intervention() {
        let event = RuntimeEvent::new(
            "event-visible",
            RuntimeEventType::VisibleText,
            "request-ws1",
            "run-ws1",
            1,
            RuntimeEventSource::Model,
            RuntimeEventVisibility::Chat,
            json!({ "text": "plain token" }),
            RuntimeEventProvenance::not_app_intervention(NotAppInterventionReason::PassThrough),
        );

        match event.provenance {
            RuntimeEventProvenance::NotAppIntervention { reason } => {
                assert_eq!(reason, NotAppInterventionReason::PassThrough);
            }
            RuntimeEventProvenance::Envelope(_) => {
                panic!("visible pass-through must not pretend to have app provenance")
            }
        }
    }

    #[test]
    fn permission_event_carries_attribution_fields_without_changing_decision() {
        let payload = PermissionAttributionPayload {
            request_id: "request-ws1".to_string(),
            run_id: "run-ws1".to_string(),
            tool_call_id: "tool-call-ws1".to_string(),
            candidate_id: Some("candidate-ws1".to_string()),
            agent_intent_source: AgentIntentSource::AgentStated,
            agent_intent_text: "write the requested file".to_string(),
            agent_intent_available: true,
            app_assessment_text: "Protected file write".to_string(),
            policy_decision: "prompt".to_string(),
            protected_boundary: true,
            action_class: "action:write-protected-file".to_string(),
            risk_scope: "tool=write_file; target=protected file; mutation=write".to_string(),
            requested_grant_scope: "once".to_string(),
            fallback_used: false,
            fallback_reason: None,
            classifier_trace_ref: Some("classifier-trace-ws1".to_string()),
            correlation: ws1_correlation(),
            decision: Some("pending".to_string()),
        };
        let event = RuntimeEvent::new(
            "event-permission",
            RuntimeEventType::PermissionRequired,
            "request-ws1",
            "run-ws1",
            1,
            RuntimeEventSource::PermissionBroker,
            RuntimeEventVisibility::Timeline,
            serde_json::to_value(&payload).unwrap(),
            RuntimeEventProvenance::not_app_intervention(
                NotAppInterventionReason::PermissionPrompt,
            ),
        );

        assert_eq!(payload.agent_intent_source, AgentIntentSource::AgentStated);
        assert_eq!(payload.agent_intent_text, "write the requested file");
        assert!(payload.agent_intent_available);
        assert_eq!(payload.app_assessment_text, "Protected file write");
        assert_eq!(payload.policy_decision, "prompt");
        assert_eq!(payload.protected_boundary, true);
        assert_eq!(
            payload.risk_scope,
            "tool=write_file; target=protected file; mutation=write"
        );
        assert_eq!(payload.requested_grant_scope, "once");
        assert!(!payload.fallback_used);
        assert_eq!(payload.decision.as_deref(), Some("pending"));
        assert_eq!(event.event_type, RuntimeEventType::PermissionRequired);
    }

    #[test]
    fn permission_attribution_missing_agent_intent_uses_explicit_fallback() {
        let payload = PermissionAttributionPayload::new(
            "request-ws4",
            "run-ws4",
            "tool-call-ws4",
            None,
            None,
            "Code Dweller assessed a protected shell command.",
            "prompt",
            true,
            "action:run-command",
            "tool=run_command; target=powershell; mutation=unknown",
            "session",
            ws1_correlation(),
        );

        assert_eq!(payload.agent_intent_source, AgentIntentSource::Missing);
        assert!(!payload.agent_intent_available);
        assert_eq!(
            payload.agent_intent_text,
            "No agent-stated intent available."
        );
        assert!(payload.fallback_used);
        assert_eq!(
            payload.fallback_reason.as_deref(),
            Some("missing_agent_stated_intent")
        );
        assert_eq!(
            payload.app_assessment_text,
            "Code Dweller assessed a protected shell command."
        );
    }

    #[test]
    fn classifier_assessment_does_not_appear_as_agent_says() {
        let payload = PermissionAttributionPayload::new(
            "request-ws4",
            "run-ws4",
            "tool-call-ws4",
            None,
            None,
            "Classifier says this edits permission controls.",
            "blocked",
            true,
            "action:permission-control-mutation",
            "tool=edit_file; target=permissions.json; mutation=write",
            "none",
            ws1_correlation(),
        );

        assert_ne!(payload.agent_intent_text, payload.app_assessment_text);
        assert_eq!(
            payload.agent_intent_text,
            "No agent-stated intent available."
        );
    }

    #[test]
    fn permission_required_event_contains_risk_scope_and_correlation_ids() {
        let payload = PermissionAttributionPayload::new(
            "request-ws4",
            "run-ws4",
            "tool-call-ws4",
            Some("candidate-ws4"),
            Some("Agent stated intent."),
            "App assessment.",
            "prompt",
            false,
            "action:write-file",
            "tool=write_file; target=workspace; mutation=write",
            "once",
            ws1_correlation(),
        );
        let value = serde_json::to_value(payload).unwrap();

        assert_eq!(
            value["riskScope"],
            "tool=write_file; target=workspace; mutation=write"
        );
        assert_eq!(value["requestId"], "request-ws4");
        assert_eq!(value["runId"], "run-ws4");
        assert_eq!(value["toolCallId"], "tool-call-ws4");
        assert_eq!(value["candidateId"], "candidate-ws4");
        assert_eq!(value["correlation"]["requestId"], "request-ws1");
    }

    #[test]
    fn permission_attribution_payload_carries_resolution_decision() {
        let mut payload = PermissionAttributionPayload::new(
            "request-ws2",
            "run-ws2",
            "tool-call-ws2",
            Some("candidate-ws2"),
            Some("Agent requested a file write."),
            "Protected write requires confirmation.",
            "prompt",
            true,
            "action:write-file",
            "tool=write_file; target=workspace; mutation=write",
            "once",
            ws1_correlation(),
        );
        payload.decision = Some("allow".to_string());

        let value = serde_json::to_value(payload).unwrap();

        assert_eq!(value["decision"], "allow");
        assert_eq!(value["toolCallId"], "tool-call-ws2");
    }

    #[test]
    fn next_run_seq_is_contiguous_per_run_and_isolated_across_runs() {
        let run_a = "test-run-seq-A";
        let run_b = "test-run-seq-B";
        clear_run_seq(run_a);
        clear_run_seq(run_b);

        // Contiguous, starting at 1, per run.
        assert_eq!(next_run_seq(run_a), 1);
        assert_eq!(next_run_seq(run_a), 2);
        // A second run keeps its own contiguous space.
        assert_eq!(next_run_seq(run_b), 1);
        assert_eq!(next_run_seq(run_a), 3);
        assert_eq!(next_run_seq(run_b), 2);

        clear_run_seq(run_a);
        // Cleared run restarts at 1.
        assert_eq!(next_run_seq(run_a), 1);

        clear_run_seq(run_a);
        clear_run_seq(run_b);
    }

    #[test]
    fn execution_event_run_id_prefers_host_request_then_request() {
        assert_eq!(
            execution_event_run_id(&serde_json::json!({
                "requestId": "permission-1",
                "hostRequestId": "chat-run-1"
            })),
            Some("chat-run-1")
        );
        assert_eq!(
            execution_event_run_id(&serde_json::json!({ "requestId": "r1" })),
            Some("r1")
        );
        assert_eq!(execution_event_run_id(&serde_json::json!({ "x": 1 })), None);
    }

    // PERF-EXECLOG-001: the cached daily-log writer appends in order and reopens
    // when the target path changes, without corrupting a prior file.
    #[test]
    fn append_daily_log_line_is_ordered_and_reopens_on_path_change() {
        use std::fs;
        use std::time::{SystemTime, UNIX_EPOCH};

        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let data_root = std::env::temp_dir().join(format!("cd-execlog-{unique}"));
        fs::create_dir_all(data_root.join("logs")).unwrap();
        let paths = CodeDwellerPaths::from_roots(
            data_root.clone(),
            "test".to_string(),
            data_root.join("project"),
        );

        append_daily_log_line(&paths, &serde_json::json!({ "n": 1 })).unwrap();
        append_daily_log_line(&paths, &serde_json::json!({ "n": 2 })).unwrap();

        let log = current_daily_log_path(&paths);
        let lines: Vec<String> = fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        assert_eq!(lines.len(), 2, "two appended lines, in order");
        assert!(lines[0].contains("\"n\":1"));
        assert!(lines[1].contains("\"n\":2"));

        // A different logs directory (path change) reopens the handle and writes
        // to the new file, leaving the first untouched.
        let data_root2 = std::env::temp_dir().join(format!("cd-execlog-{unique}-b"));
        fs::create_dir_all(data_root2.join("logs")).unwrap();
        let paths2 = CodeDwellerPaths::from_roots(
            data_root2.clone(),
            "test".to_string(),
            data_root2.join("project"),
        );
        append_daily_log_line(&paths2, &serde_json::json!({ "n": 3 })).unwrap();
        assert!(fs::read_to_string(current_daily_log_path(&paths2))
            .unwrap()
            .contains("\"n\":3"));
        assert_eq!(
            fs::read_to_string(&log).unwrap().lines().count(),
            2,
            "first file unchanged after reopen"
        );

        let _ = fs::remove_dir_all(&data_root);
        let _ = fs::remove_dir_all(&data_root2);
    }

    // §6.2 retrieval: `lookup_tool_call_evidence` must distinguish failure
    // modes rather than collapsing them to a bare miss (spec §6.2 invariant:
    // "a missing record must never read as a missing operation").
    fn temp_paths(tag: &str) -> CodeDwellerPaths {
        let unique = Uuid::new_v4();
        let data_root = std::env::temp_dir().join(format!("cd-tooloutput-{tag}-{unique}"));
        fs::create_dir_all(data_root.join("logs")).unwrap();
        CodeDwellerPaths::from_roots(data_root.clone(), "test".to_string(), data_root.join("project"))
    }

    #[test]
    fn lookup_finds_the_last_matching_tool_executed_record() {
        let paths = temp_paths("found");
        append_daily_log_line(
            &paths,
            &json!({ "type": "toolCallStarted", "toolCallId": "call-1" }),
        )
        .unwrap();
        append_daily_log_line(
            &paths,
            &json!({ "type": "toolExecuted", "toolCallId": "call-1", "output": "first" }),
        )
        .unwrap();
        // A repair re-execution of the same id: the later record wins.
        append_daily_log_line(
            &paths,
            &json!({ "type": "toolExecuted", "toolCallId": "call-1", "output": "second" }),
        )
        .unwrap();

        let result = lookup_tool_call_evidence(&paths, "call-1").unwrap();
        match result {
            ToolCallLookup::Found(value) => {
                assert_eq!(value["output"], "second");
            }
            other => panic!("expected Found, got {other:?}"),
        }
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn lookup_reports_incomplete_when_started_but_never_executed() {
        let paths = temp_paths("incomplete");
        append_daily_log_line(
            &paths,
            &json!({ "type": "toolCallStarted", "toolCallId": "call-2" }),
        )
        .unwrap();

        let result = lookup_tool_call_evidence(&paths, "call-2").unwrap();
        assert_eq!(result, ToolCallLookup::Incomplete);
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn lookup_reports_not_found_in_window_for_a_truly_unknown_id() {
        let paths = temp_paths("unknown");
        append_daily_log_line(
            &paths,
            &json!({ "type": "toolExecuted", "toolCallId": "call-other" }),
        )
        .unwrap();

        let result = lookup_tool_call_evidence(&paths, "call-never-existed").unwrap();
        assert_eq!(result, ToolCallLookup::NotFoundInWindow);
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn lookup_scans_all_retained_daily_logs_without_a_thirty_file_cutoff() {
        let paths = temp_paths("beyond-thirty-days");
        for day in 1..=31 {
            let tool_call_id = if day == 1 { "call-old" } else { "call-other" };
            let line = serde_json::to_string(&json!({
                "type": "toolExecuted",
                "toolCallId": tool_call_id,
                "output": if day == 1 { "old-output" } else { "other" },
            }))
            .unwrap();
            fs::write(
                paths.logs.join(format!("execution-2020-01-{day:02}.log")),
                format!("{line}
"),
            )
            .unwrap();
        }

        match lookup_tool_call_evidence(&paths, "call-old").unwrap() {
            ToolCallLookup::Found(value) => assert_eq!(value["output"], "old-output"),
            other => panic!("expected the oldest retained log to be searched, got {other:?}"),
        }
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn lookup_rejects_empty_or_oversized_ids() {
        let paths = temp_paths("invalid");
        assert!(lookup_tool_call_evidence(&paths, "").is_err());
        assert!(lookup_tool_call_evidence(&paths, &"x".repeat(500)).is_err());
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn execution_tool_call_detail_command_shape_matches_lookup() {
        // The IPC command is a thin Option<Value> wrapper over the shared
        // lookup so the UI's expand-on-demand path and the model-facing
        // read_tool_output tool read the exact same durable store.
        let paths = temp_paths("command-shape");
        append_daily_log_line(
            &paths,
            &json!({ "type": "toolExecuted", "toolCallId": "call-3", "output": "hello" }),
        )
        .unwrap();
        match lookup_tool_call_evidence(&paths, "call-3").unwrap() {
            ToolCallLookup::Found(value) => assert_eq!(value["output"], "hello"),
            other => panic!("expected Found, got {other:?}"),
        }
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn session_scoped_output_lookup_disambiguates_reused_tool_call_ids() {
        let paths = temp_paths("reused-tool-call-id");
        append_daily_log_line(
            &paths,
            &json!({
                "type": "toolEvidenceRecorded",
                "toolCallId": "call-reused",
                "provenance": { "sessionId": "session-a", "requestId": "request-a" },
                "result": { "toolName": "read_file", "output": "session-a output" },
            }),
        )
        .unwrap();
        append_daily_log_line(
            &paths,
            &json!({
                "type": "toolEvidenceRecorded",
                "toolCallId": "call-reused",
                "provenance": { "sessionId": "session-b", "requestId": "request-b" },
                "result": { "toolName": "read_file", "output": "session-b output" },
            }),
        )
        .unwrap();

        let page_a = (|| match lookup_tool_call_evidence_for_session(&paths, "call-reused", "session-a")? {
            ToolCallLookup::Found(record) => retained_tool_output_page(&record, "session-a", 0),
            other => Err(format!("expected Found, got {other:?}")),
        })();
        let page_b = (|| match lookup_tool_call_evidence_for_session(&paths, "call-reused", "session-b")? {
            ToolCallLookup::Found(record) => retained_tool_output_page(&record, "session-b", 0),
            other => Err(format!("expected Found, got {other:?}")),
        })();
        let unauthorized = lookup_tool_call_evidence_for_session(&paths, "call-reused", "session-c").unwrap();
        let _ = fs::remove_dir_all(&paths.data_root);

        assert_eq!(page_a.unwrap()["content"], "session-a output");
        assert_eq!(page_b.unwrap()["content"], "session-b output");
        assert!(matches!(unauthorized, ToolCallLookup::NotFoundInWindow));
    }

    #[test]
    fn caller_scoped_lookup_preserves_main_and_tagged_worker_history() {
        let paths = temp_paths("caller-tool-output-history");
        append_daily_log_line(
            &paths,
            &json!({
                "type": "toolEvidenceRecorded",
                "toolCallId": "call-main-history",
                "provenance": { "sessionId": "session-a", "requestId": "request-old" },
                "result": { "toolName": "read_file", "output": "old main output" },
            }),
        )
        .unwrap();
        append_daily_log_line(
            &paths,
            &json!({
                "type": "toolEvidenceRecorded",
                "toolCallId": "call-worker-history",
                "provenance": {
                    "sessionId": "session-a",
                    "requestId": "worker-request-old",
                    "agentId": "worker-a"
                },
                "result": { "toolName": "read_file", "output": "old worker output" },
            }),
        )
        .unwrap();
        append_daily_log_line(
            &paths,
            &json!({
                "type": "toolEvidenceRecorded",
                "toolCallId": "call-worker-untagged",
                "provenance": { "sessionId": "session-a", "requestId": "worker-request-old" },
                "result": { "toolName": "read_file", "output": "untagged worker output" },
            }),
        )
        .unwrap();

        let main_history = lookup_tool_call_evidence_for_caller(
            &paths, "call-main-history", "session-a", Some("request-current"), None,
        ).unwrap();
        let same_worker_history = lookup_tool_call_evidence_for_caller(
            &paths, "call-worker-history", "session-a", Some("worker-request-current"), Some("worker-a"),
        ).unwrap();
        let other_worker = lookup_tool_call_evidence_for_caller(
            &paths, "call-worker-history", "session-a", Some("worker-request-current"), Some("worker-b"),
        ).unwrap();
        let untagged_other_request = lookup_tool_call_evidence_for_caller(
            &paths, "call-worker-untagged", "session-a", Some("worker-request-current"), Some("worker-a"),
        ).unwrap();
        let _ = fs::remove_dir_all(&paths.data_root);

        assert!(matches!(main_history, ToolCallLookup::Found(_)));
        assert!(matches!(same_worker_history, ToolCallLookup::Found(_)));
        assert!(matches!(other_worker, ToolCallLookup::NotFoundInWindow));
        assert!(matches!(untagged_other_request, ToolCallLookup::NotFoundInWindow));
    }

    #[test]
    fn retained_output_pages_are_owner_scoped_and_recover_beyond_chat_summary_cap() {
        let text = "x".repeat(80_000);
        let record = json!({
            "type": "toolEvidenceRecorded",
            "provenance": { "sessionId": "owning-session" },
            "result": { "output": text },
        });
        assert!(retained_tool_output_page(&record, "wrong-session", 0).is_err());
        let first = retained_tool_output_page(&record, "owning-session", 0).unwrap();
        assert_eq!(first["found"], true);
        assert_eq!(first["content"].as_str().unwrap().len(), 64 * 1024);
        assert_eq!(first["totalChars"], 80_000);
        assert_eq!(first["nextOffset"], 64 * 1024);
        let second = retained_tool_output_page(&record, "owning-session", 64 * 1024).unwrap();
        assert_eq!(second["content"].as_str().unwrap().len(), 80_000 - 64 * 1024);
        assert!(second["nextOffset"].is_null());
        let legacy = json!({"type": "toolExecuted", "outputView": {"stdout": "x"}});
        assert_eq!(retained_tool_output_page(&legacy, "owning-session", 0).unwrap()["reason"], "no_exact_evidence");
        let command = json!({
            "type": "toolEvidenceRecorded",
            "provenance": { "sessionId": "owning-session" },
            "result": {
                "toolName": "run_command",
                "output": {
                    "stdout": "test one ... ok\n",
                    "stderr": "test two ... FAILED\n",
                    "exitCode": 101
                }
            }
        });
        assert_eq!(
            retained_tool_output_page(&command, "owning-session", 0).unwrap()["content"],
            "stdout:\ntest one ... ok\nstderr:\ntest two ... FAILED\n",
        );
    }

    #[test]
    fn session_evidence_lists_only_that_session_and_keeps_latest_call_record() {
        let paths = temp_paths("session-evidence");
        append_daily_log_line(
            &paths,
            &json!({
                "type": "toolEvidenceRecorded",
                "toolCallId": "call-child",
                "toolName": "read_file",
                "recordedAt": "2026-08-19T00:00:00Z",
                "provenance": { "sessionId": "child-1" },
                "result": { "output": { "evidenceView": { "source": "old.txt" } } }
            }),
        )
        .unwrap();
        append_daily_log_line(
            &paths,
            &json!({
                "type": "toolEvidenceRecorded",
                "toolCallId": "call-other",
                "toolName": "read_file",
                "provenance": { "sessionId": "other" },
                "result": { "output": { "path": "other.txt" } }
            }),
        )
        .unwrap();
        append_daily_log_line(
            &paths,
            &json!({
                "type": "toolEvidenceRecorded",
                "toolCallId": "call-child",
                "toolName": "read_file",
                "recordedAt": "2026-08-19T00:01:00Z",
                "provenance": { "sessionId": "child-1" },
                "result": { "output": { "evidenceView": { "source": "new.txt" } } }
            }),
        )
        .unwrap();

        let records = tool_evidence_for_session(&paths, "child-1").unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["recordedAt"], "2026-08-19T00:01:00Z");
        assert_eq!(records[0]["result"]["output"]["evidenceView"]["source"], "new.txt");
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn every_event_leaves_with_a_time_and_a_name() {
        let mut value = serde_json::json!({ "type": "errorOccurred", "message": "boom" });
        stamp_identity(&mut value);
        let stamped = value.as_object().unwrap();
        // A timeline needs a time. 41% of the events already on disk have none,
        // which is why Runtime Logs renders them as `--:--`.
        let timestamp = stamped.get("timestamp").and_then(Value::as_str).unwrap();
        assert!(chrono::DateTime::parse_from_rfc3339(timestamp).is_ok(), "{timestamp}");
        assert!(stamped.get("eventId").and_then(Value::as_str).unwrap().starts_with("evt-"));
    }

    #[test]
    fn an_emitter_that_knows_its_own_time_or_id_keeps_them() {
        let mut value = serde_json::json!({
            "type": "planArtifactCreated",
            "timestamp": "2026-08-19T04:00:00-04:00",
            "eventId": "plan-42",
        });
        stamp_identity(&mut value);
        assert_eq!(value["timestamp"], "2026-08-19T04:00:00-04:00");
        assert_eq!(value["eventId"], "plan-42");
        // Blank is not "already set".
        let mut blank = serde_json::json!({ "type": "errorOccurred", "timestamp": "  ", "eventId": "" });
        stamp_identity(&mut blank);
        assert_ne!(blank["timestamp"], "  ");
        assert!(blank["eventId"].as_str().unwrap().starts_with("evt-"));
    }

    #[test]
    fn two_events_in_the_same_millisecond_are_still_two_events() {
        // An error written to both the daily log and errors.log is one event
        // indexed twice; two errors emitted back to back are two. The id has to
        // tell them apart, and the clock alone does not.
        let ids: std::collections::HashSet<String> = (0..500).map(|_| next_event_id()).collect();
        assert_eq!(ids.len(), 500);
    }
}
