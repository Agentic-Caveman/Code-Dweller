use crate::{
    agentic_plan::{
        resolve_validated_plan, DeliverableSpec, EvidenceRequirement, OutputKind, OutputSpec,
        PhasePlan, PlanEnvelope, ResolvedTaskPlan, TaskPlan, ValidationError, ValidationResult,
    },
    agentic_types::{
        AgenticTaskMetadata, BlockerType, DependencyContract, EvidenceCheck, EvidenceSeverity,
        ExpectedDeliverable, ExpectedDeliverableKind, PhaseRecord, PhaseRegistry, PhaseState,
        PlanningRepairContext, ResolvedOutputRoot, ResolvedTaskInputs, ReviewRetryState,
    },
    commands::{CommandError, CommandResult},
    execution_stream::{emit_execution_event, ExecutionEvent, ExecutionEventType},
    path_resolution::{
        resolve_authored_output, resolve_dependency_input, resolve_source_input,
        PathResolutionError,
    },
    paths::CodeDwellerPaths,
    pulse,
    task_board_store::{
        CancelledTaskSet, TaskAttempt, TaskBoardStore, TaskCancellationScope,
    },
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Component, Path, PathBuf},
    sync::Mutex,
};
use tauri::{AppHandle, Manager, State};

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
    /// A persisted run whose owning application process no longer exists.
    Interrupted,
    /// Read-only compatibility for legacy JSON. Import normalizes this state
    /// to `Interrupted`; production code must never create it.
    #[serde(rename = "delegated")]
    LegacyDelegated,
    NeedsPlanningReview,
    PendingAgentReview,
    FailedPendingReview,
    /// Spec I1 — the automated failure lane is DONE with this task (budget
    /// exhausted, depth cap, dedup guard, or its decision was rejected) and a
    /// human verdict is the only path forward. `failed_pending_review` belongs
    /// to the automated lane exclusively; this state is the user's turn.
    AwaitingUserReview,
    PendingUserReview,
    /// WS5 — a correctly-authored `external_read` task that passed WS3 preflight
    /// and is waiting for an explicit user/root grant. NOT a failure, NOT under
    /// review, NOT executing: a held materialization state. Granting resumes the
    /// task (→ Queued); denial terminates it cleanly (→ Cancelled).
    BlockedPendingExternalReadGrant,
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
    pub(crate) at: String,
    pub(crate) from: TaskStatus,
    pub(crate) to: TaskStatus,
    pub(crate) by: Option<String>,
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
    /// Backend-owned id of the originating chat assistant (host) message. Set at
    /// task creation for chat-launched agentic/code tasks so task-bound
    /// tool/permission events correlate to the right chat bubble without any
    /// client-side inference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_message_id: Option<String>,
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
    current_attempts: HashMap<String, TaskAttempt>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateTaskRequest {
    description: String,
    status: Option<TaskStatus>,
    source: Option<String>,
    priority: Option<String>,
    /// Host assistant message id assigned by chat at launch (agentic/code mode).
    host_message_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskArchiveResult {
    task_id: String,
    archive_path: String,
    archived: bool,
}

fn is_pulse_origin_task(task: &TaskBoardTask) -> bool {
    task.source == "pulse" || task.task_type.as_deref() == Some("pulse")
}

fn is_pulse_finalizing_status(status: &TaskStatus) -> bool {
    matches!(
        status,
        TaskStatus::Completed
            | TaskStatus::PendingUserReview
            | TaskStatus::Cancelled
            | TaskStatus::Failed
            | TaskStatus::FailedPendingReview
    )
}

fn maybe_finalize_pulse_task_run(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    task: &TaskBoardTask,
) -> CommandResult<()> {
    if is_pulse_origin_task(task) && is_pulse_finalizing_status(&task.status) {
        pulse::finalize_task_run(app, paths, &task.task_id)?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn should_finalize_pulse_task_run_for_test(task: &TaskBoardTask) -> bool {
    is_pulse_origin_task(task) && is_pulse_finalizing_status(&task.status)
}

fn now() -> String {
    Local::now().to_rfc3339()
}

fn archive_path(paths: &CodeDwellerPaths, task_id: &str) -> std::path::PathBuf {
    paths.tasks.join("archive").join(format!("{task_id}.json"))
}

fn can_archive_task_status(status: &TaskStatus) -> bool {
    // Every status must offer either cancel or archive. Live/queued work is
    // cancelable instead; everything else — terminal, review, triage, and
    // blocked states — must remain archivable so no card is ever stuck.
    !matches!(
        status,
        TaskStatus::Queued | TaskStatus::Active
    )
}

fn observations_path(paths: &CodeDwellerPaths, task_id: &str) -> std::path::PathBuf {
    paths
        .tasks
        .join("observations")
        .join(format!("{task_id}.jsonl"))
}

pub(crate) fn read_observations(
    paths: &CodeDwellerPaths,
    task_id: &str,
) -> CommandResult<Vec<Value>> {
    read_observations_raw(paths, task_id).map(|observations| {
        observations
            .into_iter()
            .map(compact_observation_for_renderer)
            .collect()
    })
}

pub(crate) fn read_observations_raw(
    paths: &CodeDwellerPaths,
    task_id: &str,
) -> CommandResult<Vec<Value>> {
    read_observations_with_skips(paths, task_id).map(|(observations, _)| observations)
}

/// A5 (evidence-pipeline spec): observation logs are append-only JSONL that a
/// crash can leave with a torn final line. A corrupt line must never make
/// evidence derivation fail permanently — skip it, count it, and let the
/// verifier surface the count as an observation.
pub(crate) fn read_observations_with_skips(
    paths: &CodeDwellerPaths,
    task_id: &str,
) -> CommandResult<(Vec<Value>, usize)> {
    let path = observations_path(paths, task_id);
    if !path.exists() {
        return Ok((Vec::new(), 0));
    }
    let body = fs::read_to_string(&path).map_err(|error| {
        CommandError::TaskBoardFailed(format!("read {}: {error}", path.display()))
    })?;
    let mut observations = Vec::new();
    let mut skipped = 0usize;
    for (index, line) in body.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_str::<Value>(trimmed) {
            Ok(value) => observations.push(value),
            Err(error) => {
                skipped += 1;
                eprintln!(
                    "[TaskObservations] skipping unparseable line {} in {}: {error}",
                    index + 1,
                    path.display()
                );
            }
        }
    }
    Ok((observations, skipped))
}

fn compact_observation_for_renderer(mut observation: Value) -> Value {
    let Some(object) = observation.as_object_mut() else {
        return observation;
    };
    if object.contains_key("output") {
        let output = object.remove("output").unwrap_or(Value::Null);
        let (summary, chars, truncated) = compact_observation_value(&output);
        object
            .entry("outputSummary".to_string())
            .or_insert(json!(summary));
        let mut size = object
            .remove("size")
            .and_then(|value| value.as_object().cloned())
            .unwrap_or_default();
        size.entry("outputChars".to_string())
            .or_insert(json!(chars));
        size.entry("outputTruncated".to_string())
            .or_insert(json!(truncated));
        object.insert("size".to_string(), Value::Object(size));
        object
            .entry("rawDetailRef".to_string())
            .or_insert(Value::Null);
    }
    if object.contains_key("stdout") || object.contains_key("stderr") {
        let stdout = object
            .remove("stdout")
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_default();
        let stderr = object
            .remove("stderr")
            .and_then(|value| value.as_str().map(str::to_string))
            .unwrap_or_default();
        let (stdout_summary, stdout_chars, stdout_truncated) = cap_observation_text(&stdout);
        let (stderr_summary, stderr_chars, stderr_truncated) = cap_observation_text(&stderr);
        object
            .entry("stdoutSummary".to_string())
            .or_insert(json!(stdout_summary));
        object
            .entry("stderrSummary".to_string())
            .or_insert(json!(stderr_summary));
        let mut size = object
            .remove("size")
            .and_then(|value| value.as_object().cloned())
            .unwrap_or_default();
        size.entry("stdoutChars".to_string())
            .or_insert(json!(stdout_chars));
        size.entry("stderrChars".to_string())
            .or_insert(json!(stderr_chars));
        size.entry("stdoutTruncated".to_string())
            .or_insert(json!(stdout_truncated));
        size.entry("stderrTruncated".to_string())
            .or_insert(json!(stderr_truncated));
        object.insert("size".to_string(), Value::Object(size));
        object
            .entry("rawDetailRef".to_string())
            .or_insert(Value::Null);
    }
    observation
}

fn compact_observation_value(value: &Value) -> (String, usize, bool) {
    match value {
        Value::String(text) => cap_observation_text(text),
        Value::Object(map) => {
            for key in [
                "summary",
                "instruction",
                "useTool",
                "content",
                "stdout",
                "stderr",
            ] {
                if let Some(text) = map.get(key).and_then(Value::as_str) {
                    return cap_observation_text(text);
                }
            }
            cap_observation_text(&value.to_string())
        }
        _ => cap_observation_text(&value.to_string()),
    }
}

fn cap_observation_text(value: &str) -> (String, usize, bool) {
    const MAX_OBSERVATION_TEXT_CHARS: usize = 1200;
    let char_count = value.chars().count();
    if char_count <= MAX_OBSERVATION_TEXT_CHARS {
        return (value.to_string(), char_count, false);
    }
    let head = value
        .chars()
        .take(MAX_OBSERVATION_TEXT_CHARS)
        .collect::<String>();
    (format!("{head}...[truncated]"), char_count, true)
}

#[cfg(test)]
mod observation_tests {
    use super::*;

    #[test]
    fn renderer_observation_read_compacts_legacy_raw_tool_output() {
        let raw = "legacy output ".repeat(2_000);
        let compacted = compact_observation_for_renderer(json!({
            "type": "tool_executed",
            "toolName": "read_file",
            "output": { "content": raw.clone() },
        }));

        assert!(compacted.get("output").is_none());
        assert!(compacted["outputSummary"].as_str().unwrap().len() < raw.len());
        assert_eq!(compacted["size"]["outputTruncated"], true);
        assert_eq!(compacted["rawDetailRef"], Value::Null);
    }

    #[test]
    fn renderer_observation_read_compacts_legacy_command_output() {
        let stdout = "stdout ".repeat(2_000);
        let compacted = compact_observation_for_renderer(json!({
            "type": "commandRan",
            "command": "cargo test",
            "stdout": stdout.clone(),
            "stderr": "",
        }));

        assert!(compacted.get("stdout").is_none());
        assert!(compacted["stdoutSummary"].as_str().unwrap().len() < stdout.len());
        assert_eq!(compacted["size"]["stdoutTruncated"], true);
    }
}

pub fn append_observation(
    paths: &CodeDwellerPaths,
    task_id: &str,
    observation: &Value,
) -> CommandResult<()> {
    let dir = paths.tasks.join("observations");
    fs::create_dir_all(&dir).map_err(|error| {
        CommandError::TaskBoardFailed(format!("create observations dir: {error}"))
    })?;
    let path = dir.join(format!("{task_id}.jsonl"));
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|error| {
            CommandError::TaskBoardFailed(format!("open {}: {error}", path.display()))
        })?;
    let line = serde_json::to_string(observation)
        .map_err(|error| CommandError::SerializationFailed(error.to_string()))?;
    use std::io::Write;
    writeln!(file, "{line}").map_err(|error| {
        CommandError::TaskBoardFailed(format!("write {}: {error}", path.display()))
    })?;
    Ok(())
}

pub(crate) fn read_tasks(paths: &CodeDwellerPaths) -> CommandResult<Vec<TaskBoardTask>> {
    TaskBoardStore::open(paths)?.list_tasks()
}

pub(crate) fn task_validation_root(
    _paths: &CodeDwellerPaths,
    task: &TaskBoardTask,
) -> CommandResult<PathBuf> {
    let configured = task
        .agentic
        .as_ref()
        .and_then(|metadata| metadata.workspace_root.as_deref())
        .filter(|root| !root.trim().is_empty())
        .ok_or_else(|| CommandError::TaskBoardFailed(format!(
            "completed task {} has no persisted workspace root",
            task.task_id
        )))?;
    let root = PathBuf::from(configured);
    if !root.is_absolute() {
        return Err(CommandError::TaskBoardFailed(format!(
            "completed task {} has a relative workspace root",
            task.task_id
        )));
    }
    let canonical = root.canonicalize().map_err(|error| CommandError::TaskBoardFailed(format!(
        "completed task {} has an inaccessible workspace root: {error}",
        task.task_id
    )))?;
    if !canonical.is_dir() {
        return Err(CommandError::TaskBoardFailed(format!(
            "completed task {} workspace root is not a directory",
            task.task_id
        )));
    }
    if canonical.to_string_lossy() != configured {
        return Err(CommandError::TaskBoardFailed(format!(
            "completed task {} workspace root is not canonical",
            task.task_id
        )));
    }
    Ok(canonical)
}

pub(crate) fn ensure_newly_completed_tasks_validated(
    paths: &CodeDwellerPaths,
    before: &[TaskBoardTask],
    after: &[TaskBoardTask],
) -> CommandResult<()> {
    let mut completed_before = HashMap::<String, usize>::new();
    for task in before.iter().filter(|task| task.status == TaskStatus::Completed) {
        *completed_before.entry(task.task_id.clone()).or_default() += 1;
    }
    let mut completed_after = HashMap::<String, usize>::new();
    for task in after.iter().filter(|task| task.status == TaskStatus::Completed) {
        *completed_after.entry(task.task_id.clone()).or_default() += 1;
    }
    let newly_completed = completed_after
        .iter()
        .filter(|(task_id, count)| {
            **count > completed_before.get(*task_id).copied().unwrap_or(0)
        })
        .map(|(task_id, _)| task_id.as_str())
        .collect::<std::collections::HashSet<_>>();
    let mut validated_workspaces = std::collections::HashSet::new();
    // Only workflow tasks (agentic metadata) carry a persisted workspace root
    // and mandatory validation; plain board/pulse tasks have no workspace to
    // validate and must not be blocked from completing.
    for task in after.iter().filter(|task| {
        task.status == TaskStatus::Completed
            && task.agentic.is_some()
            && newly_completed.contains(task.task_id.as_str())
    }) {
        let root = task_validation_root(paths, task)?;
        let workspace = crate::tool_loop::project_root_id(&root);
        if validated_workspaces.insert(workspace) {
            crate::tool_loop::ensure_mandatory_validation_current(paths, &root)
                .map_err(|error| CommandError::TaskBoardFailed(error.to_string()))?;
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn write_tasks(paths: &CodeDwellerPaths, tasks: &[TaskBoardTask]) -> CommandResult<()> {
    let next = tasks.to_vec();
    mutate_tasks(paths, move |current| {
        *current = next;
        Ok(())
    })
}

pub(crate) fn mutate_tasks<R>(
    paths: &CodeDwellerPaths,
    mutate: impl FnOnce(&mut Vec<TaskBoardTask>) -> CommandResult<R>,
) -> CommandResult<R> {
    TaskBoardStore::open(paths)?.mutate_tasks(|tasks| {
        let mut legacy_before = std::collections::HashMap::<String, usize>::new();
        for task in tasks.iter() {
            if task.status == TaskStatus::LegacyDelegated {
                *legacy_before.entry(task.task_id.clone()).or_default() += 1;
            }
        }
        let result = mutate(tasks)?;
        let mut legacy_after = std::collections::HashMap::<String, usize>::new();
        for task in tasks.iter().filter(|task| task.status == TaskStatus::LegacyDelegated) {
            *legacy_after.entry(task.task_id.clone()).or_default() += 1;
        }
        if let Some(task) = tasks.iter().find(|task| {
            task.status == TaskStatus::LegacyDelegated
                && legacy_after.get(&task.task_id).copied().unwrap_or(0)
                    > legacy_before.get(&task.task_id).copied().unwrap_or(0)
        }) {
            return Err(CommandError::LegacyDelegatedUnsupported(format!(
                "production task mutation attempted to persist legacy delegated status for {}",
                task.task_id
            )));
        }
        Ok(result)
    })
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
    finalize_open_pulse_runs(app, paths);
    emit_task_event(app, paths, ExecutionEventType::TaskBoardUpdated, json!({}))
}

/// Pulse-run finalization sweep at the board-emit choke point. Every finishing
/// transition path emits a board update, so finalization no longer depends on
/// which of the ~15 paths a pulse-origin task happened to take.
/// `pulse::finalize_task_run` is idempotent (no-op without an open run), and the
/// sweep is best-effort: pulse bookkeeping must never fail a board emit.
fn finalize_open_pulse_runs(app: &AppHandle, paths: &CodeDwellerPaths) {
    let open = pulse::open_task_run_ids(paths);
    if open.is_empty() {
        return;
    }
    let Ok(tasks) = read_tasks(paths) else {
        return;
    };
    for task_id in open {
        let finalizing = tasks
            .iter()
            .find(|task| task.task_id == task_id)
            .is_some_and(|task| {
                is_pulse_origin_task(task) && is_pulse_finalizing_status(&task.status)
            });
        if finalizing {
            let _ = pulse::finalize_task_run(app, paths, &task_id);
        }
    }
}

pub(crate) fn try_recompute_phases(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    task: &TaskBoardTask,
) {
    if let Some(agentic) = &task.agentic {
        if let Some(parent_id) = &agentic.parent_task_id {
            run_parent_phase_maintenance(app, paths, parent_id);
        }
    }
}

/// Recompute the parent's phase registry and, when every phase and child is
/// complete, start final synthesis. Phase transitions to `Active` on empty
/// phases trigger dynamic population (inside `recompute_and_persist_phases`).
pub(crate) fn run_parent_phase_maintenance(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    parent_id: &str,
) {
    if let Err(error) = crate::sub_agents::recompute_and_persist_phases(app, paths, parent_id) {
        let _ = emit_task_event(
            app,
            paths,
            ExecutionEventType::ErrorOccurred,
            json!({
                "module": "taskBoard",
                "code": "PHASE_RECOMPUTE_FAILED",
                "taskId": parent_id,
                "message": format!("{error:?}"),
            }),
        );
        return;
    }
    match read_tasks(paths) {
        Ok(tasks) if crate::sub_agents::parent_ready_for_synthesis(&tasks, parent_id).is_ok() => {
            crate::agentic_runtime::start_final_synthesis(app.clone(), parent_id.to_string());
        }
        Ok(_) => {}
        Err(error) => {
            let _ = emit_task_event(
                app,
                paths,
                ExecutionEventType::ErrorOccurred,
                json!({
                    "module": "taskBoard",
                    "code": "PARENT_READINESS_READ_FAILED",
                    "taskId": parent_id,
                    "message": format!("{error:?}"),
                }),
            );
        }
    }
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

pub(crate) fn initial_intake_status_for_source(source: &str) -> TaskIntakeStatus {
    if source == "user-direct" {
        TaskIntakeStatus::Needed
    } else {
        TaskIntakeStatus::NotRequired
    }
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
    let store = TaskBoardStore::open(paths.inner())?;
    let mut tasks = store.list_tasks()?;
    for task in &mut tasks {
        let Some(registry) = task.phase_registry.as_mut() else {
            continue;
        };
        for row in store.load_workflow(&task.task_id)? {
            let Some(phase) = registry.get_mut(&row.phase_id) else {
                continue;
            };
            phase.description = row.description;
            phase.depends_on = row.depends_on;
            phase.state = serde_json::from_value(serde_json::Value::String(row.state))
                .map_err(|error| {
                    CommandError::TaskBoardFailed(format!(
                        "parse workflow phase state for {}: {error}",
                        phase.id
                    ))
                })?;
        }
    }
    let bindings = binding_snapshot(&state.bindings.lock().unwrap());
    let mut current_attempts = HashMap::new();
    for task in &tasks {
        if let Some(attempt) = store.latest_attempt_for_task(&task.task_id)? {
            current_attempts.insert(task.task_id.clone(), attempt);
        }
    }
    Ok(TaskBoardSnapshot {
        tasks,
        bindings,
        current_attempts,
    })
}

#[tauri::command]
pub fn task_board_get_observations(
    paths: State<'_, CodeDwellerPaths>,
    task_id: String,
) -> CommandResult<Vec<Value>> {
    read_observations(&paths, &task_id)
}

fn ensure_user_direct_subagent_preflight(source: &str, available: bool) -> CommandResult<()> {
    if source == "user-direct" && !available {
        return Err(CommandError::SubagentExecutionUnavailable(
            crate::inference::SUBAGENT_EXECUTION_UNAVAILABLE_USER_DIRECT_MESSAGE.to_string(),
        ));
    }
    Ok(())
}

fn ensure_fresh_task_status_supported(status: TaskStatus) -> CommandResult<TaskStatus> {
    if status == TaskStatus::LegacyDelegated {
        return Err(CommandError::LegacyDelegatedUnsupported(
            "fresh task creation cannot persist the legacy delegated status; use interrupted for recovered work"
                .to_string(),
        ));
    }
    Ok(status)
}

#[tauri::command]
pub fn task_board_create_task(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    request: CreateTaskRequest,
) -> CommandResult<TaskBoardTask> {
    let source = request
        .source
        .clone()
        .unwrap_or_else(|| "user-direct".to_string());
    // Authoritative pre-write gate for user-direct: require sub-agent execution
    // availability (role both OR complete separate subagent model+route). Reject
    // with the exact typed failure before any authoritative store mutation so no stranded
    // task record is left behind. Role "both" remains eligible.
    if source == "user-direct" {
        let sidecar = app.state::<crate::sidecar::LlamaSidecarState>();
        let inference = app.state::<crate::inference::InferenceState>();
        let status = crate::inference::inference_status_snapshot(&sidecar, &inference);
        ensure_user_direct_subagent_preflight(
            &source,
            crate::inference::is_subagent_execution_available(&status),
        )?;
    }
    let stamp = Local::now().format("%Y%m%d%H%M%S%3f").to_string();
    let task_id = format!("task-{stamp}");
    let status = ensure_fresh_task_status_supported(request.status.unwrap_or(TaskStatus::Queued))?;
    if status == TaskStatus::Completed {
        return Err(CommandError::TaskBoardFailed(
            "direct completed-task creation requires a persisted task workspace root".to_string(),
        ));
    }
    // Direct board adds go through TASK_BOARD_AGENT intake triage before they
    // are executor-eligible — never run under-specified work with default
    // criteria (Electron parity: source 'user-direct' ⇒ intakeStatus 'needed').
    let intake_status = initial_intake_status_for_source(&source);
    let task = TaskBoardTask {
        id: task_id.clone(),
        task_id: task_id.clone(),
        description: request.description.trim().to_string(),
        status: status.clone(),
        created: now(),
        source,
        host_message_id: request.host_message_id,
        locked_at: None,
        assigned_agent: None,
        priority: request.priority,
        error: None,
        task_type: None,
        intake_status: Some(intake_status),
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
    TaskBoardStore::open(paths.inner())?.create_task(&task)?;
    emit_task_event(
        &app,
        &paths,
        ExecutionEventType::TaskQueued,
        json!({ "taskId": task_id }),
    )?;
    emit_board_updated(&app, &paths)?;
    // Executor ignition (Electron parity: the executor subscribed to
    // taskQueued). Queued work starts when eligible instead of stranding.
    crate::task_executor::wake_from_app(
        &app,
        crate::task_executor::QueueWakeTrigger::TaskQueued,
        "task created",
    );
    // Intake triage for direct board adds (no-op when nothing is pending).
    crate::task_intake::start_intake_sweep(&app);
    Ok(task)
}

#[tauri::command]
pub fn task_board_start_task(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    task_id: String,
) -> CommandResult<TaskBoardTask> {
    let task = read_tasks(&paths)?
        .into_iter()
        .find(|candidate| candidate.task_id == task_id)
        .ok_or_else(|| CommandError::TaskBoardFailed(format!("task not found: {task_id}")))?;
    if task.status != TaskStatus::Queued
        || task.activation_policy.as_ref() != Some(&ActivationPolicy::Manual)
    {
        return Err(CommandError::TaskBoardFailed(
            "only queued manual-activation tasks can be started".to_string(),
        ));
    }
    crate::task_executor::wake_task_from_app(
        &app,
        crate::task_executor::QueueWakeTrigger::UserStart,
        "user started task",
        task_id,
    );
    Ok(task)
}

/// Terminal board statuses that must never leave a live agent↔task binding.
fn is_binding_releasing_status(status: &TaskStatus) -> bool {
    matches!(
        status,
        TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Cancelled
    )
}

#[tauri::command]
pub fn task_board_set_status(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    board_state: State<'_, TaskBoardState>,
    task_id: String,
    status: TaskStatus,
    by: Option<String>,
) -> CommandResult<TaskBoardTask> {
    // `board_state` is required so the command always has the binding registry;
    // the shared inner also resolves state from the app handle for non-command
    // callers (messaging bridge) that already hold an AppHandle.
    let _ = board_state.inner();
    set_task_status_inner(&app, &paths, &task_id, status, by)
}

#[tauri::command]
pub fn task_board_cancel(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, TaskBoardState>,
    task_id: String,
    scope: TaskCancellationScope,
    reason: Option<String>,
) -> CommandResult<CancelledTaskSet> {
    let reason = reason
        .as_deref()
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
        .unwrap_or("Cancelled by user");
    let store = TaskBoardStore::open(paths.inner())?;
    let cancelled = store.cancel_task_set(&task_id, scope, reason)?;
    for request_id in &cancelled.request_ids {
        crate::inference::inference_cancel_from_app(&app, request_id);
    }
    // Orchestration-split visibility: cancelling board work cannot reach a
    // chat-lane tool loop (taskId: null). If one is live right now, say so —
    // the audited session cancelled the parent while an unbound run kept
    // editing the repository for another half hour, invisibly.
    if let Some(inference) = app.try_state::<crate::inference::InferenceState>() {
        let unbound = crate::inference::active_unbound_chat_requests(inference.inner());
        if !unbound.is_empty() {
            let _ = emit_task_event(
                &app,
                paths.inner(),
                ExecutionEventType::PlanSurface,
                json!({
                    "kind": "unbound_run_survives_cancellation",
                    "taskId": task_id,
                    "activeChatRequests": unbound,
                    "message": "Task cancellation does not stop the live chat-lane run. Use the chat Stop control to halt it.",
                }),
            );
        }
    }
    for cancelled_task_id in &cancelled.task_ids {
        let _ = release_task_binding_inner(
            &app,
            paths.inner(),
            state.inner(),
            cancelled_task_id,
        );
        emit_task_event(
            &app,
            paths.inner(),
            ExecutionEventType::TaskCancelled,
            json!({
                "taskId": cancelled_task_id,
                "rootTaskId": task_id,
                "reason": reason,
            }),
        )?;
    }
    emit_board_updated(&app, paths.inner())?;
    Ok(cancelled)
}

#[tauri::command]
pub fn task_board_retry_interrupted(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    task_id: String,
) -> CommandResult<TaskBoardTask> {
    let task = TaskBoardStore::open(paths.inner())?
        .retry_interrupted_task(&task_id)?
        .ok_or_else(|| CommandError::TaskBoardFailed(format!("task not found: {task_id}")))?;
    emit_board_updated(&app, paths.inner())?;
    crate::task_executor::wake_task_from_app(
        &app,
        crate::task_executor::QueueWakeTrigger::TaskStateChanged,
        "user retried interrupted task",
        task_id,
    );
    Ok(task)
}

#[tauri::command]
pub fn task_board_submit_interrupted_result(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    task_id: String,
    summary: String,
) -> CommandResult<TaskBoardTask> {
    if summary.trim().is_empty() {
        return Err(CommandError::TaskBoardFailed(
            "a recovered result summary is required".to_string(),
        ));
    }
    let task = TaskBoardStore::open(paths.inner())?
        .submit_interrupted_result(&task_id, &summary)?
        .ok_or_else(|| CommandError::TaskBoardFailed(format!("task not found: {task_id}")))?;
    emit_board_updated(&app, paths.inner())?;
    crate::reviewer_lane::start_reviewer_for_task(&app, &task_id);
    Ok(task)
}

/// Shared status-set path for the board command and every non-command surface
/// (messaging bridge, future callers): one transition helper, phase recompute,
/// events, and the pulse-finalization sweep via `emit_board_updated`.
/// Terminal statuses (completed / failed / cancelled) defensively release any
/// stale agent↔task binding via the canonical dissolution path.
pub(crate) fn set_task_status_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    task_id: &str,
    status: TaskStatus,
    by: Option<String>,
) -> CommandResult<TaskBoardTask> {
    let (next, resumed) = mutate_tasks(paths, |tasks| {
        let index = tasks
            .iter()
            .position(|candidate| candidate.task_id == task_id)
            .ok_or_else(|| CommandError::TaskBoardFailed(format!("task not found: {task_id}")))?;
        transition_task_status(&mut tasks[index], status.clone(), by);
        let resumed = if status == TaskStatus::Completed {
            crate::reviewer_lane::resume_tasks_waiting_on_prerequisite(tasks, task_id)?
        } else {
            Vec::new()
        };
        Ok((tasks[index].clone(), resumed))
    })?;
    if is_binding_releasing_status(&status) {
        // Idempotent: already-unbound tasks are a no-op.
        if let Some(board_state) = app.try_state::<TaskBoardState>() {
            let _ = release_task_binding_inner(app, paths, board_state.inner(), task_id)?;
        }
    }
    try_recompute_phases(app, paths, &next);
    emit_task_event(
        app,
        paths,
        ExecutionEventType::TaskStateChanged,
        json!({ "taskId": task_id, "status": status }),
    )?;
    for resumed_task_id in resumed {
        emit_task_event(
            app,
            paths,
            ExecutionEventType::TaskResumedAfterPrerequisite,
            json!({
                "taskId": resumed_task_id,
                "prerequisiteTaskId": task_id,
            }),
        )?;
    }
    emit_board_updated(app, paths)?;
    Ok(next)
}

/// Spec §9.7 — one call reporting several plan-task transitions. Every
/// transition is validated against the live board first; if any is invalid the
/// batch commits nothing and the rejected entries are returned. Valid batches
/// mutate atomically in one store transaction (the store's completion-
/// validation gate still applies), then events/bindings/recompute run per task.
pub(crate) fn apply_plan_transition_batch(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    transitions: &[(String, TaskStatus, Option<String>)],
) -> CommandResult<serde_json::Value> {
    let tasks = read_tasks(paths)?;
    let mut rejected = Vec::new();
    for (index, (task_id, to, _reason)) in transitions.iter().enumerate() {
        match tasks.iter().find(|task| &task.task_id == task_id) {
            None => rejected.push(json!({
                "index": index,
                "taskId": task_id,
                "code": "task_not_found",
            })),
            Some(task) if task.status == *to => rejected.push(json!({
                "index": index,
                "taskId": task_id,
                "code": "already_in_state",
                "status": to,
            })),
            Some(_) => {}
        }
    }
    if !rejected.is_empty() {
        return Ok(json!({ "committed": false, "rejected": rejected }));
    }
    mutate_tasks(paths, |tasks| {
        for (task_id, to, reason) in transitions {
            let index = tasks
                .iter()
                .position(|candidate| &candidate.task_id == task_id)
                .ok_or_else(|| {
                    CommandError::TaskBoardFailed(format!("task not found: {task_id}"))
                })?;
            if let Some(reason) = reason.as_deref().filter(|reason| !reason.trim().is_empty()) {
                tasks[index].reviewer_notes = Some(reason.to_string());
            }
            transition_task_status(&mut tasks[index], to.clone(), Some("plan_batch".to_string()));
        }
        Ok(())
    })?;
    for (task_id, to, _reason) in transitions {
        if is_binding_releasing_status(to) {
            if let Some(board_state) = app.try_state::<TaskBoardState>() {
                let _ = release_task_binding_inner(app, paths, board_state.inner(), task_id)?;
            }
        }
        if let Some(task) = read_tasks(paths)?
            .into_iter()
            .find(|task| &task.task_id == task_id)
        {
            try_recompute_phases(app, paths, &task);
        }
        emit_task_event(
            app,
            paths,
            ExecutionEventType::TaskStateChanged,
            json!({ "taskId": task_id, "status": to, "via": "plan_transitions_batch" }),
        )?;
    }
    emit_board_updated(app, paths)?;
    Ok(json!({ "committed": true, "applied": transitions.len(), "rejected": [] }))
}

#[tauri::command]
pub fn task_board_verify_task(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    board_state: State<'_, TaskBoardState>,
    task_id: String,
) -> CommandResult<TaskBoardTask> {
    task_board_set_status(
        app,
        paths,
        board_state,
        task_id,
        TaskStatus::Completed,
        Some("user-verified".to_string()),
    )
}

/// Apply a user/agent rejection to a task record. Pending-review work is
/// requeued for rework with history and notes preserved (Electron parity:
/// "Rejected task returns to queued with all history preserved"); any other
/// state keeps the legacy cancel semantics. Pure mutation — unit-testable.
pub(crate) fn apply_user_rejection(task: &mut TaskBoardTask, reason: &str) -> TaskStatus {
    let reason = reason.trim();
    let effective_reason = if reason.is_empty() {
        "Rejected from task card".to_string()
    } else {
        reason.to_string()
    };
    task.rejection_history.push(TaskRejection {
        rejected_at: now(),
        rejected_by: "user".to_string(),
        reason: effective_reason.clone(),
        summary_at_rejection: task.agent_summary.clone().unwrap_or_default(),
    });
    task.reviewer_notes = Some(effective_reason.clone());
    let rework = matches!(
        task.status,
        TaskStatus::PendingUserReview | TaskStatus::PendingAgentReview
    );
    if rework {
        task.context_injections.push(format!(
            "Previous attempt was rejected. Reason: {effective_reason}"
        ));
        task.has_unread_activity = Some(true);
        task.error = None;
        task.locked_at = None;
        task.activation_policy = Some(ActivationPolicy::ResumeWhenFree);
        transition_task_status(task, TaskStatus::Queued, Some("user".to_string()));
        TaskStatus::Queued
    } else {
        task.error = Some(effective_reason);
        transition_task_status(
            task,
            TaskStatus::Cancelled,
            Some("user-rejected".to_string()),
        );
        TaskStatus::Cancelled
    }
}

#[tauri::command]
pub fn task_board_reject_task(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    board_state: State<'_, TaskBoardState>,
    task_id: String,
    reason: String,
) -> CommandResult<TaskBoardTask> {
    let _ = board_state.inner();
    reject_task_inner(&app, &paths, &task_id, &reason)
}

/// Shared rejection path for the board command and the messaging bridge: the
/// same rework-vs-cancel semantics, rejection history, phase recompute, events,
/// and wake regardless of which surface the rejection arrived through.
pub(crate) fn reject_task_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    task_id: &str,
    reason: &str,
) -> CommandResult<TaskBoardTask> {
    let (from, outcome, next) = mutate_tasks(paths, |tasks| {
        let task = tasks
            .iter_mut()
            .find(|candidate| candidate.task_id == task_id)
            .ok_or_else(|| CommandError::TaskBoardFailed(format!("task not found: {task_id}")))?;
        let from = task.status.clone();
        let outcome = apply_user_rejection(task, reason);
        Ok((from, outcome, task.clone()))
    })?;
    if is_binding_releasing_status(&outcome) {
        if let Some(board_state) = app.try_state::<TaskBoardState>() {
            let _ = release_task_binding_inner(app, paths, board_state.inner(), task_id)?;
        }
    }
    try_recompute_phases(app, paths, &next);
    if outcome == TaskStatus::Queued {
        emit_task_event(
            app,
            paths,
            ExecutionEventType::UserRejectedTask,
            json!({ "taskId": task_id, "reason": reason }),
        )?;
        emit_task_event(
            app,
            paths,
            ExecutionEventType::TaskRequeuedForRework,
            json!({ "taskId": task_id, "previousState": from, "queuedReason": "rework" }),
        )?;
    } else {
        emit_task_event(
            app,
            paths,
            ExecutionEventType::TaskCancelled,
            json!({ "taskId": task_id }),
        )?;
    }
    emit_board_updated(app, paths)?;
    // Rework is immediately eligible again.
    crate::task_executor::wake_from_app(
        app,
        crate::task_executor::QueueWakeTrigger::TaskStateChanged,
        "task rejected",
    );
    Ok(next)
}

// ---------------------------------------------------------------------------
// WS5 — external_read held-grant resume / denial
//
// A task held at `blocked_pending_external_read_grant` is well-formed and waiting
// (it passed WS3 preflight). The user's decision moves it off the held state:
//   - grant → resume EXACTLY where it stopped: transition to Queued so the pump
//     spawns it next wake. No planner rerun, no preflight rerun, no task
//     recreation — the materialized record already exists.
//   - deny → terminate cleanly: transition to Cancelled (a clean blocked/denied
//     terminal). NEVER FailedPendingReview, no reviewer, no retry. The planner
//     was correct; the user simply denied access.
// ---------------------------------------------------------------------------

/// Pure mutation: resume a held external_read task. Errors if the task is not in
/// the held state, so a stray grant can never disturb an executing/queued task.
pub(crate) fn apply_external_read_grant(task: &mut TaskBoardTask) -> CommandResult<()> {
    if task.status != TaskStatus::BlockedPendingExternalReadGrant {
        return Err(CommandError::TaskBoardFailed(format!(
            "task {} is not awaiting an external-read grant (status: {:?})",
            task.task_id, task.status
        )));
    }
    task.error = None;
    task.activation_policy = Some(ActivationPolicy::ResumeWhenFree);
    if let Some(metadata) = task.agentic.as_mut() {
        metadata.blocked_reason = None;
        metadata.blocked_since = None;
        metadata.blocked_pump_count = None;
        metadata.stalled = None;
    }
    transition_task_status(
        task,
        TaskStatus::Queued,
        Some("external-read-grant".to_string()),
    );
    Ok(())
}

/// Pure mutation: deny a held external_read task into a clean terminal state.
/// Errors if the task is not in the held state.
pub(crate) fn apply_external_read_denial(
    task: &mut TaskBoardTask,
    reason: &str,
) -> CommandResult<()> {
    if task.status != TaskStatus::BlockedPendingExternalReadGrant {
        return Err(CommandError::TaskBoardFailed(format!(
            "task {} is not awaiting an external-read grant (status: {:?})",
            task.task_id, task.status
        )));
    }
    let reason = reason.trim();
    let effective = if reason.is_empty() {
        "External-read access denied by user".to_string()
    } else {
        reason.to_string()
    };
    task.error = Some(effective);
    if let Some(metadata) = task.agentic.as_mut() {
        metadata.blocked_reason = Some("external_read_grant_denied".to_string());
    }
    transition_task_status(
        task,
        TaskStatus::Cancelled,
        Some("external-read-denied".to_string()),
    );
    Ok(())
}

#[tauri::command]
pub fn task_board_grant_external_read(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    grants: State<'_, crate::external_read_grants::GrantRegistry>,
    task_id: String,
) -> CommandResult<TaskBoardTask> {
    let (next, roots) = mutate_tasks(paths.inner(), |tasks| {
        let task = tasks
            .iter_mut()
            .find(|candidate| candidate.task_id == task_id)
            .ok_or_else(|| CommandError::TaskBoardFailed(format!("task not found: {task_id}")))?;
        let roots = task
            .agentic
            .as_ref()
            .map(|metadata| metadata.external_read_requests.clone())
            .unwrap_or_default();
        apply_external_read_grant(task)?;
        Ok((task.clone(), roots))
    })?;
    for root in &roots {
        grants.record_grant(&task_id, root);
    }
    emit_task_event(
        &app,
        &paths,
        ExecutionEventType::TaskStateChanged,
        json!({ "taskId": task_id, "status": TaskStatus::Queued }),
    )?;
    emit_board_updated(&app, &paths)?;
    // Resume: the now-queued task is immediately eligible to spawn.
    crate::task_executor::wake_from_app(
        &app,
        crate::task_executor::QueueWakeTrigger::TaskQueued,
        "external-read grant approved",
    );
    Ok(next)
}

#[tauri::command]
pub fn task_board_deny_external_read(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    grants: State<'_, crate::external_read_grants::GrantRegistry>,
    task_id: String,
    reason: String,
) -> CommandResult<TaskBoardTask> {
    let (next, roots) = mutate_tasks(paths.inner(), |tasks| {
        let task = tasks
            .iter_mut()
            .find(|candidate| candidate.task_id == task_id)
            .ok_or_else(|| CommandError::TaskBoardFailed(format!("task not found: {task_id}")))?;
        let roots = task
            .agentic
            .as_ref()
            .map(|metadata| metadata.external_read_requests.clone())
            .unwrap_or_default();
        apply_external_read_denial(task, &reason)?;
        Ok((task.clone(), roots))
    })?;
    for root in &roots {
        grants.record_denial(&task_id, root);
    }
    emit_task_event(
        &app,
        &paths,
        ExecutionEventType::TaskCancelled,
        json!({ "taskId": task_id, "reason": "external_read_grant_denied" }),
    )?;
    emit_board_updated(&app, &paths)?;
    Ok(next)
}

/// Read-only audit surface for the external-read grant ledger (Spec §5.4:
/// grants must be "explicit and auditable"). Returns every recorded grant/denial
/// with its decision, timestamp, and whether the (task, root) is currently
/// approved this session. TaskStatus remains the authoritative execution state;
/// this command only exposes the ledger and never mutates it.
#[tauri::command]
pub fn task_board_external_read_grant_history(
    grants: State<'_, crate::external_read_grants::GrantRegistry>,
) -> CommandResult<Vec<crate::external_read_grants::ExternalReadGrantRecord>> {
    Ok(grants.history())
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

/// Reserve the one-agent/one-task binding in the in-memory registry only. No
/// task-record mutation, no event emission — pure state so the binding
/// invariants (one agent ⇒ one active task, one task ⇒ one active agent) are
/// directly unit-testable. Errors if either side is already held.
pub(crate) fn reserve_binding(
    state: &TaskBoardState,
    agent_id: &str,
    task_id: &str,
) -> CommandResult<()> {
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
    registry.task_to_agent.insert(task_id, agent_id);
    Ok(())
}

/// True when `task_id` currently holds an active binding to some agent.
pub(crate) fn task_bound(state: &TaskBoardState, task_id: &str) -> Option<String> {
    state
        .bindings
        .lock()
        .unwrap()
        .task_to_agent
        .get(task_id)
        .cloned()
}

/// Apply the binding activation to a task record in memory: stamp the agent and
/// lock time, and (only from `Queued`) transition to the activation status.
/// Pure — no IO, no events — so the activation transition is unit-testable.
pub(crate) fn activate_bound_task(
    task: &mut TaskBoardTask,
    agent_id: &str,
    activation: TaskStatus,
) {
    let agent_id = normalize_agent(agent_id);
    task.assigned_agent = Some(agent_id.clone());
    task.locked_at = Some(now());
    if task.status == TaskStatus::Queued {
        transition_task_status(task, activation, Some(agent_id));
    }
}

pub(crate) fn issue_binding_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &TaskBoardState,
    agent_id: &str,
    task_id: &str,
) -> CommandResult<BindingSnapshot> {
    issue_binding_with_activation(app, paths, state, agent_id, task_id, TaskStatus::Active)
}

fn issue_binding_with_activation(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &TaskBoardState,
    agent_id: &str,
    task_id: &str,
    activation: TaskStatus,
) -> CommandResult<BindingSnapshot> {
    let agent_id = normalize_agent(agent_id);
    let task_id = task_id.to_string();
    reserve_binding(state, &agent_id, &task_id)?;

    let activated_task = match mutate_tasks(paths, |tasks| {
        let task = tasks
            .iter_mut()
            .find(|candidate| candidate.task_id == task_id)
            .ok_or_else(|| CommandError::TaskBoardFailed(format!("task not found: {task_id}")))?;
        activate_bound_task(task, &agent_id, activation);
        Ok(task.clone())
    }) {
        Ok(task) => task,
        Err(error) => {
            let mut registry = state.bindings.lock().unwrap();
            registry.agent_to_task.remove(&agent_id);
            registry.task_to_agent.remove(&task_id);
            return Err(error);
        }
    };

    try_recompute_phases(app, paths, &activated_task);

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
    dissolve_binding_with_emitter(state, agent_id, |task_id, agent_id| {
        emit_task_event(
            app,
            paths,
            ExecutionEventType::LockReleased,
            json!({ "taskId": task_id, "agentId": agent_id }),
        )?;
        emit_board_updated(app, paths)
    })
}

fn dissolve_binding_with_emitter<F>(
    state: &TaskBoardState,
    agent_id: &str,
    mut emit_release: F,
) -> CommandResult<Option<String>>
where
    F: FnMut(&str, &str) -> CommandResult<()>,
{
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
        emit_release(task_id, &agent_id)?;
    }
    Ok(task_id)
}

fn release_task_binding_with_emitter<F>(
    state: &TaskBoardState,
    task_id: &str,
    emit_release: F,
) -> CommandResult<Option<String>>
where
    F: FnMut(&str, &str) -> CommandResult<()>,
{
    let Some(agent_id) = task_bound(state, task_id) else {
        return Ok(None);
    };
    let _ = dissolve_binding_with_emitter(state, &agent_id, emit_release)?;
    Ok(Some(agent_id))
}

/// Task-scoped dissolve: look up the agent bound to `task_id` and run the
/// canonical agent-scoped dissolution (both maps + `LockReleased`). Safe when
/// the task is already unbound (returns `Ok(None)`).
pub(crate) fn release_task_binding_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &TaskBoardState,
    task_id: &str,
) -> CommandResult<Option<String>> {
    release_task_binding_with_emitter(state, task_id, |task_id, agent_id| {
        emit_task_event(
            app,
            paths,
            ExecutionEventType::LockReleased,
            json!({ "taskId": task_id, "agentId": agent_id }),
        )?;
        emit_board_updated(app, paths)
    })
}

#[tauri::command]
pub fn task_board_remove_task(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    board_state: State<'_, TaskBoardState>,
    task_id: String,
) -> CommandResult<TaskArchiveResult> {
    let mut task = TaskBoardStore::open(paths.inner())?
        .get_task(&task_id)?
        .ok_or_else(|| CommandError::TaskBoardFailed(format!("task not found: {task_id}")))?;
    if !can_archive_task_status(&task.status) {
        return Err(CommandError::TaskBoardFailed(format!(
            "cannot remove active task: {task_id}"
        )));
    }
    let expected_status = task.status.clone();
    // Archiving must not leave a live inference run (worker or reviewer)
    // grinding against a task that is about to disappear — the audited
    // session burned a full reviewer run that only discovered the archive at
    // its final write. Cancel any in-flight attempt before the record goes.
    if let Ok(Some(attempt)) =
        TaskBoardStore::open(paths.inner()).and_then(|store| store.current_attempt_for_task(&task_id))
    {
        if let Some(request_id) = attempt.request_id.as_deref() {
            crate::inference::inference_cancel_from_app(&app, request_id);
        }
    }
    // Defensive: archiving a bound terminal task must leave no registry entry.
    let _ = release_task_binding_inner(&app, &paths, &board_state, &task_id)?;
    // Archiving a card that is mid-failure-triage or awaiting the user's
    // failure verdict IS the verdict: abandon. Stamp it so the archived record
    // and the event log carry a real decision instead of the task silently
    // vanishing with no outcome.
    if matches!(
        task.status,
        TaskStatus::FailedPendingReview | TaskStatus::AwaitingUserReview
    ) {
        let reason = "abandoned: archived from board by user".to_string();
        if task.error.is_none() {
            task.error = Some(reason.clone());
        }
        task.reviewer_notes = Some(reason.clone());
        transition_task_status(&mut task, TaskStatus::Failed, Some("user".to_string()));
        emit_task_event(
            &app,
            &paths,
            ExecutionEventType::SubtaskFailureDecision,
            json!({ "taskId": task_id, "actor": "user", "decision": "abandon", "reason": reason, "via": "archive" }),
        )?;
    }
    // Finalize any open pulse run while the record still exists on disk — after
    // the archive write removes it, the emit-time sweep can no longer see it and
    // the run would stay open forever.
    maybe_finalize_pulse_task_run(&app, &paths, &task)?;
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
    let parent_id = task
        .agentic
        .as_ref()
        .and_then(|metadata| metadata.parent_task_id.clone());
    let parent_on_board = match mutate_tasks(paths.inner(), |tasks| {
        let index = tasks
            .iter()
            .position(|candidate| candidate.task_id == task_id)
            .ok_or_else(|| {
                CommandError::TaskBoardFailed(format!("task not found: {task_id}"))
            })?;
        if tasks[index].status != expected_status {
            return Err(CommandError::TaskBoardFailed(format!(
                "task changed while it was being archived: {task_id}"
            )));
        }
        tasks.remove(index);
        let mut parent_on_board = false;
        if let Some(parent_id) = parent_id.as_deref() {
            if let Some(parent) = tasks
                .iter_mut()
                .find(|candidate| candidate.task_id == parent_id)
            {
                phase_roster_remove(parent, &task_id);
                parent_on_board = true;
            }
        }
        Ok(parent_on_board)
    }) {
        Ok(parent_on_board) => parent_on_board,
        Err(error) => {
            let _ = fs::remove_file(&archive_path);
            return Err(error);
        }
    };
    // Archiving a child whose parent was already archived/removed is a normal
    // cleanup action, not a phase event — recomputing against a missing parent
    // would surface a spurious PHASE_RECOMPUTE_FAILED for every archive click.
    if let Some(parent_id) = parent_id.as_deref().filter(|_| parent_on_board) {
        run_parent_phase_maintenance(&app, &paths, parent_id);
        crate::task_executor::wake_from_app(
            &app,
            crate::task_executor::QueueWakeTrigger::TaskStateChanged,
            "task archived",
        );
    }
    emit_board_updated(&app, &paths)?;
    Ok(TaskArchiveResult {
        task_id,
        archive_path: archive_path.to_string_lossy().to_string(),
        archived: archive_path.is_file(),
    })
}

// ---------------------------------------------------------------------------
// Agentic plan intake (Slice B)
// ---------------------------------------------------------------------------

/// Outcome of consuming a `PlanEnvelope` into durable task-board records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum IntakeOutcome {
    /// A valid plan was materialized into a parent + dynamic phases + subtasks.
    Created {
        parent_task_id: String,
        phase_ids: Vec<String>,
        subtask_ids: Vec<String>,
    },
    /// Semantic validation failed. A single non-executable
    /// `needs_planning_review` parent (zero subtasks) was written. No repair
    /// prompt fired, no synthesized fallback work created.
    NeedsPlanningReview {
        parent_task_id: String,
        validation_codes: Vec<String>,
    },
    /// The plan was valid but a source/output path could not be resolved
    /// against disk truth. No executable work is written — no worker hunts a
    /// fabricated path.
    Blocked { code: String, reason: String },
}

/// Approved write/read roots for path resolution. The project-root `the_cave`
/// artifact workspace and the source root. Reused by the resolver to keep
/// model-authored paths inside trusted boundaries.
pub(crate) fn approved_roots(paths: &CodeDwellerPaths) -> Vec<PathBuf> {
    vec![paths.the_cave.clone(), paths.source_root.clone()]
}

fn sha256_hex(value: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(value);
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Checksum of the authored plan, recorded as `originalPlanChecksum` on the
/// `planSurface` validation_error payload and the needs-review parent so the
/// user can see exactly which plan did not execute.
pub(crate) fn plan_checksum(envelope: &PlanEnvelope) -> String {
    match serde_json::to_vec(envelope) {
        Ok(bytes) => sha256_hex(&bytes),
        Err(_) => String::new(),
    }
}

fn new_task_id() -> String {
    // Monotonic within a process; stamp + uuid keeps subtasks unique even when
    // created in the same millisecond during one intake pass.
    let stamp = Local::now().format("%Y%m%d%H%M%S%3f").to_string();
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    format!("task-{stamp}-{}", &suffix[..8])
}

/// Build a `TaskBoardTask` with all non-agentic fields defaulted. Callers fill
/// the agentic metadata / type / criteria they need.
pub(crate) fn blank_task(
    id: String,
    description: String,
    status: TaskStatus,
    source: &str,
) -> TaskBoardTask {
    TaskBoardTask {
        id: id.clone(),
        task_id: id,
        description,
        status,
        created: now(),
        source: source.to_string(),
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

fn deliverable_kind(kind: &str) -> ExpectedDeliverableKind {
    match kind.trim().to_ascii_lowercase().as_str() {
        "directory" | "dir" | "folder" => ExpectedDeliverableKind::Directory,
        "observed_schema" | "inline" | "inline_summary" | "summary" => {
            ExpectedDeliverableKind::InlineSummary
        }
        _ => ExpectedDeliverableKind::File,
    }
}

fn map_deliverable(spec: &DeliverableSpec) -> ExpectedDeliverable {
    ExpectedDeliverable {
        id: spec.id.clone(),
        kind: deliverable_kind(&spec.kind),
        path: spec.path.clone().unwrap_or_default(),
        description: format!("Expected deliverable {}", spec.id),
    }
}

/// Merge a task's legacy `expectedDeliverables` with its canonical WS1
/// `output.deliverables`, materialized against the WS4-resolved output root.
///
/// Plan validation already accepts `output.deliverables` as the task's
/// deliverable truth condition (`task_has_deliverable_truth_condition`), and the
/// live planner authors deliverables exclusively in that form. Without this
/// mapping the subtask metadata carries an empty deliverable list, so the worker
/// is never told what to produce and the verifier hard-blocks every submission
/// with "no expected deliverables declared" — a dead end no retry can clear.
fn expected_deliverables_for_task(
    task: &TaskPlan,
    output_root: &ResolvedOutputRoot,
) -> Vec<ExpectedDeliverable> {
    let mut deliverables: Vec<ExpectedDeliverable> = task
        .expected_deliverables
        .iter()
        .map(map_deliverable)
        .collect();
    let Some(output) = task.output.as_ref() else {
        return deliverables;
    };
    let root = output_root.path.trim();
    if root.is_empty() {
        // Coordination-only output (kind none): no writable root exists, so a
        // declared name can never land on disk. Legacy entries pass through.
        return deliverables;
    }
    for name in &output.deliverables {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Deliverable names are logical names relative to the resolved root
        // (dependency inputs reference them verbatim). A name that would escape
        // the root (absolute, drive-prefixed, or `..`) is confined to its file
        // name: the declared deliverable is kept without leaving the root.
        let named = Path::new(trimmed);
        let escapes_root = named.is_absolute()
            || named.components().any(|component| {
                matches!(
                    component,
                    Component::ParentDir | Component::Prefix(_) | Component::RootDir
                )
            });
        let relative = if escapes_root {
            PathBuf::from(named.file_name().unwrap_or_else(|| "deliverable".as_ref()))
        } else {
            named.to_path_buf()
        };
        // Path-shaping guard: when the resolved output root already *names* this
        // deliverable file (e.g. output.path = "design_research.md" and
        // deliverables = ["design_research.md"]), the root is the file itself, not
        // a directory to nest under. Joining the name again would materialize
        // `<the_cave>\design_research.md\design_research.md`. If the root basename
        // equals the deliverable basename and the root looks file-like (has an
        // extension), the expected deliverable is the root path itself. A true
        // directory root (output.path = "design_research") keeps nesting.
        let root_path = Path::new(root);
        let root_is_file_like = root_path
            .file_name()
            .zip(relative.file_name())
            .is_some_and(|(root_name, rel_name)| root_name == rel_name)
            && root_path.extension().is_some();
        let full_path = if root_is_file_like {
            root_path.to_path_buf()
        } else {
            root_path.join(&relative)
        };
        let full_string = full_path.to_string_lossy().to_string();
        let file_name = full_path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| trimmed.to_string());
        // A deliverable declared in both forms (or twice) collapses to the
        // first entry: match by id, exact resolved path, or trailing file name.
        let duplicate = deliverables.iter().any(|existing| {
            existing.id == trimmed
                || existing.path == full_string
                || (!existing.path.trim().is_empty()
                    && Path::new(&existing.path)
                        .file_name()
                        .is_some_and(|existing_name| existing_name.to_string_lossy() == file_name))
        });
        if duplicate {
            continue;
        }
        let kind = if trimmed.ends_with('/') || trimmed.ends_with('\\') {
            ExpectedDeliverableKind::Directory
        } else {
            ExpectedDeliverableKind::File
        };
        deliverables.push(ExpectedDeliverable {
            id: trimmed.to_string(),
            kind,
            path: full_string,
            description: format!("Declared output deliverable {trimmed}"),
        });
    }
    deliverables
}

fn evidence_severity(severity: Option<&str>) -> EvidenceSeverity {
    match severity.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("soft_finding") => EvidenceSeverity::SoftFinding,
        Some("review_note") => EvidenceSeverity::ReviewNote,
        // Hard blocker is the safe default: missing evidence stops review.
        _ => EvidenceSeverity::HardBlocker,
    }
}

fn map_evidence_check(req: &EvidenceRequirement) -> EvidenceCheck {
    EvidenceCheck {
        id: req.id.clone(),
        description: req
            .checks
            .clone()
            .or_else(|| req.requirement_type.clone())
            .unwrap_or_default(),
        severity: evidence_severity(req.severity.as_deref()),
        satisfied: false,
        kind: req
            .kind
            .as_deref()
            .and_then(crate::agentic_types::EvidenceKind::parse)
            .unwrap_or_default(),
    }
}

/// Resolve a single task plan's inputs into a `ResolvedTaskInputs`. Any source
/// or output failure aborts intake (returned as a `PathResolutionError`) before
/// any executable work is written.
///
/// WS4: the artifact destination and write scope derive solely from the
/// planner-authored `output.kind` (omitted → the_cave). Source inputs never
/// influence the output root.
fn resolve_task_inputs(
    task: &TaskPlan,
    paths: &CodeDwellerPaths,
) -> Result<ResolvedTaskInputs, PathResolutionError> {
    use crate::agentic_plan::{InputSpec, SourceInputName};
    use crate::agentic_types::ResolvedInputKind;

    let roots = approved_roots(paths);
    let mut source_inputs = Vec::new();
    let mut dep_names = Vec::new();

    for input in &task.inputs {
        match input {
            InputSpec::FileRead { path } => {
                source_inputs.push(resolve_source_input(
                    &SourceInputName::Path {
                        named: path.clone(),
                    },
                    &roots,
                )?);
            }
            InputSpec::CodebaseSearch { query, .. } => {
                source_inputs.push(resolve_source_input(
                    &SourceInputName::Search {
                        scope: query.clone(),
                    },
                    &roots,
                )?);
            }
            InputSpec::WebSearch { query } => {
                source_inputs.push(resolve_source_input(
                    &SourceInputName::Search {
                        scope: query.clone(),
                    },
                    &roots,
                )?);
            }
            InputSpec::ExternalRead { path, .. } => {
                // Pass through as inline; grant enforcement is WS5 (unchanged here).
                source_inputs.push(crate::agentic_types::ResolvedSourceInput {
                    name: path.clone(),
                    path: path.clone(),
                    kind: ResolvedInputKind::Inline,
                    exists: true,
                    approved_root: true,
                    kind_matches: true,
                });
            }
            InputSpec::Dependency {
                from_phase,
                deliverable,
            } => {
                dep_names.push(crate::agentic_plan::DependencyInputName {
                    from_phase: from_phase.clone(),
                    deliverable: deliverable.clone(),
                });
            }
        }
    }

    // WS4: derive the output root + write scope from the authored output.kind
    // alone (omitted → the_cave). The artifact destination is NOT inferred from
    // any source input.
    let default_output;
    let authored_output = match task.output.as_ref() {
        Some(output) => Some(output),
        None => {
            default_output = default_omitted_output_for_task(task);
            Some(&default_output)
        }
    };
    let derived =
        resolve_authored_output(authored_output, &paths.the_cave, &paths.source_root, &roots)?;
    let dependency_inputs = dep_names.iter().map(resolve_dependency_input).collect();

    Ok(ResolvedTaskInputs {
        source_inputs,
        output_root: derived.root,
        dependency_inputs,
        write_scope: derived.write_scope,
        source_root_write: derived.source_root_write,
        artifact_write: derived.artifact_write,
    })
}

fn path_resolution_validation_error(
    phase_id: &str,
    task_description: &str,
    error: PathResolutionError,
) -> ValidationError {
    let phase_id = phase_id.to_string();
    let task_description = task_description.to_string();
    match error {
        PathResolutionError::SourceMissing { named } => ValidationError::SourceInputMissing {
            phase_id,
            task_description,
            path: named,
        },
        PathResolutionError::SourceUnreadable { named } => ValidationError::SourceInputUnreadable {
            phase_id,
            task_description,
            path: named,
        },
        PathResolutionError::SourceOutsideApprovedRoot { named } => {
            ValidationError::SourceOutsideApprovedRoot {
                phase_id,
                task_description,
                path: named,
            }
        }
        PathResolutionError::OutputOutsideApprovedRoot { named } => {
            ValidationError::OutputOutsideApprovedRoot {
                phase_id,
                task_description,
                path: named,
            }
        }
        PathResolutionError::OutputFileCannotContainDeliverable { named, deliverable } => {
            ValidationError::OutputFileCannotContainDeliverable {
                phase_id,
                task_description,
                path: named,
                deliverable,
            }
        }
    }
}

/// Run the complete repairable preflight: plan validation/soul derivation,
/// followed by filesystem-aware input and output resolution. Resolution errors
/// retain their stable code and authored path so the model can repair the
/// complete original plan before intake materializes any task records.
pub(crate) fn validate_and_preflight_with_paths(
    paths: &CodeDwellerPaths,
    envelope: &PlanEnvelope,
) -> ValidationResult {
    let validation = crate::agentic_plan::validate_and_preflight(envelope);
    if !validation.is_valid() {
        return validation;
    }

    let mut errors = Vec::new();
    for phase in &envelope.phases {
        for task in &phase.tasks {
            if let Err(error) = resolve_task_inputs(task, paths) {
                errors.push(path_resolution_validation_error(
                    phase.id.trim(),
                    task.description.trim(),
                    error,
                ));
            }
        }
    }

    if errors.is_empty() {
        ValidationResult::valid()
    } else {
        ValidationResult::invalid(errors)
    }
}

fn default_omitted_output_for_task(task: &TaskPlan) -> OutputSpec {
    let slug = task_slug(&task.description);
    let digest = sha256_hex(task.description.as_bytes());
    let short = digest.get(..8).unwrap_or("00000000");
    OutputSpec {
        kind: OutputKind::TheCave,
        path: Some(format!("agentic/{slug}-{short}")),
        deliverables: Vec::new(),
        reason: None,
    }
}

fn task_slug(description: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in description.chars().flat_map(|ch| ch.to_lowercase()) {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
            last_dash = false;
        } else if !last_dash && !slug.is_empty() {
            slug.push('-');
            last_dash = true;
        }
        if slug.len() >= 48 {
            break;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        "task".to_string()
    } else {
        slug
    }
}

fn dependency_contracts(task: &TaskPlan) -> Vec<DependencyContract> {
    use crate::agentic_plan::InputSpec;
    task.inputs
        .iter()
        .filter_map(|input| match input {
            InputSpec::Dependency {
                from_phase,
                deliverable,
            } => Some(DependencyContract {
                from_phase: from_phase.clone(),
                deliverable: deliverable.clone(),
                required: true,
                resolved_path: None,
            }),
            _ => None,
        })
        .collect()
}

/// Build one durable subtask record from an already-RESOLVED plan task (spec
/// G3): the soul was derived upstream by the canonical matrix resolver and is
/// stamped here verbatim. Materialization makes no assignment decision — an
/// unresolved `TaskPlan` cannot even be passed in.
fn build_subtask(
    parent_task_id: &str,
    phase_id: &str,
    resolved_task: &ResolvedTaskPlan<'_>,
    resolved: ResolvedTaskInputs,
) -> TaskBoardTask {
    let task = resolved_task.plan;
    let mut record = blank_task(
        new_task_id(),
        task.description.trim().to_string(),
        TaskStatus::Queued,
        "agentic-intake",
    );
    record.task_type = Some("agentic_subtask".to_string());
    record.intake_status = Some(TaskIntakeStatus::Complete);
    record.activation_policy = Some(ActivationPolicy::ResumeWhenFree);
    let summary = task.completion_criteria.summary.trim();
    if !summary.is_empty() {
        record.completion_criteria = Some(summary.to_string());
    }
    // WS5: a correctly-authored external_read task (passed WS3 preflight) does
    // NOT spawn and does NOT fail — it materializes into a held waiting state and
    // records the external roots it requested, awaiting an explicit user grant.
    // The requested roots are surfaced to the user; the held-vs-not decision uses
    // the canonical predicate (true iff there is at least one such root).
    let external_read_requests = crate::external_read_grants::external_read_grant_roots(task);
    let needs_grant = crate::external_read_grants::task_needs_external_read_grant(task);
    let expected_deliverables = expected_deliverables_for_task(task, &resolved.output_root);
    let metadata = AgenticTaskMetadata {
        title: Some(crate::agentic_plan::task_title(task)),
        plan_node_id: Some(task.id.clone()),
        parent_task_id: Some(parent_task_id.to_string()),
        phase_id: Some(phase_id.to_string()),
        // The derived assignment from the canonical resolver — the board
        // record's soul is execution state, never a model declaration.
        soul_id: Some(resolved_task.soul.to_string()),
        executable: Some(true),
        resolved_inputs: Some(resolved),
        external_read_requests: external_read_requests.clone(),
        blocked_reason: if needs_grant {
            Some("awaiting_external_read_grant".to_string())
        } else {
            None
        },
        dependency_contracts: dependency_contracts(task),
        expected_deliverables,
        evidence_checks: task
            .evidence_requirements
            .iter()
            .map(map_evidence_check)
            .collect(),
        // Plan-task criteria are CAVEMAN-authored and survived plan validation,
        // so they are ratified at intake (the delegation gate requires this).
        completion_criteria_source: Some("CAVEMAN".to_string()),
        // The structured rubric travels with the record so the worker and the
        // reviewer judge against the same criteria the planner authored — the
        // prose summary alone loses must-have / must-not-have / rubric detail.
        completion_criteria_detail: {
            let criteria = &task.completion_criteria;
            let structured = !criteria.must_have.is_empty()
                || !criteria.must_not_have.is_empty()
                || !criteria.quality_bar.is_empty()
                || !criteria.acceptance_rubric.is_empty();
            structured.then(|| criteria.clone())
        },
        ..AgenticTaskMetadata::default()
    };
    record.agentic = Some(metadata);
    if needs_grant {
        // Held, not Queued: the executor pump only picks up Queued subtasks, so
        // this never spawns until the grant resumes it (→ Queued).
        transition_task_status(
            &mut record,
            TaskStatus::BlockedPendingExternalReadGrant,
            Some("intake-external-read-grant".to_string()),
        );
    }
    record
}

pub(crate) fn phase_roster_add(parent: &mut TaskBoardTask, phase_id: &str, task_id: &str) {
    if let Some(phase) = parent
        .phase_registry
        .as_mut()
        .and_then(|registry| registry.get_mut(phase_id))
    {
        if !phase.tasks.iter().any(|id| id == task_id) {
            phase.tasks.push(task_id.to_string());
        }
    }
}

pub(crate) fn phase_roster_remove(parent: &mut TaskBoardTask, task_id: &str) {
    if let Some(registry) = parent.phase_registry.as_mut() {
        for phase in registry.values_mut() {
            phase.tasks.retain(|id| id != task_id);
        }
    }
}

/// Build the dynamic phase registry from plan phases — plan-derived IDs,
/// fan-in `dependsOn`, empty dependent phases allowed. A phase with no
/// dependency starts `Active`; a dependent phase starts `Waiting`. This is the
/// real intake path; `initial_phase_registry()` is never called here.
fn build_phase_registry(
    phases: &[PhasePlan],
    phase_subtasks: &HashMap<String, Vec<String>>,
) -> PhaseRegistry {
    let mut registry: PhaseRegistry = BTreeMap::new();
    for phase in phases {
        let id = phase.id.trim().to_string();
        let depends_on: Vec<String> = phase
            .depends_on
            .iter()
            .map(|dependency| dependency.trim().to_string())
            .filter(|dependency| !dependency.is_empty())
            .collect();
        let state = if depends_on.is_empty() {
            PhaseState::Active
        } else {
            PhaseState::Waiting
        };
        registry.insert(
            id.clone(),
            PhaseRecord {
                id: id.clone(),
                description: phase.description.clone(),
                depends_on,
                tasks: phase_subtasks.get(&id).cloned().unwrap_or_default(),
                state,
            },
        );
    }
    registry
}

/// Build the non-executable `needs_planning_review` parent for a semantically
/// invalid plan. Zero subtasks. Carries the validation codes and original plan
/// checksum so the user can see why intake did not execute.
fn needs_review_parent(envelope: &PlanEnvelope, result: &ValidationResult) -> TaskBoardTask {
    let codes = result.codes();
    let mut parent = blank_task(
        new_task_id(),
        if envelope.intent_summary.trim().is_empty() {
            envelope.user_request.trim().to_string()
        } else {
            envelope.intent_summary.trim().to_string()
        },
        TaskStatus::NeedsPlanningReview,
        "agentic-intake",
    );
    parent.task_type = Some("agentic_parent".to_string());
    parent.intake_status = Some(TaskIntakeStatus::Failed);
    parent.error = Some(format!("plan validation failed: {}", codes.join(", ")));
    parent.reviewer_notes = Some(format!(
        "needs_planning_review — validation codes: {}",
        codes.join(", ")
    ));
    let mut metadata = AgenticTaskMetadata {
        executable: Some(false),
        blocked_reason: Some(format!("validation_error: {}", codes.join(", "))),
        ..AgenticTaskMetadata::default()
    };
    metadata.expected_deliverables = envelope
        .expected_deliverables
        .iter()
        .map(map_deliverable)
        .collect();
    parent.agentic = Some(metadata);
    parent
}

/// Build and persist a non-executable `needs_planning_review` parent for
/// planner output that never parsed into a `PlanEnvelope`. Mirrors Electron's
/// `createPlanningReviewParent`: the failure is visible on the board, but no
/// executable (fake) work is ever synthesized from it. Returns the parent id.
pub(crate) fn create_planning_parse_failure_parent(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    description: &str,
    reason: &str,
    repair_context: Option<PlanningRepairContext>,
) -> CommandResult<String> {
    let mut parent = blank_task(
        new_task_id(),
        description.trim().to_string(),
        TaskStatus::NeedsPlanningReview,
        "agentic-intake",
    );
    parent.task_type = Some("agentic_parent".to_string());
    parent.intake_status = Some(TaskIntakeStatus::Failed);
    parent.has_unread_activity = Some(true);
    parent.error = Some(format!("plan parse failed: {reason}"));
    parent.reviewer_notes = Some(format!("needs_planning_review — {reason}"));
    parent.agentic = Some(AgenticTaskMetadata {
        executable: Some(false),
        blocked_reason: Some("plan_parse_error".to_string()),
        planning_repair_context: repair_context,
        ..AgenticTaskMetadata::default()
    });
    let parent_id = mutate_tasks(paths, |tasks| {
        if let Some(existing) = tasks.iter_mut().find(|task| {
            task.task_type.as_deref() == Some("agentic_parent")
                && task.status == TaskStatus::NeedsPlanningReview
                && task.description == description.trim()
                && task
                    .agentic
                    .as_ref()
                    .and_then(|metadata| metadata.blocked_reason.as_deref())
                    == Some("plan_parse_error")
        }) {
            existing.intake_status = Some(TaskIntakeStatus::Failed);
            existing.has_unread_activity = Some(true);
            existing.error = parent.error.clone();
            existing.reviewer_notes = parent.reviewer_notes.clone();
            if let Some(existing_metadata) = existing.agentic.as_mut() {
                existing_metadata.executable = Some(false);
                existing_metadata.blocked_reason = Some("plan_parse_error".to_string());
                existing_metadata.planning_repair_context = parent
                    .agentic
                    .as_ref()
                    .and_then(|metadata| metadata.planning_repair_context.clone());
            } else {
                existing.agentic = parent.agentic.clone();
            }
            return Ok(existing.task_id.clone());
        }
        let parent_id = parent.task_id.clone();
        tasks.push(parent);
        Ok(parent_id)
    })?;
    emit_board_updated(app, paths)?;
    Ok(parent_id)
}

/// Spec §7.5 — automatic reopen on in-scope mutation. When a file inside a
/// verified (completed) agentic task's declared deliverable scope changes,
/// that task's verification is no longer trustworthy: flip it back to
/// `pending_agent_review`, mark its evidence stale, and emit
/// `planTaskReopened` with the invalidation cause. Tasks whose scope does not
/// include the mutated file are untouched — this is scoped invalidation, not
/// a workspace-wide reset.
pub(crate) fn reopen_completed_tasks_touching(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    mutated_path: &std::path::Path,
) -> CommandResult<Vec<String>> {
    let mutated = mutated_path.to_string_lossy().replace('\\', "/");
    let mutated_name = mutated_path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();
    let reopened = mutate_tasks(paths, |tasks| {
        let mut reopened = Vec::new();
        for task in tasks.iter_mut() {
            if task.status != TaskStatus::Completed {
                continue;
            }
            let Some(metadata) = task.agentic.as_ref() else {
                continue;
            };
            let in_scope = metadata
                .expected_deliverables
                .iter()
                .map(|deliverable| deliverable.path.as_str())
                .chain(metadata.deliverables.iter().map(|record| record.path.as_str()))
                .any(|scope_path| {
                    let scope = scope_path.replace('\\', "/");
                    !scope.is_empty()
                        && (mutated.ends_with(&scope)
                            || scope.ends_with(&mutated)
                            || (!mutated_name.is_empty() && scope.ends_with(&mutated_name)))
                });
            if !in_scope {
                continue;
            }
            task.reviewer_notes = Some(format!(
                "reopened: {mutated} changed after verification; prior evidence is stale"
            ));
            task.last_evidence_fingerprint = None;
            transition_task_status(
                task,
                TaskStatus::PendingAgentReview,
                Some("scope_mutation".to_string()),
            );
            reopened.push(task.task_id.clone());
        }
        Ok(reopened)
    })?;
    for task_id in &reopened {
        let _ = emit_task_event(
            app,
            paths,
            ExecutionEventType::PlanSurface,
            json!({
                "kind": "planTaskReopened",
                "taskId": task_id,
                "cause": format!("in-scope mutation: {mutated}"),
            }),
        );
    }
    if !reopened.is_empty() {
        emit_board_updated(app, paths)?;
    }
    Ok(reopened)
}

/// Stamp repair lineage onto freshly materialized task records: the failed
/// planning-review card this plan replaces. Called by the planner after intake
/// when the request carried `repairedFromTaskId`.
pub(crate) fn stamp_repair_lineage(
    paths: &CodeDwellerPaths,
    task_ids: &[String],
    repaired_from_task_id: &str,
) -> CommandResult<()> {
    if repaired_from_task_id.trim().is_empty() || task_ids.is_empty() {
        return Ok(());
    }
    mutate_tasks(paths, |tasks| {
        for task in tasks.iter_mut() {
            if task_ids.iter().any(|id| id == &task.task_id) {
                task.agentic
                    .get_or_insert_with(Default::default)
                    .repaired_from_task_id = Some(repaired_from_task_id.to_string());
            }
        }
        Ok(())
    })
}

/// Stamp the backend-owned chat bubble id onto a set of task records so
/// task-bound tool/permission events from CAVEMAN and worker runs correlate to
/// the originating chat message. Called by the planner after intake.
pub(crate) fn stamp_host_message_id(
    paths: &CodeDwellerPaths,
    task_ids: &[String],
    host_message_id: &str,
) -> CommandResult<()> {
    if host_message_id.trim().is_empty() || task_ids.is_empty() {
        return Ok(());
    }
    mutate_tasks(paths, |tasks| {
        for task in tasks.iter_mut() {
            if task_ids.iter().any(|id| id == &task.task_id) {
                task.host_message_id = Some(host_message_id.to_string());
            }
        }
        Ok(())
    })
}

/// CAVEMAN slot-0 task completion: store the run summary and move the task
/// `Active → PendingUserReview` (CAVEMAN has no agent-review gate — Electron
/// parity), then dissolve the CAVEMAN binding so the executor can promote the
/// next queued task.
pub(crate) fn submit_caveman_for_review_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    board_state: &TaskBoardState,
    task_id: &str,
    summary: &str,
) -> CommandResult<TaskBoardTask> {
    let next = mutate_tasks(paths, |tasks| {
        let task = tasks
            .iter_mut()
            .find(|candidate| candidate.task_id == task_id)
            .ok_or_else(|| CommandError::TaskBoardFailed(format!("task not found: {task_id}")))?;
        task.agent_summary = Some(summary.to_string());
        task.has_unread_activity = Some(true);
        transition_task_status(
            task,
            TaskStatus::PendingUserReview,
            Some("CAVEMAN".to_string()),
        );
        Ok(task.clone())
    })?;
    let _ = dissolve_binding_inner(app, paths, board_state, "CAVEMAN")?;
    emit_task_event(
        app,
        paths,
        ExecutionEventType::TaskStateChanged,
        json!({ "taskId": task_id, "status": TaskStatus::PendingUserReview }),
    )?;
    emit_board_updated(app, paths)?;
    Ok(next)
}

/// CAVEMAN slot-0 task failure: record the error, move the task to `Failed`,
/// and dissolve the CAVEMAN binding so the slot never strands.
pub(crate) fn fail_caveman_task_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    board_state: &TaskBoardState,
    task_id: &str,
    reason: &str,
) -> CommandResult<TaskBoardTask> {
    let next = mutate_tasks(paths, |tasks| {
        let task = tasks
            .iter_mut()
            .find(|candidate| candidate.task_id == task_id)
            .ok_or_else(|| CommandError::TaskBoardFailed(format!("task not found: {task_id}")))?;
        task.error = Some(reason.to_string());
        transition_task_status(task, TaskStatus::Failed, Some("CAVEMAN".to_string()));
        Ok(task.clone())
    })?;
    let _ = dissolve_binding_inner(app, paths, board_state, "CAVEMAN")?;
    emit_task_event(
        app,
        paths,
        ExecutionEventType::TaskFailed,
        json!({ "taskId": task_id, "error": reason }),
    )?;
    emit_board_updated(app, paths)?;
    Ok(next)
}

