use crate::{
    agentic_types::{
        AgentLaneRecord, AgentLaneStatus, AgenticTaskMetadata, AttemptLedgerEntry,
        DependencyContract, EvidenceCheck, ExpectedDeliverable, ExpectedDeliverableKind,
        PhaseRegistry, PhaseState, ResolvedTaskInputs, RetryConstraints, ReviewerDecision,
    },
    commands::{CommandError, CommandResult},
    execution_stream::ExecutionEventType,
    inference::{inference_status_snapshot, InferenceState},
    paths::CodeDwellerPaths,
    sidecar::{sidecar_status_snapshot, LlamaSidecarState},
    task_board::{
        emit_board_updated, emit_task_event, mutate_tasks, normalize_agent, read_tasks,
        reserve_binding, transition_task_status, TaskBoardState, TaskBoardTask, TaskStatus,
    },
    task_board_store::TaskBoardStore,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::HashMap, fs, path::Path};
use tauri::{AppHandle, Manager, State};

const T23_PREFIX: &str = "t23-";
const FRONTIER_WORKER_CAPACITY: usize = 256;
const DEFAULT_MODEL_PARALLEL: usize = 4;
const REVIEWER_SOUL: &str = "REVIEWER";

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubAgentContextPackage {
    pub soul_file: String,
    pub task_description: String,
    pub completion_criteria: String,
    /// Structured rubric (must-have / must-not-have / quality bar / acceptance
    /// rubric) when the planner authored one — the worker targets what the
    /// reviewer will judge against.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_criteria_detail: Option<crate::agentic_types::CompletionCriteria>,
    pub resolved_inputs: ResolvedTaskInputs,
    pub dependency_contracts: Vec<DependencyContract>,
    pub expected_deliverables: Vec<ExpectedDeliverable>,
    pub evidence_checks: Vec<EvidenceCheck>,
    #[serde(default)]
    pub retry_constraints: Option<RetryConstraints>,
    pub scoped_tools: Vec<String>,
    /// §9.1 soul declarations surfaced to the worker (from SOUL_CAPABILITY_MATRIX):
    /// the required deliverable style and evidence expectations for this soul.
    #[serde(default)]
    pub deliverable_style: String,
    #[serde(default)]
    pub evidence_expectations: String,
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
pub(crate) enum SpawnOutcome {
    Spawned,
    AlreadyClaimed,
    FailedBeforeSpawn(String),
    DependencyBlocked,
    CapacityPending,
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

/// How many deterministic missing-deliverable bounces (spec A4) a task may
/// receive before it proceeds to REVIEWER anyway. The bounce is an inference
/// economizer, never a verdict — REVIEWER always gets the final say.
const MAX_MISSING_DELIVERABLE_BOUNCES: u32 = 2;
const VERIFIER_ACTOR: &str = "VERIFIER";
const BOUNCE_DECISION: &str = "bounce_missing_deliverable";

fn missing_deliverable_bounces(task: &TaskBoardTask) -> u32 {
    task.agentic
        .as_ref()
        .map(|metadata| {
            metadata
                .attempt_ledger
                .iter()
                .filter(|entry| entry.actor == VERIFIER_ACTOR && entry.decision == BOUNCE_DECISION)
                .count() as u32
        })
        .unwrap_or(0)
}

fn now() -> String {
    Local::now().to_rfc3339()
}

/// Returns the base runtime tool grant for a soul in an agentic task context.
/// Derived from SOUL_CAPABILITY_MATRIX `granted_tools` (WS2). The matrix also
/// declares `artifact_write_tools` which are granted only when the task's
/// derived output scope authorizes an artifact write — see
/// `scoped_tools_for_task` (WS4).
pub(crate) fn scoped_tools_for_soul(soul_id: &str) -> Vec<String> {
    use crate::soul_capability_matrix::soul_capability;
    if let Some(cap) = soul_capability(soul_id) {
        // WS2/§9.4 runtime drift guard: the base grant must never include a tool
        // the matrix explicitly forbids for this soul. This holds by construction
        // (granted_tools and forbidden_tools are disjoint), so a violation means
        // the matrix was authored inconsistently — caught in dev builds before a
        // worker is handed a forbidden tool. Production consumer of `forbidden_tools`;
        // the prose-drift direction is covered by test A.
        debug_assert!(
            !cap.granted_tools
                .iter()
                .any(|tool| cap.forbidden_tools.contains(tool)),
            "soul {} grants a forbidden tool (granted_tools ∩ forbidden_tools must be empty)",
            cap.id,
        );
        return cap.granted_tools.iter().map(|s| s.to_string()).collect();
    }
    // Unknown soul: safe minimum grant.
    vec!["read_file".to_string()]
}

/// Write-file tools whose grant is governed by the derived artifact-write scope.
fn is_write_tool(tool: &str) -> bool {
    matches!(tool, "write_file" | "write_file_chunked" | "edit_file")
}

/// WS4: the effective runtime tool grant for a task = the soul's matrix base
/// grant adjusted by the task's derived output write scope (the WS2↔WS4
/// invariant becoming active). A soul *declaring* artifact-write capability does
/// NOT automatically receive a write tool — both conditions must hold:
///   - the matrix permits the write (base `granted_tools` or `artifact_write_tools`), AND
///   - the task's `output.kind` authorizes an artifact write (`artifact_write`).
///
/// When the derived scope authorizes an artifact write, the matrix-declared
/// conditional `artifact_write_tools` (e.g. RESEARCH/GENERALIST `write_file_chunked`)
/// are added. When it does not (`output.kind: "none"`), all write tools are
/// withheld — even from souls whose base grant lists them (CODING/WRITER).
/// The write *location* (the_cave vs source_root) is carried by the resolved
/// output root, not by the tool identity.
fn scoped_tools_for_task(soul_id: &str, artifact_write: bool) -> Vec<String> {
    use crate::soul_capability_matrix::soul_capability;
    let mut tools = scoped_tools_for_soul(soul_id);
    if artifact_write {
        if let Some(cap) = soul_capability(soul_id) {
            for tool in cap.artifact_write_tools {
                if !tools.iter().any(|t| t == tool) {
                    tools.push(tool.to_string());
                }
            }
        }
    } else {
        tools.retain(|t| !is_write_tool(t));
    }
    // WS2/§9.4 runtime drift guard: the effective task grant must never exceed the
    // soul's canonical permitted set (granted ∪ conditional artifact-write). A
    // violation means scoping logic produced a tool the matrix never declared —
    // caught in dev builds. Unknown souls have no matrix entry, so the guard is
    // scoped to known souls.
    debug_assert!(
        crate::soul_capability_matrix::soul_capability(soul_id)
            .map(|_| {
                let permitted = crate::soul_capability_matrix::all_permitted_tools(soul_id);
                tools.iter().all(|t| permitted.contains(&t.as_str()))
            })
            .unwrap_or(true),
        "soul {} task grant {:?} exceeds all_permitted_tools",
        soul_id,
        tools,
    );
    tools
}

fn is_accepted_producer(task: &TaskBoardTask) -> bool {
    task.status == TaskStatus::Completed
        && task
            .agentic
            .as_ref()
            .and_then(|metadata| metadata.reviewer_verdict.as_ref())
            .is_some_and(|verdict| {
                matches!(
                    verdict.decision,
                    ReviewerDecision::Accept | ReviewerDecision::AcceptPartial
                )
            })
}

pub(crate) fn resolve_dependency_inputs_in_place(
    task: &mut TaskBoardTask,
    all_tasks: &[TaskBoardTask],
) -> bool {
    let Some(metadata) = task.agentic.as_mut() else {
        return true;
    };
    let Some(parent_id) = metadata.parent_task_id.clone() else {
        return true;
    };
    let Some(inputs) = metadata.resolved_inputs.as_mut() else {
        return true;
    };

    for dep in inputs
        .dependency_inputs
        .iter_mut()
        .filter(|dep| !dep.available)
    {
        let producers = all_tasks
            .iter()
            .filter(|producer| {
                is_accepted_producer(producer)
                    && producer.agentic.as_ref().is_some_and(|candidate| {
                        candidate.parent_task_id.as_deref() == Some(parent_id.as_str())
                            && candidate.phase_id.as_deref() == Some(dep.from_phase.as_str())
                    })
            })
            .collect::<Vec<_>>();
        let mut matched = producers.iter().find_map(|producer| {
            producer
                .agentic
                .as_ref()?
                .deliverables
                .iter()
                .find(|record| {
                    record.id == dep.deliverable
                        || Path::new(&record.path)
                            .file_name()
                            .and_then(|name| name.to_str())
                            == Some(dep.deliverable.as_str())
                })
                .map(|record| (*producer, record))
        });
        if matched.is_none() && producers.len() == 1 {
            let producer = producers[0];
            if let Some(records) = producer
                .agentic
                .as_ref()
                .map(|candidate| &candidate.deliverables)
            {
                if records.len() == 1 {
                    matched = Some((producer, &records[0]));
                }
            }
        }
        if let Some((producer, record)) = matched {
            if record.path.is_empty() {
                let summary = producer
                    .agentic
                    .as_ref()
                    .and_then(|candidate| candidate.reviewer_verdict.as_ref())
                    .map(|verdict| sanitize(&verdict.summary))
                    .unwrap_or_else(|| sanitize(&record.summary));
                dep.inline_evidence = Some(summary);
            } else {
                dep.path = Some(record.path.clone());
            }
            dep.available = true;
            for contract in metadata.dependency_contracts.iter_mut().filter(|contract| {
                contract.from_phase == dep.from_phase && contract.deliverable == dep.deliverable
            }) {
                contract.resolved_path = if record.path.is_empty() {
                    None
                } else {
                    Some(record.path.clone())
                };
            }
        }
    }
    inputs.dependency_inputs.iter().all(|dep| dep.available)
}

/// Prepare-and-bind a worker sub-agent for a task. Slice C scope: this resolves
/// the readiness/slot gates, builds the isolated context package, and acquires
/// the `Queued → Delegated` binding. It does **not** run worker inference, does
/// not execute tools, and does not submit for review — the worker tool loop
/// lands in Slice D. Returns the outcome so the executor pump can aggregate it.
pub(crate) fn spawn_sub_agent_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    board_state: &TaskBoardState,
    task_id: &str,
    agent_id: &str,
) -> CommandResult<SpawnOutcome> {
    let (route_kind, capacity_limit) = worker_route_capacity(app);
    let prepared = mutate_tasks(paths, |tasks| {
        let all_tasks = tasks.clone();
        let task = tasks
            .iter_mut()
            .find(|candidate| candidate.task_id == task_id)
            .ok_or_else(|| {
                CommandError::SubAgentFailed(format!("task not found: {task_id}"))
            })?;
        if task.status != TaskStatus::Queued {
            return Err(CommandError::SubAgentFailed(format!(
                "task is no longer queued: {task_id}"
            )));
        }
        resolve_dependency_inputs_in_place(task, &all_tasks);
        let metadata = task.agentic.as_mut().ok_or_else(|| {
            CommandError::SubAgentFailed(format!(
                "agentic metadata missing for task: {task_id}"
            ))
        })?;
        if metadata.soul_id.as_deref() == Some(REVIEWER_SOUL) {
            return Err(CommandError::SubAgentFailed(
                "REVIEWER cannot be spawned as a worker".to_string(),
            ));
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
                return Ok(Err((SpawnOutcome::DependencyBlocked, reason.to_string())));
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
            return Ok(Err((
                SpawnOutcome::FailedBeforeSpawn(reason.to_string()),
                reason.to_string(),
            )));
        }
        metadata.blocked_reason = None;
        metadata.blocked_since = None;
        metadata.blocked_pump_count = None;
        metadata.stalled = None;
        metadata.lane_state = Some(lane_record(
            agent_id,
            task_id,
            AgentLaneStatus::Active,
            false,
        ));
        Ok(Ok(task.clone()))
    })?;
    let task = match prepared {
        Ok(task) => task,
        Err((SpawnOutcome::DependencyBlocked, reason)) => {
            emit_agentic_event(
                app,
                paths,
                ExecutionEventType::QueueSkippedBlocked,
                json!({ "taskId": task_id, "reason": reason }),
            )?;
            emit_board_updated(app, paths)?;
            return Ok(SpawnOutcome::DependencyBlocked);
        }
        Err((SpawnOutcome::FailedBeforeSpawn(outcome_reason), reason)) => {
            emit_agentic_event(
                app,
                paths,
            ExecutionEventType::SubtaskFailedReview,
            json!({ "taskId": task_id, "reason": reason }),
            )?;
            emit_board_updated(app, paths)?;
            return Ok(SpawnOutcome::FailedBeforeSpawn(outcome_reason));
        }
        Err((outcome, _)) => return Ok(outcome),
    };
    let _context = build_context_package(paths, &task)?;
    let store = TaskBoardStore::open(paths)?;
    let Some(claimed) = store.claim_queued_task(
        task_id,
        agent_id,
        &route_kind,
        capacity_limit,
    )? else {
        return Ok(if store.current_attempt_for_task(task_id)?.is_some() {
            SpawnOutcome::AlreadyClaimed
        } else {
            SpawnOutcome::CapacityPending
        });
    };
    if let Err(error) = reserve_binding(
        board_state,
        &claimed.attempt.worker_instance_id,
        task_id,
    ) {
        let _ = store.finish_attempt(
            &claimed.attempt.attempt_id,
            "interrupted",
            Some(TaskStatus::Interrupted),
            Some("binding_reservation_failed"),
            Some(&format!("{error:?}")),
        );
        return Err(error);
    }
    emit_agentic_event(
        app,
        paths,
        ExecutionEventType::SubAgentSpawned,
        json!({
            "taskId": task_id,
            "agentId": normalize_agent(agent_id),
            "attemptId": claimed.attempt.attempt_id,
            "workerInstanceId": claimed.attempt.worker_instance_id,
            "soulLabel": format!("{}.md", normalize_agent(agent_id))
        }),
    )?;
    Ok(SpawnOutcome::Spawned)
}

fn capacity_for_route(route: &str, parallel: usize, shared_local: bool) -> usize {
    if matches!(route, "frontier" | "subscription") {
        FRONTIER_WORKER_CAPACITY
    } else if shared_local {
        parallel.saturating_sub(1)
    } else {
        parallel
    }
}

fn worker_route_capacity(app: &AppHandle) -> (String, usize) {
    let Some(sidecar) = app.try_state::<LlamaSidecarState>() else {
        return ("local_shared".to_string(), DEFAULT_MODEL_PARALLEL - 1);
    };
    let parallel = sidecar_status_snapshot(sidecar.inner())
        .recommended_parallel
        .max(1) as usize;
    let Some(inference) = app.try_state::<InferenceState>() else {
        return (
            "local_shared".to_string(),
            capacity_for_route("local", parallel, true),
        );
    };
    let status = inference_status_snapshot(sidecar.inner(), inference.inner());
    let route = status
        .subagent_route
        .as_deref()
        .unwrap_or(status.route.as_str());
    let shared_local = route == "local"
        && status.subagent_route.is_none()
        && status.model_role.as_deref() == Some("both");
    let route_kind = if shared_local {
        "local_shared".to_string()
    } else if route == "local" {
        "local_subagent".to_string()
    } else {
        route.to_string()
    };
    (
        route_kind,
        capacity_for_route(route, parallel, shared_local),
    )
}

/// Extend a retry attempt's tool grant with reviewer-mandated tools
/// (`RetryConstraints.required_tools`). A rejection like "retry with
/// write_file_chunked" must actually equip the next attempt, not just be
/// narrated in the payload. Bounded by the WS2 matrix (granted ∪ conditional
/// artifact-write tools) and the WS4 write scope, so a reviewer can never
/// demand a tool the soul or the task's output scope forbids.
fn apply_required_retry_tools(
    scoped_tools: &mut Vec<String>,
    soul_id: &str,
    artifact_write: bool,
    required_tools: &[String],
) {
    use crate::soul_capability_matrix::soul_capability;
    let Some(cap) = soul_capability(soul_id) else {
        return;
    };
    for tool in required_tools {
        let tool = tool.trim();
        if tool.is_empty() || scoped_tools.iter().any(|granted| granted == tool) {
            continue;
        }
        let matrix_permits = cap.granted_tools.iter().any(|permitted| *permitted == tool)
            || cap
                .artifact_write_tools
                .iter()
                .any(|permitted| *permitted == tool);
        if matrix_permits && (artifact_write || !is_write_tool(tool)) {
            scoped_tools.push(tool.to_string());
        }
    }
}

pub(crate) fn build_context_package(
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
    // WS4: write tools are granted only when the task's derived output scope
    // authorizes an artifact write (output.kind != none).
    let artifact_write = metadata
        .resolved_inputs
        .as_ref()
        .map(|inputs| inputs.artifact_write)
        .unwrap_or(false);
    let mut scoped_tools = if metadata.scoped_tools.is_empty() {
        scoped_tools_for_task(soul_id, artifact_write)
    } else {
        metadata.scoped_tools.clone()
    };
    if let Some(retry) = metadata.retry_constraints.as_ref() {
        apply_required_retry_tools(
            &mut scoped_tools,
            soul_id,
            artifact_write,
            &retry.required_tools,
        );
    }
    // §9.1: surface the soul's declared deliverable style + evidence expectations
    // to the worker. Empty for an unknown soul (no matrix entry).
    let (deliverable_style, evidence_expectations) =
        match crate::soul_capability_matrix::soul_capability(soul_id) {
            Some(cap) => (
                cap.deliverable_style.to_string(),
                cap.evidence_expectations.to_string(),
            ),
            None => (String::new(), String::new()),
        };
    Ok(SubAgentContextPackage {
        soul_file,
        task_description: task.description.clone(),
        completion_criteria: task.completion_criteria.clone().unwrap_or_default(),
        completion_criteria_detail: metadata.completion_criteria_detail.clone(),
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
        scoped_tools,
        deliverable_style,
        evidence_expectations,
    })
}

/// Pre-spawn readiness gate for a materialized executable subtask. Checks the
/// genuine, still-reachable failure causes: a source input that is missing /
/// out-of-root / wrong-kind, or a dependency artifact not yet produced.
///
/// WS6 removed the obsolete `output_root_unavailable` branch (it only ever fired
/// on a pre-WS4 placeholder that no longer exists), and the wiring-repair arc
/// then deleted the write-only `parent_exists`/`creatable` fields entirely:
/// `resolve_authored_output` errors out at intake when an output is genuinely
/// outside an approved root, so output-destination correctness is owned by WS4
/// routing and this gate does not second-guess it.
pub(crate) fn readiness_failure(metadata: &AgenticTaskMetadata) -> Option<&'static str> {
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
    if inputs
        .dependency_inputs
        .iter()
        .any(|dependency| !dependency.available)
    {
        return Some("dependency_artifact_unavailable");
    }
    None
}

