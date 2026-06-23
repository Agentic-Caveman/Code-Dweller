use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    io::Write,
    sync::{Mutex, OnceLock},
};
use tauri::Emitter;

pub const EXECUTION_EVENT_NAME: &str = "execution-event";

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
    #[serde(rename = "agenticStatus")]
    AgenticStatus,
    #[serde(rename = "autonomousActionLogged")]
    AutonomousActionLogged,
    #[serde(rename = "autonomousStateChanged")]
    AutonomousStateChanged,
    #[serde(rename = "benchmarkCaseCompleted")]
    BenchmarkCaseCompleted,
    #[serde(rename = "benchmarkCompleted")]
    BenchmarkCompleted,
    #[serde(rename = "benchmarkFailed")]
    BenchmarkFailed,
    #[serde(rename = "benchmarkStarted")]
    BenchmarkStarted,
    #[serde(rename = "bindingRecovered")]
    BindingRecovered,
    #[serde(rename = "bindingRejected")]
    BindingRejected,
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
    #[serde(rename = "chatSecretVaulted")]
    ChatSecretVaulted,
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
    #[serde(rename = "compactAttemptDiagnosed")]
    CompactAttemptDiagnosed,
    #[serde(rename = "compactBoundedTailPolicyDecision")]
    CompactBoundedTailPolicyDecision,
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
    #[serde(rename = "compactContinuationAppended")]
    CompactContinuationAppended,
    #[serde(rename = "compactContinuationDuplicateTrimmed")]
    CompactContinuationDuplicateTrimmed,
    #[serde(rename = "compactContinuationFailed")]
    CompactContinuationFailed,
    #[serde(rename = "compactContinuationStarted")]
    CompactContinuationStarted,
    #[serde(rename = "compactFired")]
    CompactFired,
    #[serde(rename = "compactQualityFailed")]
    CompactQualityFailed,
    #[serde(rename = "compactQualityRejected")]
    CompactQualityRejected,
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
    #[serde(rename = "fileModified")]
    FileModified,
    #[serde(rename = "frontierCost")]
    FrontierCost,
    #[serde(rename = "hintTriggered")]
    HintTriggered,
    #[serde(rename = "inferenceIdle")]
    InferenceIdle,
    #[serde(rename = "intakeCompleted")]
    IntakeCompleted,
    #[serde(rename = "intakeFailed")]
    IntakeFailed,
    #[serde(rename = "intakeSkipped")]
    IntakeSkipped,
    #[serde(rename = "intakeStarted")]
    IntakeStarted,
    #[serde(rename = "laneClosed")]
    LaneClosed,
    #[serde(rename = "laneOpened")]
    LaneOpened,
    #[serde(rename = "lockAcquired")]
    LockAcquired,
    #[serde(rename = "lockReleased")]
    LockReleased,
    #[serde(rename = "modelConfigChanged")]
    ModelConfigChanged,
    #[serde(rename = "modelLoaded")]
    ModelLoaded,
    #[serde(rename = "modelPlacement")]
    ModelPlacement,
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
    #[serde(rename = "permissionStandingSet")]
    PermissionStandingSet,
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
    #[serde(rename = "recoveryComplete")]
    RecoveryComplete,
    #[serde(rename = "reviewerBlockerClassified")]
    ReviewerBlockerClassified,
    #[serde(rename = "reviewSubmitted")]
    ReviewSubmitted,
    #[serde(rename = "reviewRetryExhausted")]
    ReviewRetryExhausted,
    #[serde(rename = "reviewRetryScheduled")]
    ReviewRetryScheduled,
    #[serde(rename = "reviewRetryStarted")]
    ReviewRetryStarted,
    #[serde(rename = "securityDestructiveActionCancelled")]
    SecurityDestructiveActionCancelled,
    #[serde(rename = "securityDestructiveActionExecuted")]
    SecurityDestructiveActionExecuted,
    #[serde(rename = "securityDestructiveActionPending")]
    SecurityDestructiveActionPending,
    #[serde(rename = "securityRecovery")]
    SecurityRecovery,
    #[serde(rename = "securityTamperDetected")]
    SecurityTamperDetected,
    #[serde(rename = "slotEraseFailed")]
    SlotEraseFailed,
    #[serde(rename = "snapshotCreated")]
    SnapshotCreated,
    #[serde(rename = "steerConsumed")]
    SteerConsumed,
    #[serde(rename = "steerInjected")]
    SteerInjected,
    #[serde(rename = "steerQueued")]
    SteerQueued,
    #[serde(rename = "subAgentSpawned")]
    SubAgentSpawned,
    #[serde(rename = "subscriptionAuthPersistence")]
    SubscriptionAuthPersistence,
    #[serde(rename = "subscriptionFirstDelta")]
    SubscriptionFirstDelta,
    #[serde(rename = "subscriptionHttpResponse")]
    SubscriptionHttpResponse,
    #[serde(rename = "subscriptionRequestFailed")]
    SubscriptionRequestFailed,
    #[serde(rename = "subscriptionRequestStarted")]
    SubscriptionRequestStarted,
    #[serde(rename = "subscriptionStatusChanged")]
    SubscriptionStatusChanged,
    #[serde(rename = "subscriptionStreamStarted")]
    SubscriptionStreamStarted,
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
    #[serde(rename = "taskInterruptIntent")]
    TaskInterruptIntent,
    #[serde(rename = "taskQueued")]
    TaskQueued,
    #[serde(rename = "taskReordered")]
    TaskReordered,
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
    #[serde(rename = "toolCallCompleted")]
    ToolCallCompleted,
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
    #[serde(rename = "visionStateChanged")]
    VisionStateChanged,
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

    append_daily_log_line(paths, &value)?;

    if event.event_type == ExecutionEventType::ErrorOccurred {
        append_json_line(&paths.logs.join("errors.log"), &value, "errors log")?;
    }

    app.emit(EXECUTION_EVENT_NAME, &value)
        .map_err(|error| CommandError::EventEmitFailed(error.to_string()))?;
    Ok(())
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
        *guard = Some(DailyLogWriter {
            path: target,
            file,
        });
    }

    let writer = guard
        .as_mut()
        .expect("daily log writer is present after open");
    let line = serde_json::to_string(value)
        .map_err(|error| CommandError::SerializationFailed(error.to_string()))?;
    writeln!(writer.file, "{line}")
        .map_err(|error| CommandError::ExecutionLogWriteFailed(format!("execution log: {error}")))?;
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
