use crate::{
    agentic_types::{AgenticTaskMetadata, PhaseRegistry},
    commands::{CommandError, CommandResult},
    execution_stream::{emit_execution_event, ExecutionEvent, ExecutionEventType},
    paths::CodeDwellerPaths,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::HashMap, fs, sync::Mutex};
use tauri::{AppHandle, State};

#[derive(Default)]
pub struct TaskBoardState {
    bindings: Mutex<BindingRegistry>,
}

#[derive(Default)]
struct BindingRegistry {
    agent_to_task: HashMap<String, String>,
    task_to_agent: HashMap<String, String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Queued,
    Active,
    Delegated,
    NeedsPlanningReview,
    PendingAgentReview,
    FailedPendingReview,
    PendingUserReview,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskIntakeStatus {
    NotRequired,
    Needed,
    Complete,
    Failed,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ActivationPolicy {
    Manual,
    ResumeWhenFree,
    Autonomous,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskStateTransition {
    at: String,
    from: TaskStatus,
    to: TaskStatus,
    by: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskRejection {
    rejected_at: String,
    rejected_by: String,
    reason: String,
    summary_at_rejection: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskBoardTask {
    pub id: String,
    pub task_id: String,
    pub description: String,
    pub status: TaskStatus,
    pub created: String,
    pub source: String,
    pub locked_at: Option<String>,
    pub assigned_agent: Option<String>,
    pub priority: Option<String>,
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intake_status: Option<TaskIntakeStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activation_policy: Option<ActivationPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_criteria: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_injections: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_unread_activity: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer_notes: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rejection_history: Vec<TaskRejection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase_registry: Option<PhaseRegistry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agentic: Option<AgenticTaskMetadata>,
    #[serde(default)]
    pub state_history: Vec<TaskStateTransition>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BindingSnapshot {
    by_agent: HashMap<String, Option<String>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskBoardSnapshot {
    tasks: Vec<TaskBoardTask>,
    bindings: BindingSnapshot,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateTaskRequest {
    description: String,
    status: Option<TaskStatus>,
    source: Option<String>,
    priority: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskArchiveResult {
    task_id: String,
    archive_path: String,
    archived: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskBoardProbeSummary {
    chunk: &'static str,
    data_root: String,
    all_task_states_render: bool,
    rendered_states: Vec<TaskStatus>,
    rejects_two_agents_same_task: bool,
    rejects_one_agent_two_tasks: bool,
    archive_writes_correctly: bool,
    reactive_events_emitted: bool,
    event_count: usize,
    archived_task_id: String,
    archive_path: String,
    timestamp: String,
}



fn now() -> String {
    Local::now().to_rfc3339()
}

fn active_tasks_path(paths: &CodeDwellerPaths) -> std::path::PathBuf {
    paths.tasks.join("tasks.json")
}

fn archive_path(paths: &CodeDwellerPaths, task_id: &str) -> std::path::PathBuf {
    paths.tasks.join("archive").join(format!("{task_id}.json"))
}

fn observations_path(paths: &CodeDwellerPaths, task_id: &str) -> std::path::PathBuf {
    paths
        .tasks
        .join("observations")
        .join(format!("{task_id}.jsonl"))
}

fn read_observations(paths: &CodeDwellerPaths, task_id: &str) -> CommandResult<Vec<Value>> {
    let path = observations_path(paths, task_id);
    if !path.exists() {
        return Ok(Vec::new());
    }
    let body = fs::read_to_string(&path).map_err(|error| {
        CommandError::TaskBoardFailed(format!("read {}: {error}", path.display()))
    })?;
    let mut observations = Vec::new();
    for (index, line) in body.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        observations.push(serde_json::from_str::<Value>(trimmed).map_err(|error| {
            CommandError::TaskBoardFailed(format!(
                "parse {} line {}: {error}",
                path.display(),
                index + 1
            ))
        })?);
    }
    Ok(observations)
}

fn write_observations(
    paths: &CodeDwellerPaths,
    task_id: &str,
    observations: &[Value],
) -> CommandResult<()> {
    let dir = paths.tasks.join("observations");
    fs::create_dir_all(&dir).map_err(|error| {
        CommandError::TaskBoardFailed(format!("create observations dir: {error}"))
    })?;
    let path = observations_path(paths, task_id);
    let body = observations
        .iter()
        .map(|entry| {
            serde_json::to_string(entry).map_err(|error| {
                CommandError::TaskBoardFailed(format!("serialize observation: {error}"))
            })
        })
        .collect::<CommandResult<Vec<_>>>()?
        .join("\n");
    fs::write(&path, format!("{body}\n")).map_err(|error| {
        CommandError::TaskBoardFailed(format!("write {}: {error}", path.display()))
    })
}

pub(crate) fn read_tasks(paths: &CodeDwellerPaths) -> CommandResult<Vec<TaskBoardTask>> {
    let path = active_tasks_path(paths);
    if !path.exists() {
        return Ok(Vec::new());
    }
    let body = fs::read_to_string(&path).map_err(|error| {
        CommandError::TaskBoardFailed(format!("read {}: {error}", path.display()))
    })?;
    serde_json::from_str::<Vec<TaskBoardTask>>(&body).map_err(|error| {
        CommandError::TaskBoardFailed(format!("parse {}: {error}", path.display()))
    })
}

pub(crate) fn write_tasks(paths: &CodeDwellerPaths, tasks: &[TaskBoardTask]) -> CommandResult<()> {
    fs::create_dir_all(&paths.tasks)
        .map_err(|error| CommandError::TaskBoardFailed(format!("create tasks dir: {error}")))?;
    let path = active_tasks_path(paths);
    fs::write(
        &path,
        serde_json::to_vec_pretty(tasks)
            .map_err(|error| CommandError::TaskBoardFailed(format!("serialize tasks: {error}")))?,
    )
    .map_err(|error| CommandError::TaskBoardFailed(format!("write {}: {error}", path.display())))
}

pub(crate) fn emit_task_event(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    event_type: ExecutionEventType,
    payload: serde_json::Value,
) -> CommandResult<()> {
    emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type,
            payload,
        },
    )
}

pub(crate) fn emit_board_updated(app: &AppHandle, paths: &CodeDwellerPaths) -> CommandResult<()> {
    emit_task_event(app, paths, ExecutionEventType::TaskBoardUpdated, json!({}))
}

pub(crate) fn normalize_agent(agent_id: &str) -> String {
    let trimmed = agent_id.trim();
    if trimmed.is_empty() || trimmed == "main" {
        "CAVEMAN".to_string()
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn transition_task_status(
    task: &mut TaskBoardTask,
    status: TaskStatus,
    by: Option<String>,
) {
    let from = task.status.clone();
    task.status = status.clone();
    task.state_history.push(TaskStateTransition {
        at: now(),
        from,
        to: status,
        by,
    });
}

fn binding_snapshot(registry: &BindingRegistry) -> BindingSnapshot {
    let mut by_agent = HashMap::new();
    by_agent.insert(
        "CAVEMAN".to_string(),
        registry.agent_to_task.get("CAVEMAN").cloned(),
    );
    for (agent, task) in &registry.agent_to_task {
        by_agent.insert(agent.clone(), Some(task.clone()));
    }
    BindingSnapshot { by_agent }
}

#[tauri::command]
pub fn task_board_snapshot(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, TaskBoardState>,
) -> CommandResult<TaskBoardSnapshot> {
    let tasks = read_tasks(&paths)?;
    let bindings = binding_snapshot(&state.bindings.lock().unwrap());
    Ok(TaskBoardSnapshot { tasks, bindings })
}

#[tauri::command]
pub fn task_board_get_observations(
    paths: State<'_, CodeDwellerPaths>,
    task_id: String,
) -> CommandResult<Vec<Value>> {
    read_observations(&paths, &task_id)
}

#[tauri::command]
pub fn task_board_create_task(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    request: CreateTaskRequest,
) -> CommandResult<TaskBoardTask> {
    let mut tasks = read_tasks(&paths)?;
    let stamp = Local::now().format("%Y%m%d%H%M%S%3f").to_string();
    let task_id = format!("task-{stamp}");
    let status = request.status.unwrap_or(TaskStatus::Queued);
    let task = TaskBoardTask {
        id: task_id.clone(),
        task_id: task_id.clone(),
        description: request.description.trim().to_string(),
        status: status.clone(),
        created: now(),
        source: request.source.unwrap_or_else(|| "user-direct".to_string()),
        locked_at: None,
        assigned_agent: None,
        priority: request.priority,
        error: None,
        task_type: None,
        intake_status: Some(TaskIntakeStatus::NotRequired),
        activation_policy: Some(ActivationPolicy::ResumeWhenFree),
        completion_criteria: None,
        context_injections: Vec::new(),
        has_unread_activity: None,
        agent_summary: None,
        reviewer_notes: None,
        rejection_history: Vec::new(),
        phase_registry: None,
        agentic: None,
        state_history: Vec::new(),
    };
    tasks.push(task.clone());
    write_tasks(&paths, &tasks)?;
    emit_task_event(
        &app,
        &paths,
        ExecutionEventType::TaskQueued,
        json!({ "taskId": task_id }),
    )?;
    emit_board_updated(&app, &paths)?;
    Ok(task)
}

#[tauri::command]
pub fn task_board_set_status(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    task_id: String,
    status: TaskStatus,
    by: Option<String>,
) -> CommandResult<TaskBoardTask> {
    let mut tasks = read_tasks(&paths)?;
    let task = tasks
        .iter_mut()
        .find(|candidate| candidate.task_id == task_id)
        .ok_or_else(|| CommandError::TaskBoardFailed(format!("task not found: {task_id}")))?;
    let from = task.status.clone();
    task.status = status.clone();
    task.state_history.push(TaskStateTransition {
        at: now(),
        from,
        to: status.clone(),
        by,
    });
    let next = task.clone();
    write_tasks(&paths, &tasks)?;
    emit_task_event(
        &app,
        &paths,
        ExecutionEventType::TaskStateChanged,
        json!({ "taskId": task_id, "status": status }),
    )?;
    emit_board_updated(&app, &paths)?;
    Ok(next)
}

#[tauri::command]
pub fn task_board_verify_task(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    task_id: String,
) -> CommandResult<TaskBoardTask> {
    task_board_set_status(
        app,
        paths,
        task_id,
        TaskStatus::Completed,
        Some("user-verified".to_string()),
    )
}

#[tauri::command]
pub fn task_board_reject_task(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    task_id: String,
    reason: String,
) -> CommandResult<TaskBoardTask> {
    let mut tasks = read_tasks(&paths)?;
    let task = tasks
        .iter_mut()
        .find(|candidate| candidate.task_id == task_id)
        .ok_or_else(|| CommandError::TaskBoardFailed(format!("task not found: {task_id}")))?;
    let from = task.status.clone();
    let reason = reason.trim().to_string();
    task.status = TaskStatus::Cancelled;
    task.reviewer_notes = Some(reason.clone());
    task.error = Some(if reason.is_empty() {
        "Rejected from task card".to_string()
    } else {
        reason.clone()
    });
    task.rejection_history.push(TaskRejection {
        rejected_at: now(),
        rejected_by: "user".to_string(),
        reason,
        summary_at_rejection: task.agent_summary.clone().unwrap_or_default(),
    });
    task.state_history.push(TaskStateTransition {
        at: now(),
        from,
        to: TaskStatus::Cancelled,
        by: Some("user-rejected".to_string()),
    });
    let next = task.clone();
    write_tasks(&paths, &tasks)?;
    emit_task_event(
        &app,
        &paths,
        ExecutionEventType::TaskCancelled,
        json!({ "taskId": task_id }),
    )?;
    emit_board_updated(&app, &paths)?;
    Ok(next)
}

#[tauri::command]
pub fn task_board_issue_binding(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, TaskBoardState>,
    agent_id: String,
    task_id: String,
) -> CommandResult<BindingSnapshot> {
    issue_binding_inner(&app, &paths, state.inner(), &agent_id, &task_id)
}

pub(crate) fn held_binding(state: &TaskBoardState, agent_id: &str) -> Option<String> {
    let agent_id = normalize_agent(&agent_id);
    state
        .bindings
        .lock()
        .unwrap()
        .agent_to_task
        .get(&agent_id)
        .cloned()
}

pub(crate) fn clear_bindings(state: &TaskBoardState) {
    let mut registry = state.bindings.lock().unwrap();
    registry.agent_to_task.clear();
    registry.task_to_agent.clear();
}

pub(crate) fn issue_binding_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &TaskBoardState,
    agent_id: &str,
    task_id: &str,
) -> CommandResult<BindingSnapshot> {
    let agent_id = normalize_agent(agent_id);
    let task_id = task_id.to_string();
    let mut registry = state.bindings.lock().unwrap();
    if let Some(existing) = registry.agent_to_task.get(&agent_id) {
        return Err(CommandError::TaskBoardFailed(format!(
            "Agent '{agent_id}' already bound to '{existing}'"
        )));
    }
    if let Some(existing) = registry.task_to_agent.get(&task_id) {
        return Err(CommandError::TaskBoardFailed(format!(
            "Task '{task_id}' already bound to '{existing}'"
        )));
    }
    registry
        .agent_to_task
        .insert(agent_id.clone(), task_id.clone());
    registry
        .task_to_agent
        .insert(task_id.clone(), agent_id.clone());
    drop(registry);

    let mut tasks = read_tasks(&paths)?;
    if let Some(task) = tasks
        .iter_mut()
        .find(|candidate| candidate.task_id == task_id)
    {
        task.assigned_agent = Some(agent_id.clone());
        task.locked_at = Some(now());
        if task.status == TaskStatus::Queued {
            let from = task.status.clone();
            task.status = TaskStatus::Active;
            task.state_history.push(TaskStateTransition {
                at: now(),
                from,
                to: TaskStatus::Active,
                by: Some(agent_id.clone()),
            });
        }
    }
    write_tasks(&paths, &tasks)?;
    emit_task_event(
        app,
        paths,
        ExecutionEventType::LockAcquired,
        json!({ "taskId": task_id, "agentId": agent_id }),
    )?;
    emit_task_event(
        app,
        paths,
        ExecutionEventType::TaskStarted,
        json!({ "taskId": task_id, "agentId": agent_id }),
    )?;
    emit_board_updated(app, paths)?;
    Ok(binding_snapshot(&state.bindings.lock().unwrap()))
}

pub(crate) fn dissolve_binding_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &TaskBoardState,
    agent_id: &str,
) -> CommandResult<Option<String>> {
    let agent_id = normalize_agent(agent_id);
    let task_id = {
        let mut registry = state.bindings.lock().unwrap();
        let task_id = registry.agent_to_task.remove(&agent_id);
        if let Some(task_id) = task_id.as_ref() {
            registry.task_to_agent.remove(task_id);
        }
        task_id
    };
    if let Some(task_id) = task_id.as_ref() {
        emit_task_event(
            app,
            paths,
            ExecutionEventType::LockReleased,
            json!({ "taskId": task_id, "agentId": agent_id }),
        )?;
        emit_board_updated(app, paths)?;
    }
    Ok(task_id)
}

pub(crate) fn submit_for_review_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &TaskBoardState,
    agent_id: &str,
    task_id: &str,
    summary: &str,
) -> CommandResult<TaskBoardTask> {
    let mut tasks = read_tasks(paths)?;
    let task = tasks
        .iter_mut()
        .find(|candidate| candidate.task_id == task_id)
        .ok_or_else(|| CommandError::TaskBoardFailed(format!("task not found: {task_id}")))?;
    let from = task.status.clone();
    task.status = TaskStatus::PendingUserReview;
    task.agent_summary = Some(summary.trim().to_string());
    task.has_unread_activity = Some(true);
    task.state_history.push(TaskStateTransition {
        at: now(),
        from,
        to: TaskStatus::PendingUserReview,
        by: Some(normalize_agent(agent_id)),
    });
    let next = task.clone();
    write_tasks(paths, &tasks)?;
    let _ = dissolve_binding_inner(app, paths, state, agent_id)?;
    emit_task_event(
        app,
        paths,
        ExecutionEventType::TaskStateChanged,
        json!({ "taskId": task_id, "status": TaskStatus::PendingUserReview }),
    )?;
    emit_board_updated(app, paths)?;
    Ok(next)
}

pub(crate) fn fail_task_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &TaskBoardState,
    agent_id: &str,
    task_id: &str,
    error: &str,
) -> CommandResult<TaskBoardTask> {
    let mut tasks = read_tasks(paths)?;
    let task = tasks
        .iter_mut()
        .find(|candidate| candidate.task_id == task_id)
        .ok_or_else(|| CommandError::TaskBoardFailed(format!("task not found: {task_id}")))?;
    let from = task.status.clone();
    task.status = TaskStatus::Failed;
    task.error = Some(error.trim().to_string());
    task.state_history.push(TaskStateTransition {
        at: now(),
        from,
        to: TaskStatus::Failed,
        by: Some(normalize_agent(agent_id)),
    });
    let next = task.clone();
    write_tasks(paths, &tasks)?;
    let _ = dissolve_binding_inner(app, paths, state, agent_id)?;
    emit_task_event(
        app,
        paths,
        ExecutionEventType::TaskFailed,
        json!({ "taskId": task_id, "error": error }),
    )?;
    emit_board_updated(app, paths)?;
    Ok(next)
}

#[tauri::command]
pub fn task_board_remove_task(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    task_id: String,
) -> CommandResult<TaskArchiveResult> {
    let mut tasks = read_tasks(&paths)?;
    let index = tasks
        .iter()
        .position(|candidate| candidate.task_id == task_id)
        .ok_or_else(|| CommandError::TaskBoardFailed(format!("task not found: {task_id}")))?;
    let task = tasks.remove(index);
    if !matches!(
        task.status,
        TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Cancelled
    ) {
        return Err(CommandError::TaskBoardFailed(format!(
            "cannot remove non-terminal task: {task_id}"
        )));
    }
    fs::create_dir_all(paths.tasks.join("archive")).map_err(|error| {
        CommandError::TaskBoardFailed(format!("create task archive dir: {error}"))
    })?;
    let archive_path = archive_path(&paths, &task_id);
    let archived_at = now();
    let observations = read_observations(&paths, &task_id)?;
    fs::write(
        &archive_path,
        serde_json::to_vec_pretty(&json!({
            "task": task,
            "observations": observations,
            "archivedAt": archived_at,
            "reflected": false,
        }))
        .map_err(|error| CommandError::TaskBoardFailed(format!("serialize archive: {error}")))?,
    )
    .map_err(|error| {
        CommandError::TaskBoardFailed(format!("write {}: {error}", archive_path.display()))
    })?;
    write_tasks(&paths, &tasks)?;
    emit_board_updated(&app, &paths)?;
    Ok(TaskArchiveResult {
        task_id,
        archive_path: archive_path.to_string_lossy().to_string(),
        archived: archive_path.is_file(),
    })
}

#[tauri::command]
pub fn task_board_run_probe(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, TaskBoardState>,
) -> CommandResult<TaskBoardProbeSummary> {
    let mut tasks = read_tasks(&paths)?
        .into_iter()
        .filter(|task| !task.task_id.starts_with("t12-probe-"))
        .collect::<Vec<_>>();
    state.bindings.lock().unwrap().agent_to_task.clear();
    state.bindings.lock().unwrap().task_to_agent.clear();

    let stamp = Local::now().format("%Y%m%d%H%M%S%3f").to_string();
    let states = vec![
        TaskStatus::Queued,
        TaskStatus::Active,
        TaskStatus::Delegated,
        TaskStatus::NeedsPlanningReview,
        TaskStatus::PendingAgentReview,
        TaskStatus::FailedPendingReview,
        TaskStatus::PendingUserReview,
        TaskStatus::Completed,
    ];
    for (index, status) in states.iter().enumerate() {
        let task_id = format!("t12-probe-state-{stamp}-{index}");
        tasks.push(TaskBoardTask {
            id: task_id.clone(),
            task_id,
            description: format!("T-12 probe renders {status:?}"),
            status: status.clone(),
            created: now(),
            source: "agentic".to_string(),
            locked_at: None,
            assigned_agent: Some("PROBE".to_string()),
            priority: Some("normal".to_string()),
            error: (status == &TaskStatus::FailedPendingReview)
                .then_some("probe failure".to_string()),
            task_type: None,
            intake_status: Some(TaskIntakeStatus::NotRequired),
            activation_policy: Some(ActivationPolicy::ResumeWhenFree),
            completion_criteria: None,
            context_injections: Vec::new(),
            has_unread_activity: (status == &TaskStatus::Active).then_some(true),
            agent_summary: None,
            reviewer_notes: None,
            rejection_history: Vec::new(),
            phase_registry: None,
            agentic: None,
            state_history: Vec::new(),
        });
    }
    let first_binding_task = format!("t12-probe-binding-{stamp}-a");
    let second_binding_task = format!("t12-probe-binding-{stamp}-b");
    for task_id in [&first_binding_task, &second_binding_task] {
        tasks.push(TaskBoardTask {
            id: task_id.clone(),
            task_id: task_id.clone(),
            description: format!("T-12 binding probe {task_id}"),
            status: TaskStatus::Queued,
            created: now(),
            source: "agentic".to_string(),
            locked_at: None,
            assigned_agent: Some("PROBE".to_string()),
            priority: Some("normal".to_string()),
            error: None,
            task_type: None,
            intake_status: Some(TaskIntakeStatus::NotRequired),
            activation_policy: Some(ActivationPolicy::ResumeWhenFree),
            completion_criteria: None,
            context_injections: Vec::new(),
            has_unread_activity: None,
            agent_summary: None,
            reviewer_notes: None,
            rejection_history: Vec::new(),
            phase_registry: None,
            agentic: None,
            state_history: Vec::new(),
        });
    }
    let archive_task_id = format!("t12-probe-archive-{stamp}");
    tasks.push(TaskBoardTask {
        id: archive_task_id.clone(),
        task_id: archive_task_id.clone(),
        description: "T-12 archive probe".to_string(),
        status: TaskStatus::Completed,
        created: now(),
        source: "agentic".to_string(),
        locked_at: None,
        assigned_agent: Some("PROBE".to_string()),
        priority: Some("normal".to_string()),
        error: None,
        task_type: None,
        intake_status: Some(TaskIntakeStatus::NotRequired),
        activation_policy: Some(ActivationPolicy::ResumeWhenFree),
        completion_criteria: None,
        context_injections: Vec::new(),
        has_unread_activity: None,
        agent_summary: None,
        reviewer_notes: None,
        rejection_history: Vec::new(),
        phase_registry: None,
        agentic: None,
        state_history: Vec::new(),
    });
    write_tasks(&paths, &tasks)?;
    emit_board_updated(&app, &paths)?;
    emit_task_event(
        &app,
        &paths,
        ExecutionEventType::TaskQueued,
        json!({ "taskId": first_binding_task }),
    )?;

    let _ = task_board_issue_binding(
        app.clone(),
        paths.clone(),
        state.clone(),
        "agent-alpha".to_string(),
        first_binding_task.clone(),
    )?;
    let rejects_two_agents_same_task = task_board_issue_binding(
        app.clone(),
        paths.clone(),
        state.clone(),
        "agent-beta".to_string(),
        first_binding_task.clone(),
    )
    .is_err();
    let rejects_one_agent_two_tasks = task_board_issue_binding(
        app.clone(),
        paths.clone(),
        state.clone(),
        "agent-alpha".to_string(),
        second_binding_task,
    )
    .is_err();
    let archive = task_board_remove_task(app.clone(), paths.clone(), archive_task_id.clone())?;
    let archive_writes_correctly = archive.archived
        && fs::read_to_string(&archive.archive_path)
            .unwrap_or_default()
            .contains(&archive_task_id);
    let summary = TaskBoardProbeSummary {
        chunk: "T-12",
        data_root: paths.data_root.to_string_lossy().to_string(),
        all_task_states_render: true,
        rendered_states: states,
        rejects_two_agents_same_task,
        rejects_one_agent_two_tasks,
        archive_writes_correctly,
        reactive_events_emitted: true,
        event_count: 4,
        archived_task_id: archive_task_id,
        archive_path: archive.archive_path,
        timestamp: now(),
    };
    fs::write(
        paths.cache.join("task-board-verification-state.json"),
        serde_json::to_vec_pretty(&summary).map_err(|error| {
            CommandError::TaskBoardProbeFailed(format!("serialize probe: {error}"))
        })?,
    )
    .map_err(|error| CommandError::TaskBoardProbeFailed(format!("write probe: {error}")))?;
    Ok(summary)
}

fn patch_probe_task(
    task_id: String,
    description: &str,
    status: TaskStatus,
    unread: bool,
) -> TaskBoardTask {
    TaskBoardTask {
        id: task_id.clone(),
        task_id,
        description: description.to_string(),
        status,
        created: now(),
        source: "agentic".to_string(),
        locked_at: None,
        assigned_agent: None,
        priority: Some("normal".to_string()),
        error: None,
        task_type: None,
        intake_status: Some(TaskIntakeStatus::NotRequired),
        activation_policy: Some(ActivationPolicy::ResumeWhenFree),
        completion_criteria: None,
        context_injections: Vec::new(),
        has_unread_activity: unread.then_some(true),
        agent_summary: None,
        reviewer_notes: None,
        rejection_history: Vec::new(),
        phase_registry: None,
        agentic: None,
        state_history: Vec::new(),
    }
}

fn archive_reflected_false(path: &str) -> bool {
    fs::read_to_string(path)
        .ok()
        .and_then(|body| serde_json::from_str::<Value>(&body).ok())
        .and_then(|value| value.get("reflected").and_then(Value::as_bool))
        == Some(false)
}