pub(crate) fn submit_subagent_for_review_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    _board_state: &TaskBoardState,
    agent_id: &str,
    task_id: &str,
    attempt_id: &str,
    summary: &str,
) -> CommandResult<TaskBoardTask> {
    let store = TaskBoardStore::open(paths)?;
    if store
        .current_attempt_for_task(task_id)?
        .as_ref()
        .map(|attempt| attempt.attempt_id.as_str())
        != Some(attempt_id)
    {
        return Err(CommandError::SubAgentFailed(format!(
            "stale worker attempt cannot submit task {task_id}"
        )));
    }
    let mut tasks = read_tasks(paths)?;
    let task = tasks
        .iter_mut()
        .find(|candidate| candidate.task_id == task_id)
        .ok_or_else(|| CommandError::SubAgentFailed(format!("task not found: {task_id}")))?;
    task.agent_summary = Some(crate::agentic_evidence::sanitize_content(summary.trim()));
    task.has_unread_activity = Some(true);

    let evidence = crate::agentic_evidence::derive_evidence(paths, task)?;
    let report = crate::agentic_evidence::verify_evidence(task, &evidence);

    if let Some(metadata) = task.agentic.as_mut() {
        // Stamp only what the scanner can deterministically verify, keyed by
        // the structured evidence-kind tag — never by keyword-matching check
        // prose (spec G3/H2; the old matching rubber-stamped `satisfied: true`
        // on checks the verdict said were unmet). Kinds the scanner cannot
        // verify (browser, web, inline analysis) stay false: satisfying them
        // is REVIEWER's call, recorded in the verdict.
        for check in &mut metadata.evidence_checks {
            use crate::agentic_types::EvidenceKind;
            match check.kind {
                EvidenceKind::FileArtifact => {
                    check.satisfied = evidence.deliverables_exist && evidence.deliverables_readable;
                }
                EvidenceKind::CommandOutput => {
                    check.satisfied = evidence.command_evidence_exists
                        && evidence.command_exit_codes.contains(&0);
                }
                EvidenceKind::BrowserObservation
                | EvidenceKind::WebCitation
                | EvidenceKind::InlineAnalysis
                | EvidenceKind::Unspecified => {}
            }
        }
    }

    let mut report_json = serde_json::to_value(&report).unwrap_or_default();
    crate::agentic_evidence::sanitize_json_value(&mut report_json);
    let obs = json!({
        "type": "verifier_report",
        "report": report_json,
        "timestamp": now(),
    });
    let _ = crate::task_board::append_observation(paths, task_id, &obs);

    // A4 economizer: `review_ready == false` means every declared FILE
    // deliverable is missing with no equivalent candidate — there is no
    // artifact to review, so reviewer inference would be wasted. Bounce the
    // task straight back to the worker with a deterministic correction packet.
    // Bounded: after MAX_MISSING_DELIVERABLE_BOUNCES the task proceeds to
    // REVIEWER anyway (who will judge the absence honestly). This is the ONLY
    // action the verifier report can drive; everything else in it is advisory.
    let bounce =
        !report.review_ready && missing_deliverable_bounces(task) < MAX_MISSING_DELIVERABLE_BOUNCES;
    if bounce {
        let missing = report.missing_evidence.join("; ");
        let reason = crate::agentic_evidence::sanitize_content(&format!(
            "declared deliverable not found on disk: {missing}"
        ));
        if let Some(metadata) = task.agentic.as_mut() {
            metadata.attempt_ledger.push(AttemptLedgerEntry {
                at: now(),
                actor: VERIFIER_ACTOR.to_string(),
                decision: BOUNCE_DECISION.to_string(),
                summary: reason.clone(),
                model_called: false,
                retry_constraints: None,
                correction_packet: None,
                rejection_class: None,
                targeted_files: report.missing_evidence.clone(),
                required_action: Some(
                    "write the declared deliverable to its declared path".to_string(),
                ),
                delta_fingerprint: None,
            });
            metadata.lane_state = Some(lane_record(
                agent_id,
                task_id,
                AgentLaneStatus::Active,
                false,
            ));
        }
        task.error = None;
        task.context_injections.push(format!(
            "Deliverable check: {reason}. Write the declared deliverable to its declared path; the substantive work already done does not need to be repeated."
        ));
        let next = task.clone();
        if !store.mark_attempt_pending_cleanup(
            &next,
            attempt_id,
            "rework_pending",
            &reason,
        )? {
            return Err(CommandError::SubAgentFailed(format!(
                "worker attempt lost ownership before requeue: {attempt_id}"
            )));
        }
        emit_agentic_event(
            app,
            paths,
            ExecutionEventType::TaskRequeuedForRework,
            json!({
                "taskId": task_id,
                "agentId": normalize_agent(agent_id),
                "decision": BOUNCE_DECISION,
                "reason": reason,
                "bounces": missing_deliverable_bounces(&next),
            }),
        )?;
        emit_board_updated(app, paths)?;
        return Ok(next);
    }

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
    if !store.mark_attempt_waiting_review(&next, attempt_id, "pending_review")? {
        return Err(CommandError::SubAgentFailed(format!(
            "worker attempt lost ownership before review: {attempt_id}"
        )));
    }
    crate::task_board::try_recompute_phases(app, paths, &next);
    emit_agentic_event(
        app,
        paths,
        ExecutionEventType::SubtaskPendingReview,
        json!({ "taskId": task_id, "agentId": normalize_agent(agent_id) }),
    )?;
    emit_board_updated(app, paths)?;
    crate::reviewer_lane::start_reviewer_for_task(app, task_id);
    Ok(next)
}

