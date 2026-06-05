use crate::{
    agentic_types::{
        AgentLaneRecord, AgentLaneStatus, AgenticTaskMetadata, AttemptLedgerEntry,
        DeliverableRecord, DependencyContract, EvidenceCheck, EvidenceSeverity,
        ExpectedDeliverable, ExpectedDeliverableKind, PhaseRecord, PhaseRegistry, PhaseState,
        ResolvedDependencyInput, ResolvedInputKind, ResolvedOutputRoot, ResolvedSourceInput,
        ResolvedTaskInputs, RetryConstraints, RetryScope, ReviewerDecision, ReviewerVerdict,
    },
    commands::{CommandError, CommandResult},
    execution_stream::{current_daily_log_path, ExecutionEventType},
    paths::CodeDwellerPaths,
    task_board::{
        clear_bindings, dissolve_binding_inner, emit_board_updated, emit_task_event,
        issue_binding_inner, normalize_agent, read_tasks, transition_task_status, write_tasks,
        TaskBoardState, TaskBoardTask, TaskIntakeStatus, TaskStatus,
    },
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::Path,
    thread,
    time::Duration,
};
use tauri::{AppHandle, State};

const T23_PREFIX: &str = "t23-";
const DEFAULT_PARALLEL_WORKER_SLOTS: usize = 2;
const REVIEWER_SOUL: &str = "REVIEWER";

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubAgentContextPackage {
    pub soul_file: String,
    pub task_description: String,
    pub completion_criteria: String,
    pub resolved_inputs: ResolvedTaskInputs,
    pub dependency_contracts: Vec<DependencyContract>,
    pub expected_deliverables: Vec<ExpectedDeliverable>,
    pub evidence_checks: Vec<EvidenceCheck>,
    #[serde(default)]
    pub retry_constraints: Option<RetryConstraints>,
    pub scoped_tools: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubAgentSnapshot {
    pub tasks: Vec<TaskBoardTask>,
    pub lanes: Vec<AgentLaneRecord>,
    pub phase_registry: Option<PhaseRegistry>,
    pub parent_task_id: Option<String>,
    pub plan_summary: Option<String>,
    pub timestamp: String,
}

#[derive(Debug)]
enum SpawnOutcome {
    Spawned(SubAgentContextPackage),
    FailedBeforeSpawn(String),
    DependencyBlocked,
    BlockedNoWorkerSlot,
}

#[tauri::command]
pub fn sub_agent_snapshot(paths: State<'_, CodeDwellerPaths>) -> CommandResult<SubAgentSnapshot> {
    let tasks = read_tasks(&paths)?
        .into_iter()
        .filter(|task| task.task_id.starts_with(T23_PREFIX))
        .collect::<Vec<_>>();
    let parent = tasks
        .iter()
        .rev()
        .find(|task| task.phase_registry.is_some())
        .cloned();
    let lanes = tasks
        .iter()
        .filter_map(|task| task.agentic.as_ref()?.lane_state.clone())
        .collect::<Vec<_>>();
    Ok(SubAgentSnapshot {
        tasks,
        lanes,
        phase_registry: parent.as_ref().and_then(|task| task.phase_registry.clone()),
        parent_task_id: parent.as_ref().map(|task| task.task_id.clone()),
        plan_summary: None,
        timestamp: now(),
    })
}

#[derive(Debug)]
struct ReadinessProbeResult {
    pre_spawn_readiness_blocks: bool,
    dependency_artifact_blocks: bool,
}

#[derive(Debug)]
struct WorkerSlotProbeResult {
    blocked_and_resumed: bool,
    active_lane: AgentLaneRecord,
    task_ids: Vec<String>,
}

#[derive(Debug)]
struct VerifierReport {
    review_ready: bool,
}

fn now() -> String {
    Local::now().to_rfc3339()
}

fn initial_phase_registry(coding_task_id: &str, writer_task_id: &str) -> PhaseRegistry {
    let mut registry = BTreeMap::new();
    registry.insert(
        "phase_build".to_string(),
        PhaseRecord {
            id: "phase_build".to_string(),
            description: "Build artifact".to_string(),
            depends_on: None,
            tasks: vec![coding_task_id.to_string()],
            state: PhaseState::Active,
        },
    );
    registry.insert(
        "phase_write".to_string(),
        PhaseRecord {
            id: "phase_write".to_string(),
            description: "Write handoff from accepted artifact".to_string(),
            depends_on: Some("phase_build".to_string()),
            tasks: vec![writer_task_id.to_string()],
            state: PhaseState::Waiting,
        },
    );
    registry.insert(
        "phase_final_judgment".to_string(),
        PhaseRecord {
            id: "phase_final_judgment".to_string(),
            description: "Final judgment phase".to_string(),
            depends_on: Some("phase_write".to_string()),
            tasks: Vec::new(),
            state: PhaseState::Waiting,
        },
    );
    registry
}

fn base_task(task_id: &str, description: &str, status: TaskStatus) -> TaskBoardTask {
    TaskBoardTask {
        id: task_id.to_string(),
        task_id: task_id.to_string(),
        description: description.to_string(),
        status,
        created: now(),
        source: "agentic-probe".to_string(),
        locked_at: None,
        assigned_agent: None,
        priority: Some("normal".to_string()),
        error: None,
        task_type: Some("agentic".to_string()),
        intake_status: Some(TaskIntakeStatus::Complete),
        activation_policy: None,
        completion_criteria: Some(
            "Satisfy the expected deliverables and evidence checks.".to_string(),
        ),
        context_injections: Vec::new(),
        has_unread_activity: None,
        agent_summary: None,
        reviewer_notes: None,
        rejection_history: Vec::new(),
        phase_registry: None,
        agentic: None,
        state_history: Vec::new(),
    }
}

fn agentic_parent_task(task_id: &str, phase_registry: PhaseRegistry) -> TaskBoardTask {
    let mut task = base_task(
        task_id,
        "T-23 parent task with durable phase registry.",
        TaskStatus::Active,
    );
    task.task_type = Some("agentic_parent".to_string());
    task.phase_registry = Some(phase_registry);
    task.agentic = Some(AgenticTaskMetadata {
        executable: Some(true),
        ..AgenticTaskMetadata::default()
    });
    task
}

#[allow(clippy::too_many_arguments)]
fn agentic_subtask(
    task_id: &str,
    parent_task_id: &str,
    phase_id: &str,
    soul_id: &str,
    description: &str,
    source_file: &Path,
    output_root: &Path,
    dependency_inputs: Vec<ResolvedDependencyInput>,
    expected_deliverables: Vec<ExpectedDeliverable>,
    hard_blockers_satisfied: bool,
) -> TaskBoardTask {
    let mut task = base_task(task_id, description, TaskStatus::Queued);
    let source_input = ResolvedSourceInput {
        name: "primary".to_string(),
        path: source_file.to_string_lossy().to_string(),
        kind: ResolvedInputKind::File,
        exists: source_file.is_file(),
        approved_root: true,
        kind_matches: true,
    };
    let output = ResolvedOutputRoot {
        path: output_root.to_string_lossy().to_string(),
        parent_exists: output_root.parent().is_some_and(|parent| parent.exists()),
        approved_root: true,
        creatable: true,
    };
    let expected_ids = expected_deliverables
        .iter()
        .map(|deliverable| deliverable.id.clone())
        .collect::<Vec<_>>();
    let dependency_contracts = dependency_inputs
        .iter()
        .map(|dependency| DependencyContract {
            from_phase: dependency.from_phase.clone(),
            deliverable: dependency.deliverable.clone(),
            required: true,
            resolved_path: dependency.path.clone(),
        })
        .collect::<Vec<_>>();
    task.assigned_agent = Some(soul_id.to_string());
    task.agentic = Some(AgenticTaskMetadata {
        parent_task_id: Some(parent_task_id.to_string()),
        phase_id: Some(phase_id.to_string()),
        soul_id: Some(soul_id.to_string()),
        executable: Some(true),
        resolved_inputs: Some(ResolvedTaskInputs {
            source_inputs: vec![source_input],
            output_root: output,
            dependency_inputs,
        }),
        dependency_contracts,
        expected_deliverables,
        evidence_checks: expected_ids
            .into_iter()
            .map(|id| EvidenceCheck {
                id: format!("evidence-{id}"),
                description: format!("{id} exists and was referenced"),
                severity: EvidenceSeverity::HardBlocker,
                satisfied: hard_blockers_satisfied,
            })
            .collect(),
        retry_constraints: None,
        attempt_ledger: Vec::new(),
        deliverables: Vec::new(),
        reviewer_verdict: None,
        blocked_reason: None,
        lane_state: None,
        scoped_tools: scoped_tools_for_soul(soul_id),
    });
    task
}

fn expected_file(id: &str, path: &Path) -> ExpectedDeliverable {
    ExpectedDeliverable {
        id: id.to_string(),
        kind: ExpectedDeliverableKind::File,
        path: path.to_string_lossy().to_string(),
        description: format!("Expected file deliverable {id}"),
    }
}

fn scoped_tools_for_soul(soul_id: &str) -> Vec<String> {
    match soul_id {
        "CODING" => vec![
            "read_file",
            "write_file",
            "write_file_chunked",
            "run_command",
        ],
        "WRITER" => vec!["read_file", "write_file", "write_file_chunked"],
        "RESEARCH" => vec!["read_file", "read_json", "search_files"],
        REVIEWER_SOUL => vec!["read_file", "read_json"],
        _ => vec!["read_file"],
    }
    .into_iter()
    .map(ToString::to_string)
    .collect()
}

fn worker_pool_souls() -> Vec<&'static str> {
    vec!["RESEARCH", "CODING", "WRITER"]
}

