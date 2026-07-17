use crate::{
    agentic_evidence::{
        derive_evidence, sanitize_content, sanitize_json_value, verify_evidence, DerivedEvidence,
        VerifierReport,
    },
    agentic_types::{
        AgentLaneRecord, AgentLaneStatus, AgenticTaskMetadata, AttemptLedgerEntry, BlockerType,
        CorrectionPacket, CorrectionPacketStatus, CorrectionSeverity, DeliverableRecord,
        EvidenceCheck, EvidenceSeverity, ExpectedDeliverable, ExpectedDeliverableKind,
        InferenceFailureClass, PrerequisiteTaskRequest, RejectionClass, RetryConstraints,
        RetryScope, ReviewRetryState, ReviewerDecision, ReviewerVerdict,
    },
    commands::{CommandError, CommandResult},
    execution_stream::ExecutionEventType,
    paths::CodeDwellerPaths,
    task_board::{self, transition_task_status, TaskBoardTask, TaskStatus},
};
use chrono::{Duration, Local};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{fs, time::Duration as StdDuration};
use tauri::Manager;
use uuid::Uuid;

pub(crate) const MAX_REVIEW_ATTEMPTS: u32 = 5;
const MAX_REVIEW_INFERENCE_RETRIES: u32 = 3;
/// Output-budget exhaustion is deterministic, not transient: one retry, then
/// the failure lane. Reviewer generation is uncapped (reasoning tokens are
/// output tokens — a hard cap starves weaker reasoning models of the thinking
/// a real review needs), so this only fires when generation is truncated at
/// the context bound itself.
const MAX_OUTPUT_BUDGET_RETRIES: u32 = 1;
/// How many automated failure-lane `retry` decisions a single task may receive
/// before the lane stops deciding and leaves the task in the user's Failure
/// Review UI. Bounds the fail → CAVEMAN-retry → fail ping-pong; the user
/// override is always available regardless.
const MAX_FAILURE_LANE_AUTO_RETRIES: u32 = 2;
/// How many prerequisite hops may separate a task from a real (non-prereq)
/// task (spec D1). At the cap the lane defers to the user's review queue
/// instead of spawning — this terminal is out-of-band and never appears in any
/// model prompt. Bounds the 2026-07-09 prereq-of-prereq recursion.
const MAX_PREREQUISITE_DEPTH: u32 = 2;
/// Fallback system prompt for the automated CAVEMAN failure lane. Used when no
/// `CAVEMAN.md` soul file exists on disk. Encodes the E2E-doc decision
/// semantics (§10.3/§13): backend owns structure, CAVEMAN owns judgment.
const FAILURE_LANE_FALLBACK_PROMPT: &str = "You are CAVEMAN operating the failure lane for a failed delegated subtask. \
Decide how the task proceeds. Judge only from the packet; do not invent evidence. \
Decision semantics: \
`retry` is allowed only for quality_defect or scope_mismatch blockers — the worker had what it needed and produced insufficient work. \
`insert_prerequisite` is required for missing_input, tool_limitation, or dependency_missing blockers — retrying as-is is futile; author a prerequisite that acquires the missing evidence or dependency. \
A prerequisite must declare evidenceKinds (file_artifact, command_output, browser_observation, web_citation, inline_analysis) describing the proof it must produce; its worker and tools are derived from those kinds against the worker capabilities digest, so declare only kinds a listed worker can produce. \
`accept_partial` when the completed work substantively satisfies the completion criteria despite the rejection; include a `remainder` naming the unmet portion so it is preserved as a task. \
`abandon` only when the task is unrecoverable or its goal is moot. \
Respect the auto-retry budget in the packet: when it is exhausted, do not choose retry. \
Return a single JSON object matching the decision contract. No prose, no markdown fences.";
const REVIEWER_SOUL: &str = "REVIEWER";
const FAILURE_LANE_ACTOR: &str = "FAILURE_LANE";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum ReviewerLaneEventType {
    ReviewerBlockerClassified,
    PrerequisiteInserted,
    TaskResumedAfterPrerequisite,
    RetryPreventedNoNewEvidence,
    ReviewRetryScheduled,
    ReviewRetryStarted,
    ReviewRetryExhausted,
    DeliverableAccepted,
    DeliverableRejected,
    TaskCompleted,
    TaskFailed,
    TaskRequeuedForRework,
    SubtaskFailureDecision,
}