/// Transient worker-inference retry budget (spec E): a rate limit or transport
/// blip during worker inference is provider weather, not a task failure — it
/// must never reach the failure lane, where a model would be asked to make a
/// strategic decision about a busy signal (the 2026-07-09 incident turned one
/// HTTP 429 into a prerequisite task to "acquire a shell-enabled runner").
pub(crate) const MAX_WORKER_TRANSIENT_RETRIES: u32 = 3;
const WORKER_RETRY_ACTOR: &str = "WORKER_RETRY";

pub(crate) fn worker_transient_retries(task: &TaskBoardTask) -> u32 {
    task.agentic
        .as_ref()
        .map(|metadata| {
            metadata
                .attempt_ledger
                .iter()
                .filter(|entry| entry.actor == WORKER_RETRY_ACTOR)
                .count() as u32
        })
        .unwrap_or(0)
}

/// Requeue a delegated task whose worker inference failed transiently, with a
/// scheduled executor wake after `delay_ms`. Bounded by
/// MAX_WORKER_TRANSIENT_RETRIES — the caller falls back to the normal failure
/// path when the budget is exhausted.
pub(crate) fn requeue_subagent_transient_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    _board_state: &TaskBoardState,
    agent_id: &str,
    task_id: &str,
    attempt_id: &str,
    reason: &str,
    failure_class: &str,
) -> CommandResult<TaskBoardTask> {
    let mut tasks = read_tasks(paths)?;
    let task = tasks
        .iter_mut()
        .find(|candidate| candidate.task_id == task_id)
        .ok_or_else(|| CommandError::SubAgentFailed(format!("task not found: {task_id}")))?;
    let reason = crate::agentic_evidence::sanitize_content(reason.trim());
    if let Some(metadata) = task.agentic.as_mut() {
        metadata.attempt_ledger.push(AttemptLedgerEntry {
            at: now(),
            actor: WORKER_RETRY_ACTOR.to_string(),
            decision: "transient_retry".to_string(),
            summary: format!("worker inference failed transiently ({failure_class}): {reason}"),
            model_called: false,
            retry_constraints: None,
            correction_packet: None,
            rejection_class: None,
            targeted_files: Vec::new(),
            required_action: None,
            delta_fingerprint: None,
        });
        metadata.lane_state = Some(lane_record(
            agent_id,
            task_id,
            AgentLaneStatus::Active,
            false,
        ));
    }
    // The retry notice is informational; it must not linger as a scary error.
    task.error = Some(format!("worker inference retry scheduled: {failure_class}"));
    let next = task.clone();
    let retry_count = worker_transient_retries(&next);
    let store = TaskBoardStore::open(paths)?;
    if !store.mark_attempt_pending_cleanup(
        &next,
        attempt_id,
        "retry_pending",
        &reason,
    )? {
        return Err(CommandError::SubAgentFailed(format!(
            "worker attempt lost ownership before retry: {attempt_id}"
        )));
    }
    emit_agentic_event(
        app,
        paths,
        ExecutionEventType::TaskRequeuedForRework,
        json!({
            "taskId": task_id,
            "agentId": normalize_agent(agent_id),
            "decision": "transient_retry",
            "failureClass": failure_class,
            "retryCount": retry_count,
            "reason": reason,
        }),
    )?;
    emit_board_updated(app, paths)?;
    Ok(next)
}

pub(crate) fn fail_subagent_for_review_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    _board_state: &TaskBoardState,
    agent_id: &str,
    task_id: &str,
    attempt_id: &str,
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
    let store = TaskBoardStore::open(paths)?;
    if !store.mark_attempt_waiting_review(&next, attempt_id, "failed_pending_review")? {
        return Err(CommandError::SubAgentFailed(format!(
            "worker attempt lost ownership before failure review: {attempt_id}"
        )));
    }
    crate::task_board::try_recompute_phases(app, paths, &next);
    emit_agentic_event(
        app,
        paths,
        ExecutionEventType::SubtaskFailedReview,
        json!({ "taskId": task_id, "agentId": normalize_agent(agent_id), "error": error }),
    )?;
    emit_board_updated(app, paths)?;
    // "worker failure requires higher-level decision" (E2E §13.1): a hard
    // execution failure escalates to the automated CAVEMAN failure lane.
    if crate::reviewer_lane::failure_lane_eligible(&next) {
        crate::reviewer_lane::start_failure_lane_for_task(app, task_id);
    }
    Ok(next)
}

// ---------------------------------------------------------------------------
// Slice G — phase auto-completion, parent readiness, accepted-result
// aggregation, final synthesis transition.
// ---------------------------------------------------------------------------

fn sanitize(text: &str) -> String {
    crate::agentic_evidence::sanitize_content(text)
}

/// A phase state transition produced by `recompute_phase_registry`, surfaced so
/// the caller can persist and emit the matching execution events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PhaseTransition {
    pub phase_id: String,
    pub from: PhaseState,
    pub to: PhaseState,
}