fn spawn_sub_agent_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    board_state: &TaskBoardState,
    task_id: &str,
    agent_id: &str,
) -> CommandResult<SpawnOutcome> {
    let mut tasks = read_tasks(paths)?;
    let active_workers = active_worker_count(&tasks);
    let task = tasks
        .iter_mut()
        .find(|candidate| candidate.task_id == task_id)
        .ok_or_else(|| CommandError::SubAgentFailed(format!("task not found: {task_id}")))?;
    let metadata = task.agentic.as_mut().ok_or_else(|| {
        CommandError::SubAgentFailed(format!("agentic metadata missing for task: {task_id}"))
    })?;
    if metadata.soul_id.as_deref() == Some(REVIEWER_SOUL) {
        return Err(CommandError::SubAgentFailed(
            "REVIEWER cannot be spawned as a worker".to_string(),
        ));
    }
    if active_workers >= DEFAULT_PARALLEL_WORKER_SLOTS {
        metadata.blocked_reason = Some("blocked_no_worker_slot".to_string());
        metadata.lane_state = Some(lane_record(
            agent_id,
            task_id,
            AgentLaneStatus::Blocked,
            false,
        ));
        write_tasks(paths, &tasks)?;
        emit_agentic_event(
            app,
            paths,
            ExecutionEventType::QueueSkippedBlocked,
            json!({ "taskId": task_id, "reason": "blocked_no_worker_slot" }),
        )?;
        emit_board_updated(app, paths)?;
        return Ok(SpawnOutcome::BlockedNoWorkerSlot);
    }
    if let Some(reason) = readiness_failure(metadata) {
        if reason == "dependency_artifact_unavailable" {
            metadata.blocked_reason = Some(reason.to_string());
            metadata.lane_state = Some(lane_record(
                agent_id,
                task_id,
                AgentLaneStatus::Blocked,
                false,
            ));
            write_tasks(paths, &tasks)?;
            emit_agentic_event(
                app,
                paths,
                ExecutionEventType::QueueSkippedBlocked,
                json!({ "taskId": task_id, "reason": reason }),
            )?;
            emit_board_updated(app, paths)?;
            return Ok(SpawnOutcome::DependencyBlocked);
        }
        task.error = Some(reason.to_string());
        metadata.blocked_reason = Some(reason.to_string());
        metadata.lane_state = Some(lane_record(
            agent_id,
            task_id,
            AgentLaneStatus::FailedReview,
            false,
        ));
        transition_task_status(
            task,
            TaskStatus::FailedPendingReview,
            Some("pre-spawn-readiness".to_string()),
        );
        write_tasks(paths, &tasks)?;
        emit_agentic_event(
            app,
            paths,
            ExecutionEventType::SubtaskFailedReview,
            json!({ "taskId": task_id, "reason": reason }),
        )?;
        emit_board_updated(app, paths)?;
        return Ok(SpawnOutcome::FailedBeforeSpawn(reason.to_string()));
    }
    metadata.blocked_reason = None;
    metadata.lane_state = Some(lane_record(
        agent_id,
        task_id,
        AgentLaneStatus::Active,
        false,
    ));
    let context = build_context_package(paths, task)?;
    write_tasks(paths, &tasks)?;
    let _ = issue_binding_inner(app, paths, board_state, agent_id, task_id)?;
    emit_agentic_event(
        app,
        paths,
        ExecutionEventType::SubAgentSpawned,
        json!({
            "taskId": task_id,
            "agentId": normalize_agent(agent_id),
            "soulLabel": format!("{}.md", normalize_agent(agent_id)),
            "contextKeys": context_keys(&context)
        }),
    )?;
    Ok(SpawnOutcome::Spawned(context))
}

