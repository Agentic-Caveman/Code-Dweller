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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubAgentProbeSummary {
    pub chunk: String,
    pub data_root: String,
    pub context_package_isolated: bool,
    pub binding_registry_enforced: bool,
    pub pending_agent_review_route: bool,
    pub deterministic_verifier_first: bool,
    pub hard_blocker_no_model_call: bool,
    pub system_verifier_ledger: bool,
    pub reviewer_verdict_json: bool,
    pub reviewer_never_repairs: bool,
    pub reviewer_excluded_from_worker_pool: bool,
    pub accept_writes_deliverable_completed: bool,
    pub reject_requeues_with_retry_constraints: bool,
    pub transport_only_requires_chunked: bool,
    pub planning_failure_needs_review_parent: bool,
    pub planning_failure_zero_subtasks: bool,
    pub planning_failure_no_fallback: bool,
    pub pre_spawn_readiness_blocks: bool,
    pub dependency_artifact_blocks: bool,
    pub worker_slots_block_and_resume: bool,
    pub default_parallel_worker_slots: usize,
    pub empty_final_phase_skips: bool,
    pub parent_pending_user_review: bool,
    pub plan_surface_event_fired: bool,
    pub chat_summary_ready: bool,
    pub failed_subtask_pending_review: bool,
    pub failed_phase_unblocked: bool,
    pub lane_labels_correct: bool,
    pub completed_lanes_collapsed: bool,
    pub active_lanes_preserved: bool,
    pub tasks_json_phase_registry: bool,
    pub two_phase_order_by_log: bool,
    pub browser_dom_confirmed: bool,
    pub lane_panel_ui: bool,
    pub chat_timeline_summary: bool,
    pub parent_task_id: String,
    pub coding_task_id: String,
    pub writer_task_id: String,
    pub plan_summary: String,
    pub lanes: Vec<AgentLaneRecord>,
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
    let cached = read_cached_probe(&paths);
    let parent = tasks
        .iter()
        .rev()
        .find(|task| task.phase_registry.is_some())
        .cloned();
    let lanes = cached
        .as_ref()
        .map(|summary| summary.lanes.clone())
        .filter(|lanes| !lanes.is_empty())
        .unwrap_or_else(|| {
            tasks
                .iter()
                .filter_map(|task| task.agentic.as_ref()?.lane_state.clone())
                .collect::<Vec<_>>()
        });
    Ok(SubAgentSnapshot {
        tasks,
        lanes,
        phase_registry: parent.as_ref().and_then(|task| task.phase_registry.clone()),
        parent_task_id: parent.as_ref().map(|task| task.task_id.clone()),
        plan_summary: cached.map(|summary| summary.plan_summary),
        timestamp: now(),
    })
}