/// Consume a `PlanEnvelope` into durable task-board records. Pure persistence
/// logic with no event emission, so it is directly unit-testable; the emitting
/// wrapper (`intake_agentic_plan`) layers `planSurface`/`Intake*` events on top.
pub(crate) fn intake_validated_plan(
    paths: &CodeDwellerPaths,
    envelope: &PlanEnvelope,
) -> CommandResult<IntakeOutcome> {
    let workspace_root = paths.source_root.to_string_lossy().to_string();
    let mut normalized_envelope = envelope.clone();
    crate::agentic_plan::ensure_stable_task_ids(&mut normalized_envelope);
    let envelope = &normalized_envelope;
    // The single acceptance chokepoint (spec G3): parser/graph validation +
    // WS3 preflight + soul derivation. It runs before any materialization
    // below and, on failure, routes to needs_planning_review with zero
    // subtasks created. On success every task already carries its derived
    // soul — materialization only stamps it.
    let resolved_plan = match resolve_validated_plan(envelope) {
        Ok(resolved_plan) => resolved_plan,
        // Validation failure → one non-executable needs_planning_review parent.
        Err(validation) => {
            let mut parent = needs_review_parent(envelope, &validation);
            if let Some(metadata) = parent.agentic.as_mut() {
                metadata.workspace_root = Some(workspace_root.clone());
            }
            let parent_id = parent.task_id.clone();
            mutate_tasks(paths, |tasks| {
                tasks.push(parent);
                Ok(())
            })?;
            return Ok(IntakeOutcome::NeedsPlanningReview {
                parent_task_id: parent_id,
                validation_codes: validation.codes(),
            });
        }
    };

    let parent_id = new_task_id();

    // Build all subtasks in memory first. A path-resolution failure aborts the
    // whole intake before any record is written — no fake executable work.
    let mut subtasks: Vec<TaskBoardTask> = Vec::new();
    let mut phase_subtasks: HashMap<String, Vec<String>> = HashMap::new();
    for phase in &resolved_plan.phases {
        let phase_id = phase.plan.id.trim().to_string();
        for resolved_task in &phase.tasks {
            let resolved = match resolve_task_inputs(resolved_task.plan, paths) {
                Ok(resolved) => resolved,
                Err(err) => {
                    return Ok(IntakeOutcome::Blocked {
                        code: err.code().to_string(),
                        reason: err.message(),
                    });
                }
            };
            let mut subtask = build_subtask(&parent_id, &phase_id, resolved_task, resolved);
            if let Some(metadata) = subtask.agentic.as_mut() {
                metadata.workspace_root = Some(workspace_root.clone());
            }
            phase_subtasks
                .entry(phase_id.clone())
                .or_default()
                .push(subtask.task_id.clone());
            subtasks.push(subtask);
        }
    }

    let registry = build_phase_registry(&envelope.phases, &phase_subtasks);
    let phase_ids: Vec<String> = registry.keys().cloned().collect();
    let subtask_ids: Vec<String> = subtasks.iter().map(|t| t.task_id.clone()).collect();

    // Parent task.
    let mut parent = blank_task(
        parent_id.clone(),
        if envelope.intent_summary.trim().is_empty() {
            envelope.user_request.trim().to_string()
        } else {
            envelope.intent_summary.trim().to_string()
        },
        TaskStatus::Queued,
        "agentic-intake",
    );
    parent.task_type = Some("agentic_parent".to_string());
    parent.intake_status = Some(TaskIntakeStatus::Complete);
    parent.activation_policy = Some(ActivationPolicy::ResumeWhenFree);
    let parent_summary = envelope.parent_completion_criteria.summary.trim();
    if !parent_summary.is_empty() {
        parent.completion_criteria = Some(parent_summary.to_string());
    }
    parent.phase_registry = Some(registry);
    parent.agentic = Some(AgenticTaskMetadata {
        workspace_root: Some(workspace_root),
        executable: Some(false),
        expected_deliverables: envelope
            .expected_deliverables
            .iter()
            .map(map_deliverable)
            .collect(),
        ..AgenticTaskMetadata::default()
    });

    mutate_tasks(paths, |tasks| {
        tasks.push(parent);
        tasks.extend(subtasks);
        Ok(())
    })?;

    Ok(IntakeOutcome::Created {
        parent_task_id: parent_id,
        phase_ids,
        subtask_ids,
    })
}