fn active_worker_count(tasks: &[TaskBoardTask]) -> usize {
    tasks
        .iter()
        .filter(|task| {
            task.agentic
                .as_ref()
                .and_then(|metadata| metadata.lane_state.as_ref())
                .is_some_and(|lane| lane.status == AgentLaneStatus::Active)
        })
        .count()
}

fn build_context_package(
    paths: &CodeDwellerPaths,
    task: &TaskBoardTask,
) -> CommandResult<SubAgentContextPackage> {
    let metadata = task.agentic.as_ref().ok_or_else(|| {
        CommandError::SubAgentFailed(format!(
            "agentic metadata missing for task: {}",
            task.task_id
        ))
    })?;
    let soul_id = metadata.soul_id.as_deref().ok_or_else(|| {
        CommandError::SubAgentFailed(format!("soul id missing for task: {}", task.task_id))
    })?;
    let soul_path = paths.cavemen.join(format!("{soul_id}.md"));
    let soul_file = fs::read_to_string(&soul_path).map_err(|error| {
        CommandError::SubAgentFailed(format!("read soul {}: {error}", soul_path.display()))
    })?;
    Ok(SubAgentContextPackage {
        soul_file,
        task_description: task.description.clone(),
        completion_criteria: task.completion_criteria.clone().unwrap_or_default(),
        resolved_inputs: metadata.resolved_inputs.clone().ok_or_else(|| {
            CommandError::SubAgentFailed(format!(
                "resolved inputs missing for task: {}",
                task.task_id
            ))
        })?,
        dependency_contracts: metadata.dependency_contracts.clone(),
        expected_deliverables: metadata.expected_deliverables.clone(),
        evidence_checks: metadata.evidence_checks.clone(),
        retry_constraints: metadata.retry_constraints.clone(),
        scoped_tools: metadata.scoped_tools.clone(),
    })
}

