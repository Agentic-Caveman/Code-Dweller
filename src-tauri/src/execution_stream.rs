use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fs::{self, OpenOptions},
    io::Write,
};
use tauri::{AppHandle, Emitter};

pub const EXECUTION_EVENT_NAME: &str = "execution-event";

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
    #[serde(rename = "permissionStandingRevoked")]
    PermissionStandingRevoked,
    #[serde(rename = "permissionStandingSet")]
    PermissionStandingSet,
    #[serde(rename = "persistenceRequested")]
    PersistenceRequested,
    #[serde(rename = "phaseComplete")]
    PhaseComplete,
    #[serde(rename = "phasePopulated")]
    PhasePopulated,
    #[serde(rename = "phaseUnblocked")]
    PhaseUnblocked,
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
    #[serde(rename = "reviewSubmitted")]
    ReviewSubmitted,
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
    #[serde(rename = "toolRetrievalRedundancyNudge")]
    ToolRetrievalRedundancyNudge,
    #[serde(rename = "toolTransportDiagnostic")]
    ToolTransportDiagnostic,
    #[serde(rename = "toolWorkspaceCheckpointed")]
    ToolWorkspaceCheckpointed,
    #[serde(rename = "userRejectedTask")]
    UserRejectedTask,
    #[serde(rename = "visionStateChanged")]
    VisionStateChanged,
}

impl ExecutionEventType {
    pub fn is_renderer_emit_allowed(self) -> bool {
        matches!(
            self,
            Self::CompactAttemptDiagnosed
                | Self::CompactBoundedTailPolicyDecision
                | Self::CompactCheckpointFallbackInstalled
                | Self::CompactCheckpointFilesWritten
                | Self::CompactCheckpointInstalled
                | Self::CompactCheckpointStarted
                | Self::CompactCheckpointValidationFailed
                | Self::CompactContinuationAppended
                | Self::CompactContinuationDuplicateTrimmed
                | Self::CompactContinuationFailed
                | Self::CompactContinuationStarted
                | Self::CompactFired
                | Self::CompactQualityFailed
                | Self::CompactQualityRejected
                | Self::FrontierCost
                | Self::TokenCount
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutionEvent {
    #[serde(rename = "type")]
    pub event_type: ExecutionEventType,
    #[serde(flatten)]
    pub payload: Value,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RendererProbeSummary {
    pub allowed_event_received: bool,
    pub error_event_received: bool,
    pub rejected_type: String,
    pub rejected_code: String,
}

pub fn emit_execution_event(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    event: &ExecutionEvent,
) -> CommandResult<()> {
    append_json_line(&daily_log_path(paths), event, "execution log")?;

    if event.event_type == ExecutionEventType::ErrorOccurred {
        append_json_line(&paths.logs.join("errors.log"), event, "errors log")?;
    }

    app.emit(EXECUTION_EVENT_NAME, event)
        .map_err(|error| CommandError::EventEmitFailed(error.to_string()))?;
    Ok(())
}

pub fn emit_renderer_event(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    event: &ExecutionEvent,
) -> CommandResult<()> {
    if !event.event_type.is_renderer_emit_allowed() {
        return Err(CommandError::RendererEventRejected(format!(
            "{:?}",
            event.event_type
        )));
    }
    emit_execution_event(app, paths, event)
}

pub fn test_error_event() -> ExecutionEvent {
    test_error_event_with(
        "T02_TEST_ERROR",
        "T-02 execution stream test error",
        "execution-stream",
        "test stack",
    )
}

pub fn test_error_event_with(
    code: impl Into<String>,
    message: impl Into<String>,
    module: impl Into<String>,
    stack: impl Into<String>,
) -> ExecutionEvent {
    ExecutionEvent {
        event_type: ExecutionEventType::ErrorOccurred,
        payload: json!({
            "module": module.into(),
            "code": code.into(),
            "message": message.into(),
            "stack": stack.into()
        }),
    }
}

pub fn write_renderer_probe_summary(
    paths: &CodeDwellerPaths,
    summary: RendererProbeSummary,
) -> CommandResult<()> {
    let body = json!({
        "chunk": "T-02",
        "eventName": EXECUTION_EVENT_NAME,
        "allowedEventReceived": summary.allowed_event_received,
        "errorEventReceived": summary.error_event_received,
        "rejectedType": summary.rejected_type,
        "rejectedCode": summary.rejected_code,
        "dataRoot": paths.data_root,
        "timestamp": Local::now().to_rfc3339()
    });
    fs::write(
        paths.cache.join("execution-stream-verification-state.json"),
        serde_json::to_vec_pretty(&body)?,
    )
    .map_err(|error| CommandError::VerificationWriteFailed(error.to_string()))?;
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
