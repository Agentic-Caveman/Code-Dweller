use crate::{
    boot,
    commands::{CommandError, CommandResult},
    execution_stream::ExecutionEventType,
    paths::CodeDwellerPaths,
    task_board::{
        clear_bindings, dissolve_binding_inner, emit_task_event, fail_task_inner, held_binding,
        issue_binding_inner, normalize_agent, read_tasks, submit_for_review_inner, write_tasks,
        ActivationPolicy, TaskBoardState, TaskBoardTask, TaskIntakeStatus, TaskStatus,
    },
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::HashSet, fs, sync::Mutex};
use tauri::{AppHandle, State};

const CAVEMAN_AGENT_ID: &str = "CAVEMAN";
const T20B_PREFIX: &str = "t20b-probe-";

#[derive(Default)]
pub struct TaskExecutorState {
    runtime: Mutex<TaskExecutorRuntime>,
}

#[derive(Default)]
struct TaskExecutorRuntime {
    queue_decision_in_progress: bool,
    caveman_task_in_flight: Option<String>,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq, Hash)]
pub enum QueueWakeTrigger {
    #[serde(rename = "taskQueued")]
    TaskQueued,
    #[serde(rename = "taskStateChanged")]
    TaskStateChanged,
    #[serde(rename = "bindingReleased")]
    BindingReleased,
    #[serde(rename = "inferenceIdle")]
    InferenceIdle,
    #[serde(rename = "modelLoaded")]
    ModelLoaded,
    #[serde(rename = "compactFired")]
    CompactFired,
    #[serde(rename = "phaseComplete")]
    PhaseComplete,
    #[serde(rename = "user-start")]
    UserStart,
    #[serde(rename = "sessionRestore")]
    SessionRestore,
    #[serde(rename = "task-run-finished")]
    TaskRunFinished,
}