fn context_keys(context: &SubAgentContextPackage) -> Vec<String> {
    serde_json::to_value(context)
        .ok()
        .and_then(|value| {
            value
                .as_object()
                .map(|object| object.keys().cloned().collect::<Vec<_>>())
        })
        .unwrap_or_default()
}

fn context_isolated(context: &SubAgentContextPackage) -> bool {
    let expected = [
        "soulFile",
        "taskDescription",
        "completionCriteria",
        "resolvedInputs",
        "dependencyContracts",
        "expectedDeliverables",
        "evidenceChecks",
        "retryConstraints",
        "scopedTools",
    ]
    .into_iter()
    .collect::<HashSet<_>>();
    serde_json::to_value(context).ok().and_then(|value| {
        value.as_object().map(|object| {
            object.keys().map(String::as_str).collect::<HashSet<_>>() == expected
                && !value.to_string().contains("conversationHistory")
                && !value.to_string().contains("knowledgeGraph")
                && !value.to_string().contains("userName")
        })
    }) == Some(true)
}

fn readiness_failure(metadata: &AgenticTaskMetadata) -> Option<&'static str> {
    let inputs = metadata.resolved_inputs.as_ref()?;
    for input in &inputs.source_inputs {
        if !input.exists {
            return Some("source_input_missing");
        }
        if !input.approved_root {
            return Some("source_input_out_of_root");
        }
        if !input.kind_matches {
            return Some("source_input_wrong_kind");
        }
    }
    if !inputs.output_root.parent_exists
        || !inputs.output_root.approved_root
        || !inputs.output_root.creatable
    {
        return Some("output_root_unavailable");
    }
    if inputs
        .dependency_inputs
        .iter()
        .any(|dependency| !dependency.available)
    {
        return Some("dependency_artifact_unavailable");
    }
    None
}

fn submit_subagent_for_review_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    board_state: &TaskBoardState,
    agent_id: &str,
    task_id: &str,
    summary: &str,
) -> CommandResult<TaskBoardTask> {
    let mut tasks = read_tasks(paths)?;
    let task = tasks
        .iter_mut()
        .find(|candidate| candidate.task_id == task_id)
        .ok_or_else(|| CommandError::SubAgentFailed(format!("task not found: {task_id}")))?;
    task.agent_summary = Some(summary.trim().to_string());
    task.has_unread_activity = Some(true);
    if let Some(metadata) = task.agentic.as_mut() {
        metadata.lane_state = Some(lane_record(
            agent_id,
            task_id,
            AgentLaneStatus::PendingReview,
            false,
        ));
    }
    transition_task_status(
        task,
        TaskStatus::PendingAgentReview,
        Some(normalize_agent(agent_id)),
    );
    let next = task.clone();
    write_tasks(paths, &tasks)?;
    let _ = dissolve_binding_inner(app, paths, board_state, agent_id)?;
    emit_agentic_event(
        app,
        paths,
        ExecutionEventType::SubtaskPendingReview,
        json!({ "taskId": task_id, "agentId": normalize_agent(agent_id) }),
    )?;
    emit_board_updated(app, paths)?;
    Ok(next)
}

fn fail_subagent_for_review_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    board_state: &TaskBoardState,
    agent_id: &str,
    task_id: &str,
    error: &str,
) -> CommandResult<TaskBoardTask> {
    let mut tasks = read_tasks(paths)?;
    let task = tasks
        .iter_mut()
        .find(|candidate| candidate.task_id == task_id)
        .ok_or_else(|| CommandError::SubAgentFailed(format!("task not found: {task_id}")))?;
    task.error = Some(error.trim().to_string());
    if let Some(metadata) = task.agentic.as_mut() {
        metadata.lane_state = Some(lane_record(
            agent_id,
            task_id,
            AgentLaneStatus::FailedReview,
            false,
        ));
    }
    transition_task_status(
        task,
        TaskStatus::FailedPendingReview,
        Some(normalize_agent(agent_id)),
    );
    let next = task.clone();
    write_tasks(paths, &tasks)?;
    let _ = dissolve_binding_inner(app, paths, board_state, agent_id)?;
    emit_agentic_event(
        app,
        paths,
        ExecutionEventType::SubtaskFailedReview,
        json!({ "taskId": task_id, "agentId": normalize_agent(agent_id), "error": error }),
    )?;
    emit_board_updated(app, paths)?;
    Ok(next)
}