/// Recompute dynamic phase states from current task statuses. Pure: mutates the
/// registry in place and returns the transitions applied so the caller can
/// persist and emit events. Operates on plan-derived dynamic phase IDs and the
/// `dependsOn` edges — never hardcoded phase names.
///
/// Rules (Slice G + dynamic population):
/// * A phase with tasks completes only when every task is terminal-accepted
///   (`Completed`). Any queued/delegated/active/pending-review/failed task keeps
///   the phase out of `Completed`.
/// * A dependent phase activates (`Waiting → Active`) only once every
///   predecessor phase is `Completed`.
/// * An empty dependent phase NEVER completes by backend rule. When its
///   dependency completes it activates and waits for CAVEMAN to populate it
///   (`agentic_runtime::start_phase_population`). Only CAVEMAN's explicit
///   `{ "tasks": [] }` decision completes an empty phase
///   (`task_board::complete_populated_phase`).
pub(crate) fn recompute_phase_registry(
    registry: &mut PhaseRegistry,
    status_of: &impl Fn(&str) -> Option<TaskStatus>,
) -> Vec<PhaseTransition> {
    let mut transitions = Vec::new();
    loop {
        let mut changed = false;
        // Snapshot per-phase completion for this round's dependency lookups.
        let completed: HashMap<String, bool> = registry
            .iter()
            .map(|(id, phase)| (id.clone(), phase.state == PhaseState::Completed))
            .collect();
        for phase in registry.values_mut() {
            // Terminal phases are never reopened; a population-failure Blocked
            // phase stays blocked (visible) until resolved.
            if matches!(
                phase.state,
                PhaseState::Completed | PhaseState::Skipped | PhaseState::Blocked
            ) {
                continue;
            }
            let dep_complete = phase
                .depends_on
                .iter()
                .all(|dependency| completed.get(dependency).copied().unwrap_or(false));
            let resolvable_tasks = phase
                .tasks
                .iter()
                .filter(|task_id| status_of(task_id).is_some())
                .collect::<Vec<_>>();
            // `phase.tasks` being non-empty proves this was a populated phase;
            // missing records are historical archived-orphan ids and do not
            // count as unfinished work. The persistence wrapper prunes them.
            let all_tasks_completed = !phase.tasks.is_empty()
                && resolvable_tasks
                    .iter()
                    .all(|task_id| status_of(task_id) == Some(TaskStatus::Completed));

            let next_state = if phase.tasks.is_empty() {
                // Empty phase: activates for CAVEMAN population once its
                // dependency completes — never completed by rule.
                if dep_complete {
                    PhaseState::Active
                } else {
                    PhaseState::Waiting
                }
            } else if all_tasks_completed {
                PhaseState::Completed
            } else if dep_complete {
                PhaseState::Active
            } else {
                PhaseState::Waiting
            };

            if next_state != phase.state {
                transitions.push(PhaseTransition {
                    phase_id: phase.id.clone(),
                    from: phase.state.clone(),
                    to: next_state.clone(),
                });
                phase.state = next_state;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    transitions
}

fn prune_orphaned_phase_roster(
    registry: &mut PhaseRegistry,
    status_index: &HashMap<String, TaskStatus>,
) -> Vec<(String, String)> {
    let mut dropped = Vec::new();
    for phase in registry.values_mut() {
        phase.tasks.retain(|task_id| {
            let present = status_index.contains_key(task_id);
            if !present {
                dropped.push((phase.id.clone(), task_id.clone()));
            }
            present
        });
    }
    dropped
}

/// Recompute and persist the parent's phase registry from current task statuses,
/// emitting `PhaseComplete` for completions and `PhaseUnblocked` for activations.
/// Returns the transitions applied.
pub(crate) fn recompute_and_persist_phases(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    parent_task_id: &str,
) -> CommandResult<Vec<PhaseTransition>> {
    let (transitions, dropped_orphans, needs_population) = mutate_tasks(paths, |tasks| {
        let status_index: HashMap<String, TaskStatus> = tasks
            .iter()
            .map(|task| (task.task_id.clone(), task.status.clone()))
            .collect();
        let parent = tasks
            .iter_mut()
            .find(|candidate| candidate.task_id == parent_task_id)
            .ok_or_else(|| {
                CommandError::SubAgentFailed(format!("parent not found: {parent_task_id}"))
            })?;
        let Some(registry) = parent.phase_registry.as_mut() else {
            return Ok((Vec::new(), Vec::new(), Vec::new()));
        };
        let status_of = |task_id: &str| status_index.get(task_id).cloned();
        let transitions = recompute_phase_registry(registry, &status_of);
        let dropped_orphans = prune_orphaned_phase_roster(registry, &status_index);
        let needs_population = transitions
            .iter()
            .filter(|transition| transition.to == PhaseState::Active)
            .filter_map(|transition| {
                let phase = registry.get(&transition.phase_id)?;
                if phase.tasks.is_empty() {
                    (!phase.depends_on.is_empty())
                        .then(|| (phase.depends_on.clone(), transition.phase_id.clone()))
                } else {
                    None
                }
            })
            .collect();
        Ok((transitions, dropped_orphans, needs_population))
    })?;
    if transitions.is_empty() && dropped_orphans.is_empty() {
        return Ok(transitions);
    }
    for (phase_id, task_id) in &dropped_orphans {
        emit_agentic_event(
            app,
            paths,
            ExecutionEventType::PlanSurface,
            json!({
                "kind": "PhaseRosterOrphanDropped",
                "parentTaskId": parent_task_id,
                "phaseId": phase_id,
                "taskId": task_id,
            }),
        )?;
    }
    for transition in &transitions {
        match transition.to {
            PhaseState::Completed => emit_agentic_event(
                app,
                paths,
                ExecutionEventType::PhaseComplete,
                json!({ "parentTaskId": parent_task_id, "phaseId": transition.phase_id }),
            )?,
            PhaseState::Active => emit_agentic_event(
                app,
                paths,
                ExecutionEventType::PhaseUnblocked,
                json!({ "parentTaskId": parent_task_id, "phaseId": transition.phase_id }),
            )?,
            _ => {}
        }
    }
    emit_board_updated(app, paths)?;
    // Dynamic phase population: CAVEMAN decides what the activated empty
    // phases need, given the completed dependency outputs.
    for (completed_phase_ids, waiting_phase_id) in needs_population {
        crate::agentic_runtime::start_phase_population(
            app,
            parent_task_id,
            &completed_phase_ids,
            &waiting_phase_id,
        );
    }
    Ok(transitions)
}

/// Determine whether a parent task is ready for final synthesis. `Ok(())` means
/// ready; `Err(reason)` carries a structured reason it is not. Ready only when:
/// every phase is `Completed`, every required child subtask is `Completed`
/// (accepted/accepted-partial), none is parked behind a prerequisite, and the
/// parent has not already advanced.
pub(crate) fn parent_ready_for_synthesis(
    tasks: &[TaskBoardTask],
    parent_task_id: &str,
) -> Result<(), String> {
    let parent = tasks
        .iter()
        .find(|task| task.task_id == parent_task_id)
        .ok_or_else(|| format!("parent not found: {parent_task_id}"))?;

    if parent.status == TaskStatus::PendingUserReview {
        return Err("parent already pending user review".to_string());
    }

    let registry = parent
        .phase_registry
        .as_ref()
        .ok_or_else(|| "parent has no phase registry".to_string())?;

    for (phase_id, phase) in registry.iter() {
        if phase.state != PhaseState::Completed {
            return Err(format!("phase not complete: {phase_id}"));
        }
    }

    for task in tasks {
        let is_child = task
            .agentic
            .as_ref()
            .and_then(|metadata| metadata.parent_task_id.as_deref())
            == Some(parent_task_id);
        if !is_child {
            continue;
        }
        if let Some(prerequisite_id) = task.waiting_for_prerequisite.as_deref() {
            let prerequisite_completed = tasks.iter().any(|candidate| {
                candidate.task_id == prerequisite_id && candidate.status == TaskStatus::Completed
            });
            if !prerequisite_completed {
                return Err(format!("child waiting for prerequisite: {}", task.task_id));
            }
        }
        if task.status != TaskStatus::Completed {
            return Err(format!(
                "child not completed: {} ({:?})",
                task.task_id, task.status
            ));
        }
    }

    Ok(())
}

/// One accepted deliverable, sanitized for the final synthesis packet.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AcceptedDeliverable {
    pub id: String,
    pub kind: ExpectedDeliverableKind,
    pub path: String,
    pub summary: String,
}

/// One accepted, REVIEWER-approved subtask result, sanitized for inclusion in
/// the final synthesis packet. Excludes raw secrets, unreviewed worker output,
/// failed-attempt output, CAVEMAN private reasoning, and cross-task context.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AcceptedSubtaskResult {
    pub task_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub soul: Option<String>,
    pub task_description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completion_criteria: Option<String>,
    pub reviewer_decision: ReviewerDecision,
    pub accepted_deliverables: Vec<AcceptedDeliverable>,
    pub evidence_summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub partial_acceptance_notes: Option<String>,
    pub findings: Vec<String>,
}

/// Aggregate only accepted, REVIEWER-approved subtask results for a parent.
/// Pure over the task slice: a subtask is included only when its status is
/// `Completed` **and** it carries a reviewer verdict of `Accept`/`AcceptPartial`.
/// Unreviewed, failed, queued, pending, or cross-parent tasks are excluded. All
/// free text is run through the evidence sanitizer so no raw secret reaches the
/// packet.
pub(crate) fn aggregate_accepted_results(
    tasks: &[TaskBoardTask],
    parent_task_id: &str,
) -> Vec<AcceptedSubtaskResult> {
    let mut results = Vec::new();
    for task in tasks {
        let Some(metadata) = task.agentic.as_ref() else {
            continue;
        };
        if metadata.parent_task_id.as_deref() != Some(parent_task_id) {
            continue;
        }
        // Exclude anything not terminal-accepted by REVIEWER.
        if !is_accepted_producer(task) {
            continue;
        }
        let verdict = metadata
            .reviewer_verdict
            .as_ref()
            .expect("accepted producer has verdict");
        let accepted_deliverables = metadata
            .deliverables
            .iter()
            .map(|deliverable| AcceptedDeliverable {
                id: deliverable.id.clone(),
                kind: deliverable.kind.clone(),
                path: deliverable.path.clone(),
                summary: sanitize(&deliverable.summary),
            })
            .collect();
        let partial_acceptance_notes = if verdict.decision == ReviewerDecision::AcceptPartial {
            task.reviewer_notes.as_deref().map(sanitize)
        } else {
            None
        };
        results.push(AcceptedSubtaskResult {
            task_id: task.task_id.clone(),
            phase_id: metadata.phase_id.clone(),
            soul: metadata.soul_id.clone(),
            task_description: sanitize(&task.description),
            completion_criteria: task.completion_criteria.as_deref().map(sanitize),
            reviewer_decision: verdict.decision.clone(),
            accepted_deliverables,
            evidence_summary: sanitize(&verdict.summary),
            partial_acceptance_notes,
            findings: verdict
                .findings
                .iter()
                .map(|finding| sanitize(finding))
                .collect(),
        });
    }
    results
}

/// Build the durable user-review packet for a ready parent: the original user
/// request, the aggregated accepted results, and the CAVEMAN synthesis text,
/// fully sanitized. Stored durably and surfaced to the user at Gate 2.
pub(crate) fn build_user_review_payload(
    parent: &TaskBoardTask,
    results: &[AcceptedSubtaskResult],
    synthesis: &str,
) -> Value {
    let mut payload = json!({
        "kind": "user_review_packet",
        "parentTaskId": parent.task_id,
        "userRequest": sanitize(&parent.description),
        "completionCriteria": parent.completion_criteria.as_deref().map(sanitize),
        "synthesis": sanitize(synthesis),
        "acceptedResults": results,
        "resultCount": results.len(),
        "timestamp": now(),
    });
    crate::agentic_evidence::sanitize_json_value(&mut payload);
    payload
}

/// Electron-parity parent summary assembled from REVIEWER-accepted reality.
/// Final plan completion is deterministic: it cannot be blocked by another
/// provider call after every child has already passed review.
pub(crate) fn build_parent_review_summary(
    parent: &TaskBoardTask,
    results: &[AcceptedSubtaskResult],
) -> String {
    let mut lines = vec![
        "Agentic plan finished and is ready for user review.".to_string(),
        String::new(),
    ];
    if results.is_empty() {
        lines.push("No accepted child results were available.".to_string());
    }
    for result in results {
        let soul = result.soul.as_deref().unwrap_or("Subtask");
        lines.push(format!("## {soul} — {}", result.task_description));
        lines.push(format!(
            "Status: {}",
            match result.reviewer_decision {
                ReviewerDecision::Accept => "accepted",
                ReviewerDecision::AcceptPartial => "accepted partial",
                ReviewerDecision::Reject => "rejected",
                ReviewerDecision::Abandon => "abandoned",
            }
        ));
        if let Some(criteria) = result
            .completion_criteria
            .as_deref()
            .map(str::trim)
            .filter(|criteria| !criteria.is_empty())
        {
            lines.push(format!("Criteria: {criteria}"));
        }
        if !result.evidence_summary.trim().is_empty() {
            lines.push("Summary:".to_string());
            lines.push(result.evidence_summary.trim().to_string());
        }
        if !result.accepted_deliverables.is_empty() {
            let artifacts = result
                .accepted_deliverables
                .iter()
                .filter_map(|deliverable| {
                    let path = deliverable.path.trim();
                    (!path.is_empty()).then(|| path.to_string())
                })
                .collect::<Vec<_>>();
            if !artifacts.is_empty() {
                lines.push(format!("Artifacts: {}", artifacts.join("; ")));
            }
        }
        if let Some(notes) = result
            .partial_acceptance_notes
            .as_deref()
            .map(str::trim)
            .filter(|notes| !notes.is_empty())
        {
            lines.push(format!("Gaps: {notes}"));
        }
        lines.push(String::new());
    }
    if !parent.description.trim().is_empty() {
        lines.push(format!("Parent task: {}", parent.description.trim()));
    }
    lines.join("\n").trim().to_string()
}

/// Transition a parent task to `pending_user_review` after a successful final
/// synthesis. Gate-2 preparation only: stores the durable user-review packet and
/// the user-facing summary, records the transition in history, and emits the
/// pending-review event. It does **not** auto-accept or alter any child task, and
/// refuses (changing nothing) if the parent is not actually ready — so a
/// synthesis can never bypass phase/subtask completion or REVIEWER.
pub(crate) fn complete_parent_for_user_review(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    parent_task_id: &str,
    synthesis: &str,
) -> CommandResult<TaskBoardTask> {
    let (next, payload, results, sanitized_summary, host_message_id) =
        mutate_tasks(paths, |tasks| {
            parent_ready_for_synthesis(tasks, parent_task_id).map_err(|reason| {
                CommandError::SubAgentFailed(format!(
                    "parent not ready for user review: {reason}"
                ))
            })?;
            let results = aggregate_accepted_results(tasks, parent_task_id);
            let parent = tasks
                .iter_mut()
                .find(|candidate| candidate.task_id == parent_task_id)
                .ok_or_else(|| {
                    CommandError::SubAgentFailed(format!(
                        "parent not found: {parent_task_id}"
                    ))
                })?;
            let payload = build_user_review_payload(parent, &results, synthesis);
            let sanitized_summary = sanitize(synthesis);
            parent.agent_summary = Some(sanitized_summary.clone());
            parent.has_unread_activity = Some(true);
            parent.review_retry = None;
            parent.error = None;
            transition_task_status(
                parent,
                TaskStatus::PendingUserReview,
                Some("CAVEMAN".to_string()),
            );
            Ok((
                parent.clone(),
                payload,
                results,
                sanitized_summary,
                parent.host_message_id.clone(),
            ))
        })?;
    let observation_result = crate::task_board::append_observation(paths, parent_task_id, &payload);
    let parent_surface_result = emit_agentic_event(
        app,
        paths,
        ExecutionEventType::ParentPendingUserReview,
        json!({
            "taskId": parent_task_id,
            "hostMessageId": host_message_id,
            "resultCount": results.len(),
            "summary": sanitized_summary.clone(),
        }),
    );
    let plan_surface_result = emit_agentic_event(
        app,
        paths,
        ExecutionEventType::PlanSurface,
        json!({
            "kind": "agentic_plan_ready",
            "taskId": parent_task_id,
            "hostMessageId": host_message_id,
            "message": sanitized_summary.clone(),
        }),
    );
    let board_result = emit_board_updated(app, paths);
    for (code, result) in [
        ("PARENT_REVIEW_OBSERVATION_FAILED", observation_result),
        ("PARENT_REVIEW_BOARD_EVENT_FAILED", board_result),
    ] {
        if let Err(error) = result {
            let _ = emit_agentic_event(
                app,
                paths,
                ExecutionEventType::ErrorOccurred,
                json!({
                    "module": "subAgents",
                    "code": code,
                    "taskId": parent_task_id,
                    "message": format!("{error:?}"),
                }),
            );
        }
    }
    if parent_surface_result.is_err() && plan_surface_result.is_err() {
        return Err(CommandError::SubAgentFailed(format!(
            "parent review persisted but both completion surfaces failed: {:?}; {:?}",
            parent_surface_result.unwrap_err(),
            plan_surface_result.unwrap_err()
        )));
    }
    for (code, result) in [
        ("PARENT_REVIEW_EVENT_FAILED", parent_surface_result),
        ("PLAN_SURFACE_EVENT_FAILED", plan_surface_result),
    ] {
        if let Err(error) = result {
            let _ = emit_agentic_event(
                app,
                paths,
                ExecutionEventType::ErrorOccurred,
                json!({
                    "module": "subAgents",
                    "code": code,
                    "taskId": parent_task_id,
                    "message": format!("{error:?}"),
                }),
            );
        }
    }
    Ok(next)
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

#[cfg(test)]
mod readiness_tests {
    use super::*;
    use crate::agentic_types::{
        ResolvedDependencyInput, ResolvedInputKind, ResolvedOutputRoot, ResolvedSourceInput,
        ResolvedTaskInputs,
    };

    fn ok_source() -> ResolvedSourceInput {
        ResolvedSourceInput {
            name: "input.json".to_string(),
            path: "C:/cave/input.json".to_string(),
            kind: ResolvedInputKind::File,
            exists: true,
            approved_root: true,
            kind_matches: true,
        }
    }

    fn ok_output() -> ResolvedOutputRoot {
        ResolvedOutputRoot {
            path: "C:/cave".to_string(),
            approved_root: true,
        }
    }

    fn metadata_with(inputs: ResolvedTaskInputs) -> AgenticTaskMetadata {
        AgenticTaskMetadata {
            soul_id: Some("CODING".to_string()),
            resolved_inputs: Some(inputs),
            ..AgenticTaskMetadata::default()
        }
    }

    #[test]
    fn ready_inputs_pass() {
        let meta = metadata_with(ResolvedTaskInputs {
            source_inputs: vec![ok_source()],
            output_root: ok_output(),
            dependency_inputs: Vec::new(),
            ..Default::default()
        });
        assert!(readiness_failure(&meta).is_none());
    }

    #[test]
    fn missing_source_input_blocks_spawn() {
        let mut source = ok_source();
        source.exists = false;
        let meta = metadata_with(ResolvedTaskInputs {
            source_inputs: vec![source],
            output_root: ok_output(),
            dependency_inputs: Vec::new(),
            ..Default::default()
        });
        assert_eq!(readiness_failure(&meta), Some("source_input_missing"));
    }

    #[test]
    fn unresolved_dependency_input_blocks_spawn() {
        let meta = metadata_with(ResolvedTaskInputs {
            source_inputs: vec![ok_source()],
            output_root: ok_output(),
            dependency_inputs: vec![ResolvedDependencyInput {
                from_phase: "phase_discover".to_string(),
                deliverable: "schema".to_string(),
                path: None,
                inline_evidence: None,
                available: false,
            }],
            ..Default::default()
        });
        assert_eq!(
            readiness_failure(&meta),
            Some("dependency_artifact_unavailable")
        );
    }

    // WS6 Test H — an explicit `output.kind:"none"` record (WS4 shape: empty
    // path, all flags true) passes readiness and is never killed by the removed
    // placeholder gate. This is the incident-proofing invariant: a declared
    // no-output task spawns.
    #[test]
    fn ws6_output_none_record_passes_readiness() {
        let none_output = ResolvedOutputRoot {
            path: String::new(),
            approved_root: true,
        };
        let meta = metadata_with(ResolvedTaskInputs {
            source_inputs: vec![ok_source()],
            output_root: none_output,
            dependency_inputs: Vec::new(),
            ..Default::default()
        });
        assert!(
            readiness_failure(&meta).is_none(),
            "declared no-output task must pass readiness, not output_root_unavailable"
        );
    }

    // WS6 Test I — the obsolete placeholder readiness path is gone: there is no
    // input for which readiness returns `output_root_unavailable`. Genuine source
    // and dependency checks still fire; the output-root branch does not exist.
    #[test]
    fn ws6_no_output_root_unavailable_path_remains() {
        // Even a deliberately empty/blank output-root record (which the pre-WS4
        // placeholder would have flagged) no longer yields a readiness failure —
        // the only remaining failures are genuine source/dependency causes.
        let blank_output = ResolvedOutputRoot {
            path: String::new(),
            approved_root: false,
        };
        let meta = metadata_with(ResolvedTaskInputs {
            source_inputs: vec![ok_source()],
            output_root: blank_output,
            dependency_inputs: Vec::new(),
            ..Default::default()
        });
        // Source + dependency are fine, and the output-root branch is removed, so
        // readiness passes — proving no `output_root_unavailable` path survives.
        assert_eq!(readiness_failure(&meta), None);
    }

    #[test]
    fn route_capacity_reserves_one_shared_local_slot_only() {
        assert_eq!(capacity_for_route("local", 4, true), 3);
        assert_eq!(capacity_for_route("local", 4, false), 4);
        assert_eq!(capacity_for_route("local", 1, true), 0);
        assert_eq!(capacity_for_route("frontier", 1, false), 256);
        assert_eq!(capacity_for_route("subscription", 2, false), 256);
    }

    #[test]
    fn missing_deliverable_bounce_budget_counts_verifier_ledger_entries() {
        // The A4 bounce is bounded by VERIFIER ledger entries; other actors'
        // entries never consume the budget.
        let mut task = base_task("task-bounce", TaskStatus::PendingAgentReview);
        task.agentic = Some(crate::agentic_types::AgenticTaskMetadata::default());
        assert_eq!(missing_deliverable_bounces(&task), 0);
        if let Some(meta) = task.agentic.as_mut() {
            meta.attempt_ledger.push(AttemptLedgerEntry {
                at: now(),
                actor: VERIFIER_ACTOR.to_string(),
                decision: BOUNCE_DECISION.to_string(),
                summary: "artifact missing".to_string(),
                model_called: false,
                retry_constraints: None,
                correction_packet: None,
                rejection_class: None,
                targeted_files: Vec::new(),
                required_action: None,
                delta_fingerprint: None,
            });
            meta.attempt_ledger.push(AttemptLedgerEntry {
                at: now(),
                actor: "REVIEWER".to_string(),
                decision: "reject".to_string(),
                summary: "unrelated".to_string(),
                model_called: true,
                retry_constraints: None,
                correction_packet: None,
                rejection_class: None,
                targeted_files: Vec::new(),
                required_action: None,
                delta_fingerprint: None,
            });
        }
        assert_eq!(missing_deliverable_bounces(&task), 1);
        assert!(missing_deliverable_bounces(&task) < MAX_MISSING_DELIVERABLE_BOUNCES);
    }

    fn base_task(task_id: &str, status: TaskStatus) -> TaskBoardTask {
        TaskBoardTask {
            id: task_id.to_string(),
            task_id: task_id.to_string(),
            description: format!("test task {task_id}"),
            status,
            created: chrono::Utc::now().to_rfc3339(),
            source: "test".to_string(),
            host_message_id: None,
            locked_at: None,
            assigned_agent: None,
            priority: None,
            error: None,
            task_type: None,
            intake_status: None,
            activation_policy: None,
            completion_criteria: None,
            context_injections: Vec::new(),
            has_unread_activity: None,
            agent_summary: None,
            reviewer_notes: None,
            rejection_history: Vec::new(),
            phase_registry: None,
            agentic: Some(crate::agentic_types::AgenticTaskMetadata::default()),
            state_history: Vec::new(),
            waiting_for_prerequisite: None,
            last_evidence_fingerprint: None,
            blocker_type: None,
            review_retry: None,
        }
    }

    #[test]
    fn test_parent_ready_for_synthesis_ok() {
        let mut phases = std::collections::BTreeMap::new();
        phases.insert(
            "phase-1".to_string(),
            crate::agentic_types::PhaseRecord {
                id: "phase-1".to_string(),
                state: crate::agentic_types::PhaseState::Completed,
                description: "".to_string(),
                depends_on: Vec::new(),
                tasks: vec![],
            },
        );

        let parent = TaskBoardTask {
            phase_registry: Some(phases),
            ..base_task("parent-1", TaskStatus::Active)
        };
        let mut sub = base_task("sub-1", TaskStatus::Completed);
        sub.agentic.as_mut().unwrap().parent_task_id = Some("parent-1".to_string());

        let tasks = vec![parent, sub];
        assert_eq!(
            super::parent_ready_for_synthesis(&tasks, "parent-1"),
            Ok(())
        );
    }

    #[test]
    fn completed_prerequisite_pointer_cannot_strand_an_accepted_child() {
        let mut phases = std::collections::BTreeMap::new();
        phases.insert(
            "phase-1".to_string(),
            crate::agentic_types::PhaseRecord {
                id: "phase-1".to_string(),
                state: crate::agentic_types::PhaseState::Completed,
                description: String::new(),
                depends_on: Vec::new(),
                tasks: vec!["sub-1".to_string(), "prereq-1".to_string()],
            },
        );
        let parent = TaskBoardTask {
            phase_registry: Some(phases),
            ..base_task("parent-1", TaskStatus::Queued)
        };
        let mut sub = base_task("sub-1", TaskStatus::Completed);
        sub.agentic.as_mut().unwrap().parent_task_id = Some("parent-1".to_string());
        sub.waiting_for_prerequisite = Some("prereq-1".to_string());
        let mut prerequisite = base_task("prereq-1", TaskStatus::Completed);
        prerequisite.agentic.as_mut().unwrap().parent_task_id = Some("parent-1".to_string());

        assert_eq!(
            super::parent_ready_for_synthesis(&[parent, sub, prerequisite], "parent-1"),
            Ok(())
        );
    }

    #[test]
    fn deterministic_parent_summary_uses_only_accepted_result_data() {
        let parent = base_task("parent-1", TaskStatus::Queued);
        let result = AcceptedSubtaskResult {
            task_id: "sub-1".to_string(),
            phase_id: Some("phase-1".to_string()),
            soul: Some("CODING".to_string()),
            task_description: "Implement the fix".to_string(),
            completion_criteria: Some("Tests pass".to_string()),
            reviewer_decision: ReviewerDecision::AcceptPartial,
            accepted_deliverables: vec![AcceptedDeliverable {
                id: "source".to_string(),
                kind: ExpectedDeliverableKind::File,
                path: "src/fix.ts".to_string(),
                summary: "implemented".to_string(),
            }],
            evidence_summary: "Focused tests passed.".to_string(),
            partial_acceptance_notes: Some("Manual visual check remains.".to_string()),
            findings: Vec::new(),
        };

        let summary = build_parent_review_summary(&parent, &[result]);
        assert!(summary.starts_with("Agentic plan finished and is ready for user review."));
        assert!(summary.contains("CODING — Implement the fix"));
        assert!(summary.contains("Status: accepted partial"));
        assert!(summary.contains("Artifacts: src/fix.ts"));
        assert!(summary.contains("Gaps: Manual visual check remains."));
    }

    #[test]
    fn test_parent_ready_for_synthesis_err_incomplete_phase() {
        let mut phases = std::collections::BTreeMap::new();
        phases.insert(
            "phase-1".to_string(),
            crate::agentic_types::PhaseRecord {
                id: "phase-1".to_string(),
                state: crate::agentic_types::PhaseState::Active,
                description: "".to_string(),
                depends_on: Vec::new(),
                tasks: vec![],
            },
        );

        let parent = TaskBoardTask {
            phase_registry: Some(phases),
            ..base_task("parent-1", TaskStatus::Active)
        };
        let mut sub = base_task("sub-1", TaskStatus::Active);
        sub.agentic.as_mut().unwrap().parent_task_id = Some("parent-1".to_string());

        let tasks = vec![parent, sub];
        assert_eq!(
            super::parent_ready_for_synthesis(&tasks, "parent-1"),
            Err("phase not complete: phase-1".to_string())
        );
    }

    #[test]
    fn test_parent_ready_for_synthesis_err_pending_review() {
        let mut phases = std::collections::BTreeMap::new();
        phases.insert(
            "phase-1".to_string(),
            crate::agentic_types::PhaseRecord {
                id: "phase-1".to_string(),
                state: crate::agentic_types::PhaseState::Completed,
                description: "".to_string(),
                depends_on: Vec::new(),
                tasks: vec![],
            },
        );

        let parent = TaskBoardTask {
            phase_registry: Some(phases),
            ..base_task("parent-1", TaskStatus::Active)
        };
        let mut sub = base_task("sub-1", TaskStatus::PendingAgentReview);
        sub.agentic.as_mut().unwrap().parent_task_id = Some("parent-1".to_string());

        let tasks = vec![parent, sub];
        assert_eq!(
            super::parent_ready_for_synthesis(&tasks, "parent-1"),
            Err("child not completed: sub-1 (PendingAgentReview)".to_string())
        );
    }

    #[test]
    fn empty_dependent_phase_activates_instead_of_completing() {
        let mut phases = std::collections::BTreeMap::new();
        phases.insert(
            "phase_build".to_string(),
            crate::agentic_types::PhaseRecord {
                id: "phase_build".to_string(),
                state: crate::agentic_types::PhaseState::Completed,
                description: "build".to_string(),
                depends_on: Vec::new(),
                tasks: vec!["sub-build".to_string()],
            },
        );
        phases.insert(
            "phase_finalize".to_string(),
            crate::agentic_types::PhaseRecord {
                id: "phase_finalize".to_string(),
                state: crate::agentic_types::PhaseState::Waiting,
                description: "finalize after build".to_string(),
                depends_on: vec!["phase_build".to_string()],
                tasks: vec![],
            },
        );

        let transitions = super::recompute_phase_registry(&mut phases, &|task_id| {
            (task_id == "sub-build").then_some(TaskStatus::Completed)
        });

        assert_eq!(
            phases["phase_finalize"].state,
            crate::agentic_types::PhaseState::Active
        );
        assert!(transitions.iter().any(|transition| {
            transition.phase_id == "phase_finalize"
                && transition.from == crate::agentic_types::PhaseState::Waiting
                && transition.to == crate::agentic_types::PhaseState::Active
        }));
    }

    #[test]
    fn fan_in_phase_waits_for_every_predecessor() {
        let mut phases = std::collections::BTreeMap::new();
        for (id, task) in [("left", "left_task"), ("right", "right_task")] {
            phases.insert(
                id.to_string(),
                crate::agentic_types::PhaseRecord {
                    id: id.to_string(),
                    description: id.to_string(),
                    depends_on: Vec::new(),
                    tasks: vec![task.to_string()],
                    state: PhaseState::Active,
                },
            );
        }
        phases.insert(
            "join".to_string(),
            crate::agentic_types::PhaseRecord {
                id: "join".to_string(),
                description: "join".to_string(),
                depends_on: vec!["left".to_string(), "right".to_string()],
                tasks: vec!["join_task".to_string()],
                state: PhaseState::Waiting,
            },
        );
        super::recompute_phase_registry(&mut phases, &|task_id| match task_id {
            "left_task" => Some(TaskStatus::Completed),
            _ => Some(TaskStatus::Queued),
        });
        assert_eq!(phases["join"].state, PhaseState::Waiting);
        super::recompute_phase_registry(&mut phases, &|task_id| match task_id {
            "left_task" | "right_task" => Some(TaskStatus::Completed),
            _ => Some(TaskStatus::Queued),
        });
        assert_eq!(phases["join"].state, PhaseState::Active);
    }

    #[test]
    fn persisted_orphan_roster_completes_and_is_pruned() {
        let mut phases = std::collections::BTreeMap::new();
        phases.insert(
            "phase_build".to_string(),
            crate::agentic_types::PhaseRecord {
                id: "phase_build".to_string(),
                state: crate::agentic_types::PhaseState::Active,
                description: "build".to_string(),
                depends_on: Vec::new(),
                tasks: vec!["archived-subtask".to_string()],
            },
        );
        let status_index = std::collections::HashMap::new();
        let transitions = super::recompute_phase_registry(&mut phases, &|_| None);
        let dropped = super::prune_orphaned_phase_roster(&mut phases, &status_index);

        assert_eq!(
            phases["phase_build"].state,
            crate::agentic_types::PhaseState::Completed
        );
        assert!(phases["phase_build"].tasks.is_empty());
        assert_eq!(
            dropped,
            vec![("phase_build".to_string(), "archived-subtask".to_string())]
        );
        assert!(transitions.iter().any(|transition| {
            transition.phase_id == "phase_build"
                && transition.to == crate::agentic_types::PhaseState::Completed
        }));
    }

    #[test]
    fn failed_population_block_remains_visible() {
        let mut phases = std::collections::BTreeMap::new();
        phases.insert(
            "phase_finalize".to_string(),
            crate::agentic_types::PhaseRecord {
                id: "phase_finalize".to_string(),
                state: crate::agentic_types::PhaseState::Blocked,
                description: "finalize after build".to_string(),
                depends_on: vec!["phase_build".to_string()],
                tasks: vec![],
            },
        );

        let transitions =
            super::recompute_phase_registry(&mut phases, &|_| Some(TaskStatus::Completed));

        assert!(transitions.is_empty());
        assert_eq!(
            phases["phase_finalize"].state,
            crate::agentic_types::PhaseState::Blocked
        );
    }

    #[test]
    fn parent_waits_for_empty_populated_phase_to_complete() {
        let mut phases = std::collections::BTreeMap::new();
        phases.insert(
            "phase_build".to_string(),
            crate::agentic_types::PhaseRecord {
                id: "phase_build".to_string(),
                state: crate::agentic_types::PhaseState::Completed,
                description: "build".to_string(),
                depends_on: Vec::new(),
                tasks: vec!["sub-build".to_string()],
            },
        );
        phases.insert(
            "phase_finalize".to_string(),
            crate::agentic_types::PhaseRecord {
                id: "phase_finalize".to_string(),
                state: crate::agentic_types::PhaseState::Active,
                description: "await population".to_string(),
                depends_on: vec!["phase_build".to_string()],
                tasks: vec![],
            },
        );
        let parent = TaskBoardTask {
            phase_registry: Some(phases),
            ..base_task("parent-1", TaskStatus::Active)
        };
        let mut sub = base_task("sub-build", TaskStatus::Completed);
        sub.agentic.as_mut().unwrap().parent_task_id = Some("parent-1".to_string());

        assert_eq!(
            super::parent_ready_for_synthesis(&[parent, sub], "parent-1"),
            Err("phase not complete: phase_finalize".to_string())
        );
    }

    #[test]
    fn test_aggregate_accepted_results() {
        let parent = base_task("parent-1", TaskStatus::Active);
        let mut sub1 = base_task("sub-1", TaskStatus::Completed);
        sub1.agentic.as_mut().unwrap().parent_task_id = Some("parent-1".to_string());
        sub1.agent_summary = Some("Worker 1 did stuff.".to_string());
        sub1.agentic
            .as_mut()
            .unwrap()
            .deliverables
            .push(crate::agentic_types::DeliverableRecord {
                id: "d1".to_string(),
                task_id: "sub-1".to_string(),
                kind: crate::agentic_types::ExpectedDeliverableKind::File,
                path: "file1.txt".to_string(),
                summary: "created file1".to_string(),
                accepted_at: chrono::Utc::now().to_rfc3339(),
            });
        sub1.agentic.as_mut().unwrap().reviewer_verdict =
            Some(crate::agentic_types::ReviewerVerdict {
                decision: crate::agentic_types::ReviewerDecision::Accept,
                scope: None,
                findings: vec![],
                summary: "Looks good".to_string(),
                preserve: vec![],
                change_only: vec![],
                forbidden: vec![],
                blocker_type: None,
                missing_evidence: vec![],
                required_prerequisite: None,
                rejection_class: None,
                targeted_files: vec![],
                required_action: None,
                correction_packet: None,
            });

        let mut sub2 = base_task("sub-2", TaskStatus::Completed);
        sub2.agentic.as_mut().unwrap().parent_task_id = Some("parent-1".to_string());
        sub2.agent_summary = Some("Worker 2 did stuff.".to_string());
        sub2.agentic.as_mut().unwrap().reviewer_verdict =
            Some(crate::agentic_types::ReviewerVerdict {
                decision: crate::agentic_types::ReviewerDecision::Accept,
                scope: None,
                findings: vec![],
                summary: "Looks good too".to_string(),
                preserve: vec![],
                change_only: vec![],
                forbidden: vec![],
                blocker_type: None,
                missing_evidence: vec![],
                required_prerequisite: None,
                rejection_class: None,
                targeted_files: vec![],
                required_action: None,
                correction_packet: None,
            });

        let tasks = vec![parent, sub1, sub2];
        let agg = super::aggregate_accepted_results(&tasks, "parent-1");
        assert_eq!(agg.len(), 2);
        assert!(agg[0].task_id == "sub-1" || agg[0].task_id == "sub-2");
    }
}

// ---------------------------------------------------------------------------
// WS2 — Capability drift tests (mandatory, Spec §9.4)
//
// Test A: no soul prose/default claims a tool that is in that soul's
//         `forbidden_tools` list in the matrix.
// Test B: scoped_tools_for_soul(soul) returns only tools declared in the
//         matrix `granted_tools` for that soul — no undeclared grants.
//
// Additional focused tests:
// - RESEARCH claims tavily_search as its live web search path.
// - GENERALIST has an explicit scoped-tools arm (not the default ["read_file"]).
// - Each worker soul's runtime grant matches the matrix exactly.
// - REVIEWER runtime grant is preserved and matches the matrix.
// - No WS3 validation codes or preflight functions were introduced here.
// ---------------------------------------------------------------------------
#[cfg(test)]
mod ws2_capability_drift_tests {
    use super::scoped_tools_for_soul;
    use crate::soul_capability_matrix::{soul_capability, SOUL_CAPABILITY_MATRIX};
    use crate::soul_defaults::{CODING_MD, GENERALIST_MD, RESEARCH_MD, REVIEWER_MD, WRITER_MD};

    // ---------------------------------------------------------------------------
    // Helpers
    // ---------------------------------------------------------------------------

    fn soul_prose(soul_id: &str) -> &'static str {
        match soul_id {
            "CODING" => CODING_MD,
            "WRITER" => WRITER_MD,
            "RESEARCH" => RESEARCH_MD,
            "GENERALIST" => GENERALIST_MD,
            "REVIEWER" => REVIEWER_MD,
            _ => "",
        }
    }

    // Extract backtick-enclosed identifiers from markdown prose.
    fn backtick_tools(prose: &str) -> Vec<String> {
        let mut tools = Vec::new();
        let mut rest = prose;
        while let Some(start) = rest.find('`') {
            rest = &rest[start + 1..];
            if let Some(end) = rest.find('`') {
                let candidate = &rest[..end];
                // Keep only identifiers that look like tool names (snake_case, no spaces).
                if !candidate.contains(' ') && !candidate.is_empty() {
                    tools.push(candidate.to_string());
                }
                rest = &rest[end + 1..];
            } else {
                break;
            }
        }
        tools
    }

    // ---------------------------------------------------------------------------
    // Test A — no soul prose mentions a tool in that soul's forbidden_tools list.
    // ---------------------------------------------------------------------------
    #[test]
    fn test_a_no_forbidden_tool_in_soul_prose() {
        for cap in SOUL_CAPABILITY_MATRIX {
            let prose = soul_prose(cap.id);
            let mentioned = backtick_tools(prose);
            for tool in &mentioned {
                assert!(
                    !cap.forbidden_tools.contains(&tool.as_str()),
                    "DRIFT TEST A FAILED: soul {} prose mentions forbidden tool `{}`. \
                     Remove it from the prose or update the matrix.",
                    cap.id,
                    tool
                );
            }
        }
    }

    // ---------------------------------------------------------------------------
    // Test B — scoped_tools_for_soul returns only tools in the matrix granted_tools.
    // ---------------------------------------------------------------------------
    #[test]
    fn test_b_runtime_grant_subset_of_matrix_granted_tools() {
        for cap in SOUL_CAPABILITY_MATRIX {
            let runtime_tools = scoped_tools_for_soul(cap.id);
            for tool in &runtime_tools {
                assert!(
                    cap.granted_tools.contains(&tool.as_str()),
                    "DRIFT TEST B FAILED: scoped_tools_for_soul(\"{}\") grants `{}` \
                     which is not in the matrix granted_tools for that soul.",
                    cap.id,
                    tool
                );
            }
        }
    }

    // ---------------------------------------------------------------------------
    // Focused: RESEARCH advertises its granted live web search tool.
    // ---------------------------------------------------------------------------
    #[test]
    fn research_prose_has_tavily_search() {
        assert!(
            RESEARCH_MD.contains("tavily_search"),
            "RESEARCH_MD must claim tavily_search when the matrix grants it."
        );
    }

    #[test]
    fn research_prose_has_web_search_claim() {
        let lower = RESEARCH_MD.to_lowercase();
        assert!(
            lower.contains("web search") || lower.contains("live web"),
            "RESEARCH_MD must describe live web search capability."
        );
    }

    // ---------------------------------------------------------------------------
    // Focused: GENERALIST no longer falls to read_file-only default.
    // ---------------------------------------------------------------------------
    #[test]
    fn generalist_has_explicit_scoped_tools_not_default_fallback() {
        let tools = scoped_tools_for_soul("GENERALIST");
        assert!(
            tools.contains(&"search_files".to_string()),
            "GENERALIST must have an explicit scoped-tools arm with search_files; \
             got {:?}",
            tools
        );
        // Verify it did NOT fall through to the bare default.
        assert_ne!(
            tools,
            vec!["read_file".to_string()],
            "GENERALIST must not fall through to the bare default [read_file]."
        );
    }

    // ---------------------------------------------------------------------------
    // Focused: each worker soul runtime grant matches the matrix exactly.
    // ---------------------------------------------------------------------------
    fn assert_grant_matches_matrix(soul_id: &str) {
        let cap =
            soul_capability(soul_id).unwrap_or_else(|| panic!("{soul_id} missing from matrix"));
        let owned = scoped_tools_for_soul(soul_id);
        let mut runtime: Vec<&str> = owned.iter().map(String::as_str).collect();
        let mut expected: Vec<&str> = cap.granted_tools.to_vec();
        runtime.sort_unstable();
        expected.sort_unstable();
        assert_eq!(
            runtime, expected,
            "{soul_id} runtime grant diverged from matrix granted_tools"
        );
    }

    #[test]
    fn coding_runtime_grant_matches_matrix() {
        assert_grant_matches_matrix("CODING");
    }

    #[test]
    fn writer_runtime_grant_matches_matrix() {
        assert_grant_matches_matrix("WRITER");
    }

    #[test]
    fn research_runtime_grant_matches_matrix() {
        // write_file_chunked is in artifact_write_tools (WS4 gate), not granted_tools.
        assert_grant_matches_matrix("RESEARCH");
    }

    #[test]
    fn generalist_runtime_grant_matches_matrix() {
        assert_grant_matches_matrix("GENERALIST");
    }

    #[test]
    fn reviewer_runtime_grant_matches_matrix() {
        assert_grant_matches_matrix("REVIEWER");
    }

    // Required test 5: the task-scoped grant never exceeds the soul's canonical
    // permitted set (granted ∪ conditional artifact-write) — both with and without
    // an artifact-write scope. Mirrors the production debug_assert in
    // scoped_tools_for_task.
    #[test]
    fn scoped_task_tools_are_subset_of_all_permitted() {
        use crate::soul_capability_matrix::all_permitted_tools;
        for soul in ["CODING", "WRITER", "RESEARCH", "GENERALIST", "REVIEWER"] {
            let permitted = all_permitted_tools(soul);
            for artifact_write in [false, true] {
                for tool in super::scoped_tools_for_task(soul, artifact_write) {
                    assert!(
                        permitted.contains(&tool.as_str()),
                        "{soul} (artifact_write={artifact_write}) granted `{tool}` outside all_permitted_tools {permitted:?}"
                    );
                }
            }
        }
    }

    // The forbidden-tools production invariant holds for every shipped soul:
    // granted_tools never intersects forbidden_tools.
    #[test]
    fn granted_tools_never_intersect_forbidden() {
        use crate::soul_capability_matrix::SOUL_CAPABILITY_MATRIX;
        for cap in SOUL_CAPABILITY_MATRIX {
            for tool in cap.granted_tools {
                assert!(
                    !cap.forbidden_tools.contains(tool),
                    "{} grants forbidden tool `{}`",
                    cap.id,
                    tool
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// WS4 — runtime write-tool gating by derived output scope (WS2↔WS4 invariant).
//
// scoped_tools_for_task grants a write tool ONLY when the soul's matrix permits
// it AND the task's derived output scope authorizes an artifact write. A soul
// merely declaring artifact-write capability does not receive a write tool.
// ---------------------------------------------------------------------------
#[cfg(test)]
mod ws4_write_scope_tests {
    use super::{is_write_tool, scoped_tools_for_task};

    fn has(tools: &[String], tool: &str) -> bool {
        tools.iter().any(|t| t == tool)
    }

    // Test F — WRITER on the_cave (artifact_write) gets artifact write only.
    #[test]
    fn writer_the_cave_gets_artifact_write() {
        let tools = scoped_tools_for_task("WRITER", true);
        assert!(has(&tools, "write_file_chunked"));
        assert!(has(&tools, "write_file"));
        assert!(has(&tools, "read_file"));
        // WRITER never has source-edit/command capability regardless of scope.
        assert!(!has(&tools, "run_command"));
    }

    // Reviewer-mandated retry tools are enforced in the grant, bounded by the
    // WS2 matrix and the WS4 write scope.
    #[test]
    fn required_retry_tools_enforced_within_matrix_and_write_scope() {
        use super::apply_required_retry_tools;

        // A narrowed persisted grant gains a matrix-permitted required tool
        // when the task authorizes artifact writes.
        let mut narrowed = vec!["read_file".to_string()];
        apply_required_retry_tools(
            &mut narrowed,
            "RESEARCH",
            true,
            &["write_file_chunked".to_string()],
        );
        assert!(has(&narrowed, "write_file_chunked"));

        // The same demand on a no-write task is refused: WS4 scope wins.
        let mut no_write = vec!["read_file".to_string()];
        apply_required_retry_tools(
            &mut no_write,
            "RESEARCH",
            false,
            &["write_file_chunked".to_string()],
        );
        assert!(!has(&no_write, "write_file_chunked"));

        // A tool outside the soul's matrix is never granted, whatever the
        // reviewer says.
        let mut matrix_bound = vec!["read_file".to_string()];
        apply_required_retry_tools(
            &mut matrix_bound,
            "RESEARCH",
            true,
            &["run_command".to_string()],
        );
        assert!(!has(&matrix_bound, "run_command"));

        // Already-granted tools do not duplicate.
        let mut deduped = scoped_tools_for_task("RESEARCH", true);
        let before = deduped.len();
        apply_required_retry_tools(
            &mut deduped,
            "RESEARCH",
            true,
            &["write_file_chunked".to_string()],
        );
        assert_eq!(deduped.len(), before);
    }

    // Test E — CODING on source_root_write/the_cave (artifact_write) keeps its
    // write + command tools.
    #[test]
    fn coding_artifact_write_keeps_write_and_command_tools() {
        let tools = scoped_tools_for_task("CODING", true);
        assert!(has(&tools, "write_file"));
        assert!(has(&tools, "write_file_chunked"));
        assert!(has(&tools, "run_command"));
        assert!(has(&tools, "read_file"));
    }

    // Test C (runtime) — output.kind none (artifact_write == false) withholds ALL
    // write tools, even from a soul whose base grant lists them (CODING).
    #[test]
    fn no_artifact_write_strips_write_tools_even_for_coding() {
        let tools = scoped_tools_for_task("CODING", false);
        assert!(!tools.iter().any(|t| is_write_tool(t)), "got {tools:?}");
        assert!(has(&tools, "read_file"));
        // Non-write capability (run_command) is not governed by artifact_write.
        assert!(has(&tools, "run_command"));
    }

    // WS2↔WS4 invariant — RESEARCH/GENERALIST receive write_file_chunked ONLY
    // when the derived output scope authorizes an artifact write.
    #[test]
    fn research_conditional_chunked_write_requires_artifact_scope() {
        let granted = scoped_tools_for_task("RESEARCH", true);
        assert!(has(&granted, "write_file_chunked"));
        let withheld = scoped_tools_for_task("RESEARCH", false);
        assert!(!has(&withheld, "write_file_chunked"));
    }

    #[test]
    fn generalist_conditional_chunked_write_requires_artifact_scope() {
        assert!(has(
            &scoped_tools_for_task("GENERALIST", true),
            "write_file_chunked"
        ));
        assert!(!has(
            &scoped_tools_for_task("GENERALIST", false),
            "write_file_chunked"
        ));
    }
}
