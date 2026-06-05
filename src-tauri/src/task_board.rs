use crate::{
    agentic_types::{AgenticTaskMetadata, BlockerType, PhaseRegistry, ReviewRetryState},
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
    /// Set when this task is parked behind an inserted prerequisite task. The
    /// executor refuses to spawn a parked task. Schema only in Slice A.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_for_prerequisite: Option<String>,
    /// Fingerprint of the most recent attempt's evidence, used to detect
    /// no-new-evidence retries in a later slice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_evidence_fingerprint: Option<String>,
    /// Classification of the current blocker, set by the reviewer/failure lane
    /// in a later slice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocker_type: Option<BlockerType>,
    /// Persisted review-retry state for recoverable inference failures.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_retry: Option<ReviewRetryState>,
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
        waiting_for_prerequisite: None,
        last_evidence_fingerprint: None,
        blocker_type: None,
        review_retry: None,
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



fn archive_reflected_false(path: &str) -> bool {
    fs::read_to_string(path)
        .ok()
        .and_then(|body| serde_json::from_str::<Value>(&body).ok())
        .and_then(|value| value.get("reflected").and_then(Value::as_bool))
        == Some(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal pre-Slice-A task record: the fields old `tasks.json` files
    /// always carried, and none of the agentic/Slice-A additions. Proves old
    /// records still deserialize with no migration.
    const LEGACY_TASK_JSON: &str = r#"{
        "id": "task-legacy-1",
        "taskId": "task-legacy-1",
        "description": "an old task",
        "status": "queued",
        "created": "2026-01-01T00:00:00+00:00",
        "source": "user-direct",
        "lockedAt": null,
        "assignedAgent": null,
        "priority": null,
        "error": null
    }"#;

    #[test]
    fn legacy_task_json_deserializes_without_new_fields() {
        let task: TaskBoardTask =
            serde_json::from_str(LEGACY_TASK_JSON).expect("legacy task must deserialize");

        // Existing required fields round-trip.
        assert_eq!(task.id, "task-legacy-1");
        assert_eq!(task.task_id, "task-legacy-1");
        assert_eq!(task.description, "an old task");
        assert_eq!(task.status, TaskStatus::Queued);
        assert_eq!(task.source, "user-direct");
        assert!(task.locked_at.is_none());

        // Missing new Slice-A fields default to None / empty.
        assert!(task.waiting_for_prerequisite.is_none());
        assert!(task.last_evidence_fingerprint.is_none());
        assert!(task.blocker_type.is_none());
        assert!(task.review_retry.is_none());

        // Missing pre-existing optional/defaulted agentic fields still default.
        assert!(task.agentic.is_none());
        assert!(task.phase_registry.is_none());
        assert!(task.completion_criteria.is_none());
        assert!(task.state_history.is_empty());
    }

    #[test]
    fn legacy_task_survives_round_trip_without_migration() {
        let task: TaskBoardTask =
            serde_json::from_str(LEGACY_TASK_JSON).expect("legacy task must deserialize");
        // Re-serialize (as the lazy migration would on next write) and re-read.
        let reserialized = serde_json::to_string(&task).expect("serialize");
        let again: TaskBoardTask =
            serde_json::from_str(&reserialized).expect("round-trip must deserialize");

        assert_eq!(again.task_id, "task-legacy-1");
        assert_eq!(again.status, TaskStatus::Queued);
        assert!(again.waiting_for_prerequisite.is_none());
        assert!(again.review_retry.is_none());

        // skip_serializing_if keeps absent new fields out of the written JSON,
        // so old records are not rewritten with noise.
        assert!(!reserialized.contains("waitingForPrerequisite"));
        assert!(!reserialized.contains("reviewRetry"));
    }
}