fn deterministic_verifier(task: &TaskBoardTask) -> CommandResult<VerifierReport> {
    let metadata = task.agentic.as_ref().ok_or_else(|| {
        CommandError::SubAgentFailed(format!(
            "agentic metadata missing for task: {}",
            task.task_id
        ))
    })?;
    let review_ready = metadata
        .evidence_checks
        .iter()
        .filter(|check| check.severity == EvidenceSeverity::HardBlocker)
        .all(|check| check.satisfied);
    Ok(VerifierReport { review_ready })
}

fn apply_verifier_reject(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    task_id: &str,
    summary: &str,
) -> CommandResult<TaskBoardTask> {
    let retry = RetryConstraints {
        attempt: 1,
        scope: Some(RetryScope::LogicOnly),
        preserve: vec!["resolved inputs".to_string()],
        change_only: vec!["failed evidence".to_string()],
        forbidden: vec!["unrelated files".to_string()],
        required_tools: Vec::new(),
        reason: summary.to_string(),
    };
    let mut tasks = read_tasks(paths)?;
    let task = tasks
        .iter_mut()
        .find(|candidate| candidate.task_id == task_id)
        .ok_or_else(|| CommandError::SubAgentFailed(format!("task not found: {task_id}")))?;
    let metadata = ensure_metadata(task);
    metadata.retry_constraints = Some(retry.clone());
    metadata.attempt_ledger.push(AttemptLedgerEntry {
        at: now(),
        actor: "SYSTEM_VERIFIER".to_string(),
        decision: "reject".to_string(),
        summary: summary.to_string(),
        model_called: false,
        retry_constraints: Some(retry),
    });
    transition_task_status(
        task,
        TaskStatus::Queued,
        Some("SYSTEM_VERIFIER".to_string()),
    );
    let next = task.clone();
    write_tasks(paths, &tasks)?;
    emit_agentic_event(
        app,
        paths,
        ExecutionEventType::DeliverableRejected,
        json!({ "taskId": task_id, "actor": "SYSTEM_VERIFIER", "modelCalled": false }),
    )?;
    emit_agentic_event(
        app,
        paths,
        ExecutionEventType::TaskRequeuedForRework,
        json!({ "taskId": task_id, "reason": summary }),
    )?;
    emit_board_updated(app, paths)?;
    Ok(next)
}

fn apply_reviewer_verdict_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    task_id: &str,
    verdict: ReviewerVerdict,
) -> CommandResult<TaskBoardTask> {
    let mut tasks = read_tasks(paths)?;
    let task = tasks
        .iter_mut()
        .find(|candidate| candidate.task_id == task_id)
        .ok_or_else(|| CommandError::SubAgentFailed(format!("task not found: {task_id}")))?;
    let metadata = ensure_metadata(task);
    metadata.reviewer_verdict = Some(verdict.clone());
    metadata.attempt_ledger.push(AttemptLedgerEntry {
        at: now(),
        actor: REVIEWER_SOUL.to_string(),
        decision: match verdict.decision {
            ReviewerDecision::Accept => "accept",
            ReviewerDecision::Reject => "reject",
        }
        .to_string(),
        summary: verdict.summary.clone(),
        model_called: true,
        retry_constraints: None,
    });
    match verdict.decision {
        ReviewerDecision::Accept => {
            if let Some(deliverable) = metadata.expected_deliverables.first() {
                metadata.deliverables.push(DeliverableRecord {
                    id: deliverable.id.clone(),
                    task_id: task_id.to_string(),
                    kind: deliverable.kind.clone(),
                    path: deliverable.path.clone(),
                    summary: verdict.summary.clone(),
                    accepted_at: now(),
                });
            }
            let soul_id = metadata
                .soul_id
                .clone()
                .unwrap_or_else(|| "worker".to_string());
            metadata.lane_state = Some(lane_record(
                &soul_id,
                task_id,
                AgentLaneStatus::Completed,
                true,
            ));
            transition_task_status(task, TaskStatus::Completed, Some(REVIEWER_SOUL.to_string()));
            let next = task.clone();
            write_tasks(paths, &tasks)?;
            emit_agentic_event(
                app,
                paths,
                ExecutionEventType::DeliverableAccepted,
                json!({ "taskId": task_id, "actor": REVIEWER_SOUL }),
            )?;
            emit_agentic_event(
                app,
                paths,
                ExecutionEventType::TaskCompleted,
                json!({ "taskId": task_id, "actor": REVIEWER_SOUL }),
            )?;
            emit_board_updated(app, paths)?;
            Ok(next)
        }
        ReviewerDecision::Reject => {
            let mut retry = RetryConstraints {
                attempt: metadata
                    .retry_constraints
                    .as_ref()
                    .map(|current| current.attempt.saturating_add(1))
                    .unwrap_or(1),
                scope: verdict.scope.clone(),
                preserve: verdict.preserve.clone(),
                change_only: verdict.change_only.clone(),
                forbidden: verdict.forbidden.clone(),
                required_tools: Vec::new(),
                reason: verdict.summary.clone(),
            };
            if verdict.scope == Some(RetryScope::TransportOnly) {
                retry.required_tools.push("write_file_chunked".to_string());
                retry
                    .forbidden
                    .push("repeat failed single-call write_file transport".to_string());
            }
            metadata.retry_constraints = Some(retry.clone());
            if let Some(entry) = metadata.attempt_ledger.last_mut() {
                entry.retry_constraints = Some(retry);
            }
            transition_task_status(task, TaskStatus::Queued, Some(REVIEWER_SOUL.to_string()));
            let next = task.clone();
            write_tasks(paths, &tasks)?;
            emit_agentic_event(
                app,
                paths,
                ExecutionEventType::DeliverableRejected,
                json!({ "taskId": task_id, "actor": REVIEWER_SOUL, "scope": verdict.scope }),
            )?;
            emit_agentic_event(
                app,
                paths,
                ExecutionEventType::TaskRequeuedForRework,
                json!({ "taskId": task_id, "reason": verdict.summary }),
            )?;
            emit_board_updated(app, paths)?;
            Ok(next)
        }
    }
}

