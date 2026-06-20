use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashMap,
    fs::OpenOptions,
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
    #[serde(rename = "toolExecutionDenied")]
    ToolExecutionDenied,
    #[serde(rename = "toolExecutionResumed")]
    ToolExecutionResumed,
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

    append_json_line(&daily_log_path(paths), &value, "execution log")?;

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

fn daily_log_path(paths: &CodeDwellerPaths) -> std::path::PathBuf {
    current_daily_log_path(paths)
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
}