/// Emitting wrapper around `intake_validated_plan`. Layers the execution-stream
/// events (`IntakeStarted`, `planSurface` validation_error, `IntakeCompleted`/
/// `IntakeFailed`) on top of the pure persistence logic. Backend-driven; called
/// from the planner transaction (`agentic_planner::agentic_plan_request`).
pub(crate) fn intake_agentic_plan(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    envelope: &PlanEnvelope,
) -> CommandResult<IntakeOutcome> {
    let checksum = plan_checksum(envelope);
    emit_task_event(
        app,
        paths,
        ExecutionEventType::IntakeStarted,
        json!({ "originalPlanChecksum": checksum }),
    )?;

    let outcome = intake_validated_plan(paths, envelope)?;

    match &outcome {
        IntakeOutcome::Created {
            parent_task_id,
            phase_ids,
            subtask_ids,
        } => {
            emit_task_event(
                app,
                paths,
                ExecutionEventType::IntakeCompleted,
                json!({
                    "parentTaskId": parent_task_id,
                    "phaseIds": phase_ids,
                    "subtaskIds": subtask_ids,
                }),
            )?;
        }
        IntakeOutcome::NeedsPlanningReview {
            parent_task_id,
            validation_codes,
        } => {
            emit_task_event(
                app,
                paths,
                ExecutionEventType::PlanSurface,
                json!({
                    "kind": "validation_error",
                    "parentTaskId": parent_task_id,
                    "validationCodes": validation_codes,
                    "originalPlanChecksum": checksum,
                }),
            )?;
            emit_task_event(
                app,
                paths,
                ExecutionEventType::IntakeFailed,
                json!({
                    "parentTaskId": parent_task_id,
                    "reason": "needs_planning_review",
                    "validationCodes": validation_codes,
                }),
            )?;
        }
        IntakeOutcome::Blocked { code, reason } => {
            emit_task_event(
                app,
                paths,
                ExecutionEventType::IntakeFailed,
                json!({
                    "reason": code,
                    "message": reason,
                    "originalPlanChecksum": checksum,
                }),
            )?;
        }
    }

    emit_board_updated(app, paths)?;
    Ok(outcome)
}