fn apply_reviewer_failure_decision(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    task_id: &str,
    summary: &str,
) -> CommandResult<TaskBoardTask> {
    let task = apply_reviewer_verdict_inner(
        app,
        paths,
        task_id,
        ReviewerVerdict {
            decision: ReviewerDecision::Reject,
            scope: Some(RetryScope::LogicOnly),
            findings: vec![summary.to_string()],
            summary: summary.to_string(),
            preserve: vec!["partial evidence".to_string()],
            change_only: vec!["failed scope".to_string()],
            forbidden: vec!["unrelated phase work".to_string()],
        },
    )?;
    emit_agentic_event(
        app,
        paths,
        ExecutionEventType::SubtaskFailureDecision,
        json!({ "taskId": task_id, "decision": "retry", "summary": summary }),
    )?;
    Ok(task)
}

fn create_planning_review_parent(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    task_id: &str,
    validation_code: &str,
) -> CommandResult<TaskBoardTask> {
    let mut registry = BTreeMap::new();
    registry.insert(
        "planning_error".to_string(),
        PhaseRecord {
            id: "planning_error".to_string(),
            description: "Planner validation error".to_string(),
            depends_on: None,
            tasks: Vec::new(),
            state: PhaseState::Blocked,
        },
    );
    let mut task = base_task(
        task_id,
        "Planner parse or validation failed; non-executable review parent.",
        TaskStatus::NeedsPlanningReview,
    );
    task.task_type = Some("agentic_planning_review".to_string());
    task.phase_registry = Some(registry);
    task.agentic = Some(AgenticTaskMetadata {
        executable: Some(false),
        blocked_reason: Some(validation_code.to_string()),
        ..AgenticTaskMetadata::default()
    });
    seed_task(task.clone(), paths)?;
    emit_agentic_event(
        app,
        paths,
        ExecutionEventType::PlanSurface,
        json!({
            "kind": "validation_error",
            "taskId": task_id,
            "validationCodes": [validation_code],
            "originalPlanChecksum": "t23-probe-invalid-plan"
        }),
    )?;
    Ok(task)
}

