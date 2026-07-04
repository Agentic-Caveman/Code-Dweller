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
/// Fallback system prompt for the automated CAVEMAN failure lane. Used when no
/// `CAVEMAN.md` soul file exists on disk. Encodes the E2E-doc decision
/// semantics (§10.3/§13): backend owns structure, CAVEMAN owns judgment.
const FAILURE_LANE_FALLBACK_PROMPT: &str = "You are CAVEMAN operating the failure lane for a failed delegated subtask. \
Decide how the task proceeds. Judge only from the packet; do not invent evidence. \
Decision semantics: \
`retry` is allowed only for quality_defect or scope_mismatch blockers — the worker had what it needed and produced insufficient work. \
`insert_prerequisite` is required for missing_input, tool_limitation, or dependency_missing blockers — retrying as-is is futile; author a prerequisite that acquires the missing evidence or dependency. \
`accept_partial` when the completed work substantively satisfies the completion criteria despite the rejection. \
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
#[allow(dead_code)]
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum FailureLaneAction {
    Retried,
    AcceptedPartial,
    Abandoned,
    PrerequisiteInserted { prerequisite_task_id: String },
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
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
            "skippedLargeFilesUnhandled": evidence.skipped_large_files_unhandled,
            "missingDependencies": evidence.missing_dependencies,
        },
        "readiness": {
            "reviewReady": readiness_report.review_ready,
            "hardBlockers": readiness_report.hard_blockers,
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
    let mut payload = json!({
        "taskId": task.task_id,
        "parentTaskId": parent_task_id(task),
        "taskDescription": task.description,
        "completionCriteria": task.completion_criteria,
        "expectedDeliverables": task.agentic.as_ref().map(|m| &m.expected_deliverables),
        "sanitizedEvidenceSummary": packet.readiness_report.evidence_summary,
        "readinessReport": packet.readiness_report,
        "derivedEvidence": packet.evidence,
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
            "content": format!("Review this delegated subtask. The deterministic readiness report is included; if it lists hard blockers or missing evidence, judge whether the worker still satisfied the task, needs retry, or should be rejected.\n\n{payload}"),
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
    let deliverable = task
        .agentic
        .as_ref()
        .and_then(|metadata| metadata.expected_deliverables.first().cloned())
        .unwrap_or_else(|| ExpectedDeliverable {
            id: if partial {
                "partial-result".to_string()
            } else {
                "result".to_string()
            },
            kind: ExpectedDeliverableKind::InlineSummary,
            path: String::new(),
            description: "Reviewer accepted result".to_string(),
        });
    let metadata = ensure_metadata(task);
    metadata.deliverables.push(DeliverableRecord {
        id: deliverable.id,
        task_id,
        kind: deliverable.kind,
        path: deliverable.path,
        summary: summary.to_string(),
        accepted_at: now(),
    });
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

            if previous_rejections >= MAX_REVIEW_ATTEMPTS {
                transition_task_status(
                    &mut tasks[index],
                    TaskStatus::FailedPendingReview,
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
            events.push(event(
                ReviewerLaneEventType::SubtaskFailureDecision,
                json!({
                    "taskId": task_id,
                    "parentTaskId": parent_task_id(&tasks[index]),
                    "decision": "accept_partial",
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
            let prerequisite_id = format!("task-prereq-{}", Uuid::new_v4());
            let blocked_meta = tasks[index].agentic.clone().unwrap_or_default();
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
    TaskBoardTask {
        id: task_id.to_string(),
        task_id: task_id.to_string(),
        description: request.prerequisite_title.clone(),
        status: TaskStatus::Queued,
        created: now(),
        source: "failure-lane-prerequisite".to_string(),
        host_message_id: None,
        locked_at: None,
        assigned_agent: Some("RESEARCH".to_string()),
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
            soul_id: Some("RESEARCH".to_string()),
            executable: Some(true),
            resolved_inputs: blocked_meta.resolved_inputs.clone(),
            dependency_contracts: blocked_meta.dependency_contracts.clone(),
            expected_deliverables: vec![ExpectedDeliverable {
                id: "prerequisite-evidence".to_string(),
                kind: ExpectedDeliverableKind::InlineSummary,
                path: String::new(),
                description: evidence_description,
            }],
            evidence_checks: request
                .required_evidence
                .iter()
                .map(|evidence| EvidenceCheck {
                    id: format!("prerequisite-{}", evidence.replace(' ', "-")),
                    description: evidence.clone(),
                    severity: EvidenceSeverity::ReviewNote,
                    satisfied: false,
                })
                .collect(),
            scoped_tools: vec![
                "read_file".to_string(),
                "read_json".to_string(),
                "search_files".to_string(),
            ],
            // The success criteria come from the reviewer's prerequisite
            // request — CAVEMAN-authority — so the delegation gate passes.
            completion_criteria_source: Some("CAVEMAN".to_string()),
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

fn failure_class_str(class: InferenceFailureClass) -> &'static str {
    match class {
        InferenceFailureClass::LocalModelUnavailable => "local_model_unavailable",
        InferenceFailureClass::ProviderTransportFailure => "provider_transport_failure",
        InferenceFailureClass::RateLimit => "rate_limit",
        InferenceFailureClass::AuthenticationFailure => "authentication_failure",
        InferenceFailureClass::PermanentConfigurationError => "permanent_configuration_error",
        InferenceFailureClass::OutputBudgetExhausted => "output_budget_exhausted",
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
    if finish_reason == Some("length") {
        InferenceFailureClass::OutputBudgetExhausted
    } else {
        InferenceFailureClass::Unknown
    }
}

fn review_retry_delay_ms(retry_count: u32) -> u64 {
    2_u64.saturating_pow(retry_count).saturating_mul(2000)
}

#[allow(dead_code)]
pub(crate) fn pending_review_has_wake_source(task: &TaskBoardTask) -> bool {
    if task.status != TaskStatus::PendingAgentReview {
        return false;
    }
    let Some(retry) = task.review_retry.as_ref() else {
        return false;
    };
    matches!(
        retry.failure_class,
        Some(InferenceFailureClass::LocalModelUnavailable)
    ) || retry.next_retry_ts.is_some()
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
    verdict: ReviewerVerdict,
) -> CommandResult<TaskBoardTask> {
    let mut tasks = task_board::read_tasks(paths)?;
    let task = tasks
        .iter()
        .find(|candidate| candidate.task_id == task_id)
        .cloned()
        .ok_or_else(|| CommandError::SubAgentFailed(format!("task not found: {task_id}")))?;
    let packet = load_reviewer_evidence_packet(paths, &task)?;
    let outcome = apply_reviewer_verdict_to_tasks(
        &mut tasks,
        task_id,
        verdict,
        &packet.evidence_fingerprint,
        &packet.readiness_report,
        &packet.evidence,
    )?;
    task_board::write_tasks(paths, &tasks)?;
    crate::task_board::try_recompute_phases(app, paths, &outcome.task);
    emit_reviewer_events(app, paths, &outcome.events)?;
    task_board::emit_board_updated(app, paths)?;
    // A verdict can complete a phase or requeue rework — re-pump so newly
    // eligible queued work spawns without waiting for an external wake.
    crate::task_executor::wake_from_app(
        app,
        crate::task_executor::QueueWakeTrigger::PhaseComplete,
        "reviewer verdict applied",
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
    let mut tasks = task_board::read_tasks(paths)?;
    let outcome = apply_failure_lane_decision_to_tasks(&mut tasks, task_id, decision)?;
    task_board::write_tasks(paths, &tasks)?;
    crate::task_board::try_recompute_phases(app, paths, &outcome.task);
    emit_reviewer_events(app, paths, &outcome.events)?;
    task_board::emit_board_updated(app, paths)?;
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
    if current.status != TaskStatus::FailedPendingReview {
        return Err(CommandError::SubAgentFailed(format!(
            "failure decision requires failed_pending_review (task is {:?})",
            current.status
        )));
    }
    let task = apply_failure_lane_decision_inner(&app, &paths, &task_id, decision)?;
    // A retry/prerequisite/partial decision can unblock queued work.
    crate::task_executor::wake_from_app(
        &app,
        crate::task_executor::QueueWakeTrigger::TaskStateChanged,
        "failure lane decision",
    );
    Ok(task)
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
                "prerequisiteTitle": "imperative title for the prerequisite task",
                "successCriteria": ["how the prerequisite is judged complete"]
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

pub(crate) fn start_failure_lane_for_task(app: &tauri::AppHandle, task_id: &str) {
    let app = app.clone();
    let task_id = task_id.to_string();
    tauri::async_runtime::spawn(async move {
        let _ = run_failure_lane_for_task_from_app(&app, &task_id).await;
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
        inference::{self, GenerateParams, InferenceState, InferenceToolConfig},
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
    let _ = task_board::emit_task_event(
        app,
        paths.inner(),
        ExecutionEventType::FailureLaneStarted,
        json!({
            "taskId": task_id,
            "decidedBy": "CAVEMAN",
            "blockerType": task.blocker_type.map(blocker_type_str),
            "autoRetriesUsed": auto_retries_used,
        }),
    );

    // Judgment-only call: no tools (the packet carries the evidence), output
    // uncapped for the same reason the reviewer is uncapped.
    let tool_config = InferenceToolConfig {
        enabled: false,
        model_tool_transport_policy: None,
        metadata: None,
        allowed_tools: Vec::new(),
    };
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
            ..GenerateParams::default()
        },
        request_id,
    )
    .await;

    let defer = |reason: String| {
        let _ = task_board::emit_task_event(
            app,
            paths.inner(),
            ExecutionEventType::FailureLaneDeferredToUser,
            json!({
                "taskId": task_id,
                "reason": crate::agentic_evidence::sanitize_content(&reason),
            }),
        );
    };

    let outcome = match result {
        Ok(outcome) => outcome,
        Err(error) => {
            defer(format!(
                "failure lane inference failed: {}",
                command_error_message(&error)
            ));
            return Err(error);
        }
    };
    let mut decision = match parse_failure_lane_decision(&outcome.generated_content) {
        Ok(decision) => decision,
        Err(error) => {
            defer(format!(
                "failure lane decision unparseable: {}",
                command_error_message(&error)
            ));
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
        defer(reason);
        return Ok(fresh);
    }
    match apply_failure_lane_decision_inner(app, paths.inner(), task_id, decision) {
        Ok(applied) => {
            // A retry/prerequisite/partial decision can unblock queued work.
            crate::task_executor::wake_from_app(
                app,
                crate::task_executor::QueueWakeTrigger::TaskStateChanged,
                "automated failure lane decision",
            );
            Ok(applied)
        }
        Err(error) => {
            // The backend guards rejected the model's decision (e.g. retry on a
            // prerequisite-type blocker). The task stays with the user.
            defer(format!(
                "failure lane decision rejected: {}",
                command_error_message(&error)
            ));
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
        let _ = run_reviewer_for_task_from_app(&app, &task_id).await;
    });
}

pub(crate) fn start_reviewer_recovery_sweep(app: &tauri::AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let Some(paths) = app.try_state::<CodeDwellerPaths>() else {
            return;
        };
        let Ok(tasks) = task_board::read_tasks(paths.inner()) else {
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
        autonomous::{AutonomousMode, AutonomousState},
        browser_controller::BrowserControllerState,
        inference::{self, GenerateParams, InferenceState, InferenceToolConfig},
        sidecar::LlamaSidecarState,
        subscription::SubscriptionState,
        task_board::TaskBoardState,
        tools::ToolExecutionMetadata,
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
    let packet = load_reviewer_evidence_packet(paths.inner(), &task)?;
    let messages = build_reviewer_messages(paths.inner(), &task, &packet)?;
    let allowed_tools = reviewer_allowed_tools()?;
    let tool_config = InferenceToolConfig {
        enabled: true,
        model_tool_transport_policy: None,
        metadata: Some(ToolExecutionMetadata {
            task_id: Some(task_id.to_string()),
            request_id: None,
            tool_call_id: None,
            // Host correlation carried from the task record (assigned at chat
            // launch), so reviewer tool/permission events attach to the chat bubble.
            host_message_id: task.host_message_id.clone(),
            // Agent reviewer path: no chat session — session-scoped grants never apply.
            session_id: None,
            autonomous_mode: Some(AutonomousMode::Autonomous),
            explicit_permission_granted: None,
            // SEC-ORIGIN-001: agent reviewer path; origin is derived (autonomous).
            origin: None,
            user_explicit_verbatim_shell: None,
            agent_id: Some(REVIEWER_SOUL.to_string()),
            binding_id: None,
            allowed_tools: Some(allowed_tools.clone()),
            require_active_binding: false,
            interaction_mode: None,
        }),
        allowed_tools,
    };
    let request_id = format!("reviewer-{task_id}-{}", Uuid::new_v4());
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

    match result {
        Ok(outcome) => {
            let finish_reason = outcome.done.finish_reason.clone();
            let raw = outcome.generated_content;
            let parsed = parse_reviewer_verdict_json(&raw).and_then(|verdict| {
                normalize_reviewer_verdict(verdict, &packet.readiness_report, &packet.evidence)
            });
            match parsed {
                Ok(normalized) => {
                    apply_reviewer_verdict_inner(app, paths.inner(), task_id, normalized)
                }
                Err(error) => {
                    handle_reviewer_inference_failure_inner(
                        app,
                        paths.inner(),
                        task_id,
                        classify_reviewer_parse_failure(finish_reason.as_deref()),
                    )?;
                    Err(error)
                }
            }
        }
        Err(error) => {
            let class = classify_reviewer_inference_failure(&command_error_message(&error));
            handle_reviewer_inference_failure_inner(app, paths.inner(), task_id, class)?;
            Err(error)
        }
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
    let mut tasks = task_board::read_tasks(paths)?;
    let index = tasks
        .iter()
        .position(|candidate| candidate.task_id == task_id)
        .ok_or_else(|| CommandError::SubAgentFailed(format!("task not found: {task_id}")))?;
    let events = apply_reviewer_inference_failure_to_task(&mut tasks[index], class)?;
    let task = tasks[index].clone();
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
    task_board::write_tasks(paths, &tasks)?;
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
        let _ = run_reviewer_for_task_from_app(&app, &task_id).await;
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
            ]
            .into_iter()
            .map(String::from)
            .collect::<Vec<_>>()
        );
    }

    fn ready_report() -> VerifierReport {
        VerifierReport {
            review_ready: true,
            hard_blockers: Vec::new(),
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
        assert_eq!(tasks[0].status, TaskStatus::FailedPendingReview);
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
            }),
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
        assert!(pending_review_has_wake_source(&local));

        let plain_pending = base_task("plain", TaskStatus::PendingAgentReview);
        assert!(!pending_review_has_wake_source(&plain_pending));

        let mut task = base_task("sub-1", TaskStatus::PendingAgentReview);
        apply_reviewer_inference_failure_to_task(
            &mut task,
            InferenceFailureClass::ProviderTransportFailure,
        )
        .unwrap();
        assert_eq!(task.status, TaskStatus::PendingAgentReview);
        assert!(pending_review_has_wake_source(&task));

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
        assert!(!pending_review_has_wake_source(&task));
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
            InferenceFailureClass::Unknown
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
        };

        let mut task = base_task("failed", TaskStatus::FailedPendingReview);
        ensure_metadata(&mut task).attempt_ledger.push(lane_retry_entry());
        assert_eq!(failure_lane_auto_retries(&task), 1);
        // Budget not yet spent: retry may be applied.
        assert!(should_defer_failure_lane_decision(&task, &retry_decision).is_none());

        ensure_metadata(&mut task).attempt_ledger.push(lane_retry_entry());
        assert_eq!(failure_lane_auto_retries(&task), 2);
        // Budget spent: a retry decision is deferred to the user…
        assert!(should_defer_failure_lane_decision(&task, &retry_decision).is_some());
        // …but a non-retry decision is still applied.
        let abandon = FailureLaneDecision {
            decision: FailureLaneDecisionKind::Abandon,
            reason: "unrecoverable".to_string(),
            blocker_type: None,
            prerequisite: None,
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
        assert_eq!(
            fenced.decision,
            FailureLaneDecisionKind::InsertPrerequisite
        );
        assert_eq!(fenced.blocker_type, Some(BlockerType::ToolLimitation));

        assert!(parse_failure_lane_decision("no json here").is_err());
    }

    #[test]
    fn reviewer_messages_include_readiness_failure_for_judgment() {
        let mut report = ready_report();
        report.review_ready = false;
        report.hard_blockers = vec!["Source input not read".to_string()];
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

        assert!(serialized.contains("deterministic readiness report"));
        assert!(serialized.contains("Source input not read"));
        assert!(serialized.contains("needs retry"));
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