// ---------------------------------------------------------------------------
// Dynamic phase population persistence — CAVEMAN decides the tasks; this layer
// only resolves paths, registers records, and emits events.
// ---------------------------------------------------------------------------

/// Register CAVEMAN-generated tasks into an existing (previously empty) phase
/// of an agentic parent. Consumes already-RESOLVED tasks (spec G3) — the soul
/// was derived by the canonical resolver before acceptance; this layer never
/// assigns. Path-resolution failures abort before any record is written.
/// Stamps parent/phase ids, the parent's hostMessageId, and the CAVEMAN
/// criteria-source (criteria were validated before this call).
pub(crate) fn register_phase_tasks(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    parent_task_id: &str,
    phase_id: &str,
    plan_tasks: &[ResolvedTaskPlan<'_>],
) -> CommandResult<Vec<String>> {
    let parent = TaskBoardStore::open(paths)?
        .get_task(parent_task_id)?
        .ok_or_else(|| {
            CommandError::TaskBoardFailed(format!("parent not found: {parent_task_id}"))
        })?;
    let parent_host = parent.host_message_id.clone();
    let workspace_root = parent
        .agentic
        .as_ref()
        .and_then(|metadata| metadata.workspace_root.as_deref())
        .filter(|root| !root.trim().is_empty())
        .ok_or_else(|| CommandError::TaskBoardFailed(format!(
            "parent {parent_task_id} has no persisted workspace root"
        )))?;
    let workspace_root = PathBuf::from(workspace_root);
    if !workspace_root.is_absolute() {
        return Err(CommandError::TaskBoardFailed(format!(
            "parent {parent_task_id} has a relative workspace root"
        )));
    }
    let workspace_root = workspace_root.canonicalize().map_err(|error| {
        CommandError::TaskBoardFailed(format!(
            "parent {parent_task_id} has an inaccessible workspace root: {error}"
        ))
    })?;
    if !workspace_root.is_dir() {
        return Err(CommandError::TaskBoardFailed(format!(
            "parent {parent_task_id} workspace root is not a directory"
        )));
    }
    let scoped_paths = paths.for_working_root(workspace_root.clone());

    // Build everything in memory first — a resolution failure writes nothing.
    let mut subtasks = Vec::new();
    for resolved_task in plan_tasks {
        let resolved = resolve_task_inputs(resolved_task.plan, &scoped_paths).map_err(|error| {
            CommandError::TaskBoardFailed(format!("{}: {}", error.code(), error.message()))
        })?;
        let mut subtask = build_subtask(parent_task_id, phase_id, resolved_task, resolved);
        subtask.host_message_id = parent_host.clone();
        if let Some(metadata) = subtask.agentic.as_mut() {
            metadata.workspace_root = Some(workspace_root.to_string_lossy().to_string());
        }
        subtasks.push(subtask);
    }
    let subtask_ids: Vec<String> = subtasks.iter().map(|task| task.task_id.clone()).collect();

    mutate_tasks(paths, |tasks| {
        let parent = tasks
            .iter_mut()
            .find(|task| task.task_id == parent_task_id)
            .ok_or_else(|| {
                CommandError::TaskBoardFailed(format!("parent not found: {parent_task_id}"))
            })?;
        let registry = parent.phase_registry.as_mut().ok_or_else(|| {
            CommandError::TaskBoardFailed(format!(
                "parent has no phase registry: {parent_task_id}"
            ))
        })?;
        let phase = registry.get_mut(phase_id).ok_or_else(|| {
            CommandError::TaskBoardFailed(format!("phase not found: {phase_id}"))
        })?;
        if !phase.tasks.is_empty() {
            return Err(CommandError::TaskBoardFailed(format!(
                "phase already populated: {phase_id}"
            )));
        }
        phase.tasks.extend(subtask_ids.iter().cloned());
        parent.review_retry = None;
        if let Some(metadata) = parent.agentic.as_mut() {
            metadata.phase_population_attempts.remove(phase_id);
        }
        tasks.extend(subtasks);
        Ok(())
    })?;

    emit_task_event(
        app,
        paths,
        ExecutionEventType::PhasePopulated,
        json!({
            "parentTaskId": parent_task_id,
            "phaseId": phase_id,
            "taskCount": subtask_ids.len(),
        }),
    )?;
    for task_id in &subtask_ids {
        emit_task_event(
            app,
            paths,
            ExecutionEventType::TaskQueued,
            json!({ "taskId": task_id }),
        )?;
    }
    emit_board_updated(app, paths)?;
    Ok(subtask_ids)
}

/// CAVEMAN returned `{ "tasks": [] }` for a waiting phase: the phase is a
/// review-only/judgment phase and completes by CAVEMAN's explicit decision.
pub(crate) fn complete_populated_phase(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    parent_task_id: &str,
    phase_id: &str,
) -> CommandResult<()> {
    mutate_tasks(paths, |tasks| {
        let parent = tasks
            .iter_mut()
            .find(|task| task.task_id == parent_task_id)
            .ok_or_else(|| {
                CommandError::TaskBoardFailed(format!("parent not found: {parent_task_id}"))
            })?;
        if let Some(phase) = parent
            .phase_registry
            .as_mut()
            .and_then(|registry| registry.get_mut(phase_id))
        {
            phase.state = crate::agentic_types::PhaseState::Completed;
        }
        parent.review_retry = None;
        if let Some(metadata) = parent.agentic.as_mut() {
            metadata.phase_population_attempts.remove(phase_id);
        }
        Ok(())
    })?;
    emit_task_event(
        app,
        paths,
        ExecutionEventType::PhasePopulated,
        json!({ "parentTaskId": parent_task_id, "phaseId": phase_id, "taskCount": 0 }),
    )?;
    emit_task_event(
        app,
        paths,
        ExecutionEventType::PhaseComplete,
        json!({ "parentTaskId": parent_task_id, "phaseId": phase_id }),
    )?;
    emit_board_updated(app, paths)?;
    // The completion can cascade (unblock dependents / finish the parent).
    run_parent_phase_maintenance(app, paths, parent_task_id);
    Ok(())
}

/// Dynamic population failed: the phase becomes `Blocked` with a visible
/// reason. No fake tasks are synthesized; the parent cannot complete past a
/// blocked phase.
pub(crate) fn mark_phase_population_failed(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    parent_task_id: &str,
    phase_id: &str,
    reason: &str,
) -> CommandResult<()> {
    let (attempts, exhausted, retry_delay, escalated) = mutate_tasks(paths, |tasks| {
        let parent = tasks
            .iter_mut()
            .find(|task| task.task_id == parent_task_id)
            .ok_or_else(|| {
                CommandError::TaskBoardFailed(format!("parent not found: {parent_task_id}"))
            })?;
        let attempts = {
            let metadata = parent
                .agentic
                .get_or_insert_with(AgenticTaskMetadata::default);
            let counter = metadata
                .phase_population_attempts
                .entry(phase_id.to_string())
                .or_insert(0);
            *counter += 1;
            *counter
        };
        let exhausted = attempts >= MAX_PHASE_POPULATION_ATTEMPTS;
        let retry_delay = if exhausted {
            parent.review_retry = None;
            None
        } else {
            let delay_ms = 2_u64.saturating_pow(attempts).saturating_mul(2000);
            let next_retry = chrono::Local::now()
                + chrono::Duration::milliseconds(delay_ms as i64);
            parent.review_retry = Some(ReviewRetryState {
                retry_count: attempts,
                next_retry_ts: Some(next_retry.to_rfc3339()),
                failure_class: Some(
                    crate::reviewer_lane::classify_reviewer_inference_failure(reason),
                ),
            });
            Some(delay_ms)
        };
        parent.error = Some(format!(
            "phase \"{phase_id}\" population failed (attempt {attempts}/{MAX_PHASE_POPULATION_ATTEMPTS}): {reason}"
        ));
        if exhausted {
            if let Some(phase) = parent
                .phase_registry
                .as_mut()
                .and_then(|registry| registry.get_mut(phase_id))
            {
                phase.state = crate::agentic_types::PhaseState::Blocked;
            }
            if let Some(metadata) = parent.agentic.as_mut() {
                metadata.blocked_reason = Some(format!("phase_population_failed:{phase_id}"));
            }
            parent.has_unread_activity = Some(true);
            transition_task_status(
                parent,
                TaskStatus::AwaitingUserReview,
                Some("phase-population-exhausted".to_string()),
            );
        }
        Ok((attempts, exhausted, retry_delay, parent.clone()))
    })?;
    emit_task_event(
        app,
        paths,
        ExecutionEventType::PlanSurface,
        json!({
            "kind": "phase_population_error",
            "message": format!("I couldn't populate the next phase (\"{phase_id}\"): {reason}"),
            "parentTaskId": parent_task_id,
            "phaseId": phase_id,
            "attempt": attempts,
            "exhausted": exhausted,
        }),
    )?;
    if exhausted {
        emit_task_event(
            app,
            paths,
            ExecutionEventType::TaskStateChanged,
            json!({ "taskId": parent_task_id, "status": escalated.status }),
        )?;
    }
    emit_board_updated(app, paths)?;
    if let Some(delay_ms) = retry_delay {
        schedule_phase_population_retry(app, delay_ms);
    }
    Ok(())
}

/// Dynamic phase population gets this many attempts (retried by the wake-driven
/// pending-population scan) before the parent escalates to AwaitingUserReview.
pub(crate) const MAX_PHASE_POPULATION_ATTEMPTS: u32 = 3;

fn schedule_phase_population_retry(app: &AppHandle, delay_ms: u64) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
        crate::agentic_runtime::start_pending_population_scan(&app);
    });
}