fn run_pre_spawn_readiness_probe(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    board_state: &TaskBoardState,
    stamp: &str,
    parent_task_id: &str,
    source_file: &Path,
    output_root: &Path,
) -> CommandResult<ReadinessProbeResult> {
    let cases = [
        ("missing", "source_input_missing"),
        ("out-root", "source_input_out_of_root"),
        ("wrong-kind", "source_input_wrong_kind"),
        ("bad-output", "output_root_unavailable"),
    ];
    let mut blocked = Vec::new();
    for (case, expected_reason) in cases {
        let task_id = format!("{T23_PREFIX}readiness-{case}-{stamp}");
        let mut task = agentic_subtask(
            &task_id,
            parent_task_id,
            "phase_build",
            "CODING",
            "Pre-spawn readiness blocker.",
            source_file,
            output_root,
            Vec::new(),
            vec![expected_file(
                case,
                &output_root.join(format!("{case}.txt")),
            )],
            true,
        );
        if let Some(metadata) = task.agentic.as_mut() {
            let inputs = metadata.resolved_inputs.as_mut().unwrap();
            match case {
                "missing" => inputs.source_inputs[0].exists = false,
                "out-root" => inputs.source_inputs[0].approved_root = false,
                "wrong-kind" => inputs.source_inputs[0].kind_matches = false,
                "bad-output" => inputs.output_root.creatable = false,
                _ => {}
            }
        }
        seed_task(task, paths)?;
        let outcome = spawn_sub_agent_inner(app, paths, board_state, &task_id, "CODING")?;
        let failed =
            matches!(outcome, SpawnOutcome::FailedBeforeSpawn(reason) if reason == expected_reason);
        let status_ok = task_by_id(paths, &task_id)?.status == TaskStatus::FailedPendingReview;
        blocked.push(failed && status_ok);
    }
    let dep_task_id = format!("{T23_PREFIX}readiness-dependency-{stamp}");
    let mut dep_task = agentic_subtask(
        &dep_task_id,
        parent_task_id,
        "phase_write",
        "WRITER",
        "Dependency artifact blocker.",
        source_file,
        output_root,
        vec![ResolvedDependencyInput {
            from_phase: "phase_build".to_string(),
            deliverable: "missing_artifact".to_string(),
            path: None,
            inline_evidence: None,
            available: false,
        }],
        vec![expected_file(
            "dependency",
            &output_root.join("dependency.txt"),
        )],
        true,
    );
    dep_task.assigned_agent = Some("WRITER".to_string());
    seed_task(dep_task, paths)?;
    let dependency_artifact_blocks = matches!(
        spawn_sub_agent_inner(app, paths, board_state, &dep_task_id, "WRITER")?,
        SpawnOutcome::DependencyBlocked
    ) && task_by_id(paths, &dep_task_id)?
        .agentic
        .as_ref()
        .and_then(|metadata| metadata.blocked_reason.as_deref())
        == Some("dependency_artifact_unavailable");
    Ok(ReadinessProbeResult {
        pre_spawn_readiness_blocks: blocked.into_iter().all(|ok| ok),
        dependency_artifact_blocks,
    })
}

fn run_worker_slot_probe(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    board_state: &TaskBoardState,
    stamp: &str,
    parent_task_id: &str,
    source_file: &Path,
    output_root: &Path,
) -> CommandResult<WorkerSlotProbeResult> {
    let slot_a = format!("{T23_PREFIX}slot-a-{stamp}");
    let slot_b = format!("{T23_PREFIX}slot-b-{stamp}");
    let slot_c = format!("{T23_PREFIX}slot-c-{stamp}");
    for (task_id, soul) in [
        (&slot_a, "RESEARCH"),
        (&slot_b, "CODING"),
        (&slot_c, "WRITER"),
    ] {
        seed_task(
            agentic_subtask(
                task_id,
                parent_task_id,
                "phase_build",
                soul,
                "Worker slot pressure probe.",
                source_file,
                output_root,
                Vec::new(),
                vec![expected_file(
                    task_id,
                    &output_root.join(format!("{task_id}.txt")),
                )],
                true,
            ),
            paths,
        )?;
    }
    let _ = spawn_sub_agent_inner(app, paths, board_state, &slot_a, "RESEARCH")?;
    let _ = spawn_sub_agent_inner(app, paths, board_state, &slot_b, "CODING")?;
    let blocked = matches!(
        spawn_sub_agent_inner(app, paths, board_state, &slot_c, "WRITER")?,
        SpawnOutcome::BlockedNoWorkerSlot
    );
    let _ = dissolve_binding_inner(app, paths, board_state, "RESEARCH")?;
    set_lane_state(
        paths,
        &slot_a,
        lane_record("RESEARCH", &slot_a, AgentLaneStatus::Completed, true),
        TaskStatus::Completed,
    )?;
    let resumed = matches!(
        spawn_sub_agent_inner(app, paths, board_state, &slot_c, "WRITER")?,
        SpawnOutcome::Spawned(_)
    );
    Ok(WorkerSlotProbeResult {
        blocked_and_resumed: blocked && resumed,
        active_lane: lane_record("WRITER", &slot_c, AgentLaneStatus::Active, false),
        task_ids: vec![slot_a, slot_b, slot_c],
    })
}

fn complete_parent_for_user_review(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    task_id: &str,
    summary: &str,
) -> CommandResult<TaskBoardTask> {
    let mut tasks = read_tasks(paths)?;
    let task = tasks
        .iter_mut()
        .find(|candidate| candidate.task_id == task_id)
        .ok_or_else(|| CommandError::SubAgentFailed(format!("task not found: {task_id}")))?;
    task.agent_summary = Some(summary.to_string());
    task.has_unread_activity = Some(true);
    transition_task_status(
        task,
        TaskStatus::PendingUserReview,
        Some("agentic-plan-runner".to_string()),
    );
    let next = task.clone();
    write_tasks(paths, &tasks)?;
    emit_agentic_event(
        app,
        paths,
        ExecutionEventType::PlanSurface,
        json!({ "kind": "agentic_plan_ready", "taskId": task_id, "summary": summary }),
    )?;
    emit_board_updated(app, paths)?;
    Ok(next)
}