impl ReviewerLaneEventType {
    fn execution_event_type(self) -> ExecutionEventType {
        match self {
            Self::ReviewerBlockerClassified => ExecutionEventType::ReviewerBlockerClassified,
            Self::PrerequisiteInserted => ExecutionEventType::PrerequisiteInserted,
            Self::TaskResumedAfterPrerequisite => ExecutionEventType::TaskResumedAfterPrerequisite,
            Self::RetryPreventedNoNewEvidence => ExecutionEventType::RetryPreventedNoNewEvidence,
            Self::ReviewRetryScheduled => ExecutionEventType::ReviewRetryScheduled,
            Self::ReviewRetryStarted => ExecutionEventType::ReviewRetryStarted,
            Self::ReviewRetryExhausted => ExecutionEventType::ReviewRetryExhausted,
            Self::DeliverableAccepted => ExecutionEventType::DeliverableAccepted,
            Self::DeliverableRejected => ExecutionEventType::DeliverableRejected,
            Self::TaskCompleted => ExecutionEventType::TaskCompleted,
            Self::TaskFailed => ExecutionEventType::TaskFailed,
            Self::TaskRequeuedForRework => ExecutionEventType::TaskRequeuedForRework,
            Self::SubtaskFailureDecision => ExecutionEventType::SubtaskFailureDecision,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ReviewerLaneEvent {
    pub event_type: ReviewerLaneEventType,
    pub payload: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ReviewRouteAction {
    Accepted,
    QueuedRetry,
    EscalatedFailureLane,
    AcceptedPartial,
    Abandoned,
    ReviewCapReached,
}

#[derive(Debug, Clone)]
pub(crate) struct ReviewRouteOutcome {
    pub action: ReviewRouteAction,
    pub task: TaskBoardTask,
    pub events: Vec<ReviewerLaneEvent>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureLaneDecisionKind {
    Retry,
    AcceptPartial,
    Abandon,
    InsertPrerequisite,
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FailureLaneDecision {
    pub decision: FailureLaneDecisionKind,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub blocker_type: Option<BlockerType>,
    #[serde(default)]
    pub prerequisite: Option<PrerequisiteTaskRequest>,
    /// D4: on accept_partial, the unmet portion — materialized as a queued,
    /// unbound task so it never silently evaporates.
    #[serde(default)]
    pub remainder: Option<RemainderRequest>,
}

/// The unmet half of a partially-accepted task (spec D4). Same evidence-kind
/// vocabulary as every other declaration; the remainder task's soul is derived
/// from it when the user (or a later decider) chooses to run it.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemainderRequest {
    pub title: String,
    #[serde(default)]
    pub success_criteria: Vec<String>,
    #[serde(default)]
    pub evidence_kinds: Vec<crate::agentic_types::EvidenceKind>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FailureLaneAction {
    Retried,
    AcceptedPartial,
    Abandoned,
    PrerequisiteInserted { prerequisite_task_id: String },
}

#[derive(Debug, Clone)]
pub(crate) struct FailureLaneOutcome {
    pub action: FailureLaneAction,
    pub task: TaskBoardTask,
    pub events: Vec<ReviewerLaneEvent>,
}

#[derive(Debug, Clone)]
pub(crate) struct ReviewerEvidencePacket {
    pub evidence: DerivedEvidence,
    pub readiness_report: VerifierReport,
    pub evidence_fingerprint: String,
}

fn now() -> String {
    Local::now().to_rfc3339()
}

fn parent_task_id(task: &TaskBoardTask) -> Option<String> {
    task.agentic
        .as_ref()
        .and_then(|metadata| metadata.parent_task_id.clone())
}

fn blocker_type_str(blocker_type: BlockerType) -> &'static str {
    match blocker_type {
        BlockerType::QualityDefect => "quality_defect",
        BlockerType::MissingInput => "missing_input",
        BlockerType::ToolLimitation => "tool_limitation",
        BlockerType::DependencyMissing => "dependency_missing",
        BlockerType::ScopeMismatch => "scope_mismatch",
    }
}

fn decision_str(decision: &ReviewerDecision) -> &'static str {
    match decision {
        ReviewerDecision::Accept => "accept",
        ReviewerDecision::Reject => "reject",
        ReviewerDecision::AcceptPartial => "accept_partial",
        ReviewerDecision::Abandon => "abandon",
    }
}

fn event(event_type: ReviewerLaneEventType, mut payload: Value) -> ReviewerLaneEvent {
    if let Value::Object(object) = &mut payload {
        object.insert("timestamp".to_string(), json!(now()));
    }
    ReviewerLaneEvent {
        event_type,
        payload,
    }
}

fn ensure_metadata(task: &mut TaskBoardTask) -> &mut AgenticTaskMetadata {
    if task.agentic.is_none() {
        task.agentic = Some(AgenticTaskMetadata::default());
    }
    task.agentic.as_mut().unwrap()
}

fn lane_record(task: &TaskBoardTask, status: AgentLaneStatus, collapsed: bool) -> AgentLaneRecord {
    let soul = task
        .agentic
        .as_ref()
        .and_then(|metadata| metadata.soul_id.clone())
        .or_else(|| task.assigned_agent.clone())
        .unwrap_or_else(|| "WORKER".to_string());
    AgentLaneRecord {
        agent_id: soul.clone(),
        soul_id: soul.clone(),
        soul_label: format!("{soul}.md"),
        task_id: task.task_id.clone(),
        status,
        collapsed,
    }
}

fn reviewer_rejection_count(task: &TaskBoardTask) -> u32 {
    task.agentic
        .as_ref()
        .map(|metadata| {
            metadata
                .attempt_ledger
                .iter()
                .filter(|entry| entry.actor == REVIEWER_SOUL && entry.decision == "reject")
                .count() as u32
        })
        .unwrap_or(0)
}

fn push_reviewer_ledger(task: &mut TaskBoardTask, verdict: &ReviewerVerdict) {
    let metadata = ensure_metadata(task);
    metadata.reviewer_verdict = Some(verdict.clone());
    let delta_fingerprint = delta_fingerprint(verdict);
    metadata.attempt_ledger.push(AttemptLedgerEntry {
        at: now(),
        actor: REVIEWER_SOUL.to_string(),
        decision: decision_str(&verdict.decision).to_string(),
        summary: verdict.summary.clone(),
        model_called: true,
        retry_constraints: None,
        correction_packet: verdict.correction_packet.clone(),
        rejection_class: verdict.rejection_class.clone(),
        targeted_files: verdict.targeted_files.clone(),
        required_action: verdict.required_action.clone(),
        delta_fingerprint,
    });
}

fn set_last_ledger_retry(task: &mut TaskBoardTask, retry: RetryConstraints) {
    if let Some(metadata) = task.agentic.as_mut() {
        if let Some(entry) = metadata.attempt_ledger.last_mut() {
            entry.retry_constraints = Some(retry);
        }
    }
}

pub(crate) fn normalize_reviewer_verdict(
    mut verdict: ReviewerVerdict,
    readiness_report: &VerifierReport,
    evidence: &DerivedEvidence,
) -> CommandResult<ReviewerVerdict> {
    verdict.summary = sanitize_content(verdict.summary.trim());
    if verdict.summary.is_empty() {
        return Err(CommandError::SubAgentFailed(
            "reviewer verdict summary is required".to_string(),
        ));
    }
    verdict.findings = verdict
        .findings
        .into_iter()
        .map(|finding| sanitize_content(finding.trim()))
        .filter(|finding| !finding.is_empty())
        .collect();
    verdict.missing_evidence = verdict
        .missing_evidence
        .into_iter()
        .map(|missing| sanitize_content(missing.trim()))
        .filter(|missing| !missing.is_empty())
        .collect();
    verdict.targeted_files = verdict
        .targeted_files
        .into_iter()
        .map(|path| sanitize_content(path.trim()))
        .filter(|path| !path.is_empty())
        .collect();
    verdict.required_action = verdict
        .required_action
        .map(|action| sanitize_content(action.trim()))
        .filter(|action| !action.is_empty());
    if let Some(packet) = verdict.correction_packet.take() {
        verdict.correction_packet = Some(normalize_correction_packet(packet)?);
    }

    match verdict.decision {
        ReviewerDecision::Accept => {
            verdict.blocker_type = None;
        }
        ReviewerDecision::Reject => {
            if verdict.rejection_class.is_none() {
                verdict.rejection_class =
                    Some(infer_rejection_class(&verdict, readiness_report, evidence));
            }
            if verdict.blocker_type.is_none() {
                verdict.blocker_type =
                    Some(infer_blocker_type(&verdict, readiness_report, evidence));
            }
            ensure_reject_packet(&mut verdict);
        }
        ReviewerDecision::AcceptPartial => {
            if verdict.blocker_type.is_none() {
                verdict.blocker_type = Some(BlockerType::ScopeMismatch);
            }
        }
        ReviewerDecision::Abandon => {
            if verdict.blocker_type.is_none() {
                verdict.blocker_type = Some(BlockerType::ScopeMismatch);
            }
        }
    }
    Ok(verdict)
}

fn normalize_correction_packet(mut packet: CorrectionPacket) -> CommandResult<CorrectionPacket> {
    packet.accepted_work = packet
        .accepted_work
        .into_iter()
        .map(|entry| sanitize_content(entry.trim()))
        .filter(|entry| !entry.is_empty())
        .collect();
    packet.required_delta = packet
        .required_delta
        .into_iter()
        .map(|entry| sanitize_content(entry.trim()))
        .filter(|entry| !entry.is_empty())
        .collect();
    packet.do_not_redo = packet
        .do_not_redo
        .into_iter()
        .map(|entry| sanitize_content(entry.trim()))
        .filter(|entry| !entry.is_empty())
        .collect();
    packet.next_worker_instruction = sanitize_content(packet.next_worker_instruction.trim());
    if packet.status == CorrectionPacketStatus::Revise
        && packet.required_delta.is_empty()
        && packet.next_worker_instruction.is_empty()
    {
        return Err(CommandError::SubAgentFailed(
            "reviewer revise packet requires requiredDelta or nextWorkerInstruction".to_string(),
        ));
    }
    Ok(packet)
}

fn ensure_reject_packet(verdict: &mut ReviewerVerdict) {
    if verdict.correction_packet.is_some() {
        return;
    }
    let required_delta = if verdict.findings.is_empty() {
        vec![verdict.summary.clone()]
    } else {
        verdict.findings.clone()
    };
    verdict.correction_packet = Some(CorrectionPacket {
        status: CorrectionPacketStatus::Revise,
        severity: CorrectionSeverity::Major,
        accepted_work: Vec::new(),
        required_delta,
        do_not_redo: vec!["do not redo unrelated task scope".to_string()],
        next_worker_instruction: verdict.summary.clone(),
    });
}

fn infer_blocker_type(
    verdict: &ReviewerVerdict,
    readiness_report: &VerifierReport,
    evidence: &DerivedEvidence,
) -> BlockerType {
    if !evidence.search_coverage_complete
        || !evidence.skipped_large_file_handled
        || readiness_report
            .coverage_status
            .eq_ignore_ascii_case("INCOMPLETE")
    {
        return BlockerType::ToolLimitation;
    }
    if !evidence.dependency_evidence_present || !evidence.missing_dependencies.is_empty() {
        return BlockerType::DependencyMissing;
    }
    if !evidence.source_inputs_read
        || !evidence.unread_sources.is_empty()
        || !verdict.missing_evidence.is_empty()
        || !readiness_report.missing_evidence.is_empty()
    {
        return BlockerType::MissingInput;
    }

    let text = format!(
        "{}\n{}\n{}",
        verdict.summary,
        verdict.findings.join("\n"),
        verdict.missing_evidence.join("\n")
    )
    .to_ascii_lowercase();
    if text.contains("tool")
        || text.contains("coverage")
        || text.contains("truncated")
        || text.contains("skipped")
        || text.contains("large file")
    {
        BlockerType::ToolLimitation
    } else if text.contains("dependency")
        || text.contains("prerequisite")
        || text.contains("upstream")
    {
        BlockerType::DependencyMissing
    } else if text.contains("missing input")
        || text.contains("source input")
        || text.contains("missing source")
    {
        BlockerType::MissingInput
    } else if text.contains("scope") || text.contains("too narrow") || text.contains("too broad") {
        BlockerType::ScopeMismatch
    } else {
        BlockerType::QualityDefect
    }
}

fn infer_rejection_class(
    verdict: &ReviewerVerdict,
    readiness_report: &VerifierReport,
    evidence: &DerivedEvidence,
) -> RejectionClass {
    if !evidence.dependency_evidence_present || !evidence.missing_dependencies.is_empty() {
        return RejectionClass::DependencyUnavailable;
    }
    if !evidence.command_evidence_exists || !evidence.failed_commands.is_empty() {
        return RejectionClass::ToolFailure;
    }
    if !evidence.source_inputs_read || !verdict.missing_evidence.is_empty() {
        return RejectionClass::IncompleteEvidence;
    }
    if !evidence.deliverables_exist || !evidence.missing_deliverables.is_empty() {
        return RejectionClass::MissingArtifact;
    }
    if !evidence.deliverables_parse_json_ok {
        return RejectionClass::WrongFormat;
    }
    if !evidence.search_coverage_complete
        || !evidence.skipped_large_file_handled
        || !readiness_report
            .coverage_status
            .eq_ignore_ascii_case("COMPLETE")
    {
        return RejectionClass::ToolFailure;
    }
    let text = format!(
        "{}\n{}\n{}",
        verdict.summary,
        verdict.findings.join("\n"),
        verdict.missing_evidence.join("\n")
    )
    .to_ascii_lowercase();
    if text.contains("permission") || text.contains("grant") || text.contains("denied") {
        RejectionClass::PermissionBlocked
    } else if text.contains("format") || text.contains("extension") || text.contains("json") {
        RejectionClass::WrongFormat
    } else if text.contains("scope") || text.contains("too narrow") || text.contains("too broad") {
        RejectionClass::InsufficientScope
    } else {
        RejectionClass::SemanticMismatch
    }
}

fn normalized_required_action(verdict: &ReviewerVerdict) -> Option<String> {
    verdict
        .required_action
        .clone()
        .or_else(|| {
            verdict
                .correction_packet
                .as_ref()
                .map(|packet| packet.required_delta.join(" "))
        })
        .map(|action| {
            action
                .to_ascii_lowercase()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|action| !action.is_empty())
}

pub(crate) fn delta_fingerprint(verdict: &ReviewerVerdict) -> Option<String> {
    let class = verdict.rejection_class.as_ref()?;
    let action = normalized_required_action(verdict)?;
    let mut targeted_files = verdict
        .targeted_files
        .iter()
        .map(|file| file.trim().to_ascii_lowercase())
        .filter(|file| !file.is_empty())
        .collect::<Vec<_>>();
    targeted_files.sort();
    targeted_files.dedup();
    let input = json!({
        "rejectionClass": class,
        "targetedFiles": targeted_files,
        "requiredAction": action,
    });
    let canonical = serde_json::to_vec(&input).ok()?;
    let mut hasher = Sha256::new();
    hasher.update(canonical);
    Some(format!("{:x}", hasher.finalize()))
}

fn last_reviewer_delta_fingerprint(task: &TaskBoardTask) -> Option<String> {
    task.agentic
        .as_ref()?
        .attempt_ledger
        .iter()
        .rev()
        .find(|entry| entry.actor == REVIEWER_SOUL && entry.decision == "reject")
        .and_then(|entry| entry.delta_fingerprint.clone())
}

fn last_reviewer_rejection_class(task: &TaskBoardTask) -> Option<RejectionClass> {
    task.agentic
        .as_ref()?
        .attempt_ledger
        .iter()
        .rev()
        .find(|entry| entry.actor == REVIEWER_SOUL && entry.decision == "reject")
        .and_then(|entry| entry.rejection_class.clone())
}

fn rejection_class_retries_worker(class: Option<&RejectionClass>) -> bool {
    matches!(
        class,
        Some(RejectionClass::WrongFormat)
            | Some(RejectionClass::IncompleteEvidence)
            | Some(RejectionClass::SemanticMismatch)
            | Some(RejectionClass::InsufficientScope)
            | Some(RejectionClass::MissingArtifact)
    )
}

pub(crate) fn reviewer_evidence_fingerprint(
    task: &TaskBoardTask,
    evidence: &DerivedEvidence,
    readiness_report: &VerifierReport,
) -> String {
    let input = json!({
        "taskId": task.task_id,
        "expectedDeliverables": task.agentic.as_ref().map(|m| &m.expected_deliverables),
        "evidence": {
            "deliverablesExist": evidence.deliverables_exist,
            "deliverablesReadable": evidence.deliverables_readable,
            "deliverablesParseJsonOk": evidence.deliverables_parse_json_ok,
            "sourceInputsRead": evidence.source_inputs_read,
            "commandEvidenceExists": evidence.command_evidence_exists,
            "commandExitCodes": evidence.command_exit_codes,
            "toolLogsPresent": evidence.tool_logs_present,
            "claimedArtifactsReal": evidence.claimed_artifacts_real,
            "searchCoverageComplete": evidence.search_coverage_complete,
            "skippedLargeFileHandled": evidence.skipped_large_file_handled,
            "dependencyEvidencePresent": evidence.dependency_evidence_present,
            "missingDeliverables": evidence.missing_deliverables,
            "unreadableDeliverables": evidence.unreadable_deliverables,
            "jsonParseErrors": evidence.json_parse_errors,
            "unreadSources": evidence.unread_sources,
            "failedCommands": evidence.failed_commands,
            // C3: command dispositions are evidence — a command that goes
            // from unexecuted to executed between reviews must register as
            // changed evidence for the retry-gating logic.
            "commandsNotExecuted": evidence.commands_not_executed,
            "skippedLargeFilesUnhandled": evidence.skipped_large_files_unhandled,
            "missingDependencies": evidence.missing_dependencies,
        },
        "readiness": {
            "reviewReady": readiness_report.review_ready,
            "observations": readiness_report.observations,
            "missingEvidence": readiness_report.missing_evidence,
            "coverageStatus": readiness_report.coverage_status,
            "sanitizedEvidenceRefs": readiness_report.sanitized_evidence_refs,
        }
    });
    let canonical = serde_json::to_vec(&input).unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(canonical);
    format!("{:x}", hasher.finalize())
}

pub(crate) fn load_reviewer_evidence_packet(
    paths: &CodeDwellerPaths,
    task: &TaskBoardTask,
) -> CommandResult<ReviewerEvidencePacket> {
    let evidence = derive_evidence(paths, task)?;
    let readiness_report = verify_evidence(task, &evidence);
    let evidence_fingerprint = reviewer_evidence_fingerprint(task, &evidence, &readiness_report);
    Ok(ReviewerEvidencePacket {
        evidence,
        readiness_report,
        evidence_fingerprint,
    })
}

pub(crate) fn build_reviewer_messages(
    paths: &CodeDwellerPaths,
    task: &TaskBoardTask,
    packet: &ReviewerEvidencePacket,
) -> CommandResult<Vec<Value>> {
    let soul_path = paths.cavemen.join("REVIEWER.md");
    let soul_prompt = fs::read_to_string(&soul_path).unwrap_or_else(|_| {
        "You are REVIEWER. Inspect only the task packet and real evidence. Return strict JSON only."
            .to_string()
    });
    // C1 (evidence-pipeline spec): real command records straight from the
    // observation log — an evidence source the derivation layer does not
    // interpret, so no extractor bug can hold the reviewer hostage again.
    // Records were sanitized at write time; the packet-level sanitize below
    // re-applies the display redaction anyway.
    const MAX_COMMAND_EVIDENCE_RECORDS: usize = 10;
    let command_records = crate::task_board::read_observations_raw(paths, &task.task_id)
        .unwrap_or_default()
        .into_iter()
        .filter(|obs| obs.get("type").and_then(Value::as_str) == Some("commandRan"))
        .collect::<Vec<_>>();
    let command_evidence = command_records
        .iter()
        .skip(
            command_records
                .len()
                .saturating_sub(MAX_COMMAND_EVIDENCE_RECORDS),
        )
        .map(|obs| {
            json!({
                "command": obs.get("command").cloned().unwrap_or(Value::Null),
                "cwd": obs.get("cwd").cloned().unwrap_or(Value::Null),
                "exitCode": obs.get("exitCode").cloned().unwrap_or(Value::Null),
                "status": obs.get("status").cloned().unwrap_or(Value::Null),
                "stdoutSummary": obs.get("stdoutSummary").cloned().unwrap_or(Value::Null),
                "stderrSummary": obs.get("stderrSummary").cloned().unwrap_or(Value::Null),
                "timestamp": obs.get("timestamp").cloned().unwrap_or(Value::Null),
            })
        })
        .collect::<Vec<_>>();
    let mut payload = json!({
        "taskId": task.task_id,
        "parentTaskId": parent_task_id(task),
        "taskDescription": task.description,
        "completionCriteria": task.completion_criteria,
        // Structured rubric from the planner: must-have / must-not-have /
        // quality bar / acceptance rubric. When present, judge against it —
        // the prose summary alone under-specifies acceptance.
        "completionCriteriaDetail": task.agentic.as_ref().and_then(|m| m.completion_criteria_detail.as_ref()),
        "expectedDeliverables": task.agentic.as_ref().map(|m| &m.expected_deliverables),
        "sanitizedEvidenceSummary": packet.readiness_report.evidence_summary,
        "readinessReport": packet.readiness_report,
        "derivedEvidence": packet.evidence,
        // Raw execution records (capped): command, exit code, output summary.
        "commandEvidence": command_evidence,
        "attemptLedger": task.agentic.as_ref().map(|m| &m.attempt_ledger),
        "priorRejectionHistory": task.rejection_history,
        "workerSummary": task.agent_summary,
        "verdictContract": {
            "decision": ["accept", "reject", "accept_partial", "abandon"],
            "blockerType": ["quality_defect", "missing_input", "tool_limitation", "dependency_missing", "scope_mismatch"],
            "rejectionClass": [
                "missing_artifact",
                "wrong_format",
                "incomplete_evidence",
                "insufficient_scope",
                "tool_failure",
                "permission_blocked",
                "dependency_unavailable",
                "semantic_mismatch",
                "acceptable_substitution"
            ],
            "targetedFiles": "artifact/source paths touched by the correction delta",
            "requiredAction": "canonical verb phrase for the delta fingerprint",
            "correctionPacket": {
                "status": ["revise", "accepted", "escalate"],
                "severity": ["format_only", "minor", "major", "blocking"],
                "acceptedWork": ["substantive work the next worker must preserve"],
                "requiredDelta": ["bounded changes the next worker must make"],
                "doNotRedo": ["work the next worker must not repeat"],
                "nextWorkerInstruction": "single focused instruction for the next attempt"
            },
            "required": ["decision", "summary"],
            "rejectRequiresBlockerType": true,
            "rejectRequiresCorrectionPacket": true
        }
    });
    sanitize_json_value(&mut payload);
    let payload = serde_json::to_string_pretty(&payload).map_err(|error| {
        CommandError::SerializationFailed(format!("serialize reviewer packet: {error}"))
    })?;
    Ok(vec![
        json!({
            "role": "system",
            "content": format!(
                "{}\n\nReturn a single JSON object matching the verdict contract. Do not repair, rewrite, or execute worker output.",
                soul_prompt.trim()
            ),
        }),
        json!({
            "role": "user",
            "content": format!("Review this delegated subtask. The readiness report included is advisory output from an automated scanner and can be wrong — verify any claim you rely on with your own read tools. The commandEvidence array holds the actual execution records (command, exit code, output); use read_task_observations to inspect the task's full observation log when you need more than the packet carries. Your walk of the completion criteria decides the verdict.\n\n{payload}"),
        }),
    ])
}

pub(crate) fn parse_reviewer_verdict_json(content: &str) -> CommandResult<ReviewerVerdict> {
    let trimmed = content.trim();
    let json_text = if trimmed.starts_with("```") && trimmed.ends_with("```") {
        trimmed
            .trim_start_matches("```json")
            .trim_start_matches("```")
            .trim_end_matches("```")
            .trim()
    } else {
        trimmed
    };
    serde_json::from_str::<ReviewerVerdict>(json_text).map_err(|error| {
        CommandError::SubAgentFailed(format!("parse reviewer verdict JSON: {error}"))
    })
}

fn record_acceptance(task: &mut TaskBoardTask, summary: &str, partial: bool) {
    let task_id = task.task_id.clone();
    let sanitized_summary = sanitize_content(summary);
    let coordination_only = task
        .agentic
        .as_ref()
        .and_then(|metadata| metadata.resolved_inputs.as_ref())
        .is_some_and(|inputs| !inputs.artifact_write);
    let declared = task
        .agentic
        .as_ref()
        .map(|metadata| metadata.expected_deliverables.clone())
        .unwrap_or_default();
    let accepted_at = now();
    let metadata = ensure_metadata(task);
    let mut recorded = false;
    for deliverable in declared {
        if coordination_only && deliverable.path.trim().is_empty() {
            continue;
        }
        metadata.deliverables.push(DeliverableRecord {
            id: deliverable.id,
            task_id: task_id.clone(),
            kind: deliverable.kind,
            path: deliverable.path,
            summary: sanitized_summary.clone(),
            accepted_at: accepted_at.clone(),
        });
        recorded = true;
    }
    if !recorded && coordination_only {
        metadata.deliverables.push(DeliverableRecord {
            id: if partial { "partial-result" } else { "result" }.to_string(),
            task_id,
            kind: ExpectedDeliverableKind::InlineSummary,
            path: String::new(),
            summary: sanitized_summary,
            accepted_at,
        });
    }
}

fn quality_retry_constraints(verdict: &ReviewerVerdict, attempt: u32) -> RetryConstraints {
    if let Some(packet) = &verdict.correction_packet {
        return RetryConstraints {
            attempt,
            scope: verdict.scope.clone().or(Some(RetryScope::LogicOnly)),
            preserve: packet.accepted_work.clone(),
            change_only: packet.required_delta.clone(),
            forbidden: packet.do_not_redo.clone(),
            required_tools: if verdict.scope == Some(RetryScope::TransportOnly) {
                vec!["write_file_chunked".to_string()]
            } else {
                Vec::new()
            },
            reason: if packet.next_worker_instruction.trim().is_empty() {
                verdict.summary.clone()
            } else {
                packet.next_worker_instruction.clone()
            },
        };
    }
    let mut retry = RetryConstraints {
        attempt,
        scope: verdict.scope.clone().or(Some(RetryScope::LogicOnly)),
        preserve: if verdict.preserve.is_empty() {
            vec![
                "prior attempt history".to_string(),
                "usable evidence".to_string(),
            ]
        } else {
            verdict.preserve.clone()
        },
        change_only: if verdict.change_only.is_empty() {
            vec!["reviewer rejected scope".to_string()]
        } else {
            verdict.change_only.clone()
        },
        forbidden: if verdict.forbidden.is_empty() {
            vec!["unrelated task scope".to_string()]
        } else {
            verdict.forbidden.clone()
        },
        required_tools: Vec::new(),
        reason: verdict.summary.clone(),
    };
    if retry.scope == Some(RetryScope::TransportOnly) {
        retry.required_tools.push("write_file_chunked".to_string());
        retry
            .forbidden
            .push("repeat failed single-call write_file transport".to_string());
    }
    retry
}

pub(crate) fn apply_reviewer_verdict_to_tasks(
    tasks: &mut [TaskBoardTask],
    task_id: &str,
    verdict: ReviewerVerdict,
    evidence_fingerprint: &str,
    readiness_report: &VerifierReport,
    evidence: &DerivedEvidence,
) -> CommandResult<ReviewRouteOutcome> {
    let index = tasks
        .iter()
        .position(|candidate| candidate.task_id == task_id)
        .ok_or_else(|| CommandError::SubAgentFailed(format!("task not found: {task_id}")))?;
    let verdict = normalize_reviewer_verdict(verdict, readiness_report, evidence)?;
    let previous_rejections = reviewer_rejection_count(&tasks[index]);
    let previous_delta_fingerprint = last_reviewer_delta_fingerprint(&tasks[index]);
    let current_delta_fingerprint = delta_fingerprint(&verdict);
    // D4: captured BEFORE the fingerprint/ledger writes below — the
    // paraphrase-proof escalation guard compares against the PREVIOUS review.
    let previous_evidence_fingerprint = tasks[index].last_evidence_fingerprint.clone();
    let previous_rejection_class = last_reviewer_rejection_class(&tasks[index]);
    let mut events = Vec::new();

    {
        let task = &mut tasks[index];
        task.review_retry = None;
        task.last_evidence_fingerprint = Some(evidence_fingerprint.to_string());
        push_reviewer_ledger(task, &verdict);
    }

    match verdict.decision {
        ReviewerDecision::Accept => {
            {
                let task = &mut tasks[index];
                record_acceptance(task, &verdict.summary, false);
                task.error = None;
                task.blocker_type = None;
                let lane = lane_record(task, AgentLaneStatus::Completed, true);
                ensure_metadata(task).lane_state = Some(lane);
                transition_task_status(
                    task,
                    TaskStatus::Completed,
                    Some(REVIEWER_SOUL.to_string()),
                );
            }
            events.push(event(
                ReviewerLaneEventType::DeliverableAccepted,
                json!({ "taskId": task_id, "actor": REVIEWER_SOUL }),
            ));
            events.push(event(
                ReviewerLaneEventType::TaskCompleted,
                json!({ "taskId": task_id, "actor": REVIEWER_SOUL }),
            ));
            let resumed = resume_tasks_waiting_on_prerequisite(tasks, task_id)?;
            for resumed_task_id in resumed {
                let parent_task_id = tasks
                    .iter()
                    .find(|task| task.task_id == resumed_task_id)
                    .and_then(parent_task_id);
                events.push(event(
                    ReviewerLaneEventType::TaskResumedAfterPrerequisite,
                    json!({
                        "taskId": resumed_task_id,
                        "prerequisiteTaskId": task_id,
                        "parentTaskId": parent_task_id,
                    }),
                ));
            }
            Ok(ReviewRouteOutcome {
                action: ReviewRouteAction::Accepted,
                task: tasks[index].clone(),
                events,
            })
        }
        ReviewerDecision::Reject => {
            let blocker_type = verdict.blocker_type.ok_or_else(|| {
                CommandError::SubAgentFailed("normalized rejection lacks blocker type".to_string())
            })?;
            {
                let task = &mut tasks[index];
                task.blocker_type = Some(blocker_type);
                task.error = Some(verdict.summary.clone());
                let lane = lane_record(task, AgentLaneStatus::FailedReview, false);
                ensure_metadata(task).lane_state = Some(lane);
            }
            events.push(event(
                ReviewerLaneEventType::ReviewerBlockerClassified,
                json!({
                    "taskId": task_id,
                    "parentTaskId": parent_task_id(&tasks[index]),
                    "blockerType": blocker_type_str(blocker_type),
                    "decision": "reject",
                    "retryCount": previous_rejections,
                    "reason": verdict.summary,
                }),
            ));

            if !rejection_class_retries_worker(verdict.rejection_class.as_ref()) {
                transition_task_status(
                    &mut tasks[index],
                    TaskStatus::FailedPendingReview,
                    Some(REVIEWER_SOUL.to_string()),
                );
                events.push(event(
                    ReviewerLaneEventType::DeliverableRejected,
                    json!({
                        "taskId": task_id,
                        "actor": REVIEWER_SOUL,
                        "blockerType": blocker_type_str(blocker_type),
                    }),
                ));
                events.push(event(
                    ReviewerLaneEventType::SubtaskFailureDecision,
                    json!({
                        "taskId": task_id,
                        "decision": "failure_lane",
                        "blockerType": blocker_type_str(blocker_type),
                        "reason": tasks[index].error,
                    }),
                ));
                return Ok(ReviewRouteOutcome {
                    action: ReviewRouteAction::EscalatedFailureLane,
                    task: tasks[index].clone(),
                    events,
                });
            }

            if previous_delta_fingerprint
                .as_deref()
                .zip(current_delta_fingerprint.as_deref())
                .is_some_and(|(previous, current)| previous == current)
            {
                transition_task_status(
                    &mut tasks[index],
                    TaskStatus::FailedPendingReview,
                    Some(REVIEWER_SOUL.to_string()),
                );
                let reason = "same correction delta repeated; escalating to CAVEMAN";
                tasks[index].reviewer_notes = Some(reason.to_string());
                events.push(event(
                    ReviewerLaneEventType::RetryPreventedNoNewEvidence,
                    json!({
                        "taskId": task_id,
                        "parentTaskId": parent_task_id(&tasks[index]),
                        "blockerType": blocker_type_str(blocker_type),
                        "decision": "retry_prevented",
                        "retryCount": previous_rejections,
                        "deltaFingerprint": current_delta_fingerprint,
                        "reason": reason,
                    }),
                ));
                return Ok(ReviewRouteOutcome {
                    action: ReviewRouteAction::EscalatedFailureLane,
                    task: tasks[index].clone(),
                    events,
                });
            }

            // D4: paraphrase-proof escalation. The delta fingerprint hashes the
            // reviewer's PROSE (requiredAction), which an LLM rewords freely —
            // so a stuck review can burn every attempt without ever tripping
            // the guard above. When the underlying EVIDENCE is unchanged and
            // the rejection class is unchanged, the situation is identical no
            // matter how the correction was phrased: escalate.
            let same_evidence = previous_evidence_fingerprint.as_deref()
                == Some(evidence_fingerprint)
                && previous_evidence_fingerprint.is_some();
            let same_class = previous_rejection_class.is_some()
                && previous_rejection_class == verdict.rejection_class;
            if same_evidence && same_class {
                transition_task_status(
                    &mut tasks[index],
                    TaskStatus::FailedPendingReview,
                    Some(REVIEWER_SOUL.to_string()),
                );
                let reason =
                    "evidence and rejection class unchanged since previous review; escalating to CAVEMAN";
                tasks[index].reviewer_notes = Some(reason.to_string());
                events.push(event(
                    ReviewerLaneEventType::RetryPreventedNoNewEvidence,
                    json!({
                        "taskId": task_id,
                        "parentTaskId": parent_task_id(&tasks[index]),
                        "blockerType": blocker_type_str(blocker_type),
                        "decision": "retry_prevented",
                        "retryCount": previous_rejections,
                        "evidenceFingerprint": evidence_fingerprint,
                        "reason": reason,
                    }),
                ));
                return Ok(ReviewRouteOutcome {
                    action: ReviewRouteAction::EscalatedFailureLane,
                    task: tasks[index].clone(),
                    events,
                });
            }

            if previous_rejections >= MAX_REVIEW_ATTEMPTS {
                // Spec I1: the lane's budget is spent — this is the user's
                // turn, not another lap through the automated failure lane.
                transition_task_status(
                    &mut tasks[index],
                    TaskStatus::AwaitingUserReview,
                    Some(REVIEWER_SOUL.to_string()),
                );
                let reason =
                    format!("review rejection cap reached after {MAX_REVIEW_ATTEMPTS} attempts");
                tasks[index].reviewer_notes = Some(reason.clone());
                events.push(event(
                    ReviewerLaneEventType::SubtaskFailureDecision,
                    json!({
                        "taskId": task_id,
                        "parentTaskId": parent_task_id(&tasks[index]),
                        "blockerType": blocker_type_str(blocker_type),
                        "decision": "review_cap_reached",
                        "retryCount": previous_rejections,
                        "reason": reason,
                    }),
                ));
                return Ok(ReviewRouteOutcome {
                    action: ReviewRouteAction::ReviewCapReached,
                    task: tasks[index].clone(),
                    events,
                });
            }

            let retry = quality_retry_constraints(&verdict, previous_rejections + 1);
            ensure_metadata(&mut tasks[index]).retry_constraints = Some(retry.clone());
            set_last_ledger_retry(&mut tasks[index], retry);
            transition_task_status(
                &mut tasks[index],
                TaskStatus::Queued,
                Some(REVIEWER_SOUL.to_string()),
            );
            events.push(event(
                ReviewerLaneEventType::DeliverableRejected,
                json!({
                    "taskId": task_id,
                    "actor": REVIEWER_SOUL,
                    "blockerType": blocker_type_str(blocker_type),
                }),
            ));
            events.push(event(
                ReviewerLaneEventType::TaskRequeuedForRework,
                json!({
                    "taskId": task_id,
                    "parentTaskId": parent_task_id(&tasks[index]),
                    "blockerType": blocker_type_str(blocker_type),
                    "decision": "retry",
                    "retryCount": previous_rejections + 1,
                    "reason": tasks[index].error,
                }),
            ));
            Ok(ReviewRouteOutcome {
                action: ReviewRouteAction::QueuedRetry,
                task: tasks[index].clone(),
                events,
            })
        }
        ReviewerDecision::AcceptPartial => {
            {
                let task = &mut tasks[index];
                task.blocker_type = verdict.blocker_type;
                task.reviewer_notes = Some(format!("partial acceptance: {}", verdict.summary));
                record_acceptance(task, &format!("PARTIAL: {}", verdict.summary), true);
                task.error = None;
                task.blocker_type = None;
                let lane = lane_record(task, AgentLaneStatus::Completed, true);
                ensure_metadata(task).lane_state = Some(lane);
                transition_task_status(
                    task,
                    TaskStatus::Completed,
                    Some(REVIEWER_SOUL.to_string()),
                );
            }
            events.push(event(
                ReviewerLaneEventType::DeliverableAccepted,
                json!({ "taskId": task_id, "actor": REVIEWER_SOUL, "decision": "accept_partial" }),
            ));
            events.push(event(
                ReviewerLaneEventType::TaskCompleted,
                json!({ "taskId": task_id, "actor": REVIEWER_SOUL, "decision": "accept_partial" }),
            ));
            Ok(ReviewRouteOutcome {
                action: ReviewRouteAction::AcceptedPartial,
                task: tasks[index].clone(),
                events,
            })
        }
        ReviewerDecision::Abandon => {
            {
                let task = &mut tasks[index];
                task.blocker_type = verdict.blocker_type;
                task.error = Some(verdict.summary.clone());
                task.reviewer_notes = Some(format!("abandoned: {}", verdict.summary));
                let lane = lane_record(task, AgentLaneStatus::FailedReview, true);
                ensure_metadata(task).lane_state = Some(lane);
                transition_task_status(task, TaskStatus::Failed, Some(REVIEWER_SOUL.to_string()));
            }
            events.push(event(
                ReviewerLaneEventType::TaskFailed,
                json!({ "taskId": task_id, "actor": REVIEWER_SOUL, "decision": "abandon", "reason": tasks[index].error }),
            ));
            Ok(ReviewRouteOutcome {
                action: ReviewRouteAction::Abandoned,
                task: tasks[index].clone(),
                events,
            })
        }
    }
}

#[allow(dead_code)]
pub(crate) fn apply_failure_lane_decision_to_tasks(
    tasks: &mut Vec<TaskBoardTask>,
    task_id: &str,
    decision: FailureLaneDecision,
) -> CommandResult<FailureLaneOutcome> {
    let index = tasks
        .iter()
        .position(|candidate| candidate.task_id == task_id)
        .ok_or_else(|| CommandError::SubAgentFailed(format!("task not found: {task_id}")))?;
    let mut events = Vec::new();
    let reason = sanitize_content(decision.reason.trim());
    let reason = if reason.is_empty() {
        "failure lane decision".to_string()
    } else {
        reason
    };

    match decision.decision {
        FailureLaneDecisionKind::Retry => {
            let blocker_type = decision.blocker_type.unwrap_or(BlockerType::QualityDefect);
            if !matches!(
                blocker_type,
                BlockerType::QualityDefect | BlockerType::ScopeMismatch
            ) {
                return Err(CommandError::SubAgentFailed(format!(
                    "failure lane retry not allowed for blocker {}",
                    blocker_type_str(blocker_type)
                )));
            }
            let retry = RetryConstraints {
                attempt: reviewer_rejection_count(&tasks[index]).saturating_add(1),
                scope: Some(RetryScope::LogicOnly),
                preserve: vec![
                    "prior attempt history".to_string(),
                    "usable evidence".to_string(),
                ],
                change_only: vec!["failure-lane scoped work".to_string()],
                forbidden: vec!["restart from scratch without guidance".to_string()],
                required_tools: Vec::new(),
                reason: reason.clone(),
            };
            ensure_metadata(&mut tasks[index]).retry_constraints = Some(retry.clone());
            ensure_metadata(&mut tasks[index])
                .attempt_ledger
                .push(AttemptLedgerEntry {
                    at: now(),
                    actor: FAILURE_LANE_ACTOR.to_string(),
                    decision: "retry".to_string(),
                    summary: reason.clone(),
                    model_called: false,
                    retry_constraints: Some(retry),
                    correction_packet: None,
                    rejection_class: None,
                    targeted_files: Vec::new(),
                    required_action: None,
                    delta_fingerprint: None,
                });
            tasks[index].blocker_type = Some(blocker_type);
            transition_task_status(
                &mut tasks[index],
                TaskStatus::Queued,
                Some(FAILURE_LANE_ACTOR.to_string()),
            );
            events.push(event(
                ReviewerLaneEventType::SubtaskFailureDecision,
                json!({
                    "taskId": task_id,
                    "parentTaskId": parent_task_id(&tasks[index]),
                    "blockerType": blocker_type_str(blocker_type),
                    "decision": "retry",
                    "retryCount": reviewer_rejection_count(&tasks[index]),
                    "reason": reason,
                }),
            ));
            Ok(FailureLaneOutcome {
                action: FailureLaneAction::Retried,
                task: tasks[index].clone(),
                events,
            })
        }
        FailureLaneDecisionKind::AcceptPartial => {
            tasks[index].reviewer_notes = Some(format!("partial acceptance: {reason}"));
            record_acceptance(&mut tasks[index], &format!("PARTIAL: {reason}"), true);
            transition_task_status(
                &mut tasks[index],
                TaskStatus::Completed,
                Some(FAILURE_LANE_ACTOR.to_string()),
            );
            // Prerequisite completion has one invariant regardless of which
            // acceptance lane completed it. The normal REVIEWER accept route
            // already resumes dependants; failure-lane partial acceptance must
            // do the same or it leaves a completed prerequisite pointing at a
            // permanently parked task.
            let resumed = resume_tasks_waiting_on_prerequisite(tasks, task_id)?;
            for resumed_task_id in resumed {
                let resumed_parent_id = tasks
                    .iter()
                    .find(|task| task.task_id == resumed_task_id)
                    .and_then(parent_task_id);
                events.push(event(
                    ReviewerLaneEventType::TaskResumedAfterPrerequisite,
                    json!({
                        "taskId": resumed_task_id,
                        "prerequisiteTaskId": task_id,
                        "parentTaskId": resumed_parent_id,
                    }),
                ));
            }
            // D4: the unmet portion becomes a visible queued task instead of
            // evaporating into reviewer_notes prose nothing consumes.
            let mut remainder_task_id = None;
            if let Some(remainder) = decision.remainder.as_ref() {
                if !remainder.title.trim().is_empty() {
                    let id = format!("task-remainder-{}", Uuid::new_v4());
                    let remainder_record = remainder_task(&id, task_id, remainder);
                    tasks.push(remainder_record);
                    remainder_task_id = Some(id);
                }
            }
            events.push(event(
                ReviewerLaneEventType::SubtaskFailureDecision,
                json!({
                    "taskId": task_id,
                    "parentTaskId": parent_task_id(&tasks[index]),
                    "decision": "accept_partial",
                    "remainderTaskId": remainder_task_id,
                    "reason": reason,
                }),
            ));
            Ok(FailureLaneOutcome {
                action: FailureLaneAction::AcceptedPartial,
                task: tasks[index].clone(),
                events,
            })
        }
        FailureLaneDecisionKind::Abandon => {
            tasks[index].error = Some(reason.clone());
            tasks[index].reviewer_notes = Some(format!("abandoned: {reason}"));
            transition_task_status(
                &mut tasks[index],
                TaskStatus::Failed,
                Some(FAILURE_LANE_ACTOR.to_string()),
            );
            events.push(event(
                ReviewerLaneEventType::SubtaskFailureDecision,
                json!({
                    "taskId": task_id,
                    "parentTaskId": parent_task_id(&tasks[index]),
                    "decision": "abandon",
                    "reason": reason,
                }),
            ));
            Ok(FailureLaneOutcome {
                action: FailureLaneAction::Abandoned,
                task: tasks[index].clone(),
                events,
            })
        }
        FailureLaneDecisionKind::InsertPrerequisite => {
            let request = decision.prerequisite.ok_or_else(|| {
                CommandError::SubAgentFailed(
                    "insert_prerequisite requires prerequisite request".to_string(),
                )
            })?;
            let blocked_meta = tasks[index].agentic.clone().unwrap_or_default();
            // D1: depth cap. Prereq-of-prereq chains stop here; the rejected
            // decision leaves the task for the user (out-of-band terminal).
            if blocked_meta.prerequisite_depth >= MAX_PREREQUISITE_DEPTH {
                return Err(CommandError::SubAgentFailed(format!(
                    "prerequisite depth cap reached ({MAX_PREREQUISITE_DEPTH}); awaiting user decision"
                )));
            }
            // D2: dedup. A prerequisite whose success criteria are the blocked
            // task's own criteria restated would re-run the same impossible
            // demand under a new task id.
            let request_fingerprint = criteria_fingerprint(&request.success_criteria.join("\n"));
            let blocked_fingerprint =
                criteria_fingerprint(tasks[index].completion_criteria.as_deref().unwrap_or(""));
            if !request.success_criteria.is_empty() && request_fingerprint == blocked_fingerprint {
                return Err(CommandError::SubAgentFailed(
                    "prerequisite restates the blocked task's own criteria; awaiting user decision"
                        .to_string(),
                ));
            }
            let prerequisite_id = format!("task-prereq-{}", Uuid::new_v4());
            let prerequisite = prerequisite_task(&prerequisite_id, &request, &blocked_meta);
            tasks[index].waiting_for_prerequisite = Some(prerequisite_id.clone());
            tasks[index].blocker_type = decision.blocker_type;
            tasks[index].reviewer_notes = Some(format!(
                "waiting for prerequisite {prerequisite_id}: {reason}"
            ));
            ensure_metadata(&mut tasks[index])
                .attempt_ledger
                .push(AttemptLedgerEntry {
                    at: now(),
                    actor: FAILURE_LANE_ACTOR.to_string(),
                    decision: "insert_prerequisite".to_string(),
                    summary: reason.clone(),
                    model_called: false,
                    retry_constraints: None,
                    correction_packet: None,
                    rejection_class: None,
                    targeted_files: Vec::new(),
                    required_action: None,
                    delta_fingerprint: None,
                });
            transition_task_status(
                &mut tasks[index],
                TaskStatus::FailedPendingReview,
                Some(FAILURE_LANE_ACTOR.to_string()),
            );
            if let (Some(parent_id), Some(phase_id)) = (
                blocked_meta.parent_task_id.as_deref(),
                blocked_meta.phase_id.as_deref(),
            ) {
                if let Some(parent) = tasks
                    .iter_mut()
                    .find(|candidate| candidate.task_id == parent_id)
                {
                    crate::task_board::phase_roster_add(parent, phase_id, &prerequisite_id);
                }
            }
            tasks.push(prerequisite);
            events.push(event(
                ReviewerLaneEventType::PrerequisiteInserted,
                json!({
                    "blockedTaskId": task_id,
                    "prerequisiteTaskId": prerequisite_id,
                    "parentTaskId": blocked_meta.parent_task_id,
                    "blockerType": decision.blocker_type.map(blocker_type_str),
                    "decision": "insert_prerequisite",
                    "retryCount": reviewer_rejection_count(&tasks[index]),
                    "reason": reason,
                }),
            ));
            Ok(FailureLaneOutcome {
                action: FailureLaneAction::PrerequisiteInserted {
                    prerequisite_task_id: prerequisite_id,
                },
                task: tasks[index].clone(),
                events,
            })
        }
    }
}

/// Normalized fingerprint of criteria text for the D2 dedup guard.
fn criteria_fingerprint(text: &str) -> String {
    let normalized = text
        .to_ascii_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut hasher = Sha256::new();
    hasher.update(normalized.as_bytes());
    format!("{:x}", hasher.finalize())
}

/// Derive the worker soul + toolset for a spawned task from its declared
/// evidence kinds (spec D3/G3). Legacy requests with no kinds derive as
/// read-only research (the historical default), but the derivation is a
/// matrix lookup either way — never a hardcoded assignment.
fn derive_spawned_task_soul(kinds: &[crate::agentic_types::EvidenceKind]) -> (String, Vec<String>) {
    let derived = if kinds.is_empty() {
        None
    } else {
        crate::soul_capability_matrix::soul_for_evidence_kinds(kinds)
    };
    let soul = derived.unwrap_or("RESEARCH").to_string();
    let tools = crate::sub_agents::scoped_tools_for_soul(&soul);
    (soul, tools)
}

#[allow(dead_code)]
fn prerequisite_task(
    task_id: &str,
    request: &PrerequisiteTaskRequest,
    blocked_meta: &AgenticTaskMetadata,
) -> TaskBoardTask {
    let evidence_description = if request.required_evidence.is_empty() {
        request.reason.clone()
    } else {
        request.required_evidence.join("; ")
    };
    // D3: the soul is derived from the declared evidence kinds against the
    // capability matrix — the prerequisite is possible-by-construction. The
    // old factory hardcoded RESEARCH + read-only tools, which made every
    // shell/browser-demanding prerequisite impossible from birth.
    let (soul, scoped_tools) = derive_spawned_task_soul(&request.evidence_kinds);
    // D1 (evidence-pipeline spec): the prerequisite gets MINIMAL FRESH inputs,
    // never a clone of the blocked task's. Inheriting the parent's
    // source_inputs made the evidence extractor demand re-reads of files
    // irrelevant to the prerequisite, and inheriting artifact_write:false put
    // command-capable prereqs in the coordination-only carve-out. Only the
    // output_root carries over (a path context, not an obligation); the
    // write grant is derived from the spawned soul's own capability.
    let prerequisite_inputs = blocked_meta.resolved_inputs.as_ref().map(|parent_inputs| {
        let soul_capability = crate::soul_capability_matrix::soul_capability(&soul);
        crate::agentic_types::ResolvedTaskInputs {
            source_inputs: Vec::new(),
            output_root: parent_inputs.output_root.clone(),
            dependency_inputs: Vec::new(),
            write_scope: Default::default(),
            source_root_write: soul_capability
                .map(|capability| capability.source_root_write)
                .unwrap_or(false),
            artifact_write: soul_capability
                .map(|capability| !capability.artifact_write_tools.is_empty())
                .unwrap_or(false),
        }
    });
    let kind_for_check = |index: usize| {
        request
            .evidence_kinds
            .get(index)
            .copied()
            .unwrap_or_default()
    };
    TaskBoardTask {
        id: task_id.to_string(),
        task_id: task_id.to_string(),
        description: request.prerequisite_title.clone(),
        status: TaskStatus::Queued,
        created: now(),
        source: "failure-lane-prerequisite".to_string(),
        host_message_id: None,
        locked_at: None,
        assigned_agent: Some(soul.clone()),
        priority: None,
        error: None,
        task_type: Some("agentic_subtask".to_string()),
        intake_status: None,
        activation_policy: None,
        completion_criteria: Some(request.success_criteria.join("\n")),
        context_injections: vec![format!(
            "Prerequisite for {}: {}",
            request.blocked_task_id, request.reason
        )],
        has_unread_activity: None,
        agent_summary: None,
        reviewer_notes: None,
        rejection_history: Vec::new(),
        phase_registry: None,
        agentic: Some(AgenticTaskMetadata {
            parent_task_id: blocked_meta.parent_task_id.clone(),
            phase_id: blocked_meta.phase_id.clone(),
            soul_id: Some(soul),
            executable: Some(true),
            resolved_inputs: prerequisite_inputs,
            // Contracts describe the BLOCKED task's dependency obligations,
            // not the prerequisite's — never inherited (spec D1).
            dependency_contracts: Vec::new(),
            expected_deliverables: vec![ExpectedDeliverable {
                id: "prerequisite-evidence".to_string(),
                kind: ExpectedDeliverableKind::InlineSummary,
                path: String::new(),
                description: evidence_description,
            }],
            evidence_checks: request
                .required_evidence
                .iter()
                .enumerate()
                .map(|(index, evidence)| EvidenceCheck {
                    id: format!("prerequisite-{}", evidence.replace(' ', "-")),
                    description: evidence.clone(),
                    severity: EvidenceSeverity::ReviewNote,
                    satisfied: false,
                    kind: kind_for_check(index),
                })
                .collect(),
            scoped_tools,
            // The success criteria come from the reviewer's prerequisite
            // request — CAVEMAN-authority — so the delegation gate passes.
            completion_criteria_source: Some("CAVEMAN".to_string()),
            prerequisite_depth: blocked_meta.prerequisite_depth.saturating_add(1),
            ..AgenticTaskMetadata::default()
        }),
        state_history: Vec::new(),
        waiting_for_prerequisite: None,
        last_evidence_fingerprint: None,
        blocker_type: None,
        review_retry: None,
    }
}

/// D4: materialize the unmet half of a partially-accepted task as a queued,
/// unbound board task the user can run, edit, or delete. Never auto-run.
fn remainder_task(
    task_id: &str,
    accepted_task_id: &str,
    remainder: &RemainderRequest,
) -> TaskBoardTask {
    let (soul, scoped_tools) = derive_spawned_task_soul(&remainder.evidence_kinds);
    TaskBoardTask {
        id: task_id.to_string(),
        task_id: task_id.to_string(),
        description: remainder.title.clone(),
        status: TaskStatus::Queued,
        created: now(),
        source: "accept-partial-remainder".to_string(),
        host_message_id: None,
        locked_at: None,
        assigned_agent: None,
        priority: None,
        error: None,
        task_type: None,
        intake_status: Some(crate::task_board::TaskIntakeStatus::Needed),
        activation_policy: Some(crate::task_board::ActivationPolicy::ResumeWhenFree),
        completion_criteria: if remainder.success_criteria.is_empty() {
            None
        } else {
            Some(remainder.success_criteria.join("\n"))
        },
        context_injections: vec![format!(
            "Remainder of partially-accepted task {accepted_task_id}: this portion was not completed and was split off for a separate run."
        )],
        has_unread_activity: Some(true),
        agent_summary: None,
        reviewer_notes: None,
        rejection_history: Vec::new(),
        phase_registry: None,
        agentic: Some(AgenticTaskMetadata {
            derived_from_task_id: Some(accepted_task_id.to_string()),
            soul_id: Some(soul),
            scoped_tools,
            prerequisite_depth: 0,
            ..AgenticTaskMetadata::default()
        }),
        state_history: Vec::new(),
        waiting_for_prerequisite: None,
        last_evidence_fingerprint: None,
        blocker_type: None,
        review_retry: None,
    }
}

pub(crate) fn resume_tasks_waiting_on_prerequisite(
    tasks: &mut [TaskBoardTask],
    prerequisite_task_id: &str,
) -> CommandResult<Vec<String>> {
    let prerequisite = tasks
        .iter()
        .find(|task| task.task_id == prerequisite_task_id)
        .cloned()
        .ok_or_else(|| {
            CommandError::SubAgentFailed(format!(
                "prerequisite task not found: {prerequisite_task_id}"
            ))
        })?;
    if prerequisite.status != TaskStatus::Completed {
        return Ok(Vec::new());
    }
    let deliverables = prerequisite
        .agentic
        .as_ref()
        .map(|metadata| metadata.deliverables.clone())
        .unwrap_or_default();
    let mut resumed = Vec::new();
    for task in tasks.iter_mut() {
        if task.waiting_for_prerequisite.as_deref() != Some(prerequisite_task_id) {
            continue;
        }
        task.waiting_for_prerequisite = None;
        task.review_retry = None;
        task.error = None;
        task.context_injections.push(format!(
            "Accepted prerequisite {prerequisite_task_id}: {}",
            deliverables
                .iter()
                .map(|deliverable| deliverable.summary.as_str())
                .collect::<Vec<_>>()
                .join("; ")
        ));
        if let Some(metadata) = task.agentic.as_mut() {
            for deliverable in &deliverables {
                metadata.deliverables.push(DeliverableRecord {
                    id: format!("prerequisite:{}", deliverable.id),
                    task_id: task.task_id.clone(),
                    kind: deliverable.kind.clone(),
                    path: deliverable.path.clone(),
                    summary: deliverable.summary.clone(),
                    accepted_at: now(),
                });
            }
            metadata.attempt_ledger.push(AttemptLedgerEntry {
                at: now(),
                actor: FAILURE_LANE_ACTOR.to_string(),
                decision: "resume_after_prerequisite".to_string(),
                summary: format!("resumed after prerequisite {prerequisite_task_id}"),
                model_called: false,
                retry_constraints: metadata.retry_constraints.clone(),
                correction_packet: None,
                rejection_class: None,
                targeted_files: Vec::new(),
                required_action: None,
                delta_fingerprint: None,
            });
        }
        transition_task_status(
            task,
            TaskStatus::Queued,
            Some(FAILURE_LANE_ACTOR.to_string()),
        );
        resumed.push(task.task_id.clone());
    }
    Ok(resumed)
}

pub(crate) fn classify_reviewer_inference_failure(message: &str) -> InferenceFailureClass {
    let lower = message.to_ascii_lowercase();
    if lower.contains("no model loaded")
        || lower.contains("model not loaded")
        || lower.contains("call load_model")
    {
        InferenceFailureClass::LocalModelUnavailable
    } else if lower.contains("429")
        || lower.contains("rate limit")
        || lower.contains("too many requests")
    {
        InferenceFailureClass::RateLimit
    } else if lower.contains("401")
        || lower.contains("403")
        || lower.contains("unauthorized")
        || lower.contains("forbidden")
        || lower.contains("authentication")
    {
        InferenceFailureClass::AuthenticationFailure
    } else if lower.contains("missing provider")
        || lower.contains("missing token")
        || lower.contains("missing endpoint")
        || lower.contains("provider config")
    {
        InferenceFailureClass::PermanentConfigurationError
    } else if lower.contains("und_err_headers_timeout")
        || lower.contains("econnreset")
        || lower.contains("etimedout")
        || lower.contains("timeout")
        || lower.contains("http 5")
        || lower.contains("status 5")
    {
        InferenceFailureClass::ProviderTransportFailure
    } else {
        InferenceFailureClass::Unknown
    }
}

pub(crate) fn failure_class_str(class: InferenceFailureClass) -> &'static str {
    match class {
        InferenceFailureClass::LocalModelUnavailable => "local_model_unavailable",
        InferenceFailureClass::ProviderTransportFailure => "provider_transport_failure",
        InferenceFailureClass::RateLimit => "rate_limit",
        InferenceFailureClass::AuthenticationFailure => "authentication_failure",
        InferenceFailureClass::PermanentConfigurationError => "permanent_configuration_error",
        InferenceFailureClass::OutputBudgetExhausted => "output_budget_exhausted",
        InferenceFailureClass::ReviewerVerdictParseFailure => {
            "reviewer_verdict_parse_failure"
        }
        InferenceFailureClass::Unknown => "unknown",
    }
}

/// Classify a reviewer run that returned successfully at the transport level
/// but whose output did not parse into a verdict. A `length` finish reason
/// means the model exhausted its output budget before completing the JSON —
/// deterministic for an identical request, so it must not enter the blind
/// transient-retry ladder. Anything else stays `Unknown`.
pub(crate) fn classify_reviewer_parse_failure(
    finish_reason: Option<&str>,
) -> InferenceFailureClass {
    match finish_reason {
        Some("length") => InferenceFailureClass::OutputBudgetExhausted,
        Some("stop") => InferenceFailureClass::ReviewerVerdictParseFailure,
        _ => InferenceFailureClass::Unknown,
    }
}

fn review_retry_delay_ms(retry_count: u32) -> u64 {
    2_u64.saturating_pow(retry_count).saturating_mul(2000)
}

pub(crate) fn apply_reviewer_inference_failure_to_task(
    task: &mut TaskBoardTask,
    class: InferenceFailureClass,
) -> CommandResult<Vec<ReviewerLaneEvent>> {
    let mut events = Vec::new();
    let current_count = task
        .review_retry
        .as_ref()
        .map(|retry| retry.retry_count)
        .unwrap_or(0);
    match class {
        InferenceFailureClass::LocalModelUnavailable => {
            task.review_retry = Some(ReviewRetryState {
                retry_count: current_count,
                next_retry_ts: None,
                failure_class: Some(class),
            });
            task.error = Some("reviewer waiting for modelLoaded".to_string());
        }
        InferenceFailureClass::ProviderTransportFailure
        | InferenceFailureClass::RateLimit
        | InferenceFailureClass::Unknown
        | InferenceFailureClass::ReviewerVerdictParseFailure
        | InferenceFailureClass::OutputBudgetExhausted => {
            // Budget exhaustion is deterministic for an identical request:
            // exactly one retry (which runs with a raised output budget), then
            // the failure lane. Transient classes keep the full retry ladder.
            let class_retry_cap = if class == InferenceFailureClass::OutputBudgetExhausted {
                MAX_OUTPUT_BUDGET_RETRIES
            } else {
                MAX_REVIEW_INFERENCE_RETRIES
            };
            let next_count = current_count.saturating_add(1);
            if next_count > class_retry_cap {
                task.review_retry = Some(ReviewRetryState {
                    retry_count: current_count,
                    next_retry_ts: None,
                    failure_class: Some(class),
                });
                task.error = Some(format!(
                    "review inference retry exhausted: {}",
                    failure_class_str(class)
                ));
                transition_task_status(
                    task,
                    TaskStatus::FailedPendingReview,
                    Some(REVIEWER_SOUL.to_string()),
                );
                events.push(event(
                    ReviewerLaneEventType::ReviewRetryExhausted,
                    json!({
                        "taskId": task.task_id,
                        "parentTaskId": parent_task_id(task),
                        "failureClass": failure_class_str(class),
                        "retryCount": current_count,
                        "decision": "failed_pending_review",
                        "reason": task.error,
                    }),
                ));
            } else {
                let delay_ms = review_retry_delay_ms(next_count);
                let next_retry_ts =
                    (Local::now() + Duration::milliseconds(delay_ms as i64)).to_rfc3339();
                task.review_retry = Some(ReviewRetryState {
                    retry_count: next_count,
                    next_retry_ts: Some(next_retry_ts.clone()),
                    failure_class: Some(class),
                });
                task.error = Some(format!(
                    "review inference retry scheduled: {}",
                    failure_class_str(class)
                ));
                events.push(event(
                    ReviewerLaneEventType::ReviewRetryScheduled,
                    json!({
                        "taskId": task.task_id,
                        "parentTaskId": parent_task_id(task),
                        "failureClass": failure_class_str(class),
                        "retryCount": next_count,
                        "nextRetryTimestamp": next_retry_ts,
                        "decision": "retry",
                        "reason": task.error,
                    }),
                ));
            }
        }
        InferenceFailureClass::AuthenticationFailure
        | InferenceFailureClass::PermanentConfigurationError => {
            task.review_retry = Some(ReviewRetryState {
                retry_count: current_count,
                next_retry_ts: None,
                failure_class: Some(class),
            });
            task.error = Some(format!(
                "review inference terminal failure: {}",
                failure_class_str(class)
            ));
            transition_task_status(
                task,
                TaskStatus::FailedPendingReview,
                Some(REVIEWER_SOUL.to_string()),
            );
        }
    }
    Ok(events)
}

fn emit_reviewer_events(
    app: &tauri::AppHandle,
    paths: &CodeDwellerPaths,
    events: &[ReviewerLaneEvent],
) -> CommandResult<()> {
    for event in events {
        task_board::emit_task_event(
            app,
            paths,
            event.event_type.execution_event_type(),
            event.payload.clone(),
        )?;
    }
    Ok(())
}

pub(crate) fn apply_reviewer_verdict_inner(
    app: &tauri::AppHandle,
    paths: &CodeDwellerPaths,
    task_id: &str,
    attempt_id: &str,
    verdict: ReviewerVerdict,
) -> CommandResult<TaskBoardTask> {
    let store = crate::task_board_store::TaskBoardStore::open(paths)?;
    let task = store
        .get_task(task_id)?
        .ok_or_else(|| CommandError::SubAgentFailed(format!("task not found: {task_id}")))?;
    let packet = load_reviewer_evidence_packet(paths, &task)?;
    let outcome = store.record_reviewer_result(task_id, attempt_id, |tasks| {
        apply_reviewer_verdict_to_tasks(
            tasks,
            task_id,
            verdict,
            &packet.evidence_fingerprint,
            &packet.readiness_report,
            &packet.evidence,
        )
    })?;
    let Some(outcome) = outcome else {
        return store.get_task(task_id)?.ok_or_else(|| {
            CommandError::SubAgentFailed(format!(
                "task disappeared after reviewer ownership changed: {task_id}"
            ))
        });
    };
    crate::task_board::try_recompute_phases(app, paths, &outcome.task);
    emit_reviewer_events(app, paths, &outcome.events)?;
    task_board::emit_board_updated(app, paths)?;
    // A verdict can complete a phase or requeue rework — re-pump so newly
    // eligible queued work spawns without waiting for an external wake.
    crate::task_executor::wake_from_app(
        app,
        crate::task_executor::QueueWakeTrigger::PhaseComplete,
        match outcome.action {
            ReviewRouteAction::Accepted => "reviewer verdict applied: accepted",
            ReviewRouteAction::QueuedRetry => "reviewer verdict applied: queued retry",
            ReviewRouteAction::EscalatedFailureLane => {
                "reviewer verdict applied: escalated to failure lane"
            }
            ReviewRouteAction::AcceptedPartial => "reviewer verdict applied: accepted partial",
            ReviewRouteAction::Abandoned => "reviewer verdict applied: abandoned",
            ReviewRouteAction::ReviewCapReached => "reviewer verdict applied: review cap reached",
        },
    );
    // §13: a verdict that lands the task in failed_pending_review escalates to
    // the CAVEMAN failure lane immediately (user override remains available).
    if failure_lane_eligible(&outcome.task) {
        start_failure_lane_for_task(app, task_id);
    }
    Ok(outcome.task)
}

pub(crate) fn apply_failure_lane_decision_inner(
    app: &tauri::AppHandle,
    paths: &CodeDwellerPaths,
    task_id: &str,
    decision: FailureLaneDecision,
) -> CommandResult<TaskBoardTask> {
    // A parent escalated for exhausted phase population takes the population-
    // reset path on Retry — its "retry" means "repopulate the phase", not
    // "requeue a worker attempt with constraints".
    if decision.decision == FailureLaneDecisionKind::Retry {
        if let Some(parent) = crate::task_board::retry_phase_population(app, paths, task_id)? {
            return Ok(parent);
        }
    }
    let outcome = task_board::mutate_tasks(paths, |tasks| {
        apply_failure_lane_decision_to_tasks(tasks, task_id, decision)
    })?;
    crate::task_board::try_recompute_phases(app, paths, &outcome.task);
    emit_reviewer_events(app, paths, &outcome.events)?;
    task_board::emit_board_updated(app, paths)?;
    // Own the wake here (not in callers): a decision that requeues or parks
    // work must never depend on which surface invoked it remembering to pump.
    crate::task_executor::wake_from_app(
        app,
        crate::task_executor::QueueWakeTrigger::TaskStateChanged,
        match &outcome.action {
            FailureLaneAction::Retried => "failure lane: retry queued",
            FailureLaneAction::AcceptedPartial => "failure lane: accepted partial",
            FailureLaneAction::Abandoned => "failure lane: abandoned",
            FailureLaneAction::PrerequisiteInserted { .. } => "failure lane: prerequisite inserted",
        },
    );
    Ok(outcome.task)
}

/// User-facing failure-lane decision for a `failed_pending_review` task:
/// retry (with constraints carried into the next attempt context), accept
/// partial (records deliverables and re-checks the phase), abandon (terminal),
/// or insert prerequisite (parks the task behind generated prerequisite work).
#[tauri::command]
pub fn task_board_failure_decision(
    app: tauri::AppHandle,
    paths: tauri::State<'_, CodeDwellerPaths>,
    task_id: String,
    decision: FailureLaneDecision,
) -> CommandResult<TaskBoardTask> {
    let current = task_board::read_tasks(&paths)?
        .into_iter()
        .find(|task| task.task_id == task_id)
        .ok_or_else(|| CommandError::SubAgentFailed(format!("task not found: {task_id}")))?;
    // Spec I1: `awaiting_user_review` is the state whose card renders decision
    // controls; `failed_pending_review` stays accepted so a user can still win
    // the race against a lane that is mid-decision (their decision wins).
    if current.status != TaskStatus::FailedPendingReview
        && current.status != TaskStatus::AwaitingUserReview
    {
        return Err(CommandError::SubAgentFailed(format!(
            "failure decision requires failed_pending_review or awaiting_user_review (task is {:?})",
            current.status
        )));
    }
    // The inner applier owns the executor wake.
    apply_failure_lane_decision_inner(&app, &paths, &task_id, decision)
}

fn command_error_message(error: &CommandError) -> String {
    serde_json::to_value(error)
        .ok()
        .and_then(|value| {
            value
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| format!("{error:?}"))
}

/// A failed task is eligible for the automated CAVEMAN failure lane unless it
/// is parked behind a prerequisite (its wake source is the prerequisite
/// completing, not another lane decision).
pub(crate) fn failure_lane_eligible(task: &TaskBoardTask) -> bool {
    task.status == TaskStatus::FailedPendingReview && task.waiting_for_prerequisite.is_none()
}

/// Count of automated failure-lane `retry` decisions already spent on a task.
pub(crate) fn failure_lane_auto_retries(task: &TaskBoardTask) -> u32 {
    task.agentic
        .as_ref()
        .map(|metadata| {
            metadata
                .attempt_ledger
                .iter()
                .filter(|entry| entry.actor == FAILURE_LANE_ACTOR && entry.decision == "retry")
                .count() as u32
        })
        .unwrap_or(0)
}

/// Deterministic guard over the model's judgment: a `retry` decision past the
/// auto-retry budget is not applied — the task is left for the user instead.
pub(crate) fn should_defer_failure_lane_decision(
    task: &TaskBoardTask,
    decision: &FailureLaneDecision,
) -> Option<String> {
    if decision.decision == FailureLaneDecisionKind::Retry
        && failure_lane_auto_retries(task) >= MAX_FAILURE_LANE_AUTO_RETRIES
    {
        return Some(format!(
            "failure-lane auto-retry budget exhausted ({MAX_FAILURE_LANE_AUTO_RETRIES}); awaiting user decision"
        ));
    }
    None
}

pub(crate) fn parse_failure_lane_decision(content: &str) -> CommandResult<FailureLaneDecision> {
    let trimmed = content.trim();
    let json_text = if trimmed.starts_with("```") && trimmed.ends_with("```") {
        trimmed
            .trim_start_matches("```json")
            .trim_start_matches("```")
            .trim_end_matches("```")
            .trim()
    } else {
        trimmed
    };
    serde_json::from_str::<FailureLaneDecision>(json_text).map_err(|error| {
        CommandError::SubAgentFailed(format!("parse failure lane decision JSON: {error}"))
    })
}

fn build_failure_lane_messages(
    paths: &CodeDwellerPaths,
    task: &TaskBoardTask,
    packet: &ReviewerEvidencePacket,
    auto_retries_used: u32,
) -> CommandResult<Vec<Value>> {
    let soul_path = paths.cavemen.join("CAVEMAN.md");
    let soul_prompt =
        fs::read_to_string(&soul_path).unwrap_or_else(|_| FAILURE_LANE_FALLBACK_PROMPT.to_string());
    let mut payload = json!({
        "taskId": task.task_id,
        "parentTaskId": parent_task_id(task),
        "taskDescription": task.description,
        "completionCriteria": task.completion_criteria,
        "blockerType": task.blocker_type.map(blocker_type_str),
        "error": task.error,
        "reviewerNotes": task.reviewer_notes,
        "priorRejectionHistory": task.rejection_history,
        "attemptLedger": task.agentic.as_ref().map(|m| &m.attempt_ledger),
        "expectedDeliverables": task.agentic.as_ref().map(|m| &m.expected_deliverables),
        "readinessReport": packet.readiness_report,
        "sanitizedEvidenceSummary": packet.readiness_report.evidence_summary,
        "autoRetryBudget": {
            "used": auto_retries_used,
            "max": MAX_FAILURE_LANE_AUTO_RETRIES,
        },
        "workerCapabilities": crate::soul_capability_matrix::worker_capability_digest(),
        "decisionContract": {
            "decision": ["retry", "accept_partial", "abandon", "insert_prerequisite"],
            "reason": "required: one sentence explaining the decision",
            "blockerType": ["quality_defect", "missing_input", "tool_limitation", "dependency_missing", "scope_mismatch"],
            "retryAllowedOnlyFor": ["quality_defect", "scope_mismatch"],
            "prerequisite": {
                "requiredWhen": "decision is insert_prerequisite",
                "blockedTaskId": "the failed task id",
                "reason": "why the task cannot succeed as-is",
                "requiredEvidence": ["evidence the prerequisite must acquire"],
                "evidenceKinds": ["file_artifact | command_output | browser_observation | web_citation | inline_analysis — one per requiredEvidence entry; the prerequisite's worker and tools are derived from these"],
                "prerequisiteTitle": "imperative title for the prerequisite task",
                "successCriteria": ["how the prerequisite is judged complete"]
            },
            "remainder": {
                "optionalWhen": "decision is accept_partial",
                "title": "imperative title for the unmet portion",
                "successCriteria": ["how the remainder is judged complete"],
                "evidenceKinds": ["same closed vocabulary as prerequisite.evidenceKinds"]
            }
        }
    });
    sanitize_json_value(&mut payload);
    let payload = serde_json::to_string_pretty(&payload).map_err(|error| {
        CommandError::SerializationFailed(format!("serialize failure lane packet: {error}"))
    })?;
    Ok(vec![
        json!({
            "role": "system",
            "content": format!(
                "{}\n\nReturn a single JSON object matching the decision contract. Do not execute or rewrite worker output.",
                soul_prompt.trim()
            ),
        }),
        json!({
            "role": "user",
            "content": format!(
                "Decide the failure-lane outcome for this failed delegated subtask.\n\n{payload}"
            ),
        }),
    ])
}

fn defer_failure_lane_to_user(
    app: &tauri::AppHandle,
    paths: &CodeDwellerPaths,
    task_id: &str,
    reason: &str,
) -> CommandResult<TaskBoardTask> {
    let sanitized = crate::agentic_evidence::sanitize_content(reason);
    let next = task_board::mutate_tasks(paths, |tasks| {
        let index = tasks
            .iter()
            .position(|candidate| candidate.task_id == task_id)
            .ok_or_else(|| {
                CommandError::SubAgentFailed(format!("task not found: {task_id}"))
            })?;
        if tasks[index].status != TaskStatus::FailedPendingReview {
            return Ok(tasks[index].clone());
        }
        tasks[index].reviewer_notes = Some(sanitized.clone());
        transition_task_status(
            &mut tasks[index],
            TaskStatus::AwaitingUserReview,
            Some(FAILURE_LANE_ACTOR.to_string()),
        );
        Ok(tasks[index].clone())
    })?;
    task_board::emit_task_event(
        app,
        paths,
        ExecutionEventType::FailureLaneDeferredToUser,
        json!({ "taskId": task_id, "reason": sanitized }),
    )?;
    task_board::emit_board_updated(app, paths)?;
    Ok(next)
}

pub(crate) fn start_failure_lane_for_task(app: &tauri::AppHandle, task_id: &str) {
    let app = app.clone();
    let task_id = task_id.to_string();
    tauri::async_runtime::spawn(async move {
        if let Err(error) = run_failure_lane_for_task_from_app(&app, &task_id).await {
            if let Some(paths) = app.try_state::<CodeDwellerPaths>() {
                let reason = format!(
                    "failure lane could not complete: {}",
                    command_error_message(&error)
                );
                if let Err(defer_error) =
                    defer_failure_lane_to_user(&app, paths.inner(), &task_id, &reason)
                {
                    let _ = task_board::emit_task_event(
                        &app,
                        paths.inner(),
                        ExecutionEventType::ErrorOccurred,
                        json!({
                            "module": "failureLane",
                            "code": "FAILURE_LANE_DEFER_FAILED",
                            "taskId": task_id,
                            "message": command_error_message(&defer_error),
                            "originalError": reason,
                        }),
                    );
                }
            }
        }
    });
}

/// Automated CAVEMAN failure lane (E2E doc §13): a `failed_pending_review`
/// task gets a model-driven decision through the same guarded apply path as
/// the user's Failure Review UI. Any inference/parse/validation failure — or a
/// decision past the auto-retry budget — leaves the task in the UI: the user
/// override is the fallback and always wins a race (the apply path re-checks
/// eligibility on fresh state).
pub(crate) async fn run_failure_lane_for_task_from_app(
    app: &tauri::AppHandle,
    task_id: &str,
) -> CommandResult<TaskBoardTask> {
    use crate::{
        autonomous::AutonomousState,
        browser_controller::BrowserControllerState,
        inference::{self, GenerateParams, InferenceState},
        sidecar::LlamaSidecarState,
        subscription::SubscriptionState,
        task_board::TaskBoardState,
    };

    let paths = app
        .try_state::<CodeDwellerPaths>()
        .ok_or_else(|| CommandError::SubAgentFailed("paths state unavailable".to_string()))?;
    let sidecar = app.try_state::<LlamaSidecarState>().ok_or_else(|| {
        CommandError::SubAgentFailed("inference sidecar state unavailable".to_string())
    })?;
    let inference_state = app
        .try_state::<InferenceState>()
        .ok_or_else(|| CommandError::SubAgentFailed("inference state unavailable".to_string()))?;
    let autonomous_state = app
        .try_state::<AutonomousState>()
        .ok_or_else(|| CommandError::SubAgentFailed("autonomous state unavailable".to_string()))?;
    let subscription_state = app.try_state::<SubscriptionState>().ok_or_else(|| {
        CommandError::SubAgentFailed("subscription state unavailable".to_string())
    })?;
    let board_state = app.try_state::<TaskBoardState>();
    let browser_state = app.try_state::<BrowserControllerState>();

    let task = task_board::read_tasks(paths.inner())?
        .into_iter()
        .find(|candidate| candidate.task_id == task_id)
        .ok_or_else(|| CommandError::SubAgentFailed(format!("task not found: {task_id}")))?;
    if !failure_lane_eligible(&task) {
        return Err(CommandError::SubAgentFailed(format!(
            "task not eligible for failure lane: {task_id}"
        )));
    }
    let packet = load_reviewer_evidence_packet(paths.inner(), &task)?;
    let auto_retries_used = failure_lane_auto_retries(&task);
    let messages = build_failure_lane_messages(paths.inner(), &task, &packet, auto_retries_used)?;
    task_board::emit_task_event(
        app,
        paths.inner(),
        ExecutionEventType::FailureLaneStarted,
        json!({
            "taskId": task_id,
            "decidedBy": "CAVEMAN",
            "blockerType": task.blocker_type.map(blocker_type_str),
            "autoRetriesUsed": auto_retries_used,
        }),
    )?;

    // Judgment-only call: no tools (the packet carries the evidence), output
    // uncapped for the same reason the reviewer is uncapped. The JSON grammar
    // (spec G4) makes malformed output unsampleable on local routes; frontier
    // routes ignore it and rely on the parse-failure defer path.
    let tool_config = failure_lane_tool_config();
    let request_id = format!("failure-lane-{task_id}-{}", Uuid::new_v4());
    let result = inference::generate_internal(
        app,
        paths.inner(),
        sidecar.inner(),
        inference_state.inner(),
        autonomous_state.inner(),
        subscription_state.inner(),
        browser_state.as_ref().map(|state| state.inner()),
        board_state.as_ref().map(|state| state.inner()),
        tool_config,
        messages,
        GenerateParams {
            max_tokens: None,
            temperature: Some(0.1),
            top_p: Some(0.9),
            grammar: Some(crate::agentic_planner::AGENTIC_PLAN_JSON_GRAMMAR.to_string()),
            ..GenerateParams::default()
        },
        request_id,
    )
    .await;

    let outcome = match result {
        Ok(outcome) => outcome,
        Err(error) => {
            defer_failure_lane_to_user(
                app,
                paths.inner(),
                task_id,
                &format!(
                    "failure lane inference failed: {}",
                    command_error_message(&error)
                ),
            )?;
            return Err(error);
        }
    };
    let mut decision = match parse_failure_lane_decision(&outcome.generated_content) {
        Ok(decision) => decision,
        Err(error) => {
            defer_failure_lane_to_user(
                app,
                paths.inner(),
                task_id,
                &format!(
                    "failure lane decision unparseable: {}",
                    command_error_message(&error)
                ),
            )?;
            return Err(error);
        }
    };
    // Integrity: the prerequisite always blocks THIS task, whatever the model wrote.
    if let Some(prerequisite) = decision.prerequisite.as_mut() {
        prerequisite.blocked_task_id = task_id.to_string();
    }

    // Re-read: the user may have decided in the Failure Review UI while the
    // model was thinking. Their decision wins; ours is dropped silently.
    let fresh = task_board::read_tasks(paths.inner())?
        .into_iter()
        .find(|candidate| candidate.task_id == task_id)
        .ok_or_else(|| CommandError::SubAgentFailed(format!("task not found: {task_id}")))?;
    if !failure_lane_eligible(&fresh) {
        return Ok(fresh);
    }
    if let Some(reason) = should_defer_failure_lane_decision(&fresh, &decision) {
        return defer_failure_lane_to_user(app, paths.inner(), task_id, &reason);
    }
    match apply_failure_lane_decision_inner(app, paths.inner(), task_id, decision) {
        Ok(applied) => Ok(applied),
        Err(error) => {
            // The backend guards rejected the model's decision (e.g. retry on a
            // prerequisite-type blocker). The task stays with the user.
            defer_failure_lane_to_user(
                app,
                paths.inner(),
                task_id,
                &format!(
                    "failure lane decision rejected: {}",
                    command_error_message(&error)
                ),
            )?;
            Err(error)
        }
    }
}

fn retry_state_due(task: &TaskBoardTask) -> bool {
    let Some(next_retry_ts) = task
        .review_retry
        .as_ref()
        .and_then(|retry| retry.next_retry_ts.as_deref())
    else {
        return false;
    };
    chrono::DateTime::parse_from_rfc3339(next_retry_ts)
        .map(|ts| ts <= Local::now())
        .unwrap_or(true)
}

pub(crate) fn start_reviewer_for_task(app: &tauri::AppHandle, task_id: &str) {
    let app = app.clone();
    let task_id = task_id.to_string();
    tauri::async_runtime::spawn(async move {
        if let Err(error) = run_reviewer_for_task_from_app(&app, &task_id).await {
            if let Some(paths) = app.try_state::<CodeDwellerPaths>() {
                let reason = command_error_message(&error);
                // A task that vanished (archived/cancelled) or left review
                // mid-flight is stale work, not a failure: record a quiet
                // skip instead of an error and never run failure recovery
                // against a record that no longer exists.
                if reason.contains("task not found")
                    || reason.contains("not pending agent review")
                {
                    let _ = task_board::emit_task_event(
                        &app,
                        paths.inner(),
                        ExecutionEventType::PlanSurface,
                        json!({
                            "kind": "reviewer_skipped_stale",
                            "module": "reviewerLane",
                            "taskId": task_id,
                            "message": reason,
                        }),
                    );
                    return;
                }
                let recovery_result = handle_reviewer_inference_failure_inner(
                    &app,
                    paths.inner(),
                    &task_id,
                    classify_reviewer_inference_failure(&reason),
                );
                let _ = task_board::emit_task_event(
                    &app,
                    paths.inner(),
                    ExecutionEventType::ErrorOccurred,
                    json!({
                        "module": "reviewerLane",
                        "code": "REVIEWER_LAUNCH_FAILED",
                        "taskId": task_id,
                        "message": reason,
                        "recoveryError": recovery_result.err().map(|error| command_error_message(&error)),
                    }),
                );
            }
        }
    });
}

pub(crate) fn start_reviewer_recovery_sweep(app: &tauri::AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let Some(paths) = app.try_state::<CodeDwellerPaths>() else {
            return;
        };
        let Ok(tasks) = task_board::read_tasks(paths.inner()) else {
            let _ = task_board::emit_task_event(
                &app,
                paths.inner(),
                ExecutionEventType::ErrorOccurred,
                json!({
                    "module": "reviewerLane",
                    "code": "REVIEWER_RECOVERY_READ_FAILED",
                    "message": "Could not read the task board during reviewer recovery.",
                }),
            );
            return;
        };
        for task in tasks {
            match task.status {
                TaskStatus::PendingAgentReview => {
                    let should_start = task.review_retry.is_none()
                        || retry_state_due(&task)
                        || matches!(
                            task.review_retry
                                .as_ref()
                                .and_then(|retry| retry.failure_class),
                            Some(InferenceFailureClass::LocalModelUnavailable)
                        );
                    if should_start {
                        start_reviewer_for_task(&app, &task.task_id);
                    }
                }
                // §21.3: failed tasks awaiting a lane decision get the same
                // wake sources (startup, modelLoaded) as pending reviews.
                TaskStatus::FailedPendingReview => {
                    if failure_lane_eligible(&task) {
                        start_failure_lane_for_task(&app, &task.task_id);
                    }
                }
                _ => {}
            }
        }
    });
}

pub(crate) async fn run_reviewer_for_task_from_app(
    app: &tauri::AppHandle,
    task_id: &str,
) -> CommandResult<TaskBoardTask> {
    use crate::{
        autonomous::AutonomousState,
        browser_controller::BrowserControllerState,
        inference::{self, GenerateParams, InferenceState},
        sidecar::LlamaSidecarState,
        subscription::SubscriptionState,
        task_board::TaskBoardState,
    };

    let paths = app
        .try_state::<CodeDwellerPaths>()
        .ok_or_else(|| CommandError::SubAgentFailed("paths state unavailable".to_string()))?;
    let sidecar = app.try_state::<LlamaSidecarState>().ok_or_else(|| {
        CommandError::SubAgentFailed("inference sidecar state unavailable".to_string())
    })?;
    let inference_state = app
        .try_state::<InferenceState>()
        .ok_or_else(|| CommandError::SubAgentFailed("inference state unavailable".to_string()))?;
    let autonomous_state = app
        .try_state::<AutonomousState>()
        .ok_or_else(|| CommandError::SubAgentFailed("autonomous state unavailable".to_string()))?;
    let subscription_state = app.try_state::<SubscriptionState>().ok_or_else(|| {
        CommandError::SubAgentFailed("subscription state unavailable".to_string())
    })?;
    let board_state = app.try_state::<TaskBoardState>();
    let browser_state = app.try_state::<BrowserControllerState>();

    let task = task_board::read_tasks(paths.inner())?
        .into_iter()
        .find(|candidate| candidate.task_id == task_id)
        .ok_or_else(|| CommandError::SubAgentFailed(format!("task not found: {task_id}")))?;
    if task.status != TaskStatus::PendingAgentReview {
        return Err(CommandError::SubAgentFailed(format!(
            "task is not pending agent review: {task_id}"
        )));
    }
    let store = crate::task_board_store::TaskBoardStore::open(paths.inner())?;
    let attempt_id = store
        .current_attempt_for_task(task_id)?
        .map(|attempt| attempt.attempt_id)
        .ok_or_else(|| {
            CommandError::SubAgentFailed(format!(
                "task has no current attempt for review: {task_id}"
            ))
        })?;
    let packet = load_reviewer_evidence_packet(paths.inner(), &task)?;
    let messages = build_reviewer_messages(paths.inner(), &task, &packet)?;
    let allowed_tools = reviewer_allowed_tools()?;
    let tool_config = reviewer_tool_config(
        task_id,
        task.host_message_id.clone(),
        task.agentic
            .as_ref()
            .and_then(|metadata| metadata.workspace_root.clone()),
        allowed_tools,
    );
    let request_id = format!("reviewer-{task_id}-{}", Uuid::new_v4());
    if !store.register_review_request(task_id, &attempt_id, &request_id)? {
        return Err(CommandError::SubAgentFailed(format!(
            "reviewer attempt lost ownership before inference: {attempt_id}"
        )));
    }
    let result = inference::generate_internal(
        app,
        paths.inner(),
        sidecar.inner(),
        inference_state.inner(),
        autonomous_state.inner(),
        subscription_state.inner(),
        browser_state.as_ref().map(|state| state.inner()),
        board_state.as_ref().map(|state| state.inner()),
        tool_config,
        messages,
        GenerateParams {
            // Uncapped output, like the chat lane: reasoning tokens count
            // against max_tokens, so a hard cap silently caps review depth —
            // the review of a large artifact needs whatever thinking it needs.
            // Runaway is bounded by the context window; a `length` finish at
            // that bound is classified OutputBudgetExhausted (one retry, then
            // the failure lane), never blind-retried.
            max_tokens: None,
            temperature: Some(0.1),
            top_p: Some(0.9),
            ..GenerateParams::default()
        },
        request_id,
    )
    .await;

    let current = store.get_task(task_id)?.ok_or_else(|| {
        CommandError::SubAgentFailed(format!("task disappeared during review: {task_id}"))
    })?;
    let still_owned = store
        .current_attempt_for_task(task_id)?
        .is_some_and(|attempt| attempt.attempt_id == attempt_id);
    if !still_owned || current.status != TaskStatus::PendingAgentReview {
        return Ok(current);
    }

    let reviewed = match result {
        Ok(outcome) => {
            let finish_reason = outcome.done.finish_reason.clone();
            let raw = outcome.generated_content;
            let parsed = parse_reviewer_verdict_json(&raw).and_then(|verdict| {
                normalize_reviewer_verdict(verdict, &packet.readiness_report, &packet.evidence)
            });
            match parsed {
                Ok(normalized) => {
                    apply_reviewer_verdict_inner(
                        app,
                        paths.inner(),
                        task_id,
                        &attempt_id,
                        normalized,
                    )
                }
                Err(error) => {
                    let status = inference::inference_status_snapshot(
                        sidecar.inner(),
                        inference_state.inner(),
                    );
                    let preview = sanitize_content(&raw)
                        .chars()
                        .take(240)
                        .collect::<String>();
                    let content_hash = format!("{:x}", Sha256::digest(raw.as_bytes()));
                    let retry_number = task
                        .review_retry
                        .as_ref()
                        .map(|retry| retry.retry_count.saturating_add(1))
                        .unwrap_or(1);
                    let parser_error = command_error_message(&error);
                    let _ = task_board::emit_task_event(
                        app,
                        paths.inner(),
                        ExecutionEventType::ErrorOccurred,
                        json!({
                            "module": "reviewerLane",
                            "code": "REVIEWER_VERDICT_PARSE_FAILURE",
                            "finishReason": finish_reason.clone(),
                            "parserValidationError": parser_error,
                            "retryNumber": retry_number,
                            "modelId": status.model_id,
                            "route": status.route,
                            "taskId": task_id,
                            "attemptId": attempt_id,
                            "outputPreview": preview,
                            "contentHash": content_hash,
                        }),
                    );
                    handle_reviewer_inference_failure_inner(
                        app,
                        paths.inner(),
                        task_id,
                        classify_reviewer_parse_failure(finish_reason.as_deref()),
                    )
                    .map_err(|handler_error| {
                        CommandError::SubAgentFailed(format!(
                            "{}; additionally failed to persist reviewer parse failure: {}",
                            command_error_message(&error),
                            command_error_message(&handler_error)
                        ))
                    })
                }
            }
        }
        Err(error) => {
            let class = classify_reviewer_inference_failure(&command_error_message(&error));
            handle_reviewer_inference_failure_inner(app, paths.inner(), task_id, class).map_err(
                |handler_error| {
                    CommandError::SubAgentFailed(format!(
                        "{}; additionally failed to persist reviewer inference failure: {}",
                        command_error_message(&error),
                        command_error_message(&handler_error)
                    ))
                },
            )
        }
    }?;
    if reviewed.status != TaskStatus::PendingAgentReview {
        let attempt_status = if reviewed.status == TaskStatus::Completed
            || reviewed.status == TaskStatus::PendingUserReview
        {
            "reviewed"
        } else {
            "review_closed"
        };
        let _ = store.finish_attempt(&attempt_id, attempt_status, None, None, None)?;
    }
    Ok(reviewed)
}

fn failure_lane_tool_config() -> crate::inference::InferenceToolConfig {
    crate::inference::InferenceToolConfig {
        enabled: false,
        model_tool_transport_policy: None,
        metadata: None,
        allowed_tools: Vec::new(),
    }
}

fn reviewer_tool_config(
    task_id: &str,
    host_message_id: Option<String>,
    working_root: Option<String>,
    allowed_tools: Vec<String>,
) -> crate::inference::InferenceToolConfig {
    crate::inference::InferenceToolConfig {
        enabled: true,
        model_tool_transport_policy: None,
        metadata: Some(crate::tools::ToolExecutionMetadata {
            task_id: Some(task_id.to_string()),
            request_id: None,
            tool_call_id: None,
            model_round_id: None,
            tool_batch_id: None,
            attempt_id: None,
            parent_attempt_id: None,
            root_tool_call_id: None,
            host_message_id,
            session_id: None,
            autonomous_mode: Some(crate::autonomous::AutonomousMode::Autonomous),
            explicit_permission_granted: None,
            origin: None,
            user_explicit_verbatim_shell: None,
            agent_id: Some(REVIEWER_SOUL.to_string()),
            binding_id: None,
            allowed_tools: Some(allowed_tools.clone()),
            require_active_binding: false,
            interaction_mode: None,
            working_root,
        }),
        allowed_tools,
    }
}

fn reviewer_allowed_tools() -> CommandResult<Vec<String>> {
    crate::soul_capability_matrix::soul_capability(REVIEWER_SOUL)
        .ok_or_else(|| {
            CommandError::SubAgentFailed(format!(
                "{REVIEWER_SOUL} missing from soul capability matrix"
            ))
        })
        .map(|cap| {
            cap.granted_tools
                .iter()
                .map(|tool| tool.to_string())
                .collect()
        })
}

pub(crate) fn handle_reviewer_inference_failure_inner(
    app: &tauri::AppHandle,
    paths: &CodeDwellerPaths,
    task_id: &str,
    class: InferenceFailureClass,
) -> CommandResult<TaskBoardTask> {
    let store = crate::task_board_store::TaskBoardStore::open(paths)?;
    let attempt_id = store
        .current_attempt_for_task(task_id)?
        .map(|attempt| attempt.attempt_id)
        .ok_or_else(|| {
            CommandError::SubAgentFailed(format!(
                "review failure has no owned attempt: {task_id}"
            ))
        })?;
    let applied = store.record_reviewer_result(task_id, &attempt_id, |tasks| {
        let index = tasks
            .iter()
            .position(|candidate| candidate.task_id == task_id)
            .ok_or_else(|| {
                CommandError::SubAgentFailed(format!("task not found: {task_id}"))
            })?;
        let events = apply_reviewer_inference_failure_to_task(&mut tasks[index], class)?;
        Ok((tasks[index].clone(), events))
    })?;
    let Some((task, events)) = applied else {
        return store.get_task(task_id)?.ok_or_else(|| {
            CommandError::SubAgentFailed(format!(
                "task disappeared after reviewer ownership changed: {task_id}"
            ))
        });
    };
    let retry_count = task
        .review_retry
        .as_ref()
        .map(|retry| retry.retry_count)
        .unwrap_or(0);
    let retry_delay = task
        .review_retry
        .as_ref()
        .and_then(|retry| retry.next_retry_ts.as_ref())
        .map(|_| review_retry_delay_ms(retry_count));
    crate::task_board::try_recompute_phases(app, paths, &task);
    emit_reviewer_events(app, paths, &events)?;
    task_board::emit_board_updated(app, paths)?;
    if let Some(delay_ms) = retry_delay {
        schedule_reviewer_retry_timer(app, task_id, class, retry_count, delay_ms);
    }
    // Retry exhaustion / terminal inference failure lands the task in
    // failed_pending_review — escalate to the CAVEMAN failure lane (§13).
    if failure_lane_eligible(&task) {
        start_failure_lane_for_task(app, task_id);
    }
    Ok(task)
}

fn schedule_reviewer_retry_timer(
    app: &tauri::AppHandle,
    task_id: &str,
    class: InferenceFailureClass,
    retry_count: u32,
    delay_ms: u64,
) {
    let app = app.clone();
    let task_id = task_id.to_string();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(StdDuration::from_millis(delay_ms)).await;
        if let Some(paths) = app.try_state::<CodeDwellerPaths>() {
            let _ = task_board::emit_task_event(
                &app,
                paths.inner(),
                ExecutionEventType::ReviewRetryStarted,
                json!({
                    "taskId": task_id,
                    "failureClass": failure_class_str(class),
                    "retryCount": retry_count,
                    "reason": "scheduled review retry started",
                    "timestamp": now(),
                }),
            );
        }
        start_reviewer_for_task(&app, &task_id);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::{
        agentic_evidence::{DerivedEvidence, VerifierReport},
        agentic_types::{
            AgenticTaskMetadata, BlockerType, DeliverableRecord, ExpectedDeliverable,
            ExpectedDeliverableKind, InferenceFailureClass, ReviewerDecision, ReviewerVerdict,
        },
        task_board::{TaskBoardTask, TaskStatus},
    };

    #[test]
    fn reviewer_allowed_tools_comes_from_capability_matrix() {
        assert_eq!(
            reviewer_allowed_tools().unwrap(),
            vec![
                "read_file",
                "read_file_range",
                "read_around_match",
                "read_json",
                "search_files",
                "list_directory",
                "search_large_file",
                "read_large_file_range",
                "git_status",
                "git_diff",
                "git_branches",
                "read_task_observations",
            ]
            .into_iter()
            .map(String::from)
            .collect::<Vec<_>>()
        );
    }

    #[test]
    fn reviewer_inference_keeps_capability_matrix_tools_enabled() {
        let allowed_tools = reviewer_allowed_tools().unwrap();
        let config = reviewer_tool_config(
            "task-reviewer-tools",
            Some("host-message".to_string()),
            Some("C:\\project".to_string()),
            allowed_tools.clone(),
        );

        assert!(config.enabled);
        assert_eq!(config.allowed_tools, allowed_tools);
        let metadata = config.metadata.expect("reviewer tool metadata");
        assert_eq!(metadata.task_id.as_deref(), Some("task-reviewer-tools"));
        assert_eq!(metadata.host_message_id.as_deref(), Some("host-message"));
        assert_eq!(metadata.agent_id.as_deref(), Some(REVIEWER_SOUL));
        assert_eq!(metadata.working_root.as_deref(), Some("C:\\project"));
        assert_eq!(metadata.allowed_tools, Some(config.allowed_tools));
        assert!(!metadata.require_active_binding);
    }

    fn base_task(task_id: &str, status: TaskStatus) -> TaskBoardTask {
        TaskBoardTask {
            id: task_id.to_string(),
            task_id: task_id.to_string(),
            description: format!("review task {task_id}"),
            status,
            created: "2026-06-05T00:00:00Z".to_string(),
            source: "test".to_string(),
            host_message_id: None,
            locked_at: None,
            assigned_agent: Some("CODING".to_string()),
            priority: None,
            error: None,
            task_type: Some("agentic_subtask".to_string()),
            intake_status: None,
            activation_policy: None,
            completion_criteria: Some("ship evidence-backed work".to_string()),
            context_injections: Vec::new(),
            has_unread_activity: None,
            agent_summary: Some("worker summary".to_string()),
            reviewer_notes: None,
            rejection_history: Vec::new(),
            phase_registry: None,
            agentic: Some(AgenticTaskMetadata {
                parent_task_id: Some("parent-1".to_string()),
                phase_id: Some("phase-build".to_string()),
                soul_id: Some("CODING".to_string()),
                expected_deliverables: vec![ExpectedDeliverable {
                    id: "artifact".to_string(),
                    kind: ExpectedDeliverableKind::File,
                    path: "artifact.txt".to_string(),
                    description: "artifact".to_string(),
                }],
                ..AgenticTaskMetadata::default()
            }),
            state_history: Vec::new(),
            waiting_for_prerequisite: None,
            last_evidence_fingerprint: None,
            blocker_type: None,
            review_retry: None,
        }
    }

    fn ready_report() -> VerifierReport {
        VerifierReport {
            review_ready: true,
            observations: Vec::new(),
            soft_findings: Vec::new(),
            evidence_summary: "ready".to_string(),
            missing_evidence: Vec::new(),
            coverage_status: "COMPLETE".to_string(),
            sanitized_evidence_refs: vec!["deliverable:artifact.txt".to_string()],
        }
    }

    fn ready_evidence() -> DerivedEvidence {
        DerivedEvidence {
            deliverables_exist: true,
            deliverables_readable: true,
            deliverables_parse_json_ok: true,
            source_inputs_read: true,
            command_evidence_exists: true,
            command_exit_codes: vec![0],
            tool_logs_present: true,
            claimed_artifacts_real: true,
            search_coverage_complete: true,
            skipped_large_file_handled: true,
            dependency_evidence_present: true,
            missing_deliverables: Vec::new(),
            unreadable_deliverables: Vec::new(),
            json_parse_errors: Vec::new(),
            unread_sources: Vec::new(),
            failed_commands: Vec::new(),
            commands_not_executed: Vec::new(),
            command_disposition_history: Vec::new(),
            no_deliverables_declared: false,
            unreadable_observation_lines: 0,
            skipped_large_files_unhandled: Vec::new(),
            missing_dependencies: Vec::new(),
            equivalent_deliverable_candidates: Vec::new(),
        }
    }

    fn verdict(decision: ReviewerDecision, blocker_type: Option<BlockerType>) -> ReviewerVerdict {
        ReviewerVerdict {
            decision,
            blocker_type,
            findings: vec!["finding".to_string()],
            summary: "review summary".to_string(),
            scope: None,
            preserve: Vec::new(),
            change_only: Vec::new(),
            forbidden: Vec::new(),
            missing_evidence: Vec::new(),
            required_prerequisite: None,
            rejection_class: None,
            targeted_files: Vec::new(),
            required_action: None,
            correction_packet: None,
        }
    }

    trait VerdictRepairExt {
        fn with_repair(
            self,
            rejection_class: RejectionClass,
            targeted_files: &[&str],
            required_action: &str,
        ) -> ReviewerVerdict;
    }

    impl VerdictRepairExt for ReviewerVerdict {
        fn with_repair(
            mut self,
            rejection_class: RejectionClass,
            targeted_files: &[&str],
            required_action: &str,
        ) -> ReviewerVerdict {
            self.rejection_class = Some(rejection_class);
            self.targeted_files = targeted_files.iter().map(|file| file.to_string()).collect();
            self.required_action = Some(required_action.to_string());
            self.correction_packet = Some(CorrectionPacket {
                status: CorrectionPacketStatus::Revise,
                severity: CorrectionSeverity::Major,
                accepted_work: vec!["keep usable prior work".to_string()],
                required_delta: vec![required_action.to_string()],
                do_not_redo: vec!["do not redo unrelated work".to_string()],
                next_worker_instruction: format!("Apply only this delta: {required_action}"),
            });
            self
        }
    }

    #[test]
    fn valid_accept_verdict_completes_subtask() {
        let mut tasks = vec![base_task("sub-1", TaskStatus::PendingAgentReview)];
        let outcome = apply_reviewer_verdict_to_tasks(
            &mut tasks,
            "sub-1",
            verdict(ReviewerDecision::Accept, None),
            "fingerprint-a",
            &ready_report(),
            &ready_evidence(),
        )
        .unwrap();

        assert_eq!(outcome.action, ReviewRouteAction::Accepted);
        assert_eq!(tasks[0].status, TaskStatus::Completed);
        assert_eq!(
            tasks[0].last_evidence_fingerprint.as_deref(),
            Some("fingerprint-a")
        );
        let deliverables = &tasks[0].agentic.as_ref().unwrap().deliverables;
        assert_eq!(deliverables.len(), 1);
    }

    #[test]
    fn strict_json_verdict_parsing_accepts_valid_shape() {
        let parsed = parse_reviewer_verdict_json(
            r#"{"decision":"reject","blockerType":"quality_defect","summary":"Needs polish","findings":["weak evidence"]}"#,
        )
        .unwrap();

        assert_eq!(parsed.decision, ReviewerDecision::Reject);
        assert_eq!(parsed.blocker_type, Some(BlockerType::QualityDefect));
        assert_eq!(parsed.summary, "Needs polish");
    }

    #[test]
    fn reviewer_repair_packet_round_trips_and_drives_retry_constraints() {
        let parsed = parse_reviewer_verdict_json(
            r#"{
                "decision": "reject",
                "summary": "Format is wrong but findings are usable",
                "rejectionClass": "wrong_format",
                "targetedFiles": ["findings.txt", "findings.md"],
                "requiredAction": "convert_to_markdown",
                "correctionPacket": {
                    "status": "revise",
                    "severity": "format_only",
                    "acceptedWork": ["substantive findings in findings.txt satisfy the audit request"],
                    "requiredDelta": ["convert findings.txt into findings.md", "preserve all evidence paths"],
                    "doNotRedo": ["do not repeat the source audit"],
                    "nextWorkerInstruction": "Use findings.txt as source material and produce findings.md."
                }
            }"#,
        )
        .unwrap();

        assert_eq!(parsed.rejection_class, Some(RejectionClass::WrongFormat));
        assert_eq!(
            parsed.correction_packet.as_ref().unwrap().required_delta,
            vec![
                "convert findings.txt into findings.md".to_string(),
                "preserve all evidence paths".to_string()
            ]
        );

        let retry = quality_retry_constraints(&parsed, 1);
        assert_eq!(
            retry.change_only,
            vec![
                "convert findings.txt into findings.md".to_string(),
                "preserve all evidence paths".to_string()
            ]
        );
        assert_eq!(
            retry.forbidden,
            vec!["do not repeat the source audit".to_string()]
        );
        assert_eq!(
            retry.reason,
            "Use findings.txt as source material and produce findings.md."
        );
    }

    #[test]
    fn repeated_same_rejection_escalates_by_delta_fingerprint_not_evidence_fingerprint() {
        let mut task = base_task("sub-1", TaskStatus::PendingAgentReview);
        let first_verdict = verdict(ReviewerDecision::Reject, Some(BlockerType::QualityDefect))
            .with_repair(
                RejectionClass::WrongFormat,
                &["findings.txt"],
                "convert_to_markdown",
            );
        let first_fingerprint = delta_fingerprint(&first_verdict).unwrap();
        task.agentic
            .as_mut()
            .unwrap()
            .attempt_ledger
            .push(AttemptLedgerEntry {
                at: "2026-06-05T00:00:00Z".to_string(),
                actor: "REVIEWER".to_string(),
                decision: "reject".to_string(),
                summary: "first same reject".to_string(),
                model_called: true,
                retry_constraints: None,
                correction_packet: first_verdict.correction_packet.clone(),
                rejection_class: Some(RejectionClass::WrongFormat),
                targeted_files: vec!["findings.txt".to_string()],
                required_action: Some("convert_to_markdown".to_string()),
                delta_fingerprint: Some(first_fingerprint),
            });
        task.last_evidence_fingerprint = Some("old-evidence".to_string());
        let mut tasks = vec![task];

        let second_verdict = verdict(ReviewerDecision::Reject, Some(BlockerType::QualityDefect))
            .with_repair(
                RejectionClass::WrongFormat,
                &["findings.txt"],
                "convert_to_markdown",
            );
        let outcome = apply_reviewer_verdict_to_tasks(
            &mut tasks,
            "sub-1",
            second_verdict,
            "new-evidence",
            &ready_report(),
            &ready_evidence(),
        )
        .unwrap();

        assert_eq!(outcome.action, ReviewRouteAction::EscalatedFailureLane);
        assert_eq!(tasks[0].status, TaskStatus::FailedPendingReview);
        assert!(tasks[0]
            .reviewer_notes
            .as_deref()
            .unwrap()
            .contains("same correction delta"));
    }

    #[test]
    fn changed_evidence_does_not_block_focused_retry_when_delta_changes() {
        let mut task = base_task("sub-1", TaskStatus::PendingAgentReview);
        let prior = verdict(ReviewerDecision::Reject, Some(BlockerType::QualityDefect))
            .with_repair(
                RejectionClass::WrongFormat,
                &["findings.txt"],
                "convert_to_markdown",
            );
        task.agentic
            .as_mut()
            .unwrap()
            .attempt_ledger
            .push(AttemptLedgerEntry {
                at: "2026-06-05T00:00:00Z".to_string(),
                actor: "REVIEWER".to_string(),
                decision: "reject".to_string(),
                summary: "prior reject".to_string(),
                model_called: true,
                retry_constraints: None,
                correction_packet: prior.correction_packet.clone(),
                rejection_class: Some(RejectionClass::WrongFormat),
                targeted_files: vec!["findings.txt".to_string()],
                required_action: Some("convert_to_markdown".to_string()),
                delta_fingerprint: delta_fingerprint(&prior),
            });
        task.last_evidence_fingerprint = Some("same-evidence".to_string());
        let mut tasks = vec![task];

        let next = verdict(ReviewerDecision::Reject, Some(BlockerType::QualityDefect)).with_repair(
            RejectionClass::SemanticMismatch,
            &["findings.md"],
            "add_risk_table",
        );
        let outcome = apply_reviewer_verdict_to_tasks(
            &mut tasks,
            "sub-1",
            next,
            "same-evidence",
            &ready_report(),
            &ready_evidence(),
        )
        .unwrap();

        assert_eq!(outcome.action, ReviewRouteAction::QueuedRetry);
        assert_eq!(tasks[0].status, TaskStatus::Queued);
    }

    #[test]
    fn unchanged_evidence_and_class_escalates_even_when_prose_differs() {
        // D4 (evidence-pipeline spec): the delta fingerprint hashes reviewer
        // PROSE, which an LLM rewords freely — identical evidence plus an
        // identical rejection class must escalate no matter how the
        // requiredAction was paraphrased.
        let mut task = base_task("sub-1", TaskStatus::PendingAgentReview);
        let prior = verdict(ReviewerDecision::Reject, Some(BlockerType::QualityDefect))
            .with_repair(
                RejectionClass::SemanticMismatch,
                &["findings.txt"],
                "record_command_evidence",
            );
        task.agentic
            .as_mut()
            .unwrap()
            .attempt_ledger
            .push(AttemptLedgerEntry {
                at: "2026-06-05T00:00:00Z".to_string(),
                actor: "REVIEWER".to_string(),
                decision: "reject".to_string(),
                summary: "prior reject".to_string(),
                model_called: true,
                retry_constraints: None,
                correction_packet: prior.correction_packet.clone(),
                rejection_class: Some(RejectionClass::SemanticMismatch),
                targeted_files: vec!["findings.txt".to_string()],
                required_action: Some("record_command_evidence".to_string()),
                delta_fingerprint: delta_fingerprint(&prior),
            });
        task.last_evidence_fingerprint = Some("same-evidence".to_string());
        let mut tasks = vec![task];

        // Same class, same evidence — but the reviewer reworded the action,
        // so the delta fingerprint alone would let this burn another attempt.
        let paraphrased = verdict(ReviewerDecision::Reject, Some(BlockerType::QualityDefect))
            .with_repair(
                RejectionClass::SemanticMismatch,
                &["findings.txt"],
                "provide_recorded_successful_evidence",
            );
        let outcome = apply_reviewer_verdict_to_tasks(
            &mut tasks,
            "sub-1",
            paraphrased,
            "same-evidence",
            &ready_report(),
            &ready_evidence(),
        )
        .unwrap();

        assert_eq!(outcome.action, ReviewRouteAction::EscalatedFailureLane);
        assert_eq!(tasks[0].status, TaskStatus::FailedPendingReview);
        assert!(tasks[0]
            .reviewer_notes
            .as_deref()
            .unwrap()
            .contains("evidence and rejection class unchanged"));
    }

    #[test]
    fn quality_reject_queues_retry_within_cap_and_preserves_history() {
        let mut task = base_task("sub-1", TaskStatus::PendingAgentReview);
        task.last_evidence_fingerprint = Some("older".to_string());
        let mut tasks = vec![task];

        let outcome = apply_reviewer_verdict_to_tasks(
            &mut tasks,
            "sub-1",
            verdict(ReviewerDecision::Reject, Some(BlockerType::QualityDefect)),
            "newer",
            &ready_report(),
            &ready_evidence(),
        )
        .unwrap();

        assert_eq!(outcome.action, ReviewRouteAction::QueuedRetry);
        assert_eq!(tasks[0].status, TaskStatus::Queued);
        assert_eq!(tasks[0].last_evidence_fingerprint.as_deref(), Some("newer"));
        assert_eq!(tasks[0].agentic.as_ref().unwrap().attempt_ledger.len(), 1);
        assert!(tasks[0]
            .agentic
            .as_ref()
            .unwrap()
            .retry_constraints
            .is_some());
    }

    #[test]
    fn changed_evidence_allows_retry_after_prior_rejection() {
        let mut task = base_task("sub-1", TaskStatus::PendingAgentReview);
        task.last_evidence_fingerprint = Some("old".to_string());
        task.agentic.as_mut().unwrap().attempt_ledger.push(
            crate::agentic_types::AttemptLedgerEntry {
                at: "2026-06-05T00:00:00Z".to_string(),
                actor: "REVIEWER".to_string(),
                decision: "reject".to_string(),
                summary: "prior reject".to_string(),
                model_called: true,
                retry_constraints: None,
                correction_packet: None,
                rejection_class: None,
                targeted_files: Vec::new(),
                required_action: None,
                delta_fingerprint: None,
            },
        );
        let mut tasks = vec![task];

        let outcome = apply_reviewer_verdict_to_tasks(
            &mut tasks,
            "sub-1",
            verdict(ReviewerDecision::Reject, Some(BlockerType::QualityDefect)),
            "new",
            &ready_report(),
            &ready_evidence(),
        )
        .unwrap();

        assert_eq!(outcome.action, ReviewRouteAction::QueuedRetry);
        assert_eq!(tasks[0].agentic.as_ref().unwrap().attempt_ledger.len(), 2);
        assert_eq!(tasks[0].last_evidence_fingerprint.as_deref(), Some("new"));
    }

    #[test]
    fn missing_blocker_type_is_inferred_conservatively() {
        let mut evidence = ready_evidence();
        evidence.search_coverage_complete = false;
        let mut report = ready_report();
        report.coverage_status = "INCOMPLETE".to_string();
        let normalized =
            normalize_reviewer_verdict(verdict(ReviewerDecision::Reject, None), &report, &evidence)
                .unwrap();

        assert_eq!(normalized.blocker_type, Some(BlockerType::ToolLimitation));
    }

    #[test]
    fn incomplete_tool_coverage_routes_to_failure_lane_without_blind_retry() {
        let mut evidence = ready_evidence();
        evidence.search_coverage_complete = false;
        let mut report = ready_report();
        report.coverage_status = "INCOMPLETE".to_string();
        let mut tasks = vec![base_task("sub-1", TaskStatus::PendingAgentReview)];

        let outcome = apply_reviewer_verdict_to_tasks(
            &mut tasks,
            "sub-1",
            verdict(ReviewerDecision::Reject, None),
            "fingerprint-a",
            &report,
            &evidence,
        )
        .unwrap();

        assert_eq!(outcome.action, ReviewRouteAction::EscalatedFailureLane);
        assert_eq!(tasks[0].status, TaskStatus::FailedPendingReview);
        assert_eq!(tasks[0].blocker_type, Some(BlockerType::ToolLimitation));
        assert!(outcome
            .events
            .iter()
            .any(|event| event.event_type == ReviewerLaneEventType::ReviewerBlockerClassified));
    }

    #[test]
    fn accept_partial_records_partial_without_parent_synthesis() {
        let mut tasks = vec![
            base_task("parent-1", TaskStatus::Queued),
            base_task("sub-1", TaskStatus::PendingAgentReview),
        ];
        tasks[0].task_type = Some("agentic_parent".to_string());

        let outcome = apply_reviewer_verdict_to_tasks(
            &mut tasks,
            "sub-1",
            verdict(
                ReviewerDecision::AcceptPartial,
                Some(BlockerType::ScopeMismatch),
            ),
            "fingerprint-a",
            &ready_report(),
            &ready_evidence(),
        )
        .unwrap();

        assert_eq!(outcome.action, ReviewRouteAction::AcceptedPartial);
        assert_eq!(tasks[1].status, TaskStatus::Completed);
        assert_eq!(tasks[0].status, TaskStatus::Queued);
        assert!(tasks[1]
            .reviewer_notes
            .as_deref()
            .unwrap()
            .contains("partial"));
    }

    #[test]
    fn abandon_terminates_subtask_with_reason() {
        let mut tasks = vec![base_task("sub-1", TaskStatus::PendingAgentReview)];
        let outcome = apply_reviewer_verdict_to_tasks(
            &mut tasks,
            "sub-1",
            verdict(ReviewerDecision::Abandon, Some(BlockerType::ScopeMismatch)),
            "fingerprint-a",
            &ready_report(),
            &ready_evidence(),
        )
        .unwrap();

        assert_eq!(outcome.action, ReviewRouteAction::Abandoned);
        assert_eq!(tasks[0].status, TaskStatus::Failed);
        assert!(tasks[0]
            .error
            .as_deref()
            .unwrap()
            .contains("review summary"));
    }

    #[test]
    fn identical_evidence_alone_does_not_prevent_focused_retry() {
        let mut task = base_task("sub-1", TaskStatus::PendingAgentReview);
        task.last_evidence_fingerprint = Some("same".to_string());
        let mut tasks = vec![task];

        let outcome = apply_reviewer_verdict_to_tasks(
            &mut tasks,
            "sub-1",
            verdict(ReviewerDecision::Reject, Some(BlockerType::QualityDefect)),
            "same",
            &ready_report(),
            &ready_evidence(),
        )
        .unwrap();

        assert_eq!(outcome.action, ReviewRouteAction::QueuedRetry);
        assert_eq!(tasks[0].status, TaskStatus::Queued);
        assert_eq!(tasks[0].last_evidence_fingerprint.as_deref(), Some("same"));
    }

    #[test]
    fn cap_of_five_prevents_further_quality_retries() {
        let mut task = base_task("sub-1", TaskStatus::PendingAgentReview);
        task.last_evidence_fingerprint = Some("old".to_string());
        for idx in 0..MAX_REVIEW_ATTEMPTS {
            task.agentic.as_mut().unwrap().attempt_ledger.push(
                crate::agentic_types::AttemptLedgerEntry {
                    at: "2026-06-05T00:00:00Z".to_string(),
                    actor: "REVIEWER".to_string(),
                    decision: "reject".to_string(),
                    summary: format!("reject {idx}"),
                    model_called: true,
                    retry_constraints: None,
                    correction_packet: None,
                    rejection_class: None,
                    targeted_files: Vec::new(),
                    required_action: None,
                    delta_fingerprint: None,
                },
            );
        }
        let mut tasks = vec![task];

        let outcome = apply_reviewer_verdict_to_tasks(
            &mut tasks,
            "sub-1",
            verdict(ReviewerDecision::Reject, Some(BlockerType::QualityDefect)),
            "new",
            &ready_report(),
            &ready_evidence(),
        )
        .unwrap();

        assert_eq!(outcome.action, ReviewRouteAction::ReviewCapReached);
        // Spec I1: cap exhaustion is the user's turn, not another lap through
        // the automated failure lane.
        assert_eq!(tasks[0].status, TaskStatus::AwaitingUserReview);
    }

    #[test]
    fn insert_prerequisite_parks_and_resume_requeues_blocked_task() {
        let mut tasks = vec![base_task("blocked", TaskStatus::FailedPendingReview)];
        let decision = FailureLaneDecision {
            decision: FailureLaneDecisionKind::InsertPrerequisite,
            reason: "missing runtime logs".to_string(),
            blocker_type: Some(BlockerType::ToolLimitation),
            prerequisite: Some(crate::agentic_types::PrerequisiteTaskRequest {
                blocked_task_id: "blocked".to_string(),
                reason: "missing runtime logs".to_string(),
                required_evidence: vec!["runtime logs".to_string()],
                prerequisite_title: "Collect runtime logs".to_string(),
                success_criteria: vec!["logs attached".to_string()],
                evidence_kinds: vec![crate::agentic_types::EvidenceKind::CommandOutput],
            }),
            remainder: None,
        };

        let inserted =
            apply_failure_lane_decision_to_tasks(&mut tasks, "blocked", decision).unwrap();
        assert!(inserted
            .events
            .iter()
            .any(|event| event.event_type == ReviewerLaneEventType::PrerequisiteInserted));
        let prerequisite_id = match inserted.action {
            FailureLaneAction::PrerequisiteInserted {
                prerequisite_task_id,
            } => prerequisite_task_id,
            other => panic!("expected prerequisite insertion, got {other:?}"),
        };

        let blocked = tasks.iter().find(|task| task.task_id == "blocked").unwrap();
        assert_eq!(
            blocked.waiting_for_prerequisite.as_deref(),
            Some(prerequisite_id.as_str())
        );
        assert!(tasks.iter().any(|task| task.task_id == prerequisite_id));

        let prerequisite = tasks
            .iter_mut()
            .find(|task| task.task_id == prerequisite_id)
            .unwrap();
        prerequisite.status = TaskStatus::Completed;
        prerequisite
            .agentic
            .as_mut()
            .unwrap()
            .deliverables
            .push(DeliverableRecord {
                id: "evidence".to_string(),
                task_id: prerequisite_id.clone(),
                kind: ExpectedDeliverableKind::InlineSummary,
                path: String::new(),
                summary: "logs attached".to_string(),
                accepted_at: "2026-06-05T00:00:00Z".to_string(),
            });

        let resumed = resume_tasks_waiting_on_prerequisite(&mut tasks, &prerequisite_id).unwrap();
        assert_eq!(resumed, vec!["blocked".to_string()]);
        let blocked = tasks.iter().find(|task| task.task_id == "blocked").unwrap();
        assert_eq!(blocked.status, TaskStatus::Queued);
        assert!(blocked.waiting_for_prerequisite.is_none());
        assert!(blocked
            .context_injections
            .iter()
            .any(|entry| entry.contains("logs attached")));
    }

    #[test]
    fn failure_lane_decision_deserializes_frontend_payload_shape() {
        let decision: FailureLaneDecision = serde_json::from_value(serde_json::json!({
            "decision": "insert_prerequisite",
            "reason": "missing logs",
            "blockerType": "tool_limitation",
            "prerequisite": {
                "blockedTaskId": "blocked",
                "reason": "missing logs",
                "requiredEvidence": ["runtime logs"],
                "prerequisiteTitle": "Collect logs",
                "successCriteria": ["logs attached"]
            }
        }))
        .expect("frontend payload should deserialize");

        assert_eq!(
            decision.decision,
            FailureLaneDecisionKind::InsertPrerequisite
        );
        assert_eq!(decision.blocker_type, Some(BlockerType::ToolLimitation));
        assert_eq!(
            decision.prerequisite.unwrap().success_criteria,
            vec!["logs attached".to_string()]
        );
    }

    #[test]
    fn inference_failure_routing_never_strands_pending_without_wake() {
        let mut local = base_task("local", TaskStatus::PendingAgentReview);
        apply_reviewer_inference_failure_to_task(
            &mut local,
            InferenceFailureClass::LocalModelUnavailable,
        )
        .unwrap();
        assert_eq!(local.status, TaskStatus::PendingAgentReview);
        // Wake source: the recovery sweep restarts LocalModelUnavailable waits
        // on the next modelLoaded.
        assert_eq!(
            local.review_retry.as_ref().and_then(|r| r.failure_class),
            Some(InferenceFailureClass::LocalModelUnavailable)
        );

        // A fresh pending task with no retry record is sweep-eligible as-is.
        let plain_pending = base_task("plain", TaskStatus::PendingAgentReview);
        assert!(plain_pending.review_retry.is_none());

        let mut task = base_task("sub-1", TaskStatus::PendingAgentReview);
        apply_reviewer_inference_failure_to_task(
            &mut task,
            InferenceFailureClass::ProviderTransportFailure,
        )
        .unwrap();
        assert_eq!(task.status, TaskStatus::PendingAgentReview);
        // Transient failures carry a scheduled retry timestamp as their wake source.
        assert!(task
            .review_retry
            .as_ref()
            .is_some_and(|r| r.next_retry_ts.is_some()));

        apply_reviewer_inference_failure_to_task(
            &mut task,
            InferenceFailureClass::ProviderTransportFailure,
        )
        .unwrap();
        apply_reviewer_inference_failure_to_task(
            &mut task,
            InferenceFailureClass::ProviderTransportFailure,
        )
        .unwrap();
        apply_reviewer_inference_failure_to_task(
            &mut task,
            InferenceFailureClass::ProviderTransportFailure,
        )
        .unwrap();
        assert_eq!(task.status, TaskStatus::FailedPendingReview);
    }

    #[test]
    fn auth_and_configuration_failures_do_not_retry_blindly() {
        for class in [
            InferenceFailureClass::AuthenticationFailure,
            InferenceFailureClass::PermanentConfigurationError,
        ] {
            let mut task = base_task("sub-1", TaskStatus::PendingAgentReview);
            apply_reviewer_inference_failure_to_task(&mut task, class).unwrap();
            assert_eq!(task.status, TaskStatus::FailedPendingReview);
            assert!(task
                .review_retry
                .as_ref()
                .and_then(|retry| retry.next_retry_ts.as_ref())
                .is_none());
        }
    }

    // Regression (2026-07-02 incident): a reviewer run that hit its output
    // token ceiling while reasoning (finishReason "length", zero visible JSON)
    // was classified as transient `unknown` and blind-retried three times with
    // the identical request/budget — failing identically each time.
    #[test]
    fn parse_failure_classification_keys_on_finish_reason() {
        assert_eq!(
            classify_reviewer_parse_failure(Some("length")),
            InferenceFailureClass::OutputBudgetExhausted
        );
        assert_eq!(
            classify_reviewer_parse_failure(Some("stop")),
            InferenceFailureClass::ReviewerVerdictParseFailure
        );
        assert_eq!(
            classify_reviewer_parse_failure(None),
            InferenceFailureClass::Unknown
        );
    }

    #[test]
    fn output_budget_exhaustion_gets_one_retry_then_failure_lane() {
        let mut task = base_task("sub-1", TaskStatus::PendingAgentReview);

        // First exhaustion: one scheduled retry (which runs with a raised budget).
        apply_reviewer_inference_failure_to_task(
            &mut task,
            InferenceFailureClass::OutputBudgetExhausted,
        )
        .unwrap();
        assert_eq!(task.status, TaskStatus::PendingAgentReview);
        let retry = task.review_retry.as_ref().unwrap();
        assert_eq!(retry.retry_count, 1);
        assert!(retry.next_retry_ts.is_some());
        assert_eq!(
            retry.failure_class,
            Some(InferenceFailureClass::OutputBudgetExhausted)
        );

        // Second exhaustion: deterministic failure — no more blind retries.
        apply_reviewer_inference_failure_to_task(
            &mut task,
            InferenceFailureClass::OutputBudgetExhausted,
        )
        .unwrap();
        assert_eq!(task.status, TaskStatus::FailedPendingReview);
        assert!(task
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("output_budget_exhausted"));
    }

    #[test]
    fn verdict_parse_failure_exhaustion_enters_visible_failure_handling() {
        let mut task = base_task("sub-parse", TaskStatus::PendingAgentReview);
        for _ in 0..=MAX_REVIEW_INFERENCE_RETRIES {
            apply_reviewer_inference_failure_to_task(
                &mut task,
                InferenceFailureClass::ReviewerVerdictParseFailure,
            )
            .unwrap();
        }
        assert_eq!(task.status, TaskStatus::FailedPendingReview);
        assert!(task
            .error
            .as_deref()
            .is_some_and(|error| error.contains("reviewer_verdict_parse_failure")));
    }

    #[test]
    fn failure_lane_eligibility_excludes_parked_and_non_failed_tasks() {
        let failed = base_task("failed", TaskStatus::FailedPendingReview);
        assert!(failure_lane_eligible(&failed));

        let mut parked = base_task("parked", TaskStatus::FailedPendingReview);
        parked.waiting_for_prerequisite = Some("task-prereq-1".to_string());
        assert!(!failure_lane_eligible(&parked));

        let pending = base_task("pending", TaskStatus::PendingAgentReview);
        assert!(!failure_lane_eligible(&pending));
    }

    #[test]
    fn failure_lane_retry_defers_to_user_once_auto_budget_is_spent() {
        let lane_retry_entry = || AttemptLedgerEntry {
            at: now(),
            actor: FAILURE_LANE_ACTOR.to_string(),
            decision: "retry".to_string(),
            summary: "auto retry".to_string(),
            model_called: true,
            retry_constraints: None,
            correction_packet: None,
            rejection_class: None,
            targeted_files: Vec::new(),
            required_action: None,
            delta_fingerprint: None,
        };
        let retry_decision = FailureLaneDecision {
            decision: FailureLaneDecisionKind::Retry,
            reason: "one more pass".to_string(),
            blocker_type: Some(BlockerType::QualityDefect),
            prerequisite: None,
            remainder: None,
        };

        let mut task = base_task("failed", TaskStatus::FailedPendingReview);
        ensure_metadata(&mut task)
            .attempt_ledger
            .push(lane_retry_entry());
        assert_eq!(failure_lane_auto_retries(&task), 1);
        // Budget not yet spent: retry may be applied.
        assert!(should_defer_failure_lane_decision(&task, &retry_decision).is_none());

        ensure_metadata(&mut task)
            .attempt_ledger
            .push(lane_retry_entry());
        assert_eq!(failure_lane_auto_retries(&task), 2);
        // Budget spent: a retry decision is deferred to the user…
        assert!(should_defer_failure_lane_decision(&task, &retry_decision).is_some());
        // …but a non-retry decision is still applied.
        let abandon = FailureLaneDecision {
            decision: FailureLaneDecisionKind::Abandon,
            reason: "unrecoverable".to_string(),
            blocker_type: None,
            prerequisite: None,
            remainder: None,
        };
        assert!(should_defer_failure_lane_decision(&task, &abandon).is_none());
    }

    #[test]
    fn failure_lane_decision_parses_with_and_without_fences() {
        let plain = parse_failure_lane_decision(
            r#"{"decision":"accept_partial","reason":"criteria substantively met"}"#,
        )
        .unwrap();
        assert_eq!(plain.decision, FailureLaneDecisionKind::AcceptPartial);

        let fenced = parse_failure_lane_decision(
            "```json\n{\"decision\":\"insert_prerequisite\",\"reason\":\"missing logs\",\"blockerType\":\"tool_limitation\",\"prerequisite\":{\"blockedTaskId\":\"t1\",\"reason\":\"logs skipped\",\"requiredEvidence\":[\"runtime logs\"],\"prerequisiteTitle\":\"Collect logs\",\"successCriteria\":[\"logs attached\"]}}\n```",
        )
        .unwrap();
        assert_eq!(fenced.decision, FailureLaneDecisionKind::InsertPrerequisite);
        assert_eq!(fenced.blocker_type, Some(BlockerType::ToolLimitation));

        assert!(parse_failure_lane_decision("no json here").is_err());
    }

    #[test]
    fn reviewer_messages_include_readiness_failure_for_judgment() {
        let mut report = ready_report();
        report.review_ready = false;
        report.observations = vec!["No read of declared source input was observed".to_string()];
        let packet = ReviewerEvidencePacket {
            evidence: ready_evidence(),
            readiness_report: report,
            evidence_fingerprint: "fingerprint".to_string(),
        };
        let root = std::env::temp_dir().join(format!("cd-reviewer-lane-{}", std::process::id()));
        let paths = crate::paths::CodeDwellerPaths::from_roots(
            root.clone(),
            "test".to_string(),
            root.join("src"),
        );

        let messages = build_reviewer_messages(
            &paths,
            &base_task("sub-1", TaskStatus::PendingAgentReview),
            &packet,
        )
        .unwrap();
        let serialized = serde_json::to_string(&messages).unwrap();

        assert!(serialized.contains("advisory output from an automated scanner"));
        assert!(serialized.contains("No read of declared source input"));
        assert!(serialized.contains("completion criteria decides the verdict"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn reviewer_messages_advertise_repair_packet_and_rejection_taxonomy() {
        let packet = ReviewerEvidencePacket {
            evidence: ready_evidence(),
            readiness_report: ready_report(),
            evidence_fingerprint: "fingerprint".to_string(),
        };
        let root =
            std::env::temp_dir().join(format!("cd-reviewer-contract-{}", std::process::id()));
        let paths = crate::paths::CodeDwellerPaths::from_roots(
            root.clone(),
            "test".to_string(),
            root.join("src"),
        );
        let messages = build_reviewer_messages(
            &paths,
            &base_task("sub-1", TaskStatus::PendingAgentReview),
            &packet,
        )
        .unwrap();
        let serialized = serde_json::to_string(&messages).unwrap();

        for required in [
            "correctionPacket",
            "requiredDelta",
            "doNotRedo",
            "nextWorkerInstruction",
            "wrong_format",
            "semantic_mismatch",
            "acceptable_substitution",
            "permission_blocked",
            "dependency_unavailable",
        ] {
            assert!(
                serialized.contains(required),
                "missing reviewer contract term {required}"
            );
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn reviewer_packet_carries_real_command_records() {
        // C1/D2 (evidence-pipeline spec): the packet must include the actual
        // commandRan records (exit code, output summaries) — evidence the
        // derivation layer does not interpret — and advertise the C2
        // read_task_observations tool.
        let root = std::env::temp_dir().join(format!(
            "cd-reviewer-cmdev-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let paths = crate::paths::CodeDwellerPaths::from_roots(
            root.clone(),
            "test".to_string(),
            root.join("src"),
        );
        paths.ensure_directories().unwrap();
        let task = base_task("sub-1", TaskStatus::PendingAgentReview);

        // Writer-shaped command record (contract test: real writer, never
        // hand-rolled JSON).
        let mut args = std::collections::BTreeMap::new();
        args.insert("command".to_string(), serde_json::json!("bun test"));
        let output = serde_json::json!({
            "command": "bun test",
            "cwd": "E:\\repo",
            "runtime": "powershell",
            "exitCode": 0,
            "stdout": "11 pass\n0 fail",
            "stderr": "",
        });
        let command_obs = crate::tools::build_command_observation(
            "call-1",
            &args,
            Some(&output),
            true,
            "2026-07-11T01:07:41Z",
        )
        .expect("command observation");
        crate::task_board::append_observation(&paths, &task.task_id, &command_obs).unwrap();

        let packet = ReviewerEvidencePacket {
            evidence: ready_evidence(),
            readiness_report: ready_report(),
            evidence_fingerprint: "fingerprint".to_string(),
        };
        let messages = build_reviewer_messages(&paths, &task, &packet).unwrap();
        let serialized = serde_json::to_string(&messages).unwrap();

        assert!(serialized.contains("commandEvidence"));
        assert!(serialized.contains("bun test"));
        assert!(serialized.contains("exitCode"));
        assert!(serialized.contains("11 pass"));
        assert!(serialized.contains("read_task_observations"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn prerequisite_gets_minimal_fresh_inputs_not_parent_clone() {
        // D1 (evidence-pipeline spec): the prereq must not inherit the blocked
        // task's source_inputs (irrelevant re-read demands) nor its
        // artifact_write:false (coordination-only carve-out trap), nor its
        // dependency contracts.
        use crate::agentic_types::{ResolvedInputKind, ResolvedSourceInput, ResolvedTaskInputs};
        let mut blocked = base_task("blocked", TaskStatus::FailedPendingReview);
        if let Some(meta) = blocked.agentic.as_mut() {
            meta.resolved_inputs = Some(ResolvedTaskInputs {
                source_inputs: vec![ResolvedSourceInput {
                    name: "gitDiffModel.ts".to_string(),
                    path: "src/lib/gitDiffModel.ts".to_string(),
                    kind: ResolvedInputKind::File,
                    exists: true,
                    approved_root: true,
                    kind_matches: true,
                }],
                artifact_write: false,
                ..ResolvedTaskInputs::default()
            });
        }
        let mut tasks = vec![blocked];
        let decision = FailureLaneDecision {
            decision: FailureLaneDecisionKind::InsertPrerequisite,
            reason: "acquire command evidence".to_string(),
            blocker_type: Some(BlockerType::ToolLimitation),
            prerequisite: Some(crate::agentic_types::PrerequisiteTaskRequest {
                blocked_task_id: "blocked".to_string(),
                reason: "acquire command evidence".to_string(),
                required_evidence: vec!["recorded test run".to_string()],
                prerequisite_title: "Run and record targeted verification".to_string(),
                success_criteria: vec!["recorded exit code".to_string()],
                evidence_kinds: vec![crate::agentic_types::EvidenceKind::CommandOutput],
            }),
            remainder: None,
        };
        let outcome =
            apply_failure_lane_decision_to_tasks(&mut tasks, "blocked", decision).unwrap();
        let prerequisite_id = match outcome.action {
            FailureLaneAction::PrerequisiteInserted {
                prerequisite_task_id,
            } => prerequisite_task_id,
            other => panic!("expected prerequisite insertion, got {other:?}"),
        };
        let prerequisite = tasks
            .iter()
            .find(|task| task.task_id == prerequisite_id)
            .unwrap();
        let meta = prerequisite.agentic.as_ref().unwrap();
        let inputs = meta.resolved_inputs.as_ref().unwrap();
        assert!(
            inputs.source_inputs.is_empty(),
            "prereq must not inherit the parent's source-input obligations"
        );
        assert!(inputs.dependency_inputs.is_empty());
        assert!(meta.dependency_contracts.is_empty());
    }

    #[test]
    fn prerequisite_depth_cap_and_criteria_dedup_reject_with_user_decision() {
        // D3 (evidence-pipeline spec): both guard failures must surface as
        // errors naming the user decision, never silently spawn.
        let mut deep = base_task("blocked-deep", TaskStatus::FailedPendingReview);
        if let Some(meta) = deep.agentic.as_mut() {
            meta.prerequisite_depth = MAX_PREREQUISITE_DEPTH;
        }
        let mut tasks = vec![deep];
        let request = crate::agentic_types::PrerequisiteTaskRequest {
            blocked_task_id: "blocked-deep".to_string(),
            reason: "need evidence".to_string(),
            required_evidence: vec!["evidence".to_string()],
            prerequisite_title: "Collect evidence".to_string(),
            success_criteria: vec!["evidence collected".to_string()],
            evidence_kinds: Vec::new(),
        };
        let decision = FailureLaneDecision {
            decision: FailureLaneDecisionKind::InsertPrerequisite,
            reason: "need evidence".to_string(),
            blocker_type: Some(BlockerType::ToolLimitation),
            prerequisite: Some(request.clone()),
            remainder: None,
        };
        let error =
            apply_failure_lane_decision_to_tasks(&mut tasks, "blocked-deep", decision).unwrap_err();
        assert!(format!("{error:?}").contains("depth cap"));

        // Dedup guard: prerequisite restating the blocked task's own criteria.
        let mut restated = base_task("blocked-restate", TaskStatus::FailedPendingReview);
        restated.completion_criteria = Some("evidence collected".to_string());
        let mut tasks = vec![restated];
        let decision = FailureLaneDecision {
            decision: FailureLaneDecisionKind::InsertPrerequisite,
            reason: "need evidence".to_string(),
            blocker_type: Some(BlockerType::ToolLimitation),
            prerequisite: Some(request),
            remainder: None,
        };
        let error = apply_failure_lane_decision_to_tasks(&mut tasks, "blocked-restate", decision)
            .unwrap_err();
        assert!(format!("{error:?}").contains("restates"));
    }

    #[test]
    fn classifies_reviewer_inference_failures() {
        assert_eq!(
            classify_reviewer_inference_failure("No model loaded. Call load_model() first."),
            InferenceFailureClass::LocalModelUnavailable
        );
        assert_eq!(
            classify_reviewer_inference_failure("UND_ERR_HEADERS_TIMEOUT"),
            InferenceFailureClass::ProviderTransportFailure
        );
        assert_eq!(
            classify_reviewer_inference_failure("HTTP 429 rate limit"),
            InferenceFailureClass::RateLimit
        );
        assert_eq!(
            classify_reviewer_inference_failure("HTTP 401 unauthorized"),
            InferenceFailureClass::AuthenticationFailure
        );
        assert_eq!(
            classify_reviewer_inference_failure("missing provider config"),
            InferenceFailureClass::PermanentConfigurationError
        );
    }
}