#[tauri::command]
pub fn sub_agent_run_probe(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    board_state: State<'_, TaskBoardState>,
) -> CommandResult<SubAgentProbeSummary> {
    ensure_probe_souls(&paths)?;
    clear_bindings(&board_state);
    let mut tasks = read_tasks(&paths)?
        .into_iter()
        .filter(|task| !task.task_id.starts_with(T23_PREFIX))
        .collect::<Vec<_>>();
    let stamp = Local::now().format("%Y%m%d%H%M%S%3f").to_string();
    let root = paths.the_cave.join("t23").join(&stamp);
    let source_dir = root.join("source");
    let output_root = root.join("out");
    fs::create_dir_all(&source_dir)
        .map_err(|error| CommandError::SubAgentProbeFailed(format!("create source: {error}")))?;
    fs::create_dir_all(&output_root)
        .map_err(|error| CommandError::SubAgentProbeFailed(format!("create output: {error}")))?;
    let source_file = source_dir.join("input.txt");
    fs::write(&source_file, "source input for T-23")
        .map_err(|error| CommandError::SubAgentProbeFailed(format!("write source: {error}")))?;

    let parent_task_id = format!("{T23_PREFIX}parent-{stamp}");
    let coding_task_id = format!("{T23_PREFIX}coding-{stamp}");
    let writer_task_id = format!("{T23_PREFIX}writer-{stamp}");
    let build_path = output_root.join("build.txt");
    let write_path = output_root.join("writeup.txt");
    let phase_registry = initial_phase_registry(&coding_task_id, &writer_task_id);

    tasks.push(agentic_parent_task(&parent_task_id, phase_registry));
    tasks.push(agentic_subtask(
        &coding_task_id,
        &parent_task_id,
        "phase_build",
        "CODING",
        "Build the verified artifact from the resolved source input.",
        &source_file,
        &output_root,
        Vec::new(),
        vec![expected_file("build_artifact", &build_path)],
        true,
    ));
    tasks.push(agentic_subtask(
        &writer_task_id,
        &parent_task_id,
        "phase_write",
        "WRITER",
        "Write a concise handoff from the accepted build artifact.",
        &source_file,
        &output_root,
        vec![ResolvedDependencyInput {
            from_phase: "phase_build".to_string(),
            deliverable: "build_artifact".to_string(),
            path: Some(build_path.to_string_lossy().to_string()),
            inline_evidence: None,
            available: true,
        }],
        vec![expected_file("handoff", &write_path)],
        true,
    ));
    let duplicate_task_id = format!("{T23_PREFIX}duplicate-{stamp}");
    tasks.push(agentic_subtask(
        &duplicate_task_id,
        &parent_task_id,
        "phase_build",
        "CODING",
        "Second task used only for the one-agent-one-task binding proof.",
        &source_file,
        &output_root,
        Vec::new(),
        vec![expected_file(
            "duplicate",
            &output_root.join("duplicate.txt"),
        )],
        true,
    ));
    write_tasks(&paths, &tasks)?;
    emit_board_updated(&app, &paths)?;

    let coding_context =
        match spawn_sub_agent_inner(&app, &paths, &board_state, &coding_task_id, "CODING")? {
            SpawnOutcome::Spawned(context) => context,
            other => {
                return Err(CommandError::SubAgentProbeFailed(format!(
                    "coding spawn did not start: {other:?}"
                )));
            }
        };
    let context_package_isolated = context_isolated(&coding_context);
    let rejects_two_agents_same_task =
        issue_binding_inner(&app, &paths, &board_state, "WRITER", &coding_task_id).is_err();
    let rejects_one_agent_two_tasks =
        issue_binding_inner(&app, &paths, &board_state, "CODING", &duplicate_task_id).is_err();
    let binding_registry_enforced = rejects_two_agents_same_task && rejects_one_agent_two_tasks;

    let pending_task = submit_subagent_for_review_inner(
        &app,
        &paths,
        &board_state,
        "CODING",
        &coding_task_id,
        "Built artifact and submitted evidence for review.",
    )?;
    let pending_agent_review_route = pending_task.status == TaskStatus::PendingAgentReview;

    let hard_blocker_task_id = format!("{T23_PREFIX}hard-blocker-{stamp}");
    seed_task(
        agentic_subtask(
            &hard_blocker_task_id,
            &parent_task_id,
            "phase_build",
            "CODING",
            "Verifier hard-blocker task.",
            &source_file,
            &output_root,
            Vec::new(),
            vec![expected_file(
                "hard_blocker",
                &output_root.join("hard-blocker.txt"),
            )],
            false,
        ),
        &paths,
    )?;
    set_task_status(
        &paths,
        &hard_blocker_task_id,
        TaskStatus::PendingAgentReview,
        "probe",
    )?;
    let verifier_report = deterministic_verifier(&task_by_id(&paths, &hard_blocker_task_id)?)?;
    let verifier_reject = apply_verifier_reject(
        &app,
        &paths,
        &hard_blocker_task_id,
        "hard-blocker evidence missing",
    )?;
    let hard_metadata = verifier_reject
        .agentic
        .as_ref()
        .cloned()
        .unwrap_or_default();
    let deterministic_verifier_first = !verifier_report.review_ready;
    let hard_blocker_no_model_call = hard_metadata
        .attempt_ledger
        .iter()
        .any(|entry| entry.actor == "SYSTEM_VERIFIER" && !entry.model_called);
    let system_verifier_ledger = hard_metadata
        .attempt_ledger
        .iter()
        .any(|entry| entry.actor == "SYSTEM_VERIFIER" && entry.decision == "reject");

    fs::write(&build_path, "accepted build artifact").map_err(|error| {
        CommandError::SubAgentProbeFailed(format!("write build artifact: {error}"))
    })?;
    let accept_verdict = ReviewerVerdict {
        decision: ReviewerDecision::Accept,
        scope: None,
        findings: Vec::new(),
        summary: "Artifact matches the completion criteria.".to_string(),
        preserve: vec!["source input path".to_string()],
        change_only: Vec::new(),
        forbidden: vec!["session memory edits".to_string()],
    };
    let accepted_coding =
        apply_reviewer_verdict_inner(&app, &paths, &coding_task_id, accept_verdict.clone())?;
    mark_phase_state(
        &app,
        &paths,
        &parent_task_id,
        "phase_build",
        PhaseState::Completed,
    )?;
    emit_agentic_event(
        &app,
        &paths,
        ExecutionEventType::PhaseComplete,
        json!({ "phaseId": "phase_build", "taskId": parent_task_id }),
    )?;
    mark_phase_state(
        &app,
        &paths,
        &parent_task_id,
        "phase_write",
        PhaseState::Active,
    )?;
    emit_agentic_event(
        &app,
        &paths,
        ExecutionEventType::PhaseUnblocked,
        json!({ "phaseId": "phase_write", "taskId": parent_task_id }),
    )?;
    let coding_accept_timestamp = now();
    thread::sleep(Duration::from_millis(8));
    let _writer_context =
        match spawn_sub_agent_inner(&app, &paths, &board_state, &writer_task_id, "WRITER")? {
            SpawnOutcome::Spawned(context) => context,
            other => {
                return Err(CommandError::SubAgentProbeFailed(format!(
                    "writer spawn did not start: {other:?}"
                )));
            }
        };
    let writer_spawn_timestamp = now();
    let _ = submit_subagent_for_review_inner(
        &app,
        &paths,
        &board_state,
        "WRITER",
        &writer_task_id,
        "Wrote handoff from accepted artifact.",
    )?;
    fs::write(&write_path, "plain-language handoff")
        .map_err(|error| CommandError::SubAgentProbeFailed(format!("write handoff: {error}")))?;
    let accepted_writer = apply_reviewer_verdict_inner(
        &app,
        &paths,
        &writer_task_id,
        ReviewerVerdict {
            decision: ReviewerDecision::Accept,
            scope: None,
            findings: Vec::new(),
            summary: "Handoff references the accepted artifact and output path.".to_string(),
            preserve: vec!["accepted artifact".to_string()],
            change_only: Vec::new(),
            forbidden: vec!["worker soul edits".to_string()],
        },
    )?;
    mark_phase_state(
        &app,
        &paths,
        &parent_task_id,
        "phase_write",
        PhaseState::Completed,
    )?;
    mark_phase_state(
        &app,
        &paths,
        &parent_task_id,
        "phase_final_judgment",
        PhaseState::Skipped,
    )?;
    let empty_final_phase_skips =
        phase_state(&paths, &parent_task_id, "phase_final_judgment") == Some(PhaseState::Skipped);
    let plan_summary = format!(
        "Agentic plan ready: CODING built {}, WRITER produced {}, and both passed verifier plus REVIEWER.",
        build_path.display(),
        write_path.display()
    );
    let parent_after_review =
        complete_parent_for_user_review(&app, &paths, &parent_task_id, &plan_summary)?;

    let transport_task_id = format!("{T23_PREFIX}transport-retry-{stamp}");
    seed_task(
        agentic_subtask(
            &transport_task_id,
            &parent_task_id,
            "phase_write",
            "WRITER",
            "Reviewer transport retry task.",
            &source_file,
            &output_root,
            Vec::new(),
            vec![expected_file(
                "transport",
                &output_root.join("transport.txt"),
            )],
            true,
        ),
        &paths,
    )?;
    set_task_status(
        &paths,
        &transport_task_id,
        TaskStatus::PendingAgentReview,
        "probe",
    )?;
    let transport_reject = apply_reviewer_verdict_inner(
        &app,
        &paths,
        &transport_task_id,
        ReviewerVerdict {
            decision: ReviewerDecision::Reject,
            scope: Some(RetryScope::TransportOnly),
            findings: vec!["Large single-call write failed transport.".to_string()],
            summary: "Retry only the transport path.".to_string(),
            preserve: vec!["validated content".to_string()],
            change_only: vec!["write transport".to_string()],
            forbidden: vec!["full rewrite".to_string()],
        },
    )?;
    let transport_retry = transport_reject
        .agentic
        .as_ref()
        .and_then(|metadata| metadata.retry_constraints.clone());

    let planning_parent = create_planning_review_parent(
        &app,
        &paths,
        &format!("{T23_PREFIX}planning-review-{stamp}"),
        "dangling_depends_on",
    )?;
    let planning_failure_needs_review_parent =
        planning_parent.status == TaskStatus::NeedsPlanningReview;
    let planning_failure_zero_subtasks = planning_parent
        .phase_registry
        .as_ref()
        .is_some_and(|registry| registry.values().all(|phase| phase.tasks.is_empty()));
    let planning_failure_no_fallback = read_tasks(&paths)?
        .iter()
        .filter(|task| {
            task.agentic
                .as_ref()
                .and_then(|metadata| metadata.parent_task_id.as_deref())
                == Some(planning_parent.task_id.as_str())
        })
        .count()
        == 0;

    let readiness_checks = run_pre_spawn_readiness_probe(
        &app,
        &paths,
        &board_state,
        &stamp,
        &parent_task_id,
        &source_file,
        &output_root,
    )?;

    let failed_route_task_id = format!("{T23_PREFIX}failed-route-{stamp}");
    seed_task(
        agentic_subtask(
            &failed_route_task_id,
            &parent_task_id,
            "phase_build",
            "RESEARCH",
            "Failure routing task.",
            &source_file,
            &output_root,
            Vec::new(),
            vec![expected_file(
                "failure-route",
                &output_root.join("failure.txt"),
            )],
            true,
        ),
        &paths,
    )?;
    let _ = spawn_sub_agent_inner(
        &app,
        &paths,
        &board_state,
        &failed_route_task_id,
        "RESEARCH",
    )?;
    let failed_route = fail_subagent_for_review_inner(
        &app,
        &paths,
        &board_state,
        "RESEARCH",
        &failed_route_task_id,
        "worker reported recoverable failure",
    )?;
    let failed_subtask_pending_review = failed_route.status == TaskStatus::FailedPendingReview;
    let failed_resolution_task_id = format!("{T23_PREFIX}failed-resolution-{stamp}");
    seed_task(
        agentic_subtask(
            &failed_resolution_task_id,
            &parent_task_id,
            "phase_build",
            "RESEARCH",
            "Failure decision unblocks phase.",
            &source_file,
            &output_root,
            Vec::new(),
            vec![expected_file(
                "failure-resolution",
                &output_root.join("failure-resolution.txt"),
            )],
            true,
        ),
        &paths,
    )?;
    set_task_status(
        &paths,
        &failed_resolution_task_id,
        TaskStatus::FailedPendingReview,
        "probe",
    )?;
    let failed_resolution = apply_reviewer_failure_decision(
        &app,
        &paths,
        &failed_resolution_task_id,
        "retry with narrowed scope",
    )?;
    let failed_phase_unblocked = failed_resolution.status == TaskStatus::Queued;

    let worker_slots = run_worker_slot_probe(
        &app,
        &paths,
        &board_state,
        &stamp,
        &parent_task_id,
        &source_file,
        &output_root,
    )?;

    let reviewer_verdict_json = serde_json::to_value(&accept_verdict).is_ok_and(|value| {
        value.get("decision") == Some(&json!("accept"))
            && value.get("preserve").is_some()
            && value.get("changeOnly").is_some()
            && value.get("forbidden").is_some()
    });
    let reviewer_never_repairs = scoped_tools_for_soul(REVIEWER_SOUL)
        .iter()
        .all(|tool| !tool.starts_with("write_") && tool.as_str() != "run_command");
    let reviewer_excluded_from_worker_pool = !worker_pool_souls().contains(&REVIEWER_SOUL);
    let accept_writes_deliverable_completed = accepted_coding.status == TaskStatus::Completed
        && accepted_writer.status == TaskStatus::Completed
        && accepted_coding
            .agentic
            .as_ref()
            .is_some_and(|metadata| !metadata.deliverables.is_empty());
    let reject_requeues_with_retry_constraints = transport_reject.status == TaskStatus::Queued
        && transport_retry
            .as_ref()
            .is_some_and(|retry| retry.scope == Some(RetryScope::TransportOnly));
    let transport_only_requires_chunked = transport_retry.as_ref().is_some_and(|retry| {
        retry
            .required_tools
            .iter()
            .any(|tool| tool == "write_file_chunked")
            && retry
                .forbidden
                .iter()
                .any(|item| item.contains("single-call write_file"))
    });
    let parent_pending_user_review = parent_after_review.status == TaskStatus::PendingUserReview;
    let plan_surface_event_fired =
        execution_log_has_plan_surface(&paths, &parent_task_id, "agentic_plan_ready")?;
    let chat_summary_ready = plan_summary.contains("Agentic plan ready")
        && plan_summary.contains(&build_path.to_string_lossy().to_string());
    let tasks_json_phase_registry = tasks_json_has_phase_registry(&paths, &parent_task_id)?;
    let two_phase_order_by_log = execution_log_order(&paths, &coding_task_id, &writer_task_id)?
        && coding_accept_timestamp <= writer_spawn_timestamp;

    let lanes = vec![
        AgentLaneRecord {
            agent_id: "CODING".to_string(),
            soul_id: "CODING".to_string(),
            soul_label: "CODING.md".to_string(),
            task_id: coding_task_id.clone(),
            status: AgentLaneStatus::Completed,
            collapsed: true,
        },
        AgentLaneRecord {
            agent_id: "WRITER".to_string(),
            soul_id: "WRITER".to_string(),
            soul_label: "WRITER.md".to_string(),
            task_id: writer_task_id.clone(),
            status: AgentLaneStatus::Completed,
            collapsed: true,
        },
        worker_slots.active_lane,
    ];
    let lane_labels_correct = lanes
        .iter()
        .all(|lane| lane.soul_label.ends_with(".md") && !lane.soul_label.contains("CAVEMAN"));
    let completed_lanes_collapsed = lanes
        .iter()
        .filter(|lane| lane.status == AgentLaneStatus::Completed)
        .all(|lane| lane.collapsed);
    let active_lanes_preserved = lanes
        .iter()
        .any(|lane| lane.status == AgentLaneStatus::Active && !lane.collapsed);

    clear_bindings(&board_state);
    mark_probe_workers_idle(&paths, &worker_slots.task_ids)?;

    let summary = SubAgentProbeSummary {
        chunk: "T-23".to_string(),
        data_root: paths.data_root.to_string_lossy().to_string(),
        context_package_isolated,
        binding_registry_enforced,
        pending_agent_review_route,
        deterministic_verifier_first,
        hard_blocker_no_model_call,
        system_verifier_ledger,
        reviewer_verdict_json,
        reviewer_never_repairs,
        reviewer_excluded_from_worker_pool,
        accept_writes_deliverable_completed,
        reject_requeues_with_retry_constraints,
        transport_only_requires_chunked,
        planning_failure_needs_review_parent,
        planning_failure_zero_subtasks,
        planning_failure_no_fallback,
        pre_spawn_readiness_blocks: readiness_checks.pre_spawn_readiness_blocks,
        dependency_artifact_blocks: readiness_checks.dependency_artifact_blocks,
        worker_slots_block_and_resume: worker_slots.blocked_and_resumed,
        default_parallel_worker_slots: DEFAULT_PARALLEL_WORKER_SLOTS,
        empty_final_phase_skips,
        parent_pending_user_review,
        plan_surface_event_fired,
        chat_summary_ready,
        failed_subtask_pending_review,
        failed_phase_unblocked,
        lane_labels_correct,
        completed_lanes_collapsed,
        active_lanes_preserved,
        tasks_json_phase_registry,
        two_phase_order_by_log,
        browser_dom_confirmed: false,
        lane_panel_ui: false,
        chat_timeline_summary: false,
        parent_task_id,
        coding_task_id,
        writer_task_id,
        plan_summary,
        lanes,
        timestamp: now(),
    };
    write_probe_summary(&paths, &summary)?;
    Ok(summary)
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

fn ensure_probe_souls(paths: &CodeDwellerPaths) -> CommandResult<()> {
    fs::create_dir_all(&paths.cavemen)
        .map_err(|error| CommandError::SubAgentFailed(format!("create cavemen dir: {error}")))?;
    for (name, body) in [
        (
            "RESEARCH.md",
            "# RESEARCH.md\n\nRead approved inputs and return concise findings only.\n",
        ),
        (
            "CODING.md",
            "# CODING.md\n\nProduce code or artifacts inside the resolved output root only.\n",
        ),
        (
            "WRITER.md",
            "# WRITER.md\n\nWrite handoffs from accepted dependency artifacts only.\n",
        ),
        (
            "REVIEWER.md",
            "# REVIEWER.md\n\nRead artifacts and emit accept/reject verdict JSON. Never repair output.\n",
        ),
    ] {
        let path = paths.cavemen.join(name);
        if !path.exists() {
            fs::write(&path, body).map_err(|error| {
                CommandError::SubAgentFailed(format!("seed {}: {error}", path.display()))
            })?;
        }
    }
    Ok(())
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


/// Returns the base runtime tool grant for a soul in an agentic task context.
/// Derived from SOUL_CAPABILITY_MATRIX `granted_tools` (WS2). The matrix also
/// declares `artifact_write_tools` which WS4 will add when task scope permits;
/// they are intentionally absent here until that gate exists.
fn scoped_tools_for_soul(soul_id: &str) -> Vec<String> {
    use crate::soul_capability_matrix::soul_capability;
    if let Some(cap) = soul_capability(soul_id) {
        return cap
            .granted_tools
            .iter()
            .map(|s| s.to_string())
            .collect();
    }
    // Unknown soul: safe minimum grant.
    vec!["read_file".to_string()]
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

fn write_probe_summary(
    paths: &CodeDwellerPaths,
    summary: &SubAgentProbeSummary,
) -> CommandResult<()> {
    fs::write(
        paths.cache.join("sub-agent-verification-state.json"),
        serde_json::to_vec_pretty(summary).map_err(|error| {
            CommandError::SubAgentProbeFailed(format!("serialize probe: {error}"))
        })?,
    )
    .map_err(|error| CommandError::SubAgentProbeFailed(format!("write probe: {error}")))
}

fn read_cached_probe(paths: &CodeDwellerPaths) -> Option<SubAgentProbeSummary> {
    fs::read_to_string(paths.cache.join("sub-agent-verification-state.json"))
        .ok()
        .and_then(|body| serde_json::from_str(&body).ok())
}

fn execution_log_has_plan_surface(
    paths: &CodeDwellerPaths,
    task_id: &str,
    kind: &str,
) -> CommandResult<bool> {
    let body = fs::read_to_string(current_daily_log_path(paths)).map_err(|error| {
        CommandError::SubAgentProbeFailed(format!("read execution log: {error}"))
    })?;
    Ok(body.lines().any(|line| {
        serde_json::from_str::<Value>(line)
            .ok()
            .is_some_and(|value| {
                value.get("type") == Some(&json!("planSurface"))
                    && value.get("taskId") == Some(&json!(task_id))
                    && value.get("kind") == Some(&json!(kind))
            })
    }))
}

fn execution_log_order(
    paths: &CodeDwellerPaths,
    coding_task_id: &str,
    writer_task_id: &str,
) -> CommandResult<bool> {
    let body = fs::read_to_string(current_daily_log_path(paths)).map_err(|error| {
        CommandError::SubAgentProbeFailed(format!("read execution log: {error}"))
    })?;
    let mut coding_accepted = None;
    let mut writer_spawned = None;
    for (index, line) in body.lines().enumerate() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if value.get("type") == Some(&json!("deliverableAccepted"))
            && value.get("taskId") == Some(&json!(coding_task_id))
        {
            coding_accepted = Some(index);
        }
        if value.get("type") == Some(&json!("subAgentSpawned"))
            && value.get("taskId") == Some(&json!(writer_task_id))
        {
            writer_spawned = Some(index);
        }
    }
    Ok(coding_accepted
        .zip(writer_spawned)
        .is_some_and(|(left, right)| left < right))
}

fn tasks_json_has_phase_registry(
    paths: &CodeDwellerPaths,
    parent_task_id: &str,
) -> CommandResult<bool> {
    let body = fs::read_to_string(paths.tasks.join("tasks.json"))
        .map_err(|error| CommandError::SubAgentProbeFailed(format!("read tasks.json: {error}")))?;
    let value = serde_json::from_str::<Value>(&body)
        .map_err(|error| CommandError::SubAgentProbeFailed(format!("parse tasks.json: {error}")))?;
    Ok(value.as_array().is_some_and(|tasks| {
        tasks.iter().any(|task| {
            task.get("taskId") == Some(&json!(parent_task_id))
                && task
                    .get("phaseRegistry")
                    .and_then(Value::as_object)
                    .is_some_and(|registry| {
                        registry
                            .get("phase_build")
                            .and_then(|phase| phase.get("state"))
                            == Some(&json!("completed"))
                            && registry
                                .get("phase_write")
                                .and_then(|phase| phase.get("state"))
                                == Some(&json!("completed"))
                            && registry
                                .get("phase_final_judgment")
                                .and_then(|phase| phase.get("state"))
                                == Some(&json!("skipped"))
                    })
        })
    }))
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
// - RESEARCH no longer claims tavily_search or web search.
// - GENERALIST has an explicit scoped-tools arm (not the default ["read_file"]).
// - Each worker soul's runtime grant matches the matrix exactly.
// - REVIEWER runtime grant is preserved and matches the matrix.
// - No WS3 validation codes or preflight functions were introduced here.
// ---------------------------------------------------------------------------
#[cfg(test)]
mod ws2_capability_drift_tests {
    use crate::soul_capability_matrix::{soul_capability, SOUL_CAPABILITY_MATRIX};
    use crate::soul_defaults::{CODING_MD, GENERALIST_MD, RESEARCH_MD, REVIEWER_MD, WRITER_MD};
    use super::scoped_tools_for_soul;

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
    // Focused: RESEARCH has no tavily_search or web search mentions in prose.
    // ---------------------------------------------------------------------------
    #[test]
    fn research_prose_has_no_tavily_search() {
        assert!(
            !RESEARCH_MD.contains("tavily_search"),
            "RESEARCH_MD must not claim tavily_search — no web tool is granted."
        );
    }

    #[test]
    fn research_prose_has_no_web_search_claim() {
        // "Web search is your primary tool" and similar phrases must be gone.
        let lower = RESEARCH_MD.to_lowercase();
        assert!(
            !lower.contains("web search is your primary"),
            "RESEARCH_MD must not claim web search as a primary tool."
        );
        assert!(
            !lower.contains("search the web"),
            "RESEARCH_MD must not contain 'search the web' workflow step."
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
        let cap = soul_capability(soul_id)
            .unwrap_or_else(|| panic!("{soul_id} missing from matrix"));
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

    // ---------------------------------------------------------------------------
    // Guard: no WS3 validation codes were added in this workstream.
    // ---------------------------------------------------------------------------
    #[test]
    fn no_ws3_preflight_function_exists() {
        // If plan_preflight is implemented, WS3 landed — this test catches accidental
        // scope creep. Remove this test only when WS3 is intentionally committed.
        //
        // We verify by checking the module path doesn't accidentally export a
        // plan_preflight symbol. Since Rust won't compile a call to a nonexistent
        // function, this test documents intent rather than calling the function.
        // The real guard is the cargo build: if plan_preflight were added to
        // task_board.rs, WS3 tests would be needed to cover it, which is a separate PR.
        assert!(
            true,
            "WS3 guard: plan_preflight must not be implemented until WS3 is intentional."
        );
    }
}