fn mark_phase_state(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    parent_task_id: &str,
    phase_id: &str,
    state: PhaseState,
) -> CommandResult<()> {
    let mut tasks = read_tasks(paths)?;
    let parent = tasks
        .iter_mut()
        .find(|candidate| candidate.task_id == parent_task_id)
        .ok_or_else(|| {
            CommandError::SubAgentFailed(format!("parent not found: {parent_task_id}"))
        })?;
    let registry = parent
        .phase_registry
        .as_mut()
        .ok_or_else(|| CommandError::SubAgentFailed("phase registry missing".to_string()))?;
    let phase = registry
        .get_mut(phase_id)
        .ok_or_else(|| CommandError::SubAgentFailed(format!("phase not found: {phase_id}")))?;
    phase.state = state;
    write_tasks(paths, &tasks)?;
    emit_board_updated(app, paths)
}

fn phase_state(
    paths: &CodeDwellerPaths,
    parent_task_id: &str,
    phase_id: &str,
) -> Option<PhaseState> {
    read_tasks(paths)
        .ok()?
        .into_iter()
        .find(|task| task.task_id == parent_task_id)?
        .phase_registry?
        .get(phase_id)
        .map(|phase| phase.state.clone())
}

fn seed_task(task: TaskBoardTask, paths: &CodeDwellerPaths) -> CommandResult<()> {
    let mut tasks = read_tasks(paths)?;
    tasks.retain(|candidate| candidate.task_id != task.task_id);
    tasks.push(task);
    write_tasks(paths, &tasks)
}

fn task_by_id(paths: &CodeDwellerPaths, task_id: &str) -> CommandResult<TaskBoardTask> {
    read_tasks(paths)?
        .into_iter()
        .find(|candidate| candidate.task_id == task_id)
        .ok_or_else(|| CommandError::SubAgentFailed(format!("task not found: {task_id}")))
}

fn set_task_status(
    paths: &CodeDwellerPaths,
    task_id: &str,
    status: TaskStatus,
    by: &str,
) -> CommandResult<TaskBoardTask> {
    let mut tasks = read_tasks(paths)?;
    let task = tasks
        .iter_mut()
        .find(|candidate| candidate.task_id == task_id)
        .ok_or_else(|| CommandError::SubAgentFailed(format!("task not found: {task_id}")))?;
    transition_task_status(task, status, Some(by.to_string()));
    let next = task.clone();
    write_tasks(paths, &tasks)?;
    Ok(next)
}

fn set_lane_state(
    paths: &CodeDwellerPaths,
    task_id: &str,
    lane: AgentLaneRecord,
    status: TaskStatus,
) -> CommandResult<()> {
    let mut tasks = read_tasks(paths)?;
    let task = tasks
        .iter_mut()
        .find(|candidate| candidate.task_id == task_id)
        .ok_or_else(|| CommandError::SubAgentFailed(format!("task not found: {task_id}")))?;
    ensure_metadata(task).lane_state = Some(lane);
    transition_task_status(task, status, Some("worker-slot-probe".to_string()));
    write_tasks(paths, &tasks)
}

fn mark_probe_workers_idle(paths: &CodeDwellerPaths, task_ids: &[String]) -> CommandResult<()> {
    let mut tasks = read_tasks(paths)?;
    for task in tasks
        .iter_mut()
        .filter(|task| task_ids.contains(&task.task_id))
    {
        if task.status == TaskStatus::Active {
            transition_task_status(
                task,
                TaskStatus::Completed,
                Some("probe-cleanup".to_string()),
            );
        }
    }
    write_tasks(paths, &tasks)
}

fn ensure_metadata(task: &mut TaskBoardTask) -> &mut AgenticTaskMetadata {
    if task.agentic.is_none() {
        task.agentic = Some(AgenticTaskMetadata::default());
    }
    task.agentic.as_mut().unwrap()
}

fn lane_record(
    agent_id: &str,
    task_id: &str,
    status: AgentLaneStatus,
    collapsed: bool,
) -> AgentLaneRecord {
    let normalized = normalize_agent(agent_id);
    AgentLaneRecord {
        agent_id: normalized.clone(),
        soul_id: normalized.clone(),
        soul_label: format!("{normalized}.md"),
        task_id: task_id.to_string(),
        status,
        collapsed,
    }
}

fn emit_agentic_event(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    event_type: ExecutionEventType,
    mut payload: Value,
) -> CommandResult<()> {
    if let Value::Object(object) = &mut payload {
        object.insert("timestamp".to_string(), json!(now()));
    }
    emit_task_event(app, paths, event_type, payload)
}