/// User "retry" exit for a parent escalated on exhausted phase population:
/// reset the failed phase to Active-empty, clear the attempt counter and
/// blocker, requeue the parent, and re-run the pending-population scan.
/// Returns `Ok(None)` when the task is not a population escalation, so the
/// failure-lane applier falls through to its normal Retry semantics.
pub(crate) fn retry_phase_population(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    parent_task_id: &str,
) -> CommandResult<Option<TaskBoardTask>> {
    let next = mutate_tasks(paths, |tasks| {
        let Some(parent) = tasks
            .iter_mut()
            .find(|task| task.task_id == parent_task_id)
        else {
            return Ok(None);
        };
        let phase_id = match parent
            .agentic
            .as_ref()
            .and_then(|metadata| metadata.blocked_reason.as_deref())
            .and_then(|reason| reason.strip_prefix("phase_population_failed:"))
        {
            Some(phase_id) => phase_id.to_string(),
            None => return Ok(None),
        };
        if let Some(phase) = parent
            .phase_registry
            .as_mut()
            .and_then(|registry| registry.get_mut(&phase_id))
        {
            phase.state = crate::agentic_types::PhaseState::Active;
        }
        if let Some(metadata) = parent.agentic.as_mut() {
            metadata.blocked_reason = None;
            metadata.blocked_since = None;
            metadata.blocked_pump_count = None;
            metadata.stalled = None;
            metadata.phase_population_attempts.remove(&phase_id);
        }
        parent.error = None;
        parent.review_retry = None;
        transition_task_status(
            parent,
            TaskStatus::Queued,
            Some("user-retry-phase-population".to_string()),
        );
        Ok(Some(parent.clone()))
    })?;
    let Some(next) = next else {
        return Ok(None);
    };
    emit_task_event(
        app,
        paths,
        ExecutionEventType::TaskStateChanged,
        json!({ "taskId": parent_task_id, "status": next.status }),
    )?;
    emit_board_updated(app, paths)?;
    crate::agentic_runtime::start_pending_population_scan(app);
    Ok(Some(next))
}

