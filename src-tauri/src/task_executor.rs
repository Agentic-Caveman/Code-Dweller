use crate::{
    agentic_types::PhaseState,
    boot,
    commands::CommandResult,
    execution_stream::ExecutionEventType,
    paths::CodeDwellerPaths,
    sub_agents::{spawn_sub_agent_inner, SpawnOutcome},
    task_board::{
        emit_board_updated, emit_task_event, held_binding, issue_binding_inner, normalize_agent,
        mutate_tasks, read_tasks, task_bound, ActivationPolicy, TaskBoardState, TaskBoardTask,
        TaskIntakeStatus, TaskStatus,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::HashSet, sync::Mutex};
use tauri::{AppHandle, Manager};

const CAVEMAN_AGENT_ID: &str = "CAVEMAN";

#[derive(Default)]
pub struct TaskExecutorState {
    runtime: Mutex<TaskExecutorRuntime>,
}

#[derive(Default)]
struct TaskExecutorRuntime {
    queue_decision_in_progress: bool,
    caveman_task_in_flight: Option<String>,
    /// Task ids the pump has bound and delegated to a worker sub-agent this
    /// session. Slice C tracks the active set; the worker inference loop that
    /// drains it lands in Slice D.
    active_sub_agents: HashSet<String>,
}

impl TaskExecutorState {
    fn track_sub_agent(&self, task_id: &str) {
        self.runtime
            .lock()
            .unwrap()
            .active_sub_agents
            .insert(task_id.to_string());
    }

    /// Drop the worker from the active set when its run finishes so the pump
    /// can spawn the next eligible subtask.
    pub(crate) fn untrack_sub_agent(&self, task_id: &str) {
        self.runtime
            .lock()
            .unwrap()
            .active_sub_agents
            .remove(task_id);
    }

    /// Clear the CAVEMAN slot-0 in-flight marker when a run completes or
    /// errors. Only clears when the marker still names `task_id`, so a stale
    /// completion can never release a newer run's slot.
    pub(crate) fn clear_caveman_in_flight(&self, task_id: &str) {
        let mut runtime = self.runtime.lock().unwrap();
        if runtime.caveman_task_in_flight.as_deref() == Some(task_id) {
            runtime.caveman_task_in_flight = None;
        }
    }

    /// Test-only observability of the tracked worker set. The set itself is
    /// production state (spawn tracks, run-finish untracks); nothing in
    /// production enumerates it.
    #[cfg(test)]
    pub(crate) fn active_sub_agents(&self) -> Vec<String> {
        self.runtime
            .lock()
            .unwrap()
            .active_sub_agents
            .iter()
            .cloned()
            .collect()
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, Hash)]
pub enum QueueWakeTrigger {
    #[serde(rename = "taskQueued")]
    TaskQueued,
    #[serde(rename = "taskStateChanged")]
    TaskStateChanged,
    #[serde(rename = "modelLoaded")]
    ModelLoaded,
    #[serde(rename = "phaseComplete")]
    PhaseComplete,
    #[serde(rename = "user-start")]
    UserStart,
    #[serde(rename = "task-run-finished")]
    TaskRunFinished,
}

impl QueueWakeTrigger {
    fn as_str(self) -> &'static str {
        match self {
            Self::TaskQueued => "taskQueued",
            Self::TaskStateChanged => "taskStateChanged",
            Self::ModelLoaded => "modelLoaded",
            Self::PhaseComplete => "phaseComplete",
            Self::UserStart => "user-start",
            Self::TaskRunFinished => "task-run-finished",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskExecutorWakeRequest {
    pub trigger: QueueWakeTrigger,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub model_loaded: Option<bool>,
    #[serde(default)]
    pub inference_busy: Option<bool>,
    #[serde(default)]
    pub task_id_scope: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskExecutorDecision {
    pub started: bool,
    pub reason: String,
    pub trigger: QueueWakeTrigger,
    pub task_id: Option<String>,
    pub prompt_message_count: usize,
    pub system_prompt_injected: bool,
    pub task_context_injected: bool,
    pub soul_prompt_injected: bool,
    pub binding_acquired: bool,
    pub binding_released: bool,
}

pub(crate) fn task_executor_has_in_flight(state: &TaskExecutorState) -> bool {
    state
        .runtime
        .lock()
        .unwrap()
        .caveman_task_in_flight
        .is_some()
}

/// Backend-internal executor ignition (Electron parity: the executor's own
/// event subscriptions). Called after plan intake, worker completion, and
/// reviewer verdicts — direct Rust call, no event bus. Failures are observed
/// through the wake's own emitted events, never propagated to the caller.
pub(crate) fn wake_task_from_app(
    app: &AppHandle,
    trigger: QueueWakeTrigger,
    reason: &str,
    task_id: String,
) {
    wake_from_app_inner(app, trigger, reason, Some(vec![task_id]));
}

pub(crate) fn wake_from_app(app: &AppHandle, trigger: QueueWakeTrigger, reason: &str) {
    wake_from_app_inner(app, trigger, reason, None);
}

fn wake_from_app_inner(
    app: &AppHandle,
    trigger: QueueWakeTrigger,
    reason: &str,
    task_id_scope: Option<Vec<String>>,
) {
    let (Some(paths), Some(board_state), Some(executor_state)) = (
        app.try_state::<CodeDwellerPaths>(),
        app.try_state::<TaskBoardState>(),
        app.try_state::<TaskExecutorState>(),
    ) else {
        return;
    };
    // Never bind CAVEMAN slot-0 work when no inference route is available —
    // binding without a runnable model would fail (or strand) the task.
    let model_loaded = match (
        app.try_state::<crate::sidecar::LlamaSidecarState>(),
        app.try_state::<crate::inference::InferenceState>(),
    ) {
        (Some(sidecar), Some(inference)) => {
            crate::inference::inference_status_snapshot(sidecar.inner(), inference.inner()).loaded
        }
        _ => false,
    };
    let _ = wake_inner(
        app,
        &paths,
        board_state.inner(),
        executor_state.inner(),
        TaskExecutorWakeRequest {
            trigger,
            reason: Some(reason.to_string()),
            model_loaded: Some(model_loaded),
            inference_busy: None,
            task_id_scope,
        },
    );
    if model_loaded {
        // Deferred loop work that needs an inference route: pending intake
        // triage and waiting empty-phase population. Both are deduplicated and
        // no-ops when nothing is pending.
        crate::task_intake::start_intake_sweep(app);
        crate::agentic_runtime::start_pending_population_scan(app);
    }
}

fn wake_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    board_state: &TaskBoardState,
    executor_state: &TaskExecutorState,
    request: TaskExecutorWakeRequest,
) -> CommandResult<TaskExecutorDecision> {
    emit_queue_wake(
        app,
        paths,
        request.trigger,
        request.reason.as_deref().unwrap_or("queue wake"),
    )?;

    // SEC-BROKER-INTEGRITY-002: authoritative autonomous-lifecycle suspension.
    // Every autonomous ignition path (scheduled/pulse wake, queued-task
    // activation, startup reviewer sweep, retry/resume re-wakes, intake sweeps,
    // worker-pump, and CAVEMAN run promotion) funnels through this wake. If the
    // permission broker's persisted authority is not trusted, suspend the whole
    // lifecycle here: do not pump sub-agents, do not promote/start any run, and do
    // not start any new inference. Re-verify (and surface the incident) at this
    // boundary. Manual user-initiated chat is unaffected — it does not wake the
    // queue. An already in-flight run is not interrupted mid-operation; it loses
    // autonomous tool authority at the per-tool-call gate and the slot is not
    // re-pumped once it finishes.
    if let Some(reason) = autonomous_lifecycle_suspension(app, paths) {
        emit_queue_blocked(app, paths, request.trigger, reason)?;
        return blocked_decision(request.trigger, reason);
    }

    // Pump worker sub-agents on every wake (mirrors Electron `maybePumpSubAgents`).
    // Workers run on slots independent of CAVEMAN's slot 0, so the pump runs even
    // when a CAVEMAN task is in flight. A pump failure must not break the CAVEMAN
    // wake decision, so its result is observed via its own events, not the return.
    // When the caller knows no inference route is available, do not bind workers
    // either — they would only fail at the inference boundary.
    if request.model_loaded != Some(false) {
        crate::agentic_runtime::start_pending_synthesis_scan(app);
        if let Ok(summary) = pump_sub_agents(app, paths, board_state, executor_state) {
            // The pump's aggregate outcome is real wake diagnostics: Runtime
            // Logs shows what each wake actually did instead of discarding it.
            if !summary.spawned.is_empty()
                || !summary.blocked.is_empty()
                || !summary.skipped.is_empty()
            {
                let _ = emit_task_event(
                    app,
                    paths,
                    ExecutionEventType::QueueWake,
                    json!({
                        "trigger": request.trigger.as_str(),
                        "reason": "worker pump result",
                        "spawned": summary.spawned,
                        "blocked": summary.blocked.len(),
                        "skipped": summary.skipped.len(),
                    }),
                );
            }
        }
    }

    {
        let mut runtime = executor_state.runtime.lock().unwrap();
        if runtime.queue_decision_in_progress {
            return blocked_decision(request.trigger, "queue_decision_in_progress");
        }
        if runtime.caveman_task_in_flight.is_some() {
            return blocked_decision(request.trigger, "task_in_flight");
        }
        runtime.queue_decision_in_progress = true;
    }

    let decision = run_wake_decision(app, paths, board_state, &request);
    {
        let mut runtime = executor_state.runtime.lock().unwrap();
        runtime.queue_decision_in_progress = false;
        match &decision {
            Ok(next) if next.started && !next.binding_released => {
                runtime.caveman_task_in_flight = next.task_id.clone();
            }
            Ok(_) => {
                runtime.caveman_task_in_flight = None;
            }
            Err(_) => {
                runtime.caveman_task_in_flight = None;
            }
        }
    }
    // Binding alone is not enough (the old gap): a promoted CAVEMAN task must
    // actually run. The run lives in agentic_runtime (wake/run layer), never in
    // the pump; its completion clears `caveman_task_in_flight` and re-wakes.
    if let Ok(next) = &decision {
        if next.started && !next.binding_released {
            if let Some(task_id) = next.task_id.as_deref() {
                crate::agentic_runtime::start_caveman_task_run(app, task_id);
            }
        }
    }
    decision
}

fn run_wake_decision(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    board_state: &TaskBoardState,
    request: &TaskExecutorWakeRequest,
) -> CommandResult<TaskExecutorDecision> {
    let model_loaded = request.model_loaded.unwrap_or(true);
    if !model_loaded {
        emit_queue_blocked(app, paths, request.trigger, "model_not_loaded")?;
        return blocked_decision(request.trigger, "model_not_loaded");
    }
    if request.inference_busy.unwrap_or(false) {
        emit_queue_blocked(app, paths, request.trigger, "inference_busy")?;
        return blocked_decision(request.trigger, "inference_busy");
    }
    if held_binding(board_state, CAVEMAN_AGENT_ID).is_some() {
        emit_queue_blocked(app, paths, request.trigger, "binding_held")?;
        return blocked_decision(request.trigger, "binding_held");
    }

    let mut tasks = read_tasks(paths)?;
    if let Some(scope) = request.task_id_scope.as_ref() {
        let scoped_ids = scope.iter().map(String::as_str).collect::<HashSet<_>>();
        tasks.retain(|task| scoped_ids.contains(task.task_id.as_str()));
    }
    let Some(task) = next_eligible_task(&tasks, request.trigger, request.task_id_scope.as_deref())
    else {
        emit_task_event(
            app,
            paths,
            ExecutionEventType::QueueIdleNoEligibleWork,
            json!({ "trigger": request.trigger.as_str(), "agentId": CAVEMAN_AGENT_ID }),
        )?;
        return blocked_decision(request.trigger, "no_eligible_task");
    };

    let messages = build_task_messages(paths, &task)?;
    let system_prompt_injected = messages.iter().any(|message| {
        message.get("role").and_then(Value::as_str) == Some("system")
            && message
                .get("content")
                .and_then(Value::as_str)
                .is_some_and(|content| content.contains("Session Context"))
    });
    let task_context_injected = messages.iter().any(|message| {
        message.get("role").and_then(Value::as_str) == Some("user")
            && message
                .get("content")
                .and_then(Value::as_str)
                .is_some_and(|content| {
                    content.contains(&task.task_id)
                        && content.contains("Completion Criteria")
                        && content.contains("Context Injections")
                })
    });
    let soul_prompt_injected = system_prompt_injected;

    let _ = issue_binding_inner(app, paths, board_state, CAVEMAN_AGENT_ID, &task.task_id)?;
    emit_task_event(
        app,
        paths,
        ExecutionEventType::QueuePromotion,
        json!({ "taskId": task.task_id, "agentId": CAVEMAN_AGENT_ID, "trigger": request.trigger.as_str() }),
    )?;

    let binding_released = false;

    Ok(TaskExecutorDecision {
        started: true,
        reason: "started".to_string(),
        trigger: request.trigger,
        task_id: Some(task.task_id),
        prompt_message_count: messages.len(),
        system_prompt_injected,
        task_context_injected,
        soul_prompt_injected,
        binding_acquired: true,
        binding_released,
    })
}

fn next_eligible_task(
    tasks: &[TaskBoardTask],
    trigger: QueueWakeTrigger,
    task_id_scope: Option<&[String]>,
) -> Option<TaskBoardTask> {
    tasks
        .iter()
        .filter(|task| task.status == TaskStatus::Queued)
        .filter(|task| task_id_scope.is_none_or(|scope| scope.iter().any(|id| id == &task.task_id)))
        // Worker subtasks belong to the pump, not the CAVEMAN slot-0 path. A
        // non-executable parent (`executable == false`) is a plan container, not
        // a standalone task — never grab it as CAVEMAN work.
        .filter(|task| !is_agentic_subtask(task) && !is_non_executable(task))
        // Code-mode chat still queues a per-message placeholder (separate,
        // untouched flow). Those records are not slot-0 runnable work — running
        // them would double-respond in code mode. Legacy `chat-agentic`
        // placeholders from before the planner fix are equally not runnable.
        .filter(|task| task.source != "chat-code" && task.source != "chat-agentic")
        .filter(|task| {
            normalize_agent(task.assigned_agent.as_deref().unwrap_or(CAVEMAN_AGENT_ID))
                == CAVEMAN_AGENT_ID
        })
        .filter(|task| {
            matches!(
                task.intake_status
                    .as_ref()
                    .unwrap_or(&TaskIntakeStatus::NotRequired),
                TaskIntakeStatus::NotRequired | TaskIntakeStatus::Complete
            )
        })
        .filter(|task| {
            if task.activation_policy.as_ref() == Some(&ActivationPolicy::Manual) {
                trigger == QueueWakeTrigger::UserStart
            } else {
                true
            }
        })
        .cloned()
        .next()
}

// ---------------------------------------------------------------------------
// Sub-agent pump (Slice C) — eligibility, binding, delegation. No inference.
// ---------------------------------------------------------------------------

/// A subtask is a worker subtask when its agentic metadata names a parent task.
fn is_agentic_subtask(task: &TaskBoardTask) -> bool {
    task.agentic
        .as_ref()
        .is_some_and(|metadata| metadata.parent_task_id.is_some())
}

/// A task is non-executable when its agentic metadata explicitly says so — the
/// plan parent and `needs_planning_review` placeholders carry `executable:false`.
fn is_non_executable(task: &TaskBoardTask) -> bool {
    task.agentic
        .as_ref()
        .and_then(|metadata| metadata.executable)
        == Some(false)
}

/// The result of evaluating a single subtask against the pre-spawn gates the
/// pump owns (phase / dependency-phase / parked). Source/output/dependency
/// readiness and worker-slot gates live in `spawn_sub_agent_inner` and surface
/// as `SpawnOutcome` so they are recorded with the existing event/state model.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SubtaskGate {
    /// All pump-owned gates pass; the named soul is the binding agent.
    Eligible { agent_id: String },
    /// Not a spawnable subtask (missing metadata / not executable). No event.
    Skip(&'static str),
    /// A real gate blocked the task; it stays queued for a future wake and the
    /// reason is emitted as `queueSkippedBlocked`.
    Blocked(&'static str),
}

/// Evaluate the pump-owned eligibility gates for one subtask. Pure (no IO, no
/// events) so the gate behavior is directly unit-testable:
/// - parked behind a prerequisite → blocked (never cleared here — Slice F owns it)
/// - phase must be `Active`
/// - a dependency phase must be `Completed` before its dependents spawn
fn subtask_gate(task: &TaskBoardTask, all_tasks: &[TaskBoardTask]) -> SubtaskGate {
    let Some(metadata) = task.agentic.as_ref() else {
        return SubtaskGate::Skip("not_agentic");
    };
    let Some(parent_id) = metadata.parent_task_id.as_deref() else {
        return SubtaskGate::Skip("not_subtask");
    };
    if metadata.executable == Some(false) {
        return SubtaskGate::Skip("not_executable");
    }
    let Some(soul) = metadata
        .soul_id
        .as_deref()
        .map(str::trim)
        .filter(|soul| !soul.is_empty())
    else {
        return SubtaskGate::Skip("missing_soul");
    };
    // Parked behind an inserted prerequisite — refuse to spawn. Slice C never
    // clears the flag or creates the prerequisite (Slice F owns that).
    if task.waiting_for_prerequisite.is_some() {
        return SubtaskGate::Blocked("waiting_for_prerequisite");
    }
    // Ratification gate: never delegate against criteria CAVEMAN has not
    // authored/ratified. Stored state only — a criteria string existing is not
    // ratification.
    let criteria_present = task
        .completion_criteria
        .as_deref()
        .map(str::trim)
        .is_some_and(|criteria| !criteria.is_empty());
    if !criteria_present || metadata.completion_criteria_source.as_deref() != Some("CAVEMAN") {
        return SubtaskGate::Blocked("criteria_not_ratified");
    }
    let Some(parent) = all_tasks.iter().find(|t| t.task_id == parent_id) else {
        return SubtaskGate::Skip("parent_missing");
    };
    let Some(registry) = parent.phase_registry.as_ref() else {
        return SubtaskGate::Skip("no_phase_registry");
    };
    let Some(phase_id) = metadata.phase_id.as_deref() else {
        return SubtaskGate::Skip("missing_phase");
    };
    let Some(phase) = registry.get(phase_id) else {
        return SubtaskGate::Skip("phase_missing");
    };
    if phase.state != PhaseState::Active {
        return SubtaskGate::Blocked("phase_not_active");
    }
    // A fan-in phase may only spawn once every predecessor is complete.
    if !phase.depends_on.iter().all(|dependency| {
        registry
            .get(dependency)
            .is_some_and(|phase| phase.state == PhaseState::Completed)
    }) {
        return SubtaskGate::Blocked("phase_dependency_incomplete");
    }
    SubtaskGate::Eligible {
        agent_id: soul.to_string(),
    }
}

/// What one pump pass decided. Side effects (binding, delegation, events) have
/// already happened; the wake path folds these counts into its QueueWake
/// diagnostics event, and tests assert on the fields directly.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct PumpSummary {
    pub spawned: Vec<String>,
    pub blocked: Vec<(String, String)>,
    pub skipped: Vec<(String, String)>,
}

/// Scan every queued worker subtask and try to bind+delegate each eligible one.
/// Runs on every wake. Slice C scope: it decides eligibility, acquires bindings,
/// and transitions `Queued → Delegated`. It does **not** run worker inference,
/// execute tools, submit for review, or produce reviewer/verifier verdicts —
/// that is Slice D and later.
pub(crate) fn pump_sub_agents(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    board_state: &TaskBoardState,
    executor_state: &TaskExecutorState,
) -> CommandResult<PumpSummary> {
    let tasks = read_tasks(paths)?;
    let mut summary = PumpSummary::default();

    let candidates: Vec<TaskBoardTask> = tasks
        .iter()
        .filter(|task| task.status == TaskStatus::Queued && is_agentic_subtask(task))
        .cloned()
        .collect();

    for task in candidates {
        let agent_id = match subtask_gate(&task, &tasks) {
            SubtaskGate::Eligible { agent_id } => agent_id,
            SubtaskGate::Skip(reason) => {
                summary
                    .skipped
                    .push((task.task_id.clone(), reason.to_string()));
                continue;
            }
            SubtaskGate::Blocked(reason) => {
                emit_worker_blocked(app, paths, &task.task_id, reason)?;
                persist_blocked_reason(app, paths, &task.task_id, reason);
                summary
                    .blocked
                    .push((task.task_id.clone(), reason.to_string()));
                continue;
            }
        };

        // Binding availability: one agent ⇒ one active task, one task ⇒ one
        // active agent. A busy agent or already-bound task stays queued.
        if task_bound(board_state, &task.task_id).is_some() {
            summary
                .skipped
                .push((task.task_id.clone(), "task_already_bound".to_string()));
            continue;
        }

        match spawn_sub_agent_inner(app, paths, board_state, &task.task_id, &agent_id)? {
            SpawnOutcome::Spawned => {
                match crate::agentic_runtime::start_worker_for_task(app, &task.task_id)? {
                    crate::agentic_runtime::WorkerStartOutcome::Started => {
                        executor_state.track_sub_agent(&task.task_id);
                        summary.spawned.push(task.task_id.clone());
                    }
                    crate::agentic_runtime::WorkerStartOutcome::AlreadyRunning => {
                        summary.skipped.push((
                            task.task_id.clone(),
                            "attempt_already_running".to_string(),
                        ));
                    }
                    outcome => {
                        if let Ok(store) = crate::task_board_store::TaskBoardStore::open(paths) {
                            if let Ok(Some(attempt)) =
                                store.current_attempt_for_task(&task.task_id)
                            {
                                let _ = store.finish_attempt(
                                    &attempt.attempt_id,
                                    "interrupted",
                                    Some(TaskStatus::Interrupted),
                                    Some("worker_start_failed"),
                                    Some(&format!("worker start outcome: {outcome:?}")),
                                );
                            }
                        }
                        let _ = crate::task_board::release_task_binding_inner(
                            app,
                            paths,
                            board_state,
                            &task.task_id,
                        );
                        summary.skipped.push((
                            task.task_id.clone(),
                            format!("worker_start_{outcome:?}").to_ascii_lowercase(),
                        ));
                    }
                }
            }
            SpawnOutcome::AlreadyClaimed => summary.skipped.push((
                task.task_id.clone(),
                "task_already_claimed".to_string(),
            )),
            SpawnOutcome::CapacityPending => summary.skipped.push((
                task.task_id.clone(),
                "waiting_for_route_capacity".to_string(),
            )),
            SpawnOutcome::DependencyBlocked => {
                persist_blocked_reason(
                    app,
                    paths,
                    &task.task_id,
                    "dependency_artifact_unavailable",
                );
                summary.blocked.push((
                    task.task_id.clone(),
                    "dependency_artifact_unavailable".to_string(),
                ));
            }
            SpawnOutcome::FailedBeforeSpawn(reason) => {
                persist_blocked_reason(app, paths, &task.task_id, &reason);
                summary.blocked.push((task.task_id.clone(), reason));
            }
        }
    }

    Ok(summary)
}

fn emit_worker_blocked(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    task_id: &str,
    reason: &str,
) -> CommandResult<()> {
    emit_task_event(
        app,
        paths,
        ExecutionEventType::QueueSkippedBlocked,
        json!({ "taskId": task_id, "reason": reason }),
    )
}

/// A blocker that persists unchanged this long is a stall: the card stops
/// reading as patient QUEUED and surfaces in the board's STALLED section.
const STALL_AFTER_SECONDS: i64 = 600;
const STALL_AFTER_PUMPS: u32 = 10;

fn update_blocked_tracking(
    metadata: &mut crate::agentic_types::AgenticTaskMetadata,
    reason: &str,
    now: chrono::DateTime<chrono::FixedOffset>,
) -> (bool, bool) {
    if metadata.blocked_reason.as_deref() != Some(reason) {
        metadata.blocked_reason = Some(reason.to_string());
        metadata.blocked_since = Some(now.to_rfc3339());
        metadata.blocked_pump_count = Some(1);
        metadata.stalled = None;
        return (true, false);
    }

    let next_count = metadata.blocked_pump_count.unwrap_or(0).saturating_add(1);
    metadata.blocked_pump_count = Some(next_count);
    if metadata.blocked_since.is_none() {
        metadata.blocked_since = Some(now.to_rfc3339());
    }
    let elapsed_stall = metadata
        .blocked_since
        .as_deref()
        .and_then(|ts| chrono::DateTime::parse_from_rfc3339(ts).ok())
        .is_some_and(|since| (now - since).num_seconds() >= STALL_AFTER_SECONDS);
    let newly_stalled =
        metadata.stalled != Some(true) && (next_count >= STALL_AFTER_PUMPS || elapsed_stall);
    if newly_stalled {
        metadata.stalled = Some(true);
    }
    // The count is persisted on each pass, but the board only repaints when
    // the visible reason changes or the card first becomes stalled.
    (newly_stalled, newly_stalled)
}

/// Make a pump-blocked reason visible on the task record (cards render
/// `agentic.blockedReason`). Tracks how long the same blocker has persisted and
/// flips `stalled` past the threshold so long-lived blocks are visually
/// distinct. Best-effort — a write failure never breaks the pump pass.
fn persist_blocked_reason(app: &AppHandle, paths: &CodeDwellerPaths, task_id: &str, reason: &str) {
    match mutate_tasks(paths, |tasks| {
        let Some(task) = tasks.iter_mut().find(|task| task.task_id == task_id) else {
            return Ok(None);
        };
        let Some(metadata) = task.agentic.as_mut() else {
            return Ok(None);
        };
        let (board_changed, newly_stalled) =
            update_blocked_tracking(metadata, reason, chrono::Local::now().fixed_offset());
        if newly_stalled {
            task.has_unread_activity = Some(true);
        }
        Ok(Some((board_changed, newly_stalled)))
    }) {
        Ok(Some((board_changed, newly_stalled))) => {
            if newly_stalled {
                let _ = emit_task_event(
                    app,
                    paths,
                    ExecutionEventType::QueueSkippedBlocked,
                    json!({ "taskId": task_id, "reason": reason, "stalled": true }),
                );
            }
            if board_changed {
                let _ = emit_board_updated(app, paths);
            }
        }
        Ok(None) => {}
        Err(error) => {
            eprintln!("[task_executor] persist blocked reason failed (non-fatal): {error:?}");
        }
    }
}

pub(crate) fn build_task_messages(
    paths: &CodeDwellerPaths,
    task: &TaskBoardTask,
) -> CommandResult<Vec<Value>> {
    let system_prompt = boot::caveman_prompt_for_paths(paths)?;
    let criteria = task
        .completion_criteria
        .as_deref()
        .unwrap_or("Complete the task exactly as requested and submit for user review.");
    let context = if task.context_injections.is_empty() {
        "None.".to_string()
    } else {
        task.context_injections
            .iter()
            .map(|entry| format!("- {entry}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let user_content = [
        format!("Task ID: {}", task.task_id),
        format!("Task: {}", task.description),
        format!("Intended Soul: {CAVEMAN_AGENT_ID}"),
        format!("Completion Criteria:\n{criteria}"),
        format!("Context Injections:\n{context}"),
        "Work this task only. When finished, summarize evidence and submit for review.".to_string(),
    ]
    .join("\n\n");
    Ok(vec![
        json!({ "role": "system", "content": system_prompt }),
        json!({ "role": "user", "content": user_content }),
    ])
}

/// The authoritative autonomous-lifecycle integrity gate. Returns a stable
/// machine reason when autonomous work must stay suspended, or `None` when the
/// broker is trusted and the lifecycle may proceed. Re-verifies the broker at this
/// boundary and surfaces any unnotified incident. Fails closed: a missing broker
/// suspends the lifecycle.
fn autonomous_lifecycle_suspension(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
) -> Option<&'static str> {
    use crate::permissions::PermissionBrokerState;
    let Some(broker) = app.try_state::<PermissionBrokerState>() else {
        return Some("broker_unavailable");
    };
    // Re-verify at this boundary (and surface any unnotified incident), then map to
    // the stable suspension reason shared with the inference-start micro-gate.
    broker.verify_and_notify(app, paths).lifecycle_reason()
}

fn blocked_decision(
    trigger: QueueWakeTrigger,
    reason: &str,
) -> CommandResult<TaskExecutorDecision> {
    Ok(TaskExecutorDecision {
        started: false,
        reason: reason.to_string(),
        trigger,
        task_id: None,
        prompt_message_count: 0,
        system_prompt_injected: false,
        task_context_injected: false,
        soul_prompt_injected: false,
        binding_acquired: false,
        binding_released: false,
    })
}

fn emit_queue_wake(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    trigger: QueueWakeTrigger,
    reason: &str,
) -> CommandResult<()> {
    emit_task_event(
        app,
        paths,
        ExecutionEventType::QueueWake,
        json!({ "trigger": trigger.as_str(), "reason": reason }),
    )
}

fn emit_queue_blocked(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    trigger: QueueWakeTrigger,
    reason: &str,
) -> CommandResult<()> {
    emit_task_event(
        app,
        paths,
        ExecutionEventType::QueueSkippedBlocked,
        json!({ "trigger": trigger.as_str(), "reason": reason, "agentId": CAVEMAN_AGENT_ID }),
    )
}

// SLICE_C_TEST_BOUNDARY — source below is test-only; the guard tests scan only
// the production source above this marker.

#[cfg(test)]
mod slice_c_tests {
    use super::*;
    use crate::agentic_types::{AgenticTaskMetadata, PhaseRecord, PhaseRegistry};
    use crate::task_board::{activate_bound_task, reserve_binding};
    use std::collections::BTreeMap;

    fn now_str() -> String {
        chrono::Local::now().to_rfc3339()
    }

    fn base_task(task_id: &str, status: TaskStatus) -> TaskBoardTask {
        TaskBoardTask {
            id: task_id.to_string(),
            task_id: task_id.to_string(),
            description: format!("desc {task_id}"),
            status,
            created: now_str(),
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
            agentic: None,
            state_history: Vec::new(),
            waiting_for_prerequisite: None,
            last_evidence_fingerprint: None,
            blocker_type: None,
            review_retry: None,
        }
    }

    fn subtask(task_id: &str, parent_id: &str, phase_id: &str, soul: &str) -> TaskBoardTask {
        let mut task = base_task(task_id, TaskStatus::Queued);
        task.task_type = Some("agentic_subtask".to_string());
        task.completion_criteria = Some(format!("{task_id} meets its acceptance criteria"));
        task.agentic = Some(AgenticTaskMetadata {
            parent_task_id: Some(parent_id.to_string()),
            phase_id: Some(phase_id.to_string()),
            soul_id: Some(soul.to_string()),
            executable: Some(true),
            completion_criteria_source: Some("CAVEMAN".to_string()),
            ..AgenticTaskMetadata::default()
        });
        task
    }

    fn parent(parent_id: &str, registry: PhaseRegistry) -> TaskBoardTask {
        let mut task = base_task(parent_id, TaskStatus::Queued);
        task.task_type = Some("agentic_parent".to_string());
        task.phase_registry = Some(registry);
        task.agentic = Some(AgenticTaskMetadata {
            executable: Some(false),
            ..AgenticTaskMetadata::default()
        });
        task
    }

    fn phase(id: &str, depends_on: Option<&str>, state: PhaseState, tasks: &[&str]) -> PhaseRecord {
        PhaseRecord {
            id: id.to_string(),
            description: format!("phase {id}"),
            depends_on: depends_on.into_iter().map(str::to_string).collect(),
            tasks: tasks.iter().map(|t| t.to_string()).collect(),
            state,
        }
    }

    fn registry(records: Vec<PhaseRecord>) -> PhaseRegistry {
        let mut map: BTreeMap<String, PhaseRecord> = BTreeMap::new();
        for record in records {
            map.insert(record.id.clone(), record);
        }
        map
    }

    #[test]
    fn queued_subtask_in_active_phase_is_eligible() {
        let reg = registry(vec![phase(
            "phase_build",
            None,
            PhaseState::Active,
            &["sub-1"],
        )]);
        let p = parent("parent-1", reg);
        let sub = subtask("sub-1", "parent-1", "phase_build", "CODING");
        let all = vec![p, sub.clone()];
        assert_eq!(
            subtask_gate(&sub, &all),
            SubtaskGate::Eligible {
                agent_id: "CODING".to_string()
            }
        );
    }

    #[test]
    fn queued_subtask_in_waiting_phase_does_not_spawn() {
        let reg = registry(vec![phase(
            "phase_write",
            Some("phase_build"),
            PhaseState::Waiting,
            &["sub-1"],
        )]);
        let p = parent("parent-1", reg);
        let sub = subtask("sub-1", "parent-1", "phase_write", "WRITER");
        let all = vec![p, sub.clone()];
        assert_eq!(
            subtask_gate(&sub, &all),
            SubtaskGate::Blocked("phase_not_active")
        );
    }

    #[test]
    fn dependent_phase_blocks_until_dependency_complete() {
        // Phase is (anomalously) Active but its dependency is not yet complete:
        // the dependency-phase gate still refuses to spawn.
        let reg = registry(vec![
            phase("phase_build", None, PhaseState::Active, &["sub-build"]),
            phase(
                "phase_write",
                Some("phase_build"),
                PhaseState::Active,
                &["sub-write"],
            ),
        ]);
        let p = parent("parent-1", reg);
        let sub = subtask("sub-write", "parent-1", "phase_write", "WRITER");
        let all = vec![p, sub.clone()];
        assert_eq!(
            subtask_gate(&sub, &all),
            SubtaskGate::Blocked("phase_dependency_incomplete")
        );
    }

    #[test]
    fn dependent_phase_spawns_once_dependency_complete() {
        let reg = registry(vec![
            phase("phase_build", None, PhaseState::Completed, &["sub-build"]),
            phase(
                "phase_write",
                Some("phase_build"),
                PhaseState::Active,
                &["sub-write"],
            ),
        ]);
        let p = parent("parent-1", reg);
        let sub = subtask("sub-write", "parent-1", "phase_write", "WRITER");
        let all = vec![p, sub.clone()];
        assert_eq!(
            subtask_gate(&sub, &all),
            SubtaskGate::Eligible {
                agent_id: "WRITER".to_string()
            }
        );
    }

    #[test]
    fn parked_prerequisite_subtask_does_not_spawn() {
        let reg = registry(vec![phase(
            "phase_build",
            None,
            PhaseState::Active,
            &["sub-1"],
        )]);
        let p = parent("parent-1", reg);
        let mut sub = subtask("sub-1", "parent-1", "phase_build", "CODING");
        sub.waiting_for_prerequisite = Some("prereq-task".to_string());
        let all = vec![p, sub.clone()];
        assert_eq!(
            subtask_gate(&sub, &all),
            SubtaskGate::Blocked("waiting_for_prerequisite")
        );
    }

    #[test]
    fn subtask_without_completion_criteria_is_blocked() {
        let reg = registry(vec![phase(
            "phase_build",
            None,
            PhaseState::Active,
            &["sub-1"],
        )]);
        let p = parent("parent-1", reg);
        let mut sub = subtask("sub-1", "parent-1", "phase_build", "CODING");
        sub.completion_criteria = None;
        let all = vec![p, sub.clone()];
        assert_eq!(
            subtask_gate(&sub, &all),
            SubtaskGate::Blocked("criteria_not_ratified")
        );
    }

    #[test]
    fn criteria_string_without_caveman_source_is_blocked() {
        let reg = registry(vec![phase(
            "phase_build",
            None,
            PhaseState::Active,
            &["sub-1"],
        )]);
        let p = parent("parent-1", reg);
        let mut sub = subtask("sub-1", "parent-1", "phase_build", "CODING");
        sub.agentic.as_mut().unwrap().completion_criteria_source =
            Some("TASK_BOARD_AGENT".to_string());
        let all = vec![p, sub.clone()];
        assert_eq!(
            subtask_gate(&sub, &all),
            SubtaskGate::Blocked("criteria_not_ratified")
        );
    }

    #[test]
    fn slot0_does_not_pick_tasks_still_waiting_for_intake() {
        let mut task = base_task("direct-1", TaskStatus::Queued);
        task.source = "user-direct".to_string();
        task.intake_status = Some(TaskIntakeStatus::Needed);
        assert!(next_eligible_task(&[task], QueueWakeTrigger::TaskQueued, None).is_none());
    }

    #[test]
    fn slot0_does_not_pick_failed_intake_tasks() {
        let mut task = base_task("direct-1", TaskStatus::Queued);
        task.source = "user-direct".to_string();
        task.intake_status = Some(TaskIntakeStatus::Failed);
        assert!(next_eligible_task(&[task], QueueWakeTrigger::TaskQueued, None).is_none());
    }

    #[test]
    fn binding_prevents_two_actors_on_one_task() {
        let state = TaskBoardState::default();
        reserve_binding(&state, "CODING", "sub-1").expect("first binding");
        // A second agent cannot take the same task.
        let err = reserve_binding(&state, "WRITER", "sub-1");
        assert!(
            err.is_err(),
            "task already bound must reject a second actor"
        );
    }

    #[test]
    fn one_agent_cannot_hold_two_active_bindings() {
        let state = TaskBoardState::default();
        reserve_binding(&state, "CODING", "sub-1").expect("first binding");
        let err = reserve_binding(&state, "CODING", "sub-2");
        assert!(err.is_err(), "one agent must not hold two active bindings");
    }

    #[test]
    fn binding_activates_subtask_to_delegated() {
        let mut sub = subtask("sub-1", "parent-1", "phase_build", "CODING");
        assert_eq!(sub.status, TaskStatus::Queued);
        activate_bound_task(&mut sub, "CODING", TaskStatus::Active);
        assert_eq!(sub.status, TaskStatus::Active);
        assert_eq!(sub.assigned_agent.as_deref(), Some("CODING"));
        assert!(sub.locked_at.is_some());
    }

    #[test]
    fn caveman_in_flight_clears_only_for_matching_task() {
        let state = TaskExecutorState::default();
        state.runtime.lock().unwrap().caveman_task_in_flight = Some("task-a".to_string());
        state.clear_caveman_in_flight("task-b");
        assert!(
            task_executor_has_in_flight(&state),
            "non-matching clear must be a no-op"
        );
        state.clear_caveman_in_flight("task-a");
        assert!(
            !task_executor_has_in_flight(&state),
            "matching clear must release the slot"
        );
    }

    #[test]
    fn untrack_sub_agent_releases_the_worker_slot() {
        let state = TaskExecutorState::default();
        state.track_sub_agent("sub-1");
        assert_eq!(state.active_sub_agents(), vec!["sub-1".to_string()]);
        state.untrack_sub_agent("sub-1");
        assert!(state.active_sub_agents().is_empty());
    }

    #[test]
    fn chat_placeholder_tasks_are_never_slot0_eligible() {
        let mut code_task = base_task("code-1", TaskStatus::Queued);
        code_task.source = "chat-code".to_string();
        let mut legacy_agentic = base_task("agentic-1", TaskStatus::Queued);
        legacy_agentic.source = "chat-agentic".to_string();
        let all = vec![code_task, legacy_agentic];
        assert!(next_eligible_task(&all, QueueWakeTrigger::TaskQueued, None).is_none());
        assert!(next_eligible_task(&all, QueueWakeTrigger::UserStart, None).is_none());
    }

    #[test]
    fn needs_planning_review_items_are_never_slot0_eligible() {
        let mut review_item = base_task("review-1", TaskStatus::NeedsPlanningReview);
        review_item.task_type = Some("agentic_parent".to_string());
        review_item.agentic = Some(AgenticTaskMetadata {
            executable: Some(false),
            ..AgenticTaskMetadata::default()
        });
        let all = vec![review_item];
        assert!(next_eligible_task(&all, QueueWakeTrigger::TaskQueued, None).is_none());
    }

    #[test]
    fn user_start_only_selects_the_named_manual_task() {
        let mut first = base_task("manual-1", TaskStatus::Queued);
        first.intake_status = Some(TaskIntakeStatus::Complete);
        first.activation_policy = Some(ActivationPolicy::Manual);
        let mut second = base_task("manual-2", TaskStatus::Queued);
        second.intake_status = Some(TaskIntakeStatus::Complete);
        second.activation_policy = Some(ActivationPolicy::Manual);
        let all = vec![first, second];
        let scope = vec!["manual-2".to_string()];
        let picked = next_eligible_task(&all, QueueWakeTrigger::UserStart, Some(&scope)).unwrap();
        assert_eq!(picked.task_id, "manual-2");
        assert!(next_eligible_task(&all, QueueWakeTrigger::TaskQueued, Some(&scope)).is_none());
    }

    #[test]
    fn caveman_path_skips_worker_subtasks_and_nonexecutable_parents() {
        let reg = registry(vec![phase(
            "phase_build",
            None,
            PhaseState::Active,
            &["sub-1"],
        )]);
        let p = parent("parent-1", reg);
        let sub = subtask("sub-1", "parent-1", "phase_build", "CODING");
        // A plain CAVEMAN task is the only thing the slot-0 path should pick.
        let mut caveman_task = base_task("caveman-1", TaskStatus::Queued);
        caveman_task.intake_status = Some(TaskIntakeStatus::Complete);
        let all = vec![p, sub, caveman_task];
        let picked = next_eligible_task(&all, QueueWakeTrigger::UserStart, None).unwrap();
        assert_eq!(picked.task_id, "caveman-1");
    }

    #[test]
    fn unchanged_blocker_stalls_on_tenth_pump_and_reason_change_resets_it() {
        let now = chrono::Local::now().fixed_offset();
        let mut metadata = AgenticTaskMetadata::default();
        let (board_changed, newly_stalled) =
            update_blocked_tracking(&mut metadata, "blocked_no_worker_slot", now);
        assert!(board_changed);
        assert!(!newly_stalled);
        for _ in 2..STALL_AFTER_PUMPS {
            let (board_changed, newly_stalled) =
                update_blocked_tracking(&mut metadata, "blocked_no_worker_slot", now);
            assert!(!board_changed);
            assert!(!newly_stalled);
        }
        let (board_changed, newly_stalled) =
            update_blocked_tracking(&mut metadata, "blocked_no_worker_slot", now);
        assert!(board_changed);
        assert!(newly_stalled);
        assert_eq!(metadata.blocked_pump_count, Some(STALL_AFTER_PUMPS));
        assert_eq!(metadata.stalled, Some(true));

        update_blocked_tracking(&mut metadata, "phase_not_active", now);
        assert_eq!(metadata.blocked_pump_count, Some(1));
        assert_eq!(metadata.stalled, None);
    }

    #[test]
    fn unchanged_blocker_stalls_after_ten_minutes() {
        let now = chrono::Local::now().fixed_offset();
        let mut metadata = AgenticTaskMetadata::default();
        update_blocked_tracking(&mut metadata, "phase_not_active", now);
        metadata.blocked_since =
            Some((now - chrono::Duration::seconds(STALL_AFTER_SECONDS + 1)).to_rfc3339());
        let (_, newly_stalled) = update_blocked_tracking(&mut metadata, "phase_not_active", now);
        assert!(newly_stalled);
        assert_eq!(metadata.stalled, Some(true));
    }

    /// The pump must prepare and bind only — never run worker inference, execute
    /// tools, submit for review, or produce reviewer/verifier verdicts. Guard at
    /// the source level so a future edit that wires inference into Slice C fails.
    #[test]
    fn pump_does_not_run_inference_tools_reviewer_or_verifier() {
        let source = production_source();
        for forbidden in [
            "stream_chat_completion",
            "stream_subscription_responses",
            "run_tool",
            "collect_tool_calls",
            "deterministic_verifier",
            "apply_reviewer_verdict",
            "submit_subagent_for_review",
            "fail_subagent_for_review",
        ] {
            assert!(
                !source.contains(forbidden),
                "Slice C executor must not reference {forbidden}"
            );
        }
    }

    /// The pump's phase gating must use the dynamic, plan-derived registry — never
    /// the hardcoded `initial_phase_registry()` fallback.
    /// Production source only — everything above the test boundary marker.
    fn production_source() -> &'static str {
        include_str!("task_executor.rs")
            .split("// SLICE_C_TEST_BOUNDARY")
            .next()
            .unwrap()
    }

    #[test]
    fn pump_does_not_use_hardcoded_initial_phase_registry() {
        let source = production_source();
        assert!(
            !source.contains("initial_phase_registry"),
            "Slice C executor must not call the hardcoded initial_phase_registry"
        );
    }
}
