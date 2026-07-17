use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, File, OpenOptions},
    io::Write,
    sync::{Mutex, OnceLock},
};
use tauri::Emitter;
use uuid::Uuid;

pub const EXECUTION_EVENT_NAME: &str = "execution-event";
pub const RUNTIME_EVENT_SCHEMA_VERSION: u32 = 1;
pub const MAX_PROVENANCE_PREVIEW_CHARS: usize = 512;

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
    if let Some(session_id) = registered_session_for(value) {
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
    stamp_session_id(&mut value);
    if is_durable_runtime_event(event) {
        append_daily_log_line(paths, &value)?;
    }
    if is_durable_provenance_event(event) {
        append_provenance_value(paths, &value)?;
    }
    app.emit(EXECUTION_EVENT_NAME, &value)
        .map_err(|error| CommandError::EventEmitFailed(error.to_string()))?;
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
/// events keep `requestId` as the modal id, so host correlation wins when present;
/// task-level events fall back to `taskId`.
fn execution_event_run_id(payload: &Value) -> Option<&str> {
    payload
        .get("hostRequestId")
        .or_else(|| payload.get("requestId"))
        .or_else(|| payload.get("taskId"))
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
    #[serde(rename = "deliverableAccepted")]
    DeliverableAccepted,
    #[serde(rename = "deliverableRejected")]
    DeliverableRejected,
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
    #[serde(rename = "intakeCompleted")]
    IntakeCompleted,
    #[serde(rename = "intakeFailed")]
    IntakeFailed,
    #[serde(rename = "intakeStarted")]
    IntakeStarted,
    #[serde(rename = "lockAcquired")]
    LockAcquired,
    #[serde(rename = "lockReleased")]
    LockReleased,
    #[serde(rename = "modelLoaded")]
    ModelLoaded,
    #[serde(rename = "modelPlacement")]
    ModelPlacement,
    #[serde(rename = "modelRequestPrepared")]
    ModelRequestPrepared,
    #[serde(rename = "modelUnloaded")]
    ModelUnloaded,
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
    #[serde(rename = "phaseComplete")]
    PhaseComplete,
    #[serde(rename = "phasePopulated")]
    PhasePopulated,
    #[serde(rename = "phaseUnblocked")]
    PhaseUnblocked,
    #[serde(rename = "parentReadyForSynthesis")]
    ParentReadyForSynthesis,
    #[serde(rename = "finalSynthesisStarted")]
    FinalSynthesisStarted,
    #[serde(rename = "finalSynthesisFailed")]
    FinalSynthesisFailed,
    #[serde(rename = "finalSynthesisDeduplicated")]
    FinalSynthesisDeduplicated,
    #[serde(rename = "parentPendingUserReview")]
    ParentPendingUserReview,
    #[serde(rename = "planMaterialized")]
    PlanMaterialized,
    #[serde(rename = "planParseError")]
    PlanParseError,
    #[serde(rename = "planSurface")]
    PlanSurface,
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
    #[serde(rename = "pulseTaskQueued")]
    PulseTaskQueued,
    #[serde(rename = "pulseTickDeferred")]
    PulseTickDeferred,
    #[serde(rename = "pulseTickSkipped")]
    PulseTickSkipped,
    #[serde(rename = "pulseTickStarted")]
    PulseTickStarted,
    #[serde(rename = "pulseUpdated")]
    PulseUpdated,
    #[serde(rename = "queueIdleNoEligibleWork")]
    QueueIdleNoEligibleWork,
    #[serde(rename = "queuePromotion")]
    QueuePromotion,
    #[serde(rename = "queueSkippedBlocked")]
    QueueSkippedBlocked,
    #[serde(rename = "queueWake")]
    QueueWake,
    #[serde(rename = "reasoningStep")]
    ReasoningStep,
    #[serde(rename = "reviewerBlockerClassified")]
    ReviewerBlockerClassified,
    #[serde(rename = "reviewRetryExhausted")]
    ReviewRetryExhausted,
    #[serde(rename = "reviewRetryScheduled")]
    ReviewRetryScheduled,
    #[serde(rename = "reviewRetryStarted")]
    ReviewRetryStarted,
    #[serde(rename = "failureLaneStarted")]
    FailureLaneStarted,
    #[serde(rename = "failureLaneDeferredToUser")]
    FailureLaneDeferredToUser,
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
    #[serde(rename = "securityRecovery")]
    SecurityRecovery,
    #[serde(rename = "securityTamperDetected")]
    SecurityTamperDetected,
    #[serde(rename = "slashRuntimeEvent")]
    SlashRuntimeEvent,
    #[serde(rename = "snapshotCreated")]
    SnapshotCreated,
    #[serde(rename = "steerInjected")]
    SteerInjected,
    #[serde(rename = "steerQueued")]
    SteerQueued,
    #[serde(rename = "subAgentSpawned")]
    SubAgentSpawned,
    #[serde(rename = "subscriptionStatusChanged")]
    SubscriptionStatusChanged,
    #[serde(rename = "subtaskFailedReview")]
    SubtaskFailedReview,
    #[serde(rename = "subtaskFailureDecision")]
    SubtaskFailureDecision,
    #[serde(rename = "subtaskPendingReview")]
    SubtaskPendingReview,
    #[serde(rename = "prerequisiteInserted")]
    PrerequisiteInserted,
    #[serde(rename = "retryPreventedNoNewEvidence")]
    RetryPreventedNoNewEvidence,
    #[serde(rename = "taskBoardUpdated")]
    TaskBoardUpdated,
    #[serde(rename = "taskCancelled")]
    TaskCancelled,
    #[serde(rename = "taskCompleted")]
    TaskCompleted,
    #[serde(rename = "taskFailed")]
    TaskFailed,
    #[serde(rename = "taskQueued")]
    TaskQueued,
    #[serde(rename = "taskRequeuedForRework")]
    TaskRequeuedForRework,
    #[serde(rename = "taskResumedAfterPrerequisite")]
    TaskResumedAfterPrerequisite,
    #[serde(rename = "taskStarted")]
    TaskStarted,
    #[serde(rename = "taskStateChanged")]
    TaskStateChanged,
    #[serde(rename = "tokenCount")]
    TokenCount,
    #[serde(rename = "toolCallStarted")]
    ToolCallStarted,
    #[serde(rename = "toolCriterionCleared")]
    ToolCriterionCleared,
    #[serde(rename = "toolCriterionDeclarationFailed")]
    ToolCriterionDeclarationFailed,
    #[serde(rename = "toolCriterionDeclared")]
    ToolCriterionDeclared,
    #[serde(rename = "toolCriterionResolved")]
    ToolCriterionResolved,
    #[serde(rename = "toolCriterionSelfCheck")]
    ToolCriterionSelfCheck,
    #[serde(rename = "toolExecuted")]
    ToolExecuted,
    #[serde(rename = "toolInputRepaired")]
    ToolInputRepaired,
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
    #[serde(rename = "userRejectedTask")]
    UserRejectedTask,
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
    // Stamp the per-run sequence (TIMELINE-ORDER-001) so the frontend can order
    // this event against the inference-token stream for the same run.
    let mut value = serde_json::to_value(event)
        .map_err(|error| CommandError::SerializationFailed(error.to_string()))?;
    if let Some(run_id) = execution_event_run_id(&event.payload).map(str::to_string) {
        if let Some(object) = value.as_object_mut() {
            object.insert("seq".to_string(), Value::from(next_run_seq(&run_id)));
        }
    }
    stamp_session_id(&mut value);

    if is_durable_execution_event_value(&value) {
        append_daily_log_line(paths, &value)?;
    }

    if event.event_type == ExecutionEventType::ErrorOccurred {
        append_json_line(&paths.logs.join("errors.log"), &value, "errors log")?;
    }

    app.emit(EXECUTION_EVENT_NAME, &value)
        .map_err(|error| CommandError::EventEmitFailed(error.to_string()))?;
    Ok(())
}

fn is_durable_execution_event_value(value: &Value) -> bool {
    let event_type = value
        .get("type")
        .and_then(Value::as_str)
        .or_else(|| value.get("eventType").and_then(Value::as_str));
    !matches!(
        event_type,
        Some("tokenCount" | "visibleText" | "reasoning" | "reasoningStep")
    )
}

/// On-demand recovery of a tool call's full durable evidence from the daily
/// execution logs. The frontend bounds its retained timeline state: rows
/// outside the recent window keep only a lightweight summary plus the
/// `toolCallId` payload reference, and re-fetch the heavy payloads
/// (stdout/stderr, diff bodies, command evidence) here when the user expands
/// an older entry. Scans newest-first, bounded to the most recent log files;
/// returns `None` when the evidence has aged out of the logs.
#[tauri::command]
pub fn execution_tool_call_detail(
    paths: tauri::State<'_, CodeDwellerPaths>,
    tool_call_id: String,
) -> CommandResult<Option<Value>> {
    let tool_call_id = tool_call_id.trim().to_string();
    if tool_call_id.is_empty() || tool_call_id.len() > 200 {
        return Err(CommandError::SerializationFailed(
            "invalid tool call id".to_string(),
        ));
    }
    const MAX_LOG_FILES: usize = 30;
    let mut log_files: Vec<std::path::PathBuf> = fs::read_dir(&paths.logs)
        .map_err(|error| CommandError::SerializationFailed(format!("read logs dir: {error}")))?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .map(|name| name.starts_with("execution-") && name.ends_with(".log"))
                .unwrap_or(false)
        })
        .collect();
    // Filenames embed the date (execution-YYYY-MM-DD.log): lexicographic sort
    // descending is newest-first.
    log_files.sort();
    log_files.reverse();
    for path in log_files.into_iter().take(MAX_LOG_FILES) {
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        // The last matching toolExecuted line is authoritative for the row
        // (repair loops can re-execute the same id).
        let mut found: Option<Value> = None;
        for line in raw.lines() {
            if !line.contains(&tool_call_id) {
                continue;
            }
            let Ok(value) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let is_match = value.get("type").and_then(Value::as_str) == Some("toolExecuted")
                && value.get("toolCallId").and_then(Value::as_str) == Some(tool_call_id.as_str());
            if is_match {
                found = Some(value);
            }
        }
        if found.is_some() {
            return Ok(found);
        }
    }
    Ok(None)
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
fn append_daily_log_line(paths: &CodeDwellerPaths, value: &Value) -> CommandResult<()> {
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
    let line = serde_json::to_string(value)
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
    fn execution_event_run_id_prefers_host_request_then_request_then_task() {
        assert_eq!(
            execution_event_run_id(&serde_json::json!({
                "requestId": "permission-1",
                "hostRequestId": "chat-run-1",
                "taskId": "t1"
            })),
            Some("chat-run-1")
        );
        assert_eq!(
            execution_event_run_id(&serde_json::json!({ "requestId": "r1", "taskId": "t1" })),
            Some("r1")
        );
        assert_eq!(
            execution_event_run_id(&serde_json::json!({ "taskId": "t1" })),
            Some("t1")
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
}