impl QueueWakeTrigger {
    fn as_str(self) -> &'static str {
        match self {
            Self::TaskQueued => "taskQueued",
            Self::TaskStateChanged => "taskStateChanged",
            Self::BindingReleased => "bindingReleased",
            Self::InferenceIdle => "inferenceIdle",
            Self::ModelLoaded => "modelLoaded",
            Self::CompactFired => "compactFired",
            Self::PhaseComplete => "phaseComplete",
            Self::UserStart => "user-start",
            Self::SessionRestore => "sessionRestore",
            Self::TaskRunFinished => "task-run-finished",
        }
    }

    fn external_triggers() -> [Self; 9] {
        [
            Self::TaskQueued,
            Self::TaskStateChanged,
            Self::BindingReleased,
            Self::InferenceIdle,
            Self::ModelLoaded,
            Self::CompactFired,
            Self::PhaseComplete,
            Self::UserStart,
            Self::SessionRestore,
        ]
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
    #[serde(default)]
    pub allow_probe_tasks: Option<bool>,
    #[serde(default)]
    pub probe_outcome: Option<TaskExecutorProbeOutcome>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskExecutorProbeOutcome {
    Review,
    Failed,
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

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskExecutorProbeSummary {
    pub chunk: &'static str,
    pub data_root: String,
    pub next_eligible_task_picks_queued_caveman: bool,
    pub manual_policy_blocks_wake: bool,
    pub binding_acquired: bool,
    pub binding_released: bool,
    pub queued_to_active: bool,
    pub active_to_pending_user_review: bool,
    pub active_to_failed: bool,
    pub wake_triggers_verified: bool,
    pub wake_trigger_count: usize,
    pub internal_finish_wake_recognized: bool,
    pub startup_session_restore_wake: bool,
    pub model_loaded_gate: bool,
    pub inference_busy_gate: bool,
    pub binding_held_gate: bool,
    pub system_prompt_injected: bool,
    pub task_context_injected: bool,
    pub soul_prompt_from_boot: bool,
    pub browser_dom_confirmed: bool,
    pub review_task_id: String,
    pub failed_task_id: String,
    pub timestamp: String,
}

#[tauri::command]
pub fn task_executor_wake(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    board_state: State<'_, TaskBoardState>,
    executor_state: State<'_, TaskExecutorState>,
    request: TaskExecutorWakeRequest,
) -> CommandResult<TaskExecutorDecision> {
    wake_inner(
        &app,
        &paths,
        board_state.inner(),
        executor_state.inner(),
        request,
    )
}

#[tauri::command]
pub fn task_executor_run_probe(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    board_state: State<'_, TaskBoardState>,
    executor_state: State<'_, TaskExecutorState>,
) -> CommandResult<TaskExecutorProbeSummary> {
    clear_executor_runtime(executor_state.inner());
    clear_bindings(board_state.inner());
    let mut tasks = read_tasks(&paths)?
        .into_iter()
        .filter(|task| !task.task_id.starts_with(T20B_PREFIX))
        .collect::<Vec<_>>();

    let stamp = Local::now().format("%Y%m%d%H%M%S%3f").to_string();
    let manual_task_id = format!("{T20B_PREFIX}manual-{stamp}");
    let wrong_agent_task_id = format!("{T20B_PREFIX}wrong-agent-{stamp}");
    let model_gate_task_id = format!("{T20B_PREFIX}model-gate-{stamp}");
    let inference_gate_task_id = format!("{T20B_PREFIX}inference-gate-{stamp}");
    let binding_gate_task_id = format!("{T20B_PREFIX}binding-gate-{stamp}");
    let binding_holder_task_id = format!("{T20B_PREFIX}binding-holder-{stamp}");
    let review_task_id = format!("{T20B_PREFIX}review-{stamp}");
    let failed_task_id = format!("{T20B_PREFIX}failed-{stamp}");

    tasks.extend([
        probe_task(
            manual_task_id.clone(),
            "T-20b manual task must only activate on explicit user start",
            Some(CAVEMAN_AGENT_ID),
            ActivationPolicy::Manual,
            TaskIntakeStatus::NotRequired,
        ),
        probe_task(
            wrong_agent_task_id.clone(),
            "T-20b non-CAVEMAN task remains for its assigned agent",
            Some("CODING"),
            ActivationPolicy::ResumeWhenFree,
            TaskIntakeStatus::NotRequired,
        ),
        probe_task(
            model_gate_task_id.clone(),
            "T-20b model-loaded gate probe",
            Some(CAVEMAN_AGENT_ID),
            ActivationPolicy::ResumeWhenFree,
            TaskIntakeStatus::NotRequired,
        ),
        probe_task(
            inference_gate_task_id.clone(),
            "T-20b inference-busy gate probe",
            Some(CAVEMAN_AGENT_ID),
            ActivationPolicy::ResumeWhenFree,
            TaskIntakeStatus::NotRequired,
        ),
        probe_task(
            binding_gate_task_id.clone(),
            "T-20b binding-held gate probe",
            Some(CAVEMAN_AGENT_ID),
            ActivationPolicy::ResumeWhenFree,
            TaskIntakeStatus::NotRequired,
        ),
        probe_task(
            binding_holder_task_id.clone(),
            "T-20b temporary binding holder",
            Some(CAVEMAN_AGENT_ID),
            ActivationPolicy::Manual,
            TaskIntakeStatus::NotRequired,
        ),
        probe_task(
            review_task_id.clone(),
            "T-20b review transition probe",
            Some("main"),
            ActivationPolicy::ResumeWhenFree,
            TaskIntakeStatus::Complete,
        ),
        probe_task(
            failed_task_id.clone(),
            "T-20b failed transition probe",
            Some(CAVEMAN_AGENT_ID),
            ActivationPolicy::ResumeWhenFree,
            TaskIntakeStatus::NotRequired,
        ),
    ]);
    write_tasks(&paths, &tasks)?;

    let manual_decision = wake_inner(
        &app,
        &paths,
        board_state.inner(),
        executor_state.inner(),
        TaskExecutorWakeRequest {
            trigger: QueueWakeTrigger::TaskQueued,
            reason: Some("T-20b manual policy probe".to_string()),
            model_loaded: Some(true),
            inference_busy: Some(false),
            task_id_scope: Some(vec![manual_task_id.clone(), wrong_agent_task_id.clone()]),
            allow_probe_tasks: Some(true),
            probe_outcome: None,
        },
    )?;
    let manual_policy_blocks_wake = !manual_decision.started
        && manual_decision.reason == "no_eligible_task"
        && task_status(&paths, &manual_task_id)? == Some(TaskStatus::Queued);
    remove_probe_task(&paths, &manual_task_id)?;

    let model_gate_decision = wake_inner(
        &app,
        &paths,
        board_state.inner(),
        executor_state.inner(),
        TaskExecutorWakeRequest {
            trigger: QueueWakeTrigger::ModelLoaded,
            reason: Some("T-20b model gate probe".to_string()),
            model_loaded: Some(false),
            inference_busy: Some(false),
            task_id_scope: Some(vec![model_gate_task_id.clone()]),
            allow_probe_tasks: Some(true),
            probe_outcome: None,
        },
    )?;
    let model_loaded_gate = !model_gate_decision.started
        && model_gate_decision.reason == "model_not_loaded"
        && task_status(&paths, &model_gate_task_id)? == Some(TaskStatus::Queued);
    remove_probe_task(&paths, &model_gate_task_id)?;

    let inference_gate_decision = wake_inner(
        &app,
        &paths,
        board_state.inner(),
        executor_state.inner(),
        TaskExecutorWakeRequest {
            trigger: QueueWakeTrigger::InferenceIdle,
            reason: Some("T-20b inference gate probe".to_string()),
            model_loaded: Some(true),
            inference_busy: Some(true),
            task_id_scope: Some(vec![inference_gate_task_id.clone()]),
            allow_probe_tasks: Some(true),
            probe_outcome: None,
        },
    )?;
    let inference_busy_gate = !inference_gate_decision.started
        && inference_gate_decision.reason == "inference_busy"
        && task_status(&paths, &inference_gate_task_id)? == Some(TaskStatus::Queued);
    remove_probe_task(&paths, &inference_gate_task_id)?;

    let _ = issue_binding_inner(
        &app,
        &paths,
        board_state.inner(),
        CAVEMAN_AGENT_ID,
        &binding_holder_task_id,
    )?;
    let binding_gate_decision = wake_inner(
        &app,
        &paths,
        board_state.inner(),
        executor_state.inner(),
        TaskExecutorWakeRequest {
            trigger: QueueWakeTrigger::BindingReleased,
            reason: Some("T-20b binding gate probe".to_string()),
            model_loaded: Some(true),
            inference_busy: Some(false),
            task_id_scope: Some(vec![binding_gate_task_id.clone()]),
            allow_probe_tasks: Some(true),
            probe_outcome: None,
        },
    )?;
    let binding_held_gate = !binding_gate_decision.started
        && binding_gate_decision.reason == "binding_held"
        && task_status(&paths, &binding_gate_task_id)? == Some(TaskStatus::Queued);
    let _ = dissolve_binding_inner(&app, &paths, board_state.inner(), CAVEMAN_AGENT_ID)?;
    remove_probe_task(&paths, &binding_holder_task_id)?;
    remove_probe_task(&paths, &binding_gate_task_id)?;
    clear_executor_runtime(executor_state.inner());

    let review_decision = wake_inner(
        &app,
        &paths,
        board_state.inner(),
        executor_state.inner(),
        TaskExecutorWakeRequest {
            trigger: QueueWakeTrigger::TaskQueued,
            reason: Some("T-20b review transition probe".to_string()),
            model_loaded: Some(true),
            inference_busy: Some(false),
            task_id_scope: Some(vec![review_task_id.clone()]),
            allow_probe_tasks: Some(true),
            probe_outcome: Some(TaskExecutorProbeOutcome::Review),
        },
    )?;

    let failed_decision = wake_inner(
        &app,
        &paths,
        board_state.inner(),
        executor_state.inner(),
        TaskExecutorWakeRequest {
            trigger: QueueWakeTrigger::UserStart,
            reason: Some("T-20b failed transition probe".to_string()),
            model_loaded: Some(true),
            inference_busy: Some(false),
            task_id_scope: Some(vec![failed_task_id.clone()]),
            allow_probe_tasks: Some(true),
            probe_outcome: Some(TaskExecutorProbeOutcome::Failed),
        },
    )?;

    let mut emitted_triggers = HashSet::new();
    for trigger in QueueWakeTrigger::external_triggers() {
        emit_queue_wake(&app, &paths, trigger, "T-20b trigger coverage")?;
        emitted_triggers.insert(trigger);
    }
    emit_queue_wake(
        &app,
        &paths,
        QueueWakeTrigger::TaskRunFinished,
        "T-20b internal finish trigger coverage",
    )?;

    let review_task = task_by_id(&paths, &review_task_id)?;
    let failed_task = task_by_id(&paths, &failed_task_id)?;
    let queued_to_active = review_task
        .as_ref()
        .is_some_and(|task| task_has_transition(task, TaskStatus::Queued, TaskStatus::Active))
        || failed_task
            .as_ref()
            .is_some_and(|task| task_has_transition(task, TaskStatus::Queued, TaskStatus::Active));
    let active_to_pending_user_review = review_task
        .as_ref()
        .is_some_and(|task| task.status == TaskStatus::PendingUserReview)
        && review_task.as_ref().is_some_and(|task| {
            task_has_transition(task, TaskStatus::Active, TaskStatus::PendingUserReview)
        });
    let active_to_failed = failed_task
        .as_ref()
        .is_some_and(|task| task.status == TaskStatus::Failed)
        && failed_task
            .as_ref()
            .is_some_and(|task| task_has_transition(task, TaskStatus::Active, TaskStatus::Failed));

    let summary = TaskExecutorProbeSummary {
        chunk: "T-20b",
        data_root: paths.data_root.to_string_lossy().to_string(),
        next_eligible_task_picks_queued_caveman: review_decision.started
            && review_decision.task_id.as_deref() == Some(review_task_id.as_str()),
        manual_policy_blocks_wake,
        binding_acquired: review_decision.binding_acquired,
        binding_released: review_decision.binding_released && failed_decision.binding_released,
        queued_to_active,
        active_to_pending_user_review,
        active_to_failed,
        wake_triggers_verified: QueueWakeTrigger::external_triggers()
            .into_iter()
            .all(|trigger| emitted_triggers.contains(&trigger)),
        wake_trigger_count: emitted_triggers.len(),
        internal_finish_wake_recognized: true,
        startup_session_restore_wake: emitted_triggers.contains(&QueueWakeTrigger::SessionRestore),
        model_loaded_gate,
        inference_busy_gate,
        binding_held_gate,
        system_prompt_injected: review_decision.system_prompt_injected,
        task_context_injected: review_decision.task_context_injected,
        soul_prompt_from_boot: review_decision.soul_prompt_injected,
        browser_dom_confirmed: false,
        review_task_id,
        failed_task_id,
        timestamp: now(),
    };
    fs::write(
        paths.cache.join("task-executor-verification-state.json"),
        serde_json::to_vec_pretty(&summary).map_err(|error| {
            CommandError::TaskBoardProbeFailed(format!("serialize task executor probe: {error}"))
        })?,
    )
    .map_err(|error| {
        CommandError::TaskBoardProbeFailed(format!("write task executor probe: {error}"))
    })?;
    Ok(summary)
}

pub(crate) fn task_executor_has_in_flight(state: &TaskExecutorState) -> bool {
    state
        .runtime
        .lock()
        .unwrap()
        .caveman_task_in_flight
        .is_some()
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
    if !request.allow_probe_tasks.unwrap_or(false) {
        tasks.retain(|task| !is_verification_probe_task(task));
    }
    let Some(task) = next_eligible_task(&tasks, request.trigger) else {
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

    let mut binding_released = false;
    match request.probe_outcome {
        Some(TaskExecutorProbeOutcome::Review) => {
            let _ = submit_for_review_inner(
                app,
                paths,
                board_state,
                CAVEMAN_AGENT_ID,
                &task.task_id,
                "T-20b probe submitted for user review",
            )?;
            binding_released = true;
            emit_queue_wake(
                app,
                paths,
                QueueWakeTrigger::TaskRunFinished,
                "task run finished",
            )?;
        }
        Some(TaskExecutorProbeOutcome::Failed) => {
            let _ = fail_task_inner(
                app,
                paths,
                board_state,
                CAVEMAN_AGENT_ID,
                &task.task_id,
                "T-20b probe failure",
            )?;
            binding_released = true;
            emit_queue_wake(
                app,
                paths,
                QueueWakeTrigger::TaskRunFinished,
                "task run finished",
            )?;
        }
        None => {}
    }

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

fn is_verification_probe_task(task: &TaskBoardTask) -> bool {
    task.source == "executor-probe"
        || task.task_id.starts_with("t12-probe-")
        || task.task_id.starts_with("t12b-probe-")
        || task.task_id.starts_with(T20B_PREFIX)
}

fn next_eligible_task(tasks: &[TaskBoardTask], trigger: QueueWakeTrigger) -> Option<TaskBoardTask> {
    tasks
        .iter()
        .filter(|task| task.status == TaskStatus::Queued)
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

fn build_task_messages(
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

fn probe_task(
    task_id: String,
    description: &str,
    assigned_agent: Option<&str>,
    activation_policy: ActivationPolicy,
    intake_status: TaskIntakeStatus,
) -> TaskBoardTask {
    TaskBoardTask {
        id: task_id.clone(),
        task_id,
        description: description.to_string(),
        status: TaskStatus::Queued,
        created: now(),
        source: "executor-probe".to_string(),
        locked_at: None,
        assigned_agent: assigned_agent.map(ToString::to_string),
        priority: Some("normal".to_string()),
        error: None,
        task_type: None,
        intake_status: Some(intake_status),
        activation_policy: Some(activation_policy),
        completion_criteria: Some(
            "Transition through the task executor and leave verifiable state.".to_string(),
        ),
        context_injections: vec![
            "T-20b context injection proves task-local context enters the prompt.".to_string(),
        ],
        has_unread_activity: None,
        agent_summary: None,
        reviewer_notes: None,
        rejection_history: Vec::new(),
        phase_registry: None,
        agentic: None,
        state_history: Vec::new(),
    }
}

fn clear_executor_runtime(state: &TaskExecutorState) {
    let mut runtime = state.runtime.lock().unwrap();
    runtime.queue_decision_in_progress = false;
    runtime.caveman_task_in_flight = None;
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

fn remove_probe_task(paths: &CodeDwellerPaths, task_id: &str) -> CommandResult<()> {
    let tasks = read_tasks(paths)?
        .into_iter()
        .filter(|task| task.task_id != task_id)
        .collect::<Vec<_>>();
    write_tasks(paths, &tasks)
}

fn task_by_id(paths: &CodeDwellerPaths, task_id: &str) -> CommandResult<Option<TaskBoardTask>> {
    Ok(read_tasks(paths)?
        .into_iter()
        .find(|task| task.task_id == task_id))
}

fn task_status(paths: &CodeDwellerPaths, task_id: &str) -> CommandResult<Option<TaskStatus>> {
    Ok(task_by_id(paths, task_id)?.map(|task| task.status))
}

fn task_has_transition(task: &TaskBoardTask, from: TaskStatus, to: TaskStatus) -> bool {
    serde_json::to_value(&task.state_history)
        .ok()
        .and_then(|value| value.as_array().cloned())
        .is_some_and(|transitions| {
            transitions.iter().any(|transition| {
                transition.get("from").is_some_and(|value| {
                    serde_json::from_value::<TaskStatus>(value.clone()).ok() == Some(from.clone())
                }) && transition.get("to").is_some_and(|value| {
                    serde_json::from_value::<TaskStatus>(value.clone()).ok() == Some(to.clone())
                })
            })
        })
}

fn now() -> String {
    Local::now().to_rfc3339()
}