#[cfg(test)]
mod intake_tests {
    use super::*;
    use crate::agentic_plan::{
        DeliverableSpec, InputSpec, OutputKind, OutputSpec, PhasePlan, PlanEnvelope, TaskPlan,
    };
    use crate::agentic_types::CompletionCriteria;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn temp_paths() -> (PathBuf, CodeDwellerPaths) {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let unique = format!(
            "cd-intake-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        );
        let base = std::env::temp_dir().join(unique);
        let data_root = base.join("data");
        let source_root = base.join("src");
        let paths = CodeDwellerPaths::from_roots(data_root, "test".to_string(), source_root);
        fs::create_dir_all(&paths.tasks).unwrap();
        fs::create_dir_all(&paths.the_cave).unwrap();
        (base, paths)
    }

    fn criteria(summary: &str) -> CompletionCriteria {
        CompletionCriteria {
            summary: summary.to_string(),
            ..Default::default()
        }
    }

    fn evidence(id: &str, kind: &str) -> EvidenceRequirement {
        EvidenceRequirement {
            id: id.to_string(),
            checks: Some(format!("{id} verifiably present")),
            kind: Some(kind.to_string()),
            ..Default::default()
        }
    }

    fn task(desc: &str) -> TaskPlan {
        TaskPlan {
            id: format!("task_{}", uuid::Uuid::new_v4().simple()),
            description: desc.to_string(),
            completion_criteria: criteria("does the thing"),
            // G3: staffing derives from declared evidence kinds; read/search
            // proof is the minimal declaration for these mechanics fixtures.
            evidence_requirements: vec![evidence("proof", "inline_analysis")],
            // WS3: these intake fixtures exercise materialization/registry
            // mechanics, not authored-input richness. They declare the explicit
            // coordination-only marker (output.kind == none) so plan preflight's
            // EMPTY_INPUTS check passes — the minimal shape that satisfies
            // preflight without perturbing output-root resolution (which WS4
            // will generalize to default omitted outputs to the_cave).
            output: Some(OutputSpec {
                kind: OutputKind::None,
                path: None,
                deliverables: vec![],
                reason: Some("test fixture: coordination-only".to_string()),
            }),
            ..Default::default()
        }
    }

    fn phase(id: &str, depends_on: Option<&str>, tasks: Vec<TaskPlan>) -> PhasePlan {
        PhasePlan {
            id: id.to_string(),
            description: format!("desc {id}"),
            depends_on: depends_on.into_iter().map(str::to_string).collect(),
            completion_criteria: criteria("phase criteria"),
            tasks,
        }
    }

    fn valid_envelope() -> PlanEnvelope {
        PlanEnvelope {
            user_request: "build a thing".to_string(),
            intent_summary: "Build the thing for the user".to_string(),
            parent_completion_criteria: criteria("Deliver the thing"),
            phases: vec![
                phase("phase_discover", None, vec![task("Discover schema")]),
                phase(
                    "phase_build",
                    Some("phase_discover"),
                    vec![task("Build report")],
                ),
            ],
            expected_deliverables: vec![DeliverableSpec {
                id: "report".to_string(),
                kind: "html".to_string(),
                path: Some("report.html".to_string()),
            }],
            ..Default::default()
        }
    }

    // Path-shaping regression: output.path names the same file as
    // output.deliverables[0]. The resolved output root is then the file itself,
    // so the expected deliverable must be that path, not the file nested under
    // itself (`design_research.md\design_research.md`).
    #[test]
    fn deliverable_not_nested_when_output_path_names_the_file() {
        let mut plan = task("Research design trends");
        plan.output = Some(OutputSpec {
            kind: OutputKind::TheCave,
            path: Some("design_research.md".to_string()),
            deliverables: vec!["design_research.md".to_string()],
            reason: None,
        });
        // WS4 resolves output.path against the_cave, yielding the file itself.
        let root = ResolvedOutputRoot {
            path: "C:\\Users\\test\\the_cave\\design_research.md".to_string(),
            approved_root: true,
        };
        let deliverables = expected_deliverables_for_task(&plan, &root);
        assert_eq!(deliverables.len(), 1);
        let path = deliverables[0].path.replace('/', "\\");
        assert!(
            path.ends_with("the_cave\\design_research.md"),
            "unexpected path: {path}"
        );
        assert!(
            !path.ends_with("design_research.md\\design_research.md"),
            "deliverable nested under itself: {path}"
        );
    }

    // Preserve directory-root nesting: output.path = "design_research" is a
    // directory, so the deliverable lands inside it.
    #[test]
    fn deliverable_nested_when_output_path_is_a_directory() {
        let mut plan = task("Research design trends");
        plan.output = Some(OutputSpec {
            kind: OutputKind::TheCave,
            path: Some("design_research".to_string()),
            deliverables: vec!["design_research.md".to_string()],
            reason: None,
        });
        let root = ResolvedOutputRoot {
            path: "C:\\Users\\test\\the_cave\\design_research".to_string(),
            approved_root: true,
        };
        let deliverables = expected_deliverables_for_task(&plan, &root);
        assert_eq!(deliverables.len(), 1);
        let path = deliverables[0].path.replace('/', "\\");
        assert!(
            path.ends_with("the_cave\\design_research\\design_research.md"),
            "directory root should nest deliverable: {path}"
        );
    }

    #[test]
    fn valid_plan_creates_one_parent_task() {
        let (base, paths) = temp_paths();
        let outcome = intake_validated_plan(&paths, &valid_envelope()).unwrap();
        let parent_id = match outcome {
            IntakeOutcome::Created { parent_task_id, .. } => parent_task_id,
            other => panic!("expected Created, got {other:?}"),
        };
        let tasks = read_tasks(&paths).unwrap();
        let parents: Vec<_> = tasks
            .iter()
            .filter(|t| t.task_type.as_deref() == Some("agentic_parent"))
            .collect();
        assert_eq!(parents.len(), 1, "exactly one parent");
        assert_eq!(parents[0].task_id, parent_id);
        assert_eq!(parents[0].status, TaskStatus::Queued);
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn project_scoped_plan_stamps_worker_and_reviewer_working_root() {
        let (base, paths) = temp_paths();
        let project_root = base.join("selected-project");
        fs::create_dir_all(&project_root).unwrap();
        let scoped_paths = paths.for_working_root(project_root.clone());

        intake_validated_plan(&scoped_paths, &valid_envelope()).unwrap();
        let tasks = read_tasks(&paths).unwrap();
        assert!(!tasks.is_empty());
        for task in tasks {
            assert_eq!(
                task.agentic
                    .as_ref()
                    .and_then(|metadata| metadata.workspace_root.as_deref()),
                Some(project_root.to_string_lossy().as_ref())
            );
        }

        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn valid_plan_creates_dynamic_phase_registry_from_plan_phase_ids() {
        let (base, paths) = temp_paths();
        intake_validated_plan(&paths, &valid_envelope()).unwrap();
        let tasks = read_tasks(&paths).unwrap();
        let parent = tasks
            .iter()
            .find(|t| t.task_type.as_deref() == Some("agentic_parent"))
            .unwrap();
        let registry = parent.phase_registry.as_ref().expect("phase registry");
        let mut ids: Vec<_> = registry.keys().cloned().collect();
        ids.sort();
        assert_eq!(
            ids,
            vec!["phase_build".to_string(), "phase_discover".to_string()]
        );
        // The independent phase is Active; the dependent one Waiting.
        assert_eq!(registry["phase_discover"].state, PhaseState::Active);
        assert_eq!(registry["phase_build"].state, PhaseState::Waiting);
        assert_eq!(
            registry["phase_build"].depends_on,
            vec!["phase_discover".to_string()]
        );
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn hardcoded_initial_phase_registry_is_not_used() {
        let (base, paths) = temp_paths();
        intake_validated_plan(&paths, &valid_envelope()).unwrap();
        let tasks = read_tasks(&paths).unwrap();
        let parent = tasks
            .iter()
            .find(|t| t.task_type.as_deref() == Some("agentic_parent"))
            .unwrap();
        let registry = parent.phase_registry.as_ref().unwrap();
        // The hardcoded fallback registry uses these exact ids — the dynamic
        // intake path must not produce them.
        for hardcoded in ["phase_write", "phase_final_judgment"] {
            assert!(
                !registry.contains_key(hardcoded),
                "intake must not use hardcoded phase {hardcoded}"
            );
        }
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn valid_plan_creates_subtasks_under_correct_parent_and_phase() {
        let (base, paths) = temp_paths();
        let outcome = intake_validated_plan(&paths, &valid_envelope()).unwrap();
        let parent_id = match outcome {
            IntakeOutcome::Created { parent_task_id, .. } => parent_task_id,
            other => panic!("expected Created, got {other:?}"),
        };
        let tasks = read_tasks(&paths).unwrap();
        let subtasks: Vec<_> = tasks
            .iter()
            .filter(|t| t.task_type.as_deref() == Some("agentic_subtask"))
            .collect();
        assert_eq!(subtasks.len(), 2);
        for sub in &subtasks {
            let meta = sub.agentic.as_ref().expect("agentic metadata");
            assert_eq!(meta.parent_task_id.as_deref(), Some(parent_id.as_str()));
            assert!(meta.phase_id.is_some());
            assert_eq!(meta.executable, Some(true));
            assert!(meta.soul_id.is_some());
            assert_eq!(sub.status, TaskStatus::Queued);
        }
        // Each subtask id is registered under its phase.
        let parent = tasks.iter().find(|t| t.task_id == parent_id).unwrap();
        let registry = parent.phase_registry.as_ref().unwrap();
        let discover_task = subtasks
            .iter()
            .find(|t| t.agentic.as_ref().unwrap().phase_id.as_deref() == Some("phase_discover"))
            .unwrap();
        assert!(registry["phase_discover"]
            .tasks
            .contains(&discover_task.task_id));
        let _ = fs::remove_dir_all(base);
    }

    // G3: the soul on the materialized board task is the canonical resolver's
    // derivation (inline_analysis + output none → RESEARCH), and the declared
    // evidence checks arrive on the record unchanged — same count, same ids,
    // same kinds, unsatisfied.
    #[test]
    fn g3_materialized_subtask_carries_derived_soul_and_untouched_evidence() {
        let (base, paths) = temp_paths();
        let plan = valid_envelope();
        let expected_node_ids: std::collections::BTreeSet<_> = plan
            .phases
            .iter()
            .flat_map(|phase| phase.tasks.iter().map(|task| task.id.clone()))
            .collect();
        intake_validated_plan(&paths, &plan).unwrap();
        let tasks = read_tasks(&paths).unwrap();
        let subtasks: Vec<_> = tasks
            .iter()
            .filter(|t| t.task_type.as_deref() == Some("agentic_subtask"))
            .collect();
        assert_eq!(subtasks.len(), 2);
        let mut materialized_node_ids = std::collections::BTreeSet::new();
        for sub in subtasks {
            let meta = sub.agentic.as_ref().unwrap();
            materialized_node_ids.insert(meta.plan_node_id.clone().unwrap());
            assert_eq!(
                meta.soul_id.as_deref(),
                Some(
                    crate::soul_capability_matrix::soul_for_task_requirements(
                        &[crate::agentic_types::EvidenceKind::InlineAnalysis],
                        "none",
                    )
                    .unwrap()
                ),
                "board soul must equal the canonical matrix derivation"
            );
            assert_eq!(meta.evidence_checks.len(), 1);
            assert_eq!(meta.evidence_checks[0].id, "proof");
            assert_eq!(
                meta.evidence_checks[0].kind,
                crate::agentic_types::EvidenceKind::InlineAnalysis
            );
            assert!(!meta.evidence_checks[0].satisfied);
        }
        assert_eq!(materialized_node_ids, expected_node_ids);
        let _ = fs::remove_dir_all(base);
    }

    // G3: a plan whose task declares a soul never materializes — it routes to
    // needs_planning_review with the DECLARED_SOUL code and zero subtasks.
    #[test]
    fn g3_declared_soul_plan_never_materializes() {
        let (base, paths) = temp_paths();
        let mut envelope = valid_envelope();
        envelope.phases[0].tasks[0].declared_soul = Some("CODING".to_string());
        let outcome = intake_validated_plan(&paths, &envelope).unwrap();
        let codes = match outcome {
            IntakeOutcome::NeedsPlanningReview {
                validation_codes, ..
            } => validation_codes,
            other => panic!("expected NeedsPlanningReview, got {other:?}"),
        };
        assert!(codes.contains(&"DECLARED_SOUL".to_string()));
        let tasks = read_tasks(&paths).unwrap();
        assert_eq!(
            tasks
                .iter()
                .filter(|t| t.task_type.as_deref() == Some("agentic_subtask"))
                .count(),
            0,
            "a declared-soul plan must create no executable work"
        );
        let _ = fs::remove_dir_all(base);
    }

    // G3: an unsatisfiable evidence union never materializes either.
    #[test]
    fn g3_unsatisfiable_union_plan_never_materializes() {
        let (base, paths) = temp_paths();
        let mut envelope = valid_envelope();
        envelope.phases[0].tasks[0].evidence_requirements = vec![
            evidence("build", "command_output"),
            evidence("render", "browser_observation"),
        ];
        let outcome = intake_validated_plan(&paths, &envelope).unwrap();
        let codes = match outcome {
            IntakeOutcome::NeedsPlanningReview {
                validation_codes, ..
            } => validation_codes,
            other => panic!("expected NeedsPlanningReview, got {other:?}"),
        };
        assert!(codes.contains(&"UNSATISFIABLE_EVIDENCE_KINDS".to_string()));
        let tasks = read_tasks(&paths).unwrap();
        assert_eq!(
            tasks
                .iter()
                .filter(|t| t.task_type.as_deref() == Some("agentic_subtask"))
                .count(),
            0
        );
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn invalid_plan_produces_needs_planning_review_and_no_executable_subtasks() {
        let (base, paths) = temp_paths();
        let mut envelope = valid_envelope();
        // Dangling dependency — semantically invalid.
        envelope.phases[1].depends_on = vec!["phase_missing".to_string()];
        let outcome = intake_validated_plan(&paths, &envelope).unwrap();
        let codes = match outcome {
            IntakeOutcome::NeedsPlanningReview {
                validation_codes, ..
            } => validation_codes,
            other => panic!("expected NeedsPlanningReview, got {other:?}"),
        };
        assert!(codes.contains(&"DANGLING_DEPENDENCY".to_string()));

        let tasks = read_tasks(&paths).unwrap();
        // Exactly one parent in needs_planning_review, zero subtasks.
        let parents: Vec<_> = tasks
            .iter()
            .filter(|t| t.status == TaskStatus::NeedsPlanningReview)
            .collect();
        assert_eq!(parents.len(), 1);
        let subtasks = tasks
            .iter()
            .filter(|t| t.task_type.as_deref() == Some("agentic_subtask"))
            .count();
        assert_eq!(subtasks, 0, "no executable subtasks for an invalid plan");
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn source_input_missing_does_not_spawn_executable_work() {
        let (base, paths) = temp_paths();
        let mut envelope = valid_envelope();
        // Point a source input at a non-existent path inside an approved root.
        let missing = paths.the_cave.join("does_not_exist.json");
        envelope.phases[0].tasks[0].inputs = vec![InputSpec::FileRead {
            path: missing.to_string_lossy().to_string(),
        }];
        let outcome = intake_validated_plan(&paths, &envelope).unwrap();
        match outcome {
            IntakeOutcome::Blocked { code, .. } => {
                assert_eq!(code, "source_input_missing");
            }
            other => panic!("expected Blocked, got {other:?}"),
        }
        // Nothing written — no fake executable work.
        let tasks = read_tasks(&paths).unwrap();
        assert!(
            tasks.is_empty(),
            "no records written when a source is missing"
        );
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn output_root_parent_exists_allows_non_existing_child() {
        let (base, paths) = temp_paths();
        let mut envelope = valid_envelope();
        // A not-yet-created child of the_cave (which exists) is a valid output
        // root — validated by parent-exists, not self-existence (Resolution 8).
        let child = paths.the_cave.join("brand_revamp");
        // Output is the_cave (not the coordination-only none marker), so WS3
        // preflight requires a real input; the explicit output root means this
        // codebase_search does not affect output-root resolution.
        envelope.phases[1].tasks[0].inputs = vec![InputSpec::CodebaseSearch {
            root: Some("source_root".to_string()),
            query: "brand assets".to_string(),
        }];
        // A real (the_cave) output must declare its deliverable truth condition
        // to pass plan validation (MISSING_COMPLETION_CRITERIA otherwise).
        envelope.phases[1].tasks[0].output = Some(OutputSpec {
            kind: OutputKind::TheCave,
            path: Some(child.to_string_lossy().to_string()),
            deliverables: vec!["report.md".to_string()],
            reason: None,
        });
        let outcome = intake_validated_plan(&paths, &envelope).unwrap();
        assert!(
            matches!(outcome, IntakeOutcome::Created { .. }),
            "expected Created, got {outcome:?}"
        );
        assert!(!child.exists(), "child output root not created at intake");
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn test_ws4_omitted_output_defaults_to_the_cave() {
        let (base, paths) = temp_paths();
        let mut envelope = valid_envelope();
        // Omitted output with valid codebase search input
        envelope.phases[0].tasks[0].inputs = vec![InputSpec::CodebaseSearch {
            root: Some("source_root".to_string()),
            query: "some search".to_string(),
        }];
        envelope.phases[0].tasks[0].output = None;

        let outcome = intake_validated_plan(&paths, &envelope).unwrap();
        assert!(matches!(outcome, IntakeOutcome::Created { .. }));

        let tasks = read_tasks(&paths).unwrap();
        let subtask = tasks
            .iter()
            .find(|t| t.task_type.as_deref() == Some("agentic_subtask"))
            .expect("subtask created");
        let resolved = subtask
            .agentic
            .as_ref()
            .unwrap()
            .resolved_inputs
            .as_ref()
            .unwrap();

        assert!(resolved.artifact_write);
        assert!(!resolved.source_root_write);
        assert_eq!(
            resolved.write_scope,
            crate::agentic_types::WriteScope::DeclaredOutputRootOnly
        );
        assert!(!resolved.output_root.path.is_empty());
        assert!(crate::path_safety::contains(
            &paths.the_cave,
            std::path::Path::new(&resolved.output_root.path)
        ));
        assert_ne!(
            std::path::Path::new(&resolved.output_root.path),
            paths.the_cave.as_path(),
            "omitted executable output defaults to a task-specific cave subfolder, not bare the_cave"
        );
        assert!(
            resolved.output_root.path.contains("discover-schema"),
            "task description should seed the default output folder: {}",
            resolved.output_root.path
        );

        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn test_ws4_output_none_creates_no_artifact_destination() {
        let (base, paths) = temp_paths();
        let mut envelope = valid_envelope();
        // output.kind is none (with valid codebase search input)
        envelope.phases[0].tasks[0].inputs = vec![InputSpec::CodebaseSearch {
            root: Some("source_root".to_string()),
            query: "some search".to_string(),
        }];
        envelope.phases[0].tasks[0].output = Some(OutputSpec {
            kind: OutputKind::None,
            path: None,
            deliverables: vec![],
            reason: Some("coordination-only".to_string()),
        });

        let outcome = intake_validated_plan(&paths, &envelope).unwrap();
        assert!(matches!(outcome, IntakeOutcome::Created { .. }));

        let tasks = read_tasks(&paths).unwrap();
        let subtask = tasks
            .iter()
            .find(|t| t.task_type.as_deref() == Some("agentic_subtask"))
            .expect("subtask created");
        let resolved = subtask
            .agentic
            .as_ref()
            .unwrap()
            .resolved_inputs
            .as_ref()
            .unwrap();

        assert!(!resolved.artifact_write);
        assert!(!resolved.source_root_write);
        assert_eq!(resolved.write_scope, crate::agentic_types::WriteScope::None);
        assert!(resolved.output_root.path.is_empty());

        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn test_ws4_coding_with_source_root_write() {
        let (base, paths) = temp_paths();
        let mut envelope = valid_envelope();
        // The phase_build task authors a source_root_write output; its derived
        // soul must be the source-writing specialist. GENERALIST remains a
        // fallback only when no specialist can satisfy the requirements.
        envelope.phases[1].tasks[0].inputs = vec![InputSpec::CodebaseSearch {
            root: Some("source_root".to_string()),
            query: "some search".to_string(),
        }];
        envelope.phases[1].tasks[0].output = Some(OutputSpec {
            kind: OutputKind::SourceRootWrite,
            path: Some("src/gen".to_string()),
            deliverables: vec![],
            reason: None,
        });

        let outcome = intake_validated_plan(&paths, &envelope).unwrap();
        assert!(matches!(outcome, IntakeOutcome::Created { .. }));

        let tasks = read_tasks(&paths).unwrap();
        let subtask = tasks
            .iter()
            .find(|t| t.description == "Build report")
            .expect("source-writing subtask created");
        assert_eq!(
            subtask.agentic.as_ref().unwrap().soul_id.as_deref(),
            Some("CODING"),
            "derived soul must allow source_root_write"
        );
        let resolved = subtask
            .agentic
            .as_ref()
            .unwrap()
            .resolved_inputs
            .as_ref()
            .unwrap();

        assert!(resolved.artifact_write);
        assert!(resolved.source_root_write);
        assert_eq!(
            resolved.write_scope,
            crate::agentic_types::WriteScope::DeclaredOutputRootOnly
        );
        assert!(crate::path_safety::contains(
            &paths.source_root,
            std::path::Path::new(&resolved.output_root.path)
        ));

        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn test_ws4_source_paths_do_not_influence_output_root() {
        let (base, paths) = temp_paths();
        let input_a = paths.source_root.join("a.rs");
        let input_b = paths.source_root.join("b.rs");
        fs::create_dir_all(&paths.source_root).unwrap();
        fs::write(&input_a, "// a").unwrap();
        fs::write(&input_b, "// b").unwrap();

        let task_a = TaskPlan {
            description: "Task A".to_string(),
            completion_criteria: criteria("criteria"),
            inputs: vec![InputSpec::FileRead {
                path: input_a.to_string_lossy().to_string(),
            }],
            output: None,
            ..Default::default()
        };

        let task_b = TaskPlan {
            description: "Task B".to_string(),
            completion_criteria: criteria("criteria"),
            inputs: vec![InputSpec::FileRead {
                path: input_b.to_string_lossy().to_string(),
            }],
            output: None,
            ..Default::default()
        };

        let resolved_a = resolve_task_inputs(&task_a, &paths).unwrap();
        let resolved_b = resolve_task_inputs(&task_b, &paths).unwrap();

        assert!(crate::path_safety::contains(
            &paths.the_cave,
            std::path::Path::new(&resolved_a.output_root.path)
        ));
        assert!(crate::path_safety::contains(
            &paths.the_cave,
            std::path::Path::new(&resolved_b.output_root.path)
        ));
        assert_ne!(
            resolved_a.output_root.path, resolved_b.output_root.path,
            "different tasks receive isolated default cave folders"
        );
        assert!(resolved_a.output_root.path.contains("task-a"));
        assert!(resolved_b.output_root.path.contains("task-b"));
        assert!(!resolved_a.output_root.path.ends_with("a.rs"));
        assert!(!resolved_b.output_root.path.ends_with("b.rs"));
        let _ = fs::remove_dir_all(base);
    }

    // Regression (2026-07-02 incident): the live planner authors deliverables
    // exclusively as canonical `output.deliverables`. Intake used to map only
    // the legacy `expectedDeliverables` field, so every subtask materialized
    // with an empty deliverable list — the worker was never told what to
    // produce and the verifier hard-blocked all submissions with
    // "no expected deliverables declared".
    #[test]
    fn intake_maps_canonical_output_deliverables_into_subtask_metadata() {
        let (base, paths) = temp_paths();
        fs::create_dir_all(&paths.source_root).unwrap();
        let input_file = paths.source_root.join("package.json");
        fs::write(&input_file, "{}").unwrap();

        let envelope = PlanEnvelope {
            user_request: "Security audit".to_string(),
            intent_summary: "Audit the repo".to_string(),
            parent_completion_criteria: criteria("audit done"),
            phases: vec![phase(
                "phase_1",
                None,
                vec![TaskPlan {
                    description: "Inventory the application stack".to_string(),
                    completion_criteria: criteria("inventory produced"),
                    evidence_requirements: vec![evidence("inventory", "file_artifact")],
                    inputs: vec![InputSpec::FileRead {
                        path: input_file.to_string_lossy().to_string(),
                    }],
                    output: Some(OutputSpec {
                        kind: OutputKind::TheCave,
                        path: Some("task-folder".to_string()),
                        deliverables: vec!["inventory.md".to_string(), "evidence.json".to_string()],
                        reason: None,
                    }),
                    ..Default::default()
                }],
            )],
            ..Default::default()
        };

        let outcome = intake_validated_plan(&paths, &envelope).unwrap();
        assert!(matches!(outcome, IntakeOutcome::Created { .. }));

        let tasks = read_tasks(&paths).unwrap();
        let subtask = tasks
            .iter()
            .find(|t| t.task_type.as_deref() == Some("agentic_subtask"))
            .expect("subtask materialized");
        let metadata = subtask.agentic.as_ref().unwrap();
        let output_root = &metadata.resolved_inputs.as_ref().unwrap().output_root;
        assert!(!output_root.path.is_empty());

        let deliverables = &metadata.expected_deliverables;
        assert_eq!(
            deliverables.len(),
            2,
            "canonical output.deliverables must materialize into metadata"
        );
        for (deliverable, name) in deliverables.iter().zip(["inventory.md", "evidence.json"]) {
            assert_eq!(deliverable.id, name);
            assert!(matches!(deliverable.kind, ExpectedDeliverableKind::File));
            let expected_path = std::path::Path::new(&output_root.path).join(name);
            assert_eq!(
                deliverable.path,
                expected_path.to_string_lossy(),
                "deliverable must resolve to the declared name under the output root"
            );
            // The cave root exists on disk, so containment is provable there.
            assert!(
                crate::path_safety::contains(
                    &paths.the_cave,
                    std::path::Path::new(&deliverable.path)
                ),
                "deliverable path {} must live under the cave",
                deliverable.path
            );
        }
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn canonical_deliverables_dedupe_against_legacy_and_confine_escaping_names() {
        let root = ResolvedOutputRoot {
            path: "C:\\cave\\task-x".to_string(),
            approved_root: true,
        };
        let task = TaskPlan {
            description: "Dedupe test".to_string(),
            completion_criteria: criteria("done"),
            expected_deliverables: vec![DeliverableSpec {
                id: "inventory.md".to_string(),
                kind: "file".to_string(),
                path: Some("C:\\cave\\task-x\\inventory.md".to_string()),
            }],
            output: Some(OutputSpec {
                kind: OutputKind::TheCave,
                path: Some("task-x".to_string()),
                deliverables: vec!["inventory.md".to_string(), "../../escape.md".to_string()],
                reason: None,
            }),
            ..Default::default()
        };

        let deliverables = expected_deliverables_for_task(&task, &root);
        // Legacy entry survives; the canonical duplicate collapses into it.
        assert_eq!(deliverables.len(), 2);
        assert_eq!(deliverables[0].id, "inventory.md");
        // The escaping name is confined to its file name under the root.
        assert_eq!(deliverables[1].id, "../../escape.md");
        let confined = std::path::Path::new(&root.path).join("escape.md");
        assert_eq!(
            deliverables[1].path,
            confined.to_string_lossy(),
            "escaping names must be confined to their file name under the root"
        );
        assert!(!deliverables[1].path.contains(".."));
    }

    #[test]
    fn coordination_only_output_contributes_no_deliverables() {
        let root = ResolvedOutputRoot {
            path: String::new(),
            approved_root: true,
        };
        let task = TaskPlan {
            description: "Coordination".to_string(),
            completion_criteria: criteria("done"),
            output: Some(OutputSpec {
                kind: OutputKind::None,
                path: None,
                deliverables: vec!["stray.md".to_string()],
                reason: Some("coordination-only".to_string()),
            }),
            ..Default::default()
        };
        assert!(expected_deliverables_for_task(&task, &root).is_empty());
    }

    #[test]
    fn test_ws4_old_incident_regression() {
        let (base, paths) = temp_paths();
        fs::create_dir_all(&paths.source_root).unwrap();

        // 1. Repaired incident: valid inputs + omitted output
        let input_file = paths.source_root.join("main.rs");
        fs::write(&input_file, "// main").unwrap();

        let repaired_envelope = PlanEnvelope {
            user_request: "Incident fix".to_string(),
            intent_summary: "fix".to_string(),
            parent_completion_criteria: criteria("done"),
            phases: vec![phase(
                "phase_1",
                None,
                vec![TaskPlan {
                    description: "Repaired task".to_string(),
                    completion_criteria: criteria("done"),
                    evidence_requirements: vec![evidence("proof", "inline_analysis")],
                    inputs: vec![InputSpec::FileRead {
                        path: input_file.to_string_lossy().to_string(),
                    }],
                    output: None,
                    ..Default::default()
                }],
            )],
            ..Default::default()
        };

        let outcome = intake_validated_plan(&paths, &repaired_envelope).unwrap();
        assert!(matches!(outcome, IntakeOutcome::Created { .. }));

        let tasks = read_tasks(&paths).unwrap();
        let subtask = tasks
            .iter()
            .find(|t| t.task_type.as_deref() == Some("agentic_subtask"))
            .expect("subtask materialized");
        let resolved = subtask
            .agentic
            .as_ref()
            .unwrap()
            .resolved_inputs
            .as_ref()
            .unwrap();
        assert!(!resolved.output_root.path.is_empty());
        assert!(crate::path_safety::contains(
            &paths.the_cave,
            std::path::Path::new(&resolved.output_root.path)
        ));

        // Clear authoritative task rows for the independent second scenario.
        write_tasks(&paths, &[]).unwrap();

        // 2. Raw incident: empty inputs + omitted output
        let raw_envelope = PlanEnvelope {
            user_request: "Incident raw".to_string(),
            intent_summary: "raw".to_string(),
            parent_completion_criteria: criteria("done"),
            phases: vec![phase(
                "phase_1",
                None,
                vec![TaskPlan {
                    description: "Raw task".to_string(),
                    completion_criteria: criteria("done"),
                    evidence_requirements: vec![evidence("proof", "inline_analysis")],
                    inputs: vec![],
                    output: None,
                    ..Default::default()
                }],
            )],
            ..Default::default()
        };

        let raw_outcome = intake_validated_plan(&paths, &raw_envelope).unwrap();
        let codes = match raw_outcome {
            IntakeOutcome::NeedsPlanningReview {
                validation_codes, ..
            } => validation_codes,
            other => panic!("expected NeedsPlanningReview, got {other:?}"),
        };
        assert!(codes.contains(&"EMPTY_INPUTS".to_string()));

        let tasks_raw = read_tasks(&paths).unwrap();
        let subtask_count = tasks_raw
            .iter()
            .filter(|t| t.task_type.as_deref() == Some("agentic_subtask"))
            .count();
        assert_eq!(subtask_count, 0);

        let _ = fs::remove_dir_all(base);
    }

    // -----------------------------------------------------------------------
    // WS5 — external_read held-grant state
    // -----------------------------------------------------------------------

    /// A correctly-authored external_read task (Worked Examples §6): a real
    /// in-root input plus a grant-gated out-of-root read, writing to the_cave.
    fn external_read_task() -> TaskPlan {
        TaskPlan {
            description: "Compare this repo to the controller checkout".to_string(),
            completion_criteria: criteria("diff produced"),
            evidence_requirements: vec![evidence("diff", "file_artifact")],
            inputs: vec![
                InputSpec::CodebaseSearch {
                    root: Some("source_root".to_string()),
                    query: "tool transport emit arbitration".to_string(),
                },
                InputSpec::ExternalRead {
                    path: "E:\\code_dweller_controller".to_string(),
                    grant_required: true,
                },
            ],
            output: Some(OutputSpec {
                kind: OutputKind::TheCave,
                path: Some("research/controller-divergence".to_string()),
                deliverables: vec!["diff.md".to_string()],
                reason: None,
            }),
            ..Default::default()
        }
    }

    fn external_read_envelope(tasks: Vec<TaskPlan>) -> PlanEnvelope {
        PlanEnvelope {
            user_request: "compare repos".to_string(),
            intent_summary: "Compare repositories".to_string(),
            parent_completion_criteria: criteria("Deliver the comparison"),
            phases: vec![phase("phase_compare", None, tasks)],
            ..Default::default()
        }
    }

    fn only_subtask(paths: &CodeDwellerPaths) -> TaskBoardTask {
        read_tasks(paths)
            .unwrap()
            .into_iter()
            .find(|t| t.task_type.as_deref() == Some("agentic_subtask"))
            .expect("one agentic subtask")
    }

    // Test A — a correct external_read passes WS3, materializes into the held
    // state (NOT failure review, NOT a worker), and records the requested root.
    #[test]
    fn ws5_external_read_materializes_held_and_creates_no_worker() {
        let (base, paths) = temp_paths();
        let outcome =
            intake_validated_plan(&paths, &external_read_envelope(vec![external_read_task()]))
                .unwrap();
        assert!(
            matches!(outcome, IntakeOutcome::Created { .. }),
            "well-formed: {outcome:?}"
        );
        let sub = only_subtask(&paths);
        assert_eq!(sub.status, TaskStatus::BlockedPendingExternalReadGrant);
        // Held, never failure review.
        assert_ne!(sub.status, TaskStatus::FailedPendingReview);
        let meta = sub.agentic.as_ref().unwrap();
        assert_eq!(
            meta.blocked_reason.as_deref(),
            Some("awaiting_external_read_grant")
        );
        assert_eq!(
            meta.external_read_requests,
            vec!["E:\\code_dweller_controller".to_string()]
        );
        // No worker lane was created — nothing spawned.
        assert!(meta.lane_state.is_none());
        let _ = fs::remove_dir_all(base);
    }

    // Test B — granting resumes the task to Queued (where the pump spawns it).
    // No planner rerun / preflight rerun / task recreation: the same record is
    // transitioned in place.
    #[test]
    fn ws5_grant_resumes_task_to_queued() {
        let (base, paths) = temp_paths();
        intake_validated_plan(&paths, &external_read_envelope(vec![external_read_task()])).unwrap();
        let mut tasks = read_tasks(&paths).unwrap();
        let original_id = only_subtask(&paths).task_id;
        let sub = tasks.iter_mut().find(|t| t.task_id == original_id).unwrap();
        apply_external_read_grant(sub).unwrap();
        assert_eq!(sub.status, TaskStatus::Queued);
        assert!(sub.agentic.as_ref().unwrap().blocked_reason.is_none());
        write_tasks(&paths, &tasks).unwrap();
        // Same task id — not recreated.
        assert_eq!(only_subtask(&paths).task_id, original_id);
        let subtask_count = read_tasks(&paths)
            .unwrap()
            .iter()
            .filter(|t| t.task_type.as_deref() == Some("agentic_subtask"))
            .count();
        assert_eq!(subtask_count, 1);
        let _ = fs::remove_dir_all(base);
    }

    // Test C — denial terminates cleanly (Cancelled): never failure review, no
    // reviewer work, no retry.
    #[test]
    fn ws5_denial_terminates_cleanly_without_review() {
        let (base, paths) = temp_paths();
        intake_validated_plan(&paths, &external_read_envelope(vec![external_read_task()])).unwrap();
        let mut tasks = read_tasks(&paths).unwrap();
        let id = only_subtask(&paths).task_id;
        let sub = tasks.iter_mut().find(|t| t.task_id == id).unwrap();
        apply_external_read_denial(sub, "user denied").unwrap();
        assert_eq!(sub.status, TaskStatus::Cancelled);
        assert_ne!(sub.status, TaskStatus::FailedPendingReview);
        assert_eq!(
            sub.agentic.as_ref().unwrap().blocked_reason.as_deref(),
            Some("external_read_grant_denied")
        );
        assert!(is_terminal(&sub.status));
        let _ = fs::remove_dir_all(base);
    }

    fn is_terminal(status: &TaskStatus) -> bool {
        matches!(
            status,
            TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Cancelled
        )
    }

    // Grant/deny only act on a held task — a stray decision can never disturb a
    // queued/executing task.
    #[test]
    fn ws5_grant_rejects_non_held_task() {
        let mut task = blank_task(
            "t-queued".to_string(),
            "queued".to_string(),
            TaskStatus::Queued,
            "agentic-intake",
        );
        assert!(apply_external_read_grant(&mut task).is_err());
        assert!(apply_external_read_denial(&mut task, "x").is_err());
    }

    // Test F (regression) — two simultaneous external_read tasks. Granting one
    // must not unblock the other: resume is by explicit task id.
    #[test]
    fn ws5_two_held_tasks_grant_one_leaves_other_held() {
        let (base, paths) = temp_paths();
        let mut t2 = external_read_task();
        t2.description = "Second cross-repo compare".to_string();
        // Distinct deliverable id keeps DANGLING_DELIVERABLE decidable.
        t2.output = Some(OutputSpec {
            kind: OutputKind::TheCave,
            path: Some("research/controller-divergence-2".to_string()),
            deliverables: vec!["diff2.md".to_string()],
            reason: None,
        });
        intake_validated_plan(
            &paths,
            &external_read_envelope(vec![external_read_task(), t2]),
        )
        .unwrap();
        let mut tasks = read_tasks(&paths).unwrap();
        let held: Vec<String> = tasks
            .iter()
            .filter(|t| t.status == TaskStatus::BlockedPendingExternalReadGrant)
            .map(|t| t.task_id.clone())
            .collect();
        assert_eq!(held.len(), 2, "both materialize held");
        let grant_id = held[0].clone();
        let other_id = held[1].clone();
        let registry = crate::external_read_grants::GrantRegistry::default();
        {
            let sub = tasks.iter_mut().find(|t| t.task_id == grant_id).unwrap();
            for root in sub.agentic.as_ref().unwrap().external_read_requests.clone() {
                registry.record_grant(&grant_id, &root);
            }
            apply_external_read_grant(sub).unwrap();
        }
        let granted = tasks.iter().find(|t| t.task_id == grant_id).unwrap();
        let other = tasks.iter().find(|t| t.task_id == other_id).unwrap();
        assert_eq!(granted.status, TaskStatus::Queued);
        assert_eq!(other.status, TaskStatus::BlockedPendingExternalReadGrant);
        // Registry scoping: grant for task A's root does not authorize task B.
        let root = "E:\\code_dweller_controller";
        assert!(registry.is_granted(&grant_id, root));
        assert!(!registry.is_granted(&other_id, root));
        let _ = fs::remove_dir_all(base);
    }

    // Test G (restart safety) — grants are not persisted by design; the HELD
        // STATUS is. Re-opening the SQLite store returns the held state, so
    // the task waits again for an explicit decision.
    #[test]
    fn ws5_held_state_survives_restart_as_waiting() {
        let (base, paths) = temp_paths();
        intake_validated_plan(&paths, &external_read_envelope(vec![external_read_task()])).unwrap();
        // Simulate restart: a fresh read of the persisted board.
        let reread = only_subtask(&paths);
        assert_eq!(reread.status, TaskStatus::BlockedPendingExternalReadGrant);
        assert_eq!(
            reread.agentic.as_ref().unwrap().external_read_requests,
            vec!["E:\\code_dweller_controller".to_string()]
        );
        let _ = fs::remove_dir_all(base);
    }

    // Test E (regression) — a normal file_read task is unaffected: it
    // materializes Queued, not held.
    #[test]
    fn ws5_normal_file_read_task_is_not_held() {
        let (base, paths) = temp_paths();
        // A real in-root file so file_read resolution succeeds.
        let file = paths.source_root.join("input.rs");
        fs::create_dir_all(&paths.source_root).unwrap();
        fs::write(&file, "// x").unwrap();
        let normal = TaskPlan {
            description: "Read a local file".to_string(),
            completion_criteria: criteria("read"),
            evidence_requirements: vec![evidence("notes", "file_artifact")],
            inputs: vec![InputSpec::FileRead {
                path: file.to_string_lossy().to_string(),
            }],
            output: Some(OutputSpec {
                kind: OutputKind::TheCave,
                path: Some("research/local".to_string()),
                deliverables: vec!["notes.md".to_string()],
                reason: None,
            }),
            ..Default::default()
        };
        intake_validated_plan(&paths, &external_read_envelope(vec![normal])).unwrap();
        let sub = only_subtask(&paths);
        assert_eq!(sub.status, TaskStatus::Queued);
        assert!(sub
            .agentic
            .as_ref()
            .unwrap()
            .external_read_requests
            .is_empty());
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn unavailable_user_direct_preflight_has_no_persistence_or_event_side_effect() {
        let (base, paths) = temp_paths();
        paths.ensure_directories().unwrap();
        let tasks_before = read_tasks(&paths).unwrap();
        let logs_before = fs::read_dir(&paths.logs).unwrap().count();

        let error = ensure_user_direct_subagent_preflight("user-direct", false).unwrap_err();
        assert!(matches!(error, CommandError::SubagentExecutionUnavailable(_)));
        assert_eq!(read_tasks(&paths).unwrap().len(), tasks_before.len());
        assert_eq!(fs::read_dir(&paths.logs).unwrap().count(), logs_before);
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn fresh_and_direct_status_paths_reject_legacy_delegated_without_persisting_it() {
        let (base, paths) = temp_paths();
        paths.ensure_directories().unwrap();
        let error = ensure_fresh_task_status_supported(TaskStatus::LegacyDelegated).unwrap_err();
        assert!(matches!(error, CommandError::LegacyDelegatedUnsupported(_)));

        let queued: TaskBoardTask = serde_json::from_value(json!({
            "id":"task-status-guard",
            "taskId":"task-status-guard",
            "description":"guard status",
            "status":"queued",
            "created":"2026-01-01T00:00:00Z",
            "source":"agentic-intake"
        }))
        .unwrap();
        mutate_tasks(&paths, |tasks| {
            tasks.push(queued);
            Ok(())
        })
        .unwrap();
        let error = mutate_tasks(&paths, |tasks| {
            tasks[0].status = TaskStatus::LegacyDelegated;
            Ok(())
        })
        .unwrap_err();
        assert!(matches!(error, CommandError::LegacyDelegatedUnsupported(_)));
        assert_eq!(read_tasks(&paths).unwrap()[0].status, TaskStatus::Queued);
        let _ = fs::remove_dir_all(base);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release_binding_recorded(
        state: &TaskBoardState,
        task_id: &str,
        releases: &mut Vec<(String, String)>,
    ) -> CommandResult<Option<String>> {
        release_task_binding_with_emitter(state, task_id, |released_task, agent_id| {
            releases.push((released_task.to_string(), agent_id.to_string()));
            Ok(())
        })
    }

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
        // Absent host_message_id defaults to None (no migration needed).
        assert!(task.host_message_id.is_none());

        // Missing pre-existing optional/defaulted agentic fields still default.
        assert!(task.agentic.is_none());
        assert!(task.phase_registry.is_none());
        assert!(task.completion_criteria.is_none());
        assert!(task.state_history.is_empty());
    }

    #[test]
    fn create_request_parses_and_persists_host_message_id() {
        // Chat (agentic/code) launch supplies the host bubble id; it must parse
        // off the camelCase IPC payload and survive the persistence round-trip
        // (write_tasks/read_tasks use the same serde path).
        let request: CreateTaskRequest = serde_json::from_value(serde_json::json!({
            "description": "wire the agentic toggle",
            "status": "queued",
            "source": "chat-agentic",
            "priority": "normal",
            "hostMessageId": "assistant-notice-42",
        }))
        .expect("create request parses");
        assert_eq!(
            request.host_message_id.as_deref(),
            Some("assistant-notice-42")
        );

        // The task built from it carries the id, and a serialize→deserialize
        // (the persistence path) preserves it under the camelCase key.
        let task = blank_task(
            "task-x".to_string(),
            request.description.clone(),
            TaskStatus::Queued,
            "chat-agentic",
        );
        let task = TaskBoardTask {
            host_message_id: request.host_message_id.clone(),
            ..task
        };
        let json = serde_json::to_string(&task).expect("serialize");
        assert!(json.contains("\"hostMessageId\":\"assistant-notice-42\""));
        let restored: TaskBoardTask = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(
            restored.host_message_id.as_deref(),
            Some("assistant-notice-42")
        );
    }

    #[test]
    fn direct_board_tasks_enter_intake_but_non_direct_sources_do_not() {
        assert_eq!(
            initial_intake_status_for_source("user-direct"),
            TaskIntakeStatus::Needed
        );
        assert_eq!(
            initial_intake_status_for_source("agentic-intake"),
            TaskIntakeStatus::NotRequired
        );
        assert_eq!(
            initial_intake_status_for_source("failure-lane-prerequisite"),
            TaskIntakeStatus::NotRequired
        );
    }

    #[test]
    fn review_statuses_are_archivable_but_active_work_is_not() {
        assert!(can_archive_task_status(&TaskStatus::NeedsPlanningReview));
        assert!(can_archive_task_status(&TaskStatus::PendingAgentReview));
        assert!(can_archive_task_status(&TaskStatus::Completed));
        assert!(can_archive_task_status(&TaskStatus::FailedPendingReview));
        assert!(can_archive_task_status(&TaskStatus::AwaitingUserReview));
        assert!(can_archive_task_status(&TaskStatus::PendingUserReview));
        assert!(can_archive_task_status(
            &TaskStatus::BlockedPendingExternalReadGrant
        ));
        assert!(!can_archive_task_status(&TaskStatus::Queued));
        assert!(!can_archive_task_status(&TaskStatus::Active));
        assert!(!can_archive_task_status(&TaskStatus::Active));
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

    #[test]
    fn terminal_statuses_are_binding_releasing() {
        assert!(is_binding_releasing_status(&TaskStatus::Completed));
        assert!(is_binding_releasing_status(&TaskStatus::Failed));
        assert!(is_binding_releasing_status(&TaskStatus::Cancelled));
        assert!(!is_binding_releasing_status(&TaskStatus::Queued));
        assert!(!is_binding_releasing_status(&TaskStatus::Active));
        assert!(!is_binding_releasing_status(&TaskStatus::Active));
        assert!(!is_binding_releasing_status(&TaskStatus::PendingUserReview));
    }

    #[test]
    fn bound_task_release_clears_both_binding_maps() {
        let state = TaskBoardState::default();
        let mut releases = Vec::new();
        reserve_binding(&state, "CAVEMAN", "task-bound-1").expect("reserve");
        assert_eq!(
            task_bound(&state, "task-bound-1").as_deref(),
            Some("CAVEMAN")
        );
        assert_eq!(
            held_binding(&state, "CAVEMAN").as_deref(),
            Some("task-bound-1")
        );

        let agent = release_binding_recorded(&state, "task-bound-1", &mut releases)
            .expect("canonical task-scoped release core");
        assert_eq!(agent.as_deref(), Some("CAVEMAN"));
        assert!(task_bound(&state, "task-bound-1").is_none());
        assert!(held_binding(&state, "CAVEMAN").is_none());
        // Both maps empty after cancel/complete-style release.
        let registry = state.bindings.lock().unwrap();
        assert!(registry.agent_to_task.is_empty());
        assert!(registry.task_to_agent.is_empty());
        assert_eq!(
            releases,
            vec![("task-bound-1".to_string(), "CAVEMAN".to_string())]
        );
    }

    #[test]
    fn unbound_task_release_is_idempotent_no_op() {
        let state = TaskBoardState::default();
        let mut releases = Vec::new();
        // Queued/unbound cancel path: dissolution must succeed without error.
        assert!(
            release_binding_recorded(&state, "task-never-bound", &mut releases)
                .expect("first canonical no-op release")
                .is_none()
        );
        assert!(task_bound(&state, "task-never-bound").is_none());
        // Second call remains safe (defensive cleanup for already-unbound).
        assert!(
            release_binding_recorded(&state, "task-never-bound", &mut releases)
                .expect("second canonical no-op release")
                .is_none()
        );
        assert!(releases.is_empty());
    }

    #[test]
    fn defensive_completed_and_failed_cleanup_clears_stale_bindings() {
        let state = TaskBoardState::default();
        let mut releases = Vec::new();
        reserve_binding(&state, "WORKER-A", "task-stale-complete").expect("reserve");
        // Simulate completed transition cleanup (same pure map clear the command uses).
        assert!(is_binding_releasing_status(&TaskStatus::Completed));
        assert_eq!(
            release_binding_recorded(&state, "task-stale-complete", &mut releases)
                .expect("completed-task canonical release")
                .as_deref(),
            Some("WORKER-A")
        );
        assert!(task_bound(&state, "task-stale-complete").is_none());

        reserve_binding(&state, "WORKER-B", "task-stale-fail").expect("reserve");
        assert!(is_binding_releasing_status(&TaskStatus::Failed));
        assert_eq!(
            release_binding_recorded(&state, "task-stale-fail", &mut releases)
                .expect("failed-task canonical release")
                .as_deref(),
            Some("WORKER-B")
        );
        assert!(task_bound(&state, "task-stale-fail").is_none());
        assert!(held_binding(&state, "WORKER-B").is_none());
        assert_eq!(releases.len(), 2);
    }

    #[test]
    fn archive_removal_style_release_leaves_no_registry_entry() {
        let state = TaskBoardState::default();
        let mut releases = Vec::new();
        reserve_binding(&state, "CAVEMAN", "task-archive-me").expect("reserve");
        // task_board_remove_task calls release_task_binding_inner → maps clear.
        let agent = release_binding_recorded(&state, "task-archive-me", &mut releases)
            .expect("archive canonical release");
        assert_eq!(agent.as_deref(), Some("CAVEMAN"));
        assert!(task_bound(&state, "task-archive-me").is_none());
        assert!(held_binding(&state, "CAVEMAN").is_none());
        let registry = state.bindings.lock().unwrap();
        assert!(!registry.task_to_agent.contains_key("task-archive-me"));
        assert!(!registry.agent_to_task.contains_key("CAVEMAN"));
        assert_eq!(releases.len(), 1);
    }

    #[test]
    fn freed_agent_can_bind_newly_queued_task_without_orphan_recovery() {
        let state = TaskBoardState::default();
        let mut releases = Vec::new();
        reserve_binding(&state, "CAVEMAN", "task-old").expect("first bind");
        // Cancel/complete releases binding (normal path, not orphan recovery).
        assert_eq!(
            release_binding_recorded(&state, "task-old", &mut releases)
                .expect("canonical release before rebind")
                .as_deref(),
            Some("CAVEMAN")
        );
        // Immediate rebind of a newly queued task must succeed.
        reserve_binding(&state, "CAVEMAN", "task-new").expect("rebind without orphan recovery");
        assert_eq!(task_bound(&state, "task-new").as_deref(), Some("CAVEMAN"));
        assert_eq!(held_binding(&state, "CAVEMAN").as_deref(), Some("task-new"));
        // Old task must not remain in either map.
        assert!(task_bound(&state, "task-old").is_none());
        assert_eq!(releases.len(), 1);
    }
}
