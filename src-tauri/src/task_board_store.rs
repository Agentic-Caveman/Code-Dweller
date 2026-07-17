use crate::{
    agentic_plan::{PlanEnvelope, ValidationResult},
    agentic_types::DeliverableRecord,
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
    task_board::{TaskBoardTask, TaskStateTransition, TaskStatus},
};
use chrono::{DateTime, Local};
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::PathBuf,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};
use uuid::Uuid;

const SCHEMA_VERSION: i64 = 3;
const DB_FILE_NAME: &str = "task-board.sqlite";

const SCHEMA_V1: &str = r#"
CREATE TABLE IF NOT EXISTS tasks (
    task_id TEXT PRIMARY KEY,
    parent_task_id TEXT NULL,
    phase_id TEXT NULL,
    title TEXT NOT NULL,
    description TEXT NOT NULL,
    status TEXT NOT NULL,
    source TEXT NOT NULL,
    priority TEXT NULL,
    assigned_soul_id TEXT NULL,
    current_attempt_id TEXT NULL,
    host_message_id TEXT NULL,
    completion_criteria TEXT NULL,
    agentic_metadata_json TEXT NULL,
    phase_registry_json TEXT NULL,
    reviewer_notes TEXT NULL,
    agent_summary TEXT NULL,
    error TEXT NULL,
    created_at TEXT NOT NULL,
    queued_at TEXT NULL,
    state_changed_at TEXT NOT NULL,
    completed_at TEXT NULL,
    cancelled_at TEXT NULL,
    interrupted_at TEXT NULL,
    has_unread_activity INTEGER NOT NULL DEFAULT 0,
    task_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS task_attempts (
    attempt_id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL,
    attempt_number INTEGER NOT NULL,
    run_id TEXT NOT NULL UNIQUE,
    request_id TEXT NULL UNIQUE,
    worker_instance_id TEXT NOT NULL,
    soul_id TEXT NOT NULL,
    route_kind TEXT NOT NULL,
    runtime_substate TEXT NOT NULL,
    status TEXT NOT NULL,
    started_at TEXT NOT NULL,
    inference_expected_at TEXT NULL,
    request_registered_at TEXT NULL,
    last_token_at TEXT NULL,
    ended_at TEXT NULL,
    cancel_requested_at TEXT NULL,
    failure_class TEXT NULL,
    error TEXT NULL,
    FOREIGN KEY(task_id) REFERENCES tasks(task_id) ON DELETE CASCADE,
    UNIQUE(task_id, attempt_number)
);

CREATE TABLE IF NOT EXISTS task_transitions (
    transition_id INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id TEXT NOT NULL,
    attempt_id TEXT NULL,
    from_status TEXT NOT NULL,
    to_status TEXT NOT NULL,
    actor TEXT NULL,
    reason TEXT NULL,
    occurred_at TEXT NOT NULL,
    FOREIGN KEY(task_id) REFERENCES tasks(task_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS workflow_phases (
    workflow_id TEXT NOT NULL,
    phase_id TEXT NOT NULL,
    title TEXT NULL,
    description TEXT NOT NULL,
    state TEXT NOT NULL,
    position INTEGER NOT NULL,
    completion_criteria_json TEXT NULL,
    PRIMARY KEY(workflow_id, phase_id)
);

CREATE TABLE IF NOT EXISTS phase_dependencies (
    workflow_id TEXT NOT NULL,
    phase_id TEXT NOT NULL,
    depends_on_phase_id TEXT NOT NULL,
    PRIMARY KEY(workflow_id, phase_id, depends_on_phase_id)
);

CREATE TABLE IF NOT EXISTS deliverables (
    deliverable_id TEXT NOT NULL,
    task_id TEXT NOT NULL,
    attempt_id TEXT NULL,
    kind TEXT NOT NULL,
    path TEXT NOT NULL,
    summary TEXT NOT NULL,
    accepted_at TEXT NOT NULL,
    PRIMARY KEY(task_id, deliverable_id),
    FOREIGN KEY(task_id) REFERENCES tasks(task_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS schema_migrations (
    version INTEGER PRIMARY KEY,
    applied_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_tasks_status ON tasks(status);
CREATE INDEX IF NOT EXISTS idx_tasks_parent_phase ON tasks(parent_task_id, phase_id);
CREATE INDEX IF NOT EXISTS idx_attempts_task_status ON task_attempts(task_id, status);
CREATE INDEX IF NOT EXISTS idx_attempts_request ON task_attempts(request_id);
CREATE INDEX IF NOT EXISTS idx_transitions_task ON task_transitions(task_id, occurred_at);
"#;

const SCHEMA_V2: &str = r#"
CREATE TABLE IF NOT EXISTS workflow_revisions (
    revision_id TEXT PRIMARY KEY,
    workflow_id TEXT NOT NULL,
    revision_number INTEGER NOT NULL,
    source TEXT NOT NULL CHECK(source IN ('caveman', 'user_edit')),
    status TEXT NOT NULL CHECK(status IN ('draft', 'accepted', 'rejected', 'superseded')),
    created_at TEXT NOT NULL,
    accepted_at TEXT NULL,
    base_revision_id TEXT NULL,
    plan_json TEXT NOT NULL,
    validation_json TEXT NOT NULL,
    materialized_parent_task_id TEXT NULL,
    UNIQUE(workflow_id, revision_number),
    FOREIGN KEY(base_revision_id) REFERENCES workflow_revisions(revision_id)
);

CREATE TABLE IF NOT EXISTS revision_phases (
    revision_id TEXT NOT NULL,
    phase_id TEXT NOT NULL,
    position INTEGER NOT NULL,
    description TEXT NOT NULL,
    completion_criteria_json TEXT NOT NULL,
    PRIMARY KEY(revision_id, phase_id),
    FOREIGN KEY(revision_id) REFERENCES workflow_revisions(revision_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS revision_tasks (
    revision_id TEXT NOT NULL,
    task_id TEXT NOT NULL,
    phase_id TEXT NOT NULL,
    position INTEGER NOT NULL,
    title TEXT NOT NULL,
    description TEXT NOT NULL,
    completion_criteria_json TEXT NOT NULL,
    task_json TEXT NOT NULL,
    PRIMARY KEY(revision_id, task_id),
    FOREIGN KEY(revision_id, phase_id) REFERENCES revision_phases(revision_id, phase_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS revision_dependencies (
    revision_id TEXT NOT NULL,
    phase_id TEXT NOT NULL,
    depends_on_phase_id TEXT NOT NULL,
    PRIMARY KEY(revision_id, phase_id, depends_on_phase_id),
    FOREIGN KEY(revision_id, phase_id) REFERENCES revision_phases(revision_id, phase_id) ON DELETE CASCADE,
    FOREIGN KEY(revision_id, depends_on_phase_id) REFERENCES revision_phases(revision_id, phase_id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_workflow_revisions_status
    ON workflow_revisions(workflow_id, status, revision_number);
"#;

const SCHEMA_V3: &str = r#"
ALTER TABLE workflow_revisions ADD COLUMN workspace_root TEXT NULL;
"#;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeSubstate {
    Starting,
    StartingInference,
    Inferencing,
    RunningTool,
    AwaitingPermission,
    AwaitingPlanDecision,
    RetryBackoff,
    SubmittingResult,
    Cancelling,
    Finished,
}

impl RuntimeSubstate {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::StartingInference => "starting_inference",
            Self::Inferencing => "inferencing",
            Self::RunningTool => "running_tool",
            Self::AwaitingPermission => "awaiting_permission",
            Self::AwaitingPlanDecision => "awaiting_plan_decision",
            Self::RetryBackoff => "retry_backoff",
            Self::SubmittingResult => "submitting_result",
            Self::Cancelling => "cancelling",
            Self::Finished => "finished",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskAttempt {
    pub attempt_id: String,
    pub task_id: String,
    pub attempt_number: u32,
    pub run_id: String,
    pub request_id: Option<String>,
    pub worker_instance_id: String,
    pub soul_id: String,
    pub route_kind: String,
    pub runtime_substate: RuntimeSubstate,
    pub status: String,
    pub started_at: String,
    pub inference_expected_at: Option<String>,
    pub request_registered_at: Option<String>,
    pub last_token_at: Option<String>,
    pub ended_at: Option<String>,
    pub cancel_requested_at: Option<String>,
    pub failure_class: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaimedTask {
    pub task: TaskBoardTask,
    pub attempt: TaskAttempt,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskCancellationScope {
    ThisTask,
    TaskAndDependents,
    EntireWorkflow,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelledTaskSet {
    pub task_ids: Vec<String>,
    pub request_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchdogDiagnostic {
    pub task_id: String,
    pub attempt_id: String,
    pub run_id: String,
    pub request_id: Option<String>,
    pub runtime_substate: RuntimeSubstate,
    pub inference_expected_at: Option<String>,
    pub request_registered_at: Option<String>,
    pub last_token_at: Option<String>,
    pub active_request_lookup: bool,
    pub active_tool_lookup: bool,
    pub decision_gate_lookup: bool,
}

static TOKEN_FLUSHES: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
const TOKEN_FLUSH_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowPhaseRow {
    pub workflow_id: String,
    pub phase_id: String,
    pub title: Option<String>,
    pub description: String,
    pub state: String,
    pub position: i64,
    pub completion_criteria_json: Option<String>,
    pub depends_on: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRevisionRecord {
    pub workflow_id: String,
    pub revision_id: String,
    pub revision_number: i64,
    pub source: String,
    pub status: String,
    pub created_at: String,
    pub accepted_at: Option<String>,
    pub base_revision_id: Option<String>,
    /// Canonical existing workspace directory captured when this revision was created.
    pub workspace_root: Option<String>,
    pub plan: PlanEnvelope,
    pub validation: ValidationResult,
    pub materialized_parent_task_id: Option<String>,
}

pub struct TaskBoardStore {
    db_path: PathBuf,
    validation_paths: Option<CodeDwellerPaths>,
}

impl TaskBoardStore {
    pub fn open(paths: &CodeDwellerPaths) -> CommandResult<Self> {
        fs::create_dir_all(&paths.data_root).map_err(|error| {
            CommandError::TaskBoardFailed(format!("create task board data root: {error}"))
        })?;
        let store = Self {
            db_path: paths.data_root.join(DB_FILE_NAME),
            validation_paths: Some(paths.clone()),
        };
        let mut conn = store.open_connection()?;
        apply_migrations(&mut conn)?;
        import_legacy_if_needed(&mut conn, paths)?;
        Ok(store)
    }

    #[cfg(test)]
    fn at_path(db_path: PathBuf) -> CommandResult<Self> {
        if let Some(parent) = db_path.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                CommandError::TaskBoardFailed(format!("create test store parent: {error}"))
            })?;
        }
        let store = Self {
            db_path,
            validation_paths: None,
        };
        let mut conn = store.open_connection()?;
        apply_migrations(&mut conn)?;
        Ok(store)
    }

    #[cfg(test)]
    pub fn db_path(&self) -> &std::path::Path {
        &self.db_path
    }

    fn open_connection(&self) -> CommandResult<Connection> {
        let conn = Connection::open(&self.db_path).map_err(db_error("open task board"))?;
        conn.busy_timeout(Duration::from_millis(5_000))
            .map_err(db_error("set task board busy timeout"))?;
        let _: String = conn
            .pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))
            .map_err(db_error("enable task board WAL"))?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(db_error("set task board synchronous"))?;
        conn.pragma_update(None, "foreign_keys", "ON")
            .map_err(db_error("enable task board foreign keys"))?;
        Ok(conn)
    }

    pub fn list_tasks(&self) -> CommandResult<Vec<TaskBoardTask>> {
        let conn = self.open_connection()?;
        load_tasks(&conn)
    }

    pub fn get_task(&self, task_id: &str) -> CommandResult<Option<TaskBoardTask>> {
        let conn = self.open_connection()?;
        load_task(&conn, task_id)
    }

    pub fn create_task(&self, task: &TaskBoardTask) -> CommandResult<()> {
        let mut conn = self.open_connection()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error("begin create task"))?;
        let exists: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM tasks WHERE task_id = ?1)",
                params![task.task_id],
                |row| row.get(0),
            )
            .map_err(db_error("check task identity"))?;
        if exists {
            return Err(CommandError::TaskBoardFailed(format!(
                "task already exists: {}",
                task.task_id
            )));
        }
        upsert_task_tx(&tx, task)?;
        tx.commit().map_err(db_error("commit create task"))
    }

    /// Mutate the authoritative board inside one short SQLite write
    /// transaction. Callers must perform inference, filesystem work, and event
    /// emission before or after this closure; the closure is for deterministic
    /// in-memory state transformation only.
    pub fn mutate_tasks<R>(
        &self,
        mutate: impl FnOnce(&mut Vec<TaskBoardTask>) -> CommandResult<R>,
    ) -> CommandResult<R> {
        let mut conn = self.open_connection()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error("begin task mutation"))?;
        let mut tasks = load_tasks(&tx)?;
        let baseline = tasks.clone();
        let result = mutate(&mut tasks)?;
        if let Some(paths) = self.validation_paths.as_ref() {
            crate::task_board::ensure_newly_completed_tasks_validated(
                paths,
                &baseline,
                &tasks,
            )?;
        }
        apply_task_delta_tx(&tx, &baseline, &tasks)?;
        tx.commit().map_err(db_error("commit task mutation"))?;
        Ok(result)
    }

    pub fn transition_task(
        &self,
        task_id: &str,
        attempt_id: Option<&str>,
        next_status: TaskStatus,
        actor: Option<&str>,
        reason: Option<&str>,
    ) -> CommandResult<Option<TaskBoardTask>> {
        let mut conn = self.open_connection()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error("begin task transition"))?;
        let Some(mut task) = load_task(&tx, task_id)? else {
            return Ok(None);
        };
        if let Some(attempt_id) = attempt_id {
            if !attempt_owns_task(&tx, task_id, attempt_id)? {
                return Ok(None);
            }
        }
        let from = task.status.clone();
        let stamp = now();
        task.status = next_status.clone();
        if next_status == TaskStatus::Completed {
            if let Some(paths) = self.validation_paths.as_ref() {
                crate::task_board::ensure_newly_completed_tasks_validated(
                    paths,
                    &[load_task(&tx, task_id)?.expect("task was loaded")],
                    &[task.clone()],
                )?;
            }
        }
        task.state_history.push(TaskStateTransition {
            at: stamp.clone(),
            from: from.clone(),
            to: next_status.clone(),
            by: actor.map(str::to_string),
        });
        upsert_task_tx(&tx, &task)?;
        insert_transition_tx(
            &tx,
            task_id,
            attempt_id,
            &from,
            &next_status,
            actor,
            reason,
            &stamp,
        )?;
        tx.commit().map_err(db_error("commit task transition"))?;
        Ok(Some(task))
    }

    pub fn claim_queued_task(
        &self,
        task_id: &str,
        soul_id: &str,
        route_kind: &str,
        capacity_limit: usize,
    ) -> CommandResult<Option<ClaimedTask>> {
        if capacity_limit == 0 {
            return Ok(None);
        }
        let mut conn = self.open_connection()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error("begin queued task claim"))?;
        let Some(mut task) = load_task(&tx, task_id)? else {
            return Ok(None);
        };
        if task.status != TaskStatus::Queued || !dependencies_complete(&tx, &task)? {
            return Ok(None);
        }
        let current_attempt: Option<String> = tx
            .query_row(
                "SELECT current_attempt_id FROM tasks WHERE task_id = ?1",
                params![task_id],
                |row| row.get(0),
            )
            .map_err(db_error("read current attempt before claim"))?;
        if current_attempt.is_some() {
            return Ok(None);
        }
        let active_on_route: usize = tx
            .query_row(
                "SELECT COUNT(*) FROM task_attempts WHERE route_kind = ?1 AND ended_at IS NULL AND status NOT IN ('completed', 'failed', 'cancelled', 'interrupted')",
                params![route_kind],
                |row| row.get(0),
            )
            .map_err(db_error("count active route attempts"))?;
        if active_on_route >= capacity_limit {
            return Ok(None);
        }
        let attempt_number: u32 = tx
            .query_row(
                "SELECT COALESCE(MAX(attempt_number), 0) + 1 FROM task_attempts WHERE task_id = ?1",
                params![task_id],
                |row| row.get(0),
            )
            .map_err(db_error("allocate attempt number"))?;
        let stamp = now();
        let attempt_id = Uuid::new_v4().to_string();
        let run_id = Uuid::new_v4().to_string();
        let worker_instance_id = format!(
            "{}:{}:{}",
            soul_id.trim().to_ascii_uppercase(),
            task_id,
            attempt_number
        );
        let attempt = TaskAttempt {
            attempt_id: attempt_id.clone(),
            task_id: task_id.to_string(),
            attempt_number,
            run_id,
            request_id: None,
            worker_instance_id,
            soul_id: soul_id.to_string(),
            route_kind: route_kind.to_string(),
            runtime_substate: RuntimeSubstate::Starting,
            status: "running".to_string(),
            started_at: stamp.clone(),
            inference_expected_at: None,
            request_registered_at: None,
            last_token_at: None,
            ended_at: None,
            cancel_requested_at: None,
            failure_class: None,
            error: None,
        };
        Self::create_attempt(&tx, &attempt)?;

        let from = task.status.clone();
        task.status = TaskStatus::Active;
        task.assigned_agent = Some(soul_id.to_string());
        task.locked_at = Some(stamp.clone());
        task.state_history.push(TaskStateTransition {
            at: stamp.clone(),
            from: from.clone(),
            to: TaskStatus::Active,
            by: Some(attempt.worker_instance_id.clone()),
        });
        upsert_task_tx(&tx, &task)?;
        tx.execute(
            "UPDATE tasks SET current_attempt_id = ?1, assigned_soul_id = ?2, status = 'active', state_changed_at = ?3 WHERE task_id = ?4",
            params![attempt_id, soul_id, stamp, task_id],
        )
        .map_err(db_error("attach claimed attempt"))?;
        insert_transition_tx(
            &tx,
            task_id,
            Some(&attempt.attempt_id),
            &from,
            &TaskStatus::Active,
            Some(&attempt.worker_instance_id),
            Some("worker attempt claimed queued task"),
            &stamp,
        )?;
        tx.commit().map_err(db_error("commit queued task claim"))?;
        Ok(Some(ClaimedTask { task, attempt }))
    }

    fn create_attempt(tx: &Transaction<'_>, attempt: &TaskAttempt) -> CommandResult<()> {
        insert_attempt_tx(tx, attempt)
    }

    pub fn get_attempt(&self, attempt_id: &str) -> CommandResult<Option<TaskAttempt>> {
        let conn = self.open_connection()?;
        conn.query_row(
            "SELECT attempt_id, task_id, attempt_number, run_id, request_id, worker_instance_id, soul_id, route_kind, runtime_substate, status, started_at, inference_expected_at, request_registered_at, last_token_at, ended_at, cancel_requested_at, failure_class, error FROM task_attempts WHERE attempt_id = ?1",
            params![attempt_id],
            task_attempt_from_row,
        )
        .optional()
        .map_err(db_error("get task attempt"))
    }

    pub fn current_attempt_for_task(&self, task_id: &str) -> CommandResult<Option<TaskAttempt>> {
        let conn = self.open_connection()?;
        conn.query_row(
            "SELECT a.attempt_id, a.task_id, a.attempt_number, a.run_id, a.request_id, a.worker_instance_id, a.soul_id, a.route_kind, a.runtime_substate, a.status, a.started_at, a.inference_expected_at, a.request_registered_at, a.last_token_at, a.ended_at, a.cancel_requested_at, a.failure_class, a.error FROM task_attempts a JOIN tasks t ON t.current_attempt_id = a.attempt_id WHERE t.task_id = ?1",
            params![task_id],
            task_attempt_from_row,
        )
        .optional()
        .map_err(db_error("get current task attempt"))
    }

    pub fn latest_attempt_for_task(&self, task_id: &str) -> CommandResult<Option<TaskAttempt>> {
        let conn = self.open_connection()?;
        conn.query_row(
            "SELECT attempt_id, task_id, attempt_number, run_id, request_id, worker_instance_id, soul_id, route_kind, runtime_substate, status, started_at, inference_expected_at, request_registered_at, last_token_at, ended_at, cancel_requested_at, failure_class, error FROM task_attempts WHERE task_id = ?1 ORDER BY attempt_number DESC LIMIT 1",
            params![task_id],
            task_attempt_from_row,
        )
        .optional()
        .map_err(db_error("get latest task attempt"))
    }

    pub fn set_runtime_substate(
        &self,
        attempt_id: &str,
        substate: RuntimeSubstate,
    ) -> CommandResult<bool> {
        let conn = self.open_connection()?;
        let stamp = now();
        let inference_expected_at = matches!(
            substate,
            RuntimeSubstate::StartingInference | RuntimeSubstate::Inferencing
        )
        .then_some(stamp);
        let changed = conn
            .execute(
                "UPDATE task_attempts SET runtime_substate = ?1, inference_expected_at = COALESCE(?2, inference_expected_at) WHERE attempt_id = ?3 AND ended_at IS NULL",
                params![substate.as_str(), inference_expected_at, attempt_id],
            )
            .map_err(db_error("set attempt runtime substate"))?;
        Ok(changed == 1)
    }

    pub fn register_attempt_request(
        &self,
        attempt_id: &str,
        request_id: &str,
    ) -> CommandResult<bool> {
        let conn = self.open_connection()?;
        let changed = conn
            .execute(
                "UPDATE task_attempts SET request_id = ?1, request_registered_at = ?2, runtime_substate = 'inferencing' WHERE attempt_id = ?3 AND ended_at IS NULL",
                params![request_id, now(), attempt_id],
            )
            .map_err(db_error("register attempt request"))?;
        Ok(changed == 1)
    }

    pub fn register_review_request(
        &self,
        task_id: &str,
        attempt_id: &str,
        request_id: &str,
    ) -> CommandResult<bool> {
        let conn = self.open_connection()?;
        let changed = conn
            .execute(
                "UPDATE task_attempts SET request_id = ?1, request_registered_at = ?2, runtime_substate = 'inferencing', status = 'reviewing' WHERE attempt_id = ?3 AND EXISTS(SELECT 1 FROM tasks WHERE task_id = ?4 AND current_attempt_id = ?3 AND status = 'pending_agent_review')",
                params![request_id, now(), attempt_id, task_id],
            )
            .map_err(db_error("register reviewer request"))?;
        Ok(changed == 1)
    }

    pub fn record_last_token(&self, request_id: &str, at: &str) -> CommandResult<bool> {
        let conn = self.open_connection()?;
        let changed = conn
            .execute(
                "UPDATE task_attempts SET last_token_at = ?1 WHERE request_id = ?2 AND runtime_substate = 'inferencing' AND ended_at IS NULL",
                params![at, request_id],
            )
            .map_err(db_error("record attempt token progress"))?;
        Ok(changed == 1)
    }

    pub fn watchdog_candidates(&self) -> CommandResult<Vec<TaskAttempt>> {
        let conn = self.open_connection()?;
        let mut statement = conn
            .prepare(
                "SELECT a.attempt_id, a.task_id, a.attempt_number, a.run_id, a.request_id, a.worker_instance_id, a.soul_id, a.route_kind, a.runtime_substate, a.status, a.started_at, a.inference_expected_at, a.request_registered_at, a.last_token_at, a.ended_at, a.cancel_requested_at, a.failure_class, a.error FROM task_attempts a JOIN tasks t ON t.current_attempt_id = a.attempt_id WHERE t.status = 'active' AND a.ended_at IS NULL AND a.runtime_substate IN ('starting_inference', 'inferencing')",
            )
            .map_err(db_error("prepare watchdog candidates"))?;
        let rows = statement
            .query_map([], task_attempt_from_row)
            .map_err(db_error("query watchdog candidates"))?;
        let mut attempts = Vec::new();
        for row in rows {
            attempts.push(row.map_err(db_error("read watchdog candidate"))?);
        }
        Ok(attempts)
    }

    pub fn watchdog_interrupt_if_missing(
        &self,
        attempt_id: &str,
        matching_request_active: bool,
        now_at: &str,
        grace_seconds: i64,
    ) -> CommandResult<Option<WatchdogDiagnostic>> {
        if matching_request_active {
            return Ok(None);
        }
        let mut conn = self.open_connection()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error("begin watchdog reconciliation"))?;
        let attempt = tx
            .query_row(
                "SELECT a.attempt_id, a.task_id, a.attempt_number, a.run_id, a.request_id, a.worker_instance_id, a.soul_id, a.route_kind, a.runtime_substate, a.status, a.started_at, a.inference_expected_at, a.request_registered_at, a.last_token_at, a.ended_at, a.cancel_requested_at, a.failure_class, a.error FROM task_attempts a JOIN tasks t ON t.current_attempt_id = a.attempt_id WHERE a.attempt_id = ?1 AND t.status = 'active' AND a.ended_at IS NULL",
                params![attempt_id],
                task_attempt_from_row,
            )
            .optional()
            .map_err(db_error("load watchdog candidate"))?;
        let Some(attempt) = attempt else {
            return Ok(None);
        };
        if !watchdog_substate_eligible(&attempt.runtime_substate) {
            return Ok(None);
        }
        let reference = attempt
            .request_registered_at
            .as_deref()
            .or(attempt.inference_expected_at.as_deref());
        let Some(reference) = reference else {
            return Ok(None);
        };
        if !timestamp_exceeds_grace(reference, now_at, grace_seconds) {
            return Ok(None);
        }
        let Some(mut task) = load_task(&tx, &attempt.task_id)? else {
            return Ok(None);
        };
        let stamp = now_at.to_string();
        let from = task.status.clone();
        task.status = TaskStatus::Interrupted;
        task.locked_at = None;
        task.assigned_agent = None;
        task.error = Some("Inference ownership disappeared during execution".to_string());
        task.state_history.push(TaskStateTransition {
            at: stamp.clone(),
            from: from.clone(),
            to: TaskStatus::Interrupted,
            by: Some("inference_watchdog".to_string()),
        });
        upsert_task_tx(&tx, &task)?;
        tx.execute(
            "UPDATE task_attempts SET status = 'interrupted', runtime_substate = 'finished', ended_at = ?1, failure_class = 'missing_inference_owner', error = 'Inference ownership disappeared during execution' WHERE attempt_id = ?2 AND ended_at IS NULL",
            params![stamp, attempt_id],
        )
        .map_err(db_error("interrupt watchdog attempt"))?;
        tx.execute(
            "UPDATE tasks SET current_attempt_id = NULL, assigned_soul_id = NULL, interrupted_at = ?1 WHERE task_id = ?2 AND current_attempt_id = ?3",
            params![stamp, attempt.task_id, attempt_id],
        )
        .map_err(db_error("release watchdog ownership"))?;
        insert_transition_tx(
            &tx,
            &attempt.task_id,
            Some(attempt_id),
            &from,
            &TaskStatus::Interrupted,
            Some("inference_watchdog"),
            Some("expected inference request has no active owner"),
            &stamp,
        )?;
        tx.commit()
            .map_err(db_error("commit watchdog reconciliation"))?;
        Ok(Some(WatchdogDiagnostic {
            task_id: attempt.task_id,
            attempt_id: attempt.attempt_id,
            run_id: attempt.run_id,
            request_id: attempt.request_id,
            runtime_substate: attempt.runtime_substate,
            inference_expected_at: attempt.inference_expected_at,
            request_registered_at: attempt.request_registered_at,
            last_token_at: attempt.last_token_at,
            active_request_lookup: false,
            active_tool_lookup: false,
            decision_gate_lookup: false,
        }))
    }

    pub fn interrupt_active_tasks_without_attempt(&self) -> CommandResult<Vec<String>> {
        let task_ids = self
            .list_tasks()?
            .into_iter()
            .filter(|task| task.status == TaskStatus::Active)
            .filter_map(|task| {
                self.current_attempt_for_task(&task.task_id)
                    .ok()
                    .flatten()
                    .is_none()
                    .then_some(task.task_id)
            })
            .collect::<Vec<_>>();
        let mut interrupted = Vec::new();
        for task_id in task_ids {
            if self
                .transition_task(
                    &task_id,
                    None,
                    TaskStatus::Interrupted,
                    Some("inference_watchdog"),
                    Some("active task has no runtime attempt"),
                )?
                .is_some()
            {
                interrupted.push(task_id);
            }
        }
        Ok(interrupted)
    }

    pub fn quarantine_orphan_attempts(&self) -> CommandResult<Vec<TaskAttempt>> {
        let mut conn = self.open_connection()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error("begin orphan attempt quarantine"))?;
        let mut statement = tx
            .prepare(
                "SELECT a.attempt_id, a.task_id, a.attempt_number, a.run_id, a.request_id, a.worker_instance_id, a.soul_id, a.route_kind, a.runtime_substate, a.status, a.started_at, a.inference_expected_at, a.request_registered_at, a.last_token_at, a.ended_at, a.cancel_requested_at, a.failure_class, a.error FROM task_attempts a WHERE a.ended_at IS NULL AND NOT EXISTS(SELECT 1 FROM tasks t WHERE t.current_attempt_id = a.attempt_id)",
            )
            .map_err(db_error("prepare orphan attempt query"))?;
        let rows = statement
            .query_map([], task_attempt_from_row)
            .map_err(db_error("query orphan attempts"))?;
        let mut attempts = Vec::new();
        for row in rows {
            attempts.push(row.map_err(db_error("read orphan attempt"))?);
        }
        drop(statement);
        let stamp = now();
        for attempt in &attempts {
            tx.execute(
                "UPDATE task_attempts SET status = 'interrupted', runtime_substate = 'finished', ended_at = ?1, failure_class = 'orphan_runtime', error = 'Runtime attempt has no owning task' WHERE attempt_id = ?2 AND ended_at IS NULL",
                params![stamp, attempt.attempt_id],
            )
            .map_err(db_error("quarantine orphan attempt"))?;
        }
        tx.commit()
            .map_err(db_error("commit orphan attempt quarantine"))?;
        Ok(attempts)
    }

    pub fn mark_attempt_pending_cleanup(
        &self,
        task: &TaskBoardTask,
        attempt_id: &str,
        status: &str,
        reason: &str,
    ) -> CommandResult<bool> {
        let mut conn = self.open_connection()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error("begin pending attempt cleanup"))?;
        if !attempt_owns_task(&tx, &task.task_id, attempt_id)? {
            return Ok(false);
        }
        let Some(current) = load_task(&tx, &task.task_id)? else {
            return Ok(false);
        };
        if is_terminal(&current.status) || current.status == TaskStatus::Interrupted {
            return Ok(false);
        }
        upsert_task_tx(&tx, task)?;
        tx.execute(
            "UPDATE task_attempts SET status = ?1, error = ?2, runtime_substate = 'finishing' WHERE attempt_id = ?3 AND ended_at IS NULL",
            params![status, reason, attempt_id],
        )
        .map_err(db_error("mark attempt pending cleanup"))?;
        tx.commit()
            .map_err(db_error("commit pending attempt cleanup"))?;
        Ok(true)
    }

    pub fn mark_attempt_waiting_review(
        &self,
        task: &TaskBoardTask,
        attempt_id: &str,
        attempt_status: &str,
    ) -> CommandResult<bool> {
        let mut conn = self.open_connection()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error("begin attempt review handoff"))?;
        if !attempt_owns_task(&tx, &task.task_id, attempt_id)? {
            return Ok(false);
        }
        let Some(current) = load_task(&tx, &task.task_id)? else {
            return Ok(false);
        };
        if is_terminal(&current.status) || current.status == TaskStatus::Interrupted {
            return Ok(false);
        }
        upsert_task_tx(&tx, task)?;
        tx.execute(
            "UPDATE task_attempts SET status = ?1, runtime_substate = 'finished', ended_at = COALESCE(ended_at, ?2) WHERE attempt_id = ?3",
            params![attempt_status, now(), attempt_id],
        )
        .map_err(db_error("mark attempt waiting review"))?;
        tx.commit()
            .map_err(db_error("commit attempt review handoff"))?;
        Ok(true)
    }

    pub fn finish_attempt(
        &self,
        attempt_id: &str,
        attempt_status: &str,
        task_status: Option<TaskStatus>,
        failure_class: Option<&str>,
        error: Option<&str>,
    ) -> CommandResult<bool> {
        let mut conn = self.open_connection()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error("begin finish attempt"))?;
        let task_id: Option<String> = tx
            .query_row(
                "SELECT task_id FROM task_attempts WHERE attempt_id = ?1",
                params![attempt_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_error("find attempt task"))?;
        let Some(task_id) = task_id else {
            return Ok(false);
        };
        let stamp = now();
        tx.execute(
            "UPDATE task_attempts SET status = ?1, runtime_substate = 'finished', ended_at = COALESCE(ended_at, ?2), failure_class = ?3, error = ?4 WHERE attempt_id = ?5",
            params![attempt_status, stamp, failure_class, error, attempt_id],
        )
        .map_err(db_error("finish attempt row"))?;

        let owns = attempt_owns_task(&tx, &task_id, attempt_id)?;
        if owns {
            if let Some(next_status) = task_status {
                if let Some(mut task) = load_task(&tx, &task_id)? {
                    if !is_terminal(&task.status)
                        && task.status != TaskStatus::Interrupted
                        && task.status != TaskStatus::Cancelled
                    {
                        let from = task.status.clone();
                        task.status = next_status.clone();
                        task.error = error.map(str::to_string);
                        task.state_history.push(TaskStateTransition {
                            at: stamp.clone(),
                            from: from.clone(),
                            to: next_status.clone(),
                            by: Some(attempt_id.to_string()),
                        });
                        upsert_task_tx(&tx, &task)?;
                        insert_transition_tx(
                            &tx,
                            &task_id,
                            Some(attempt_id),
                            &from,
                            &next_status,
                            Some(attempt_id),
                            error,
                            &stamp,
                        )?;
                    }
                }
            }
            tx.execute(
                "UPDATE tasks SET current_attempt_id = NULL WHERE task_id = ?1 AND current_attempt_id = ?2",
                params![task_id, attempt_id],
            )
            .map_err(db_error("release finished attempt ownership"))?;
        }
        tx.commit().map_err(db_error("commit finish attempt"))?;
        Ok(owns)
    }

    pub fn requeue_after_attempt(
        &self,
        attempt_id: &str,
        reason: &str,
    ) -> CommandResult<bool> {
        let mut conn = self.open_connection()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error("begin attempt requeue"))?;
        let attempt_row: Option<(String, String)> = tx
            .query_row(
                "SELECT task_id, status FROM task_attempts WHERE attempt_id = ?1",
                params![attempt_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(db_error("find requeue attempt"))?;
        let Some((task_id, pending_status)) = attempt_row else {
            return Ok(false);
        };
        if !attempt_owns_task(&tx, &task_id, attempt_id)? {
            return Ok(false);
        }
        let stamp = now();
        let failure_class = if pending_status == "retry_pending" {
            "transient_inference"
        } else {
            "missing_deliverable"
        };
        tx.execute(
            "UPDATE task_attempts SET status = 'rework', runtime_substate = 'finished', ended_at = ?1, failure_class = ?2, error = ?3 WHERE attempt_id = ?4 AND ended_at IS NULL",
            params![stamp, failure_class, reason, attempt_id],
        )
        .map_err(db_error("close rework attempt"))?;
        let Some(mut task) = load_task(&tx, &task_id)? else {
            return Ok(false);
        };
        let from = task.status.clone();
        task.status = TaskStatus::Queued;
        task.locked_at = None;
        task.assigned_agent = None;
        task.error = Some(reason.to_string());
        task.state_history.push(TaskStateTransition {
            at: stamp.clone(),
            from: from.clone(),
            to: TaskStatus::Queued,
            by: Some(attempt_id.to_string()),
        });
        upsert_task_tx(&tx, &task)?;
        tx.execute(
            "UPDATE tasks SET current_attempt_id = NULL, assigned_soul_id = NULL, queued_at = ?1 WHERE task_id = ?2 AND current_attempt_id = ?3",
            params![stamp, task_id, attempt_id],
        )
        .map_err(db_error("release requeued attempt ownership"))?;
        insert_transition_tx(
            &tx,
            &task_id,
            Some(attempt_id),
            &from,
            &TaskStatus::Queued,
            Some(attempt_id),
            Some(reason),
            &stamp,
        )?;
        tx.commit().map_err(db_error("commit attempt requeue"))?;
        Ok(true)
    }

    pub fn cancel_task_set(
        &self,
        task_id: &str,
        scope: TaskCancellationScope,
        reason: &str,
    ) -> CommandResult<CancelledTaskSet> {
        let tasks = self.list_tasks()?;
        let Some(root) = tasks.iter().find(|task| task.task_id == task_id) else {
            return Ok(CancelledTaskSet {
                task_ids: Vec::new(),
                request_ids: Vec::new(),
            });
        };
        let mut selected = HashSet::from([task_id.to_string()]);
        match scope {
            TaskCancellationScope::ThisTask => {}
            TaskCancellationScope::EntireWorkflow => {
                let workflow_id = root
                    .agentic
                    .as_ref()
                    .and_then(|metadata| metadata.parent_task_id.clone())
                    .unwrap_or_else(|| root.task_id.clone());
                selected.insert(workflow_id.clone());
                selected.extend(tasks.iter().filter_map(|task| {
                    task.agentic
                        .as_ref()
                        .is_some_and(|metadata| {
                            metadata.parent_task_id.as_deref() == Some(workflow_id.as_str())
                        })
                        .then(|| task.task_id.clone())
                }));
            }
            TaskCancellationScope::TaskAndDependents => {
                let mut changed = true;
                while changed {
                    changed = false;
                    for task in &tasks {
                        if selected.contains(&task.task_id) {
                            continue;
                        }
                        let dependent = task
                            .waiting_for_prerequisite
                            .as_ref()
                            .is_some_and(|id| selected.contains(id))
                            || task.agentic.as_ref().is_some_and(|metadata| {
                                metadata
                                    .derived_from_task_id
                                    .as_ref()
                                    .is_some_and(|id| selected.contains(id))
                                    || metadata
                                        .parent_task_id
                                        .as_ref()
                                        .is_some_and(|id| selected.contains(id))
                            });
                        if dependent {
                            changed |= selected.insert(task.task_id.clone());
                        }
                    }
                }
            }
        }

        // Referential integrity: a cancelled parent must never strand live
        // children (the audited failure left a child in pending_agent_review
        // pointing at a cancelled parent). Children always follow their
        // selected parents, transitively, regardless of the requested scope.
        let mut changed = true;
        while changed {
            changed = false;
            for task in &tasks {
                if selected.contains(&task.task_id) {
                    continue;
                }
                let parent_selected = task.agentic.as_ref().is_some_and(|metadata| {
                    metadata
                        .parent_task_id
                        .as_ref()
                        .is_some_and(|id| selected.contains(id))
                });
                if parent_selected {
                    changed |= selected.insert(task.task_id.clone());
                }
            }
        }

        let mut conn = self.open_connection()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error("begin scoped cancellation"))?;
        let stamp = now();
        let mut cancelled = Vec::new();
        let mut request_ids = Vec::new();
        for selected_id in selected {
            let Some(mut task) = load_task(&tx, &selected_id)? else {
                continue;
            };
            if is_terminal(&task.status) {
                continue;
            }
            let current_attempt: Option<String> = tx
                .query_row(
                    "SELECT current_attempt_id FROM tasks WHERE task_id = ?1",
                    params![selected_id],
                    |row| row.get(0),
                )
                .map_err(db_error("read scoped cancellation attempt"))?;
            if let Some(attempt_id) = current_attempt.as_deref() {
                let request_id: Option<String> = tx
                    .query_row(
                        "SELECT request_id FROM task_attempts WHERE attempt_id = ?1",
                        params![attempt_id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(db_error("read scoped cancellation request"))?
                    .flatten();
                if let Some(request_id) = request_id {
                    request_ids.push(request_id);
                }
                tx.execute(
                    "UPDATE task_attempts SET cancel_requested_at = ?1, runtime_substate = 'cancelling', status = 'cancelling' WHERE attempt_id = ?2 AND ended_at IS NULL",
                    params![stamp, attempt_id],
                )
                .map_err(db_error("request scoped attempt cancellation"))?;
            }
            let from = task.status.clone();
            task.status = TaskStatus::Cancelled;
            task.error = Some(reason.to_string());
            task.state_history.push(TaskStateTransition {
                at: stamp.clone(),
                from: from.clone(),
                to: TaskStatus::Cancelled,
                by: Some("user".to_string()),
            });
            // A cancelled workflow must not persist live phases — the audit
            // found a cancelled parent whose phase registry still said Active.
            if let Some(registry) = task.phase_registry.as_mut() {
                for phase in registry.values_mut() {
                    if matches!(
                        phase.state,
                        crate::agentic_types::PhaseState::Waiting
                            | crate::agentic_types::PhaseState::Active
                            | crate::agentic_types::PhaseState::Blocked
                    ) {
                        phase.state = crate::agentic_types::PhaseState::Skipped;
                    }
                }
            }
            upsert_task_tx(&tx, &task)?;
            tx.execute(
                "UPDATE tasks SET cancelled_at = ?1 WHERE task_id = ?2",
                params![stamp, selected_id],
            )
            .map_err(db_error("stamp scoped task cancellation"))?;
            insert_transition_tx(
                &tx,
                &selected_id,
                current_attempt.as_deref(),
                &from,
                &TaskStatus::Cancelled,
                Some("user"),
                Some(reason),
                &stamp,
            )?;
            cancelled.push(selected_id);
        }
        cancelled.sort();
        request_ids.sort();
        request_ids.dedup();
        tx.commit()
            .map_err(db_error("commit scoped cancellation"))?;
        Ok(CancelledTaskSet {
            task_ids: cancelled,
            request_ids,
        })
    }

    pub fn record_reviewer_result<R>(
        &self,
        task_id: &str,
        attempt_id: &str,
        mutate: impl FnOnce(&mut Vec<TaskBoardTask>) -> CommandResult<R>,
    ) -> CommandResult<Option<R>> {
        let mut conn = self.open_connection()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error("begin reviewer result"))?;
        if !attempt_owns_task(&tx, task_id, attempt_id)? {
            return Ok(None);
        }
        let Some(before_task) = load_task(&tx, task_id)? else {
            return Ok(None);
        };
        if is_terminal(&before_task.status) || before_task.status == TaskStatus::Interrupted {
            return Ok(None);
        }
        let mut tasks = load_tasks(&tx)?;
        let baseline = tasks.clone();
        let result = mutate(&mut tasks)?;
        if let Some(paths) = self.validation_paths.as_ref() {
            crate::task_board::ensure_newly_completed_tasks_validated(
                paths,
                &baseline,
                &tasks,
            )?;
        }
        apply_task_delta_tx(&tx, &baseline, &tasks)?;

        let after_task = tasks
            .iter()
            .find(|task| task.task_id == task_id)
            .ok_or_else(|| {
                CommandError::TaskBoardFailed(format!(
                    "reviewer mutation removed owned task: {task_id}"
                ))
            })?;
        for transition in after_task
            .state_history
            .iter()
            .skip(before_task.state_history.len())
        {
            let from = status_text(&transition.from)?;
            let to = status_text(&transition.to)?;
            tx.execute(
                "DELETE FROM task_transitions WHERE task_id = ?1 AND attempt_id IS NULL AND from_status = ?2 AND to_status = ?3 AND occurred_at = ?4",
                params![task_id, from, to, transition.at],
            )
            .map_err(db_error("replace unowned reviewer transition"))?;
            insert_transition_tx(
                &tx,
                task_id,
                Some(attempt_id),
                &transition.from,
                &transition.to,
                transition.by.as_deref().or(Some("REVIEWER")),
                after_task.reviewer_notes.as_deref(),
                &transition.at,
            )?;
        }
        let before_deliverables = before_task
            .agentic
            .as_ref()
            .map(|metadata| &metadata.deliverables);
        if let Some(after_deliverables) = after_task
            .agentic
            .as_ref()
            .map(|metadata| &metadata.deliverables)
        {
            for deliverable in after_deliverables {
                let changed = before_deliverables.is_none_or(|before| {
                    before.iter().all(|existing| {
                        existing.id != deliverable.id
                            || serde_json::to_vec(existing).ok()
                                != serde_json::to_vec(deliverable).ok()
                    })
                });
                if changed {
                    Self::record_deliverables(
                        &tx,
                        task_id,
                        Some(attempt_id),
                        std::slice::from_ref(deliverable),
                    )?;
                }
            }
        }
        tx.commit().map_err(db_error("commit reviewer result"))?;
        Ok(Some(result))
    }

    fn record_deliverables(
        tx: &Transaction<'_>,
        task_id: &str,
        attempt_id: Option<&str>,
        deliverables: &[DeliverableRecord],
    ) -> CommandResult<()> {
        for deliverable in deliverables {
            insert_deliverable_tx(tx, task_id, attempt_id, deliverable)?;
        }
        Ok(())
    }

    pub fn mark_interrupted_runs(&self) -> CommandResult<Vec<String>> {
        let mut conn = self.open_connection()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error("begin interrupted-run recovery"))?;
        let mut statement = tx
            .prepare(
                "SELECT attempt_id, task_id FROM task_attempts WHERE ended_at IS NULL AND status NOT IN ('completed', 'failed', 'cancelled', 'interrupted')",
            )
            .map_err(db_error("prepare interrupted attempts"))?;
        let rows = statement
            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
            .map_err(db_error("query interrupted attempts"))?;
        let mut attempts = Vec::new();
        for row in rows {
            attempts.push(row.map_err(db_error("read interrupted attempt"))?);
        }
        drop(statement);
        let stamp = now();
        let mut interrupted_tasks = Vec::new();
        for (attempt_id, task_id) in attempts {
            tx.execute(
                "UPDATE task_attempts SET status = 'interrupted', runtime_substate = 'finished', ended_at = ?1, failure_class = 'process_restart', error = COALESCE(error, 'Application exited before the attempt finished') WHERE attempt_id = ?2",
                params![stamp, attempt_id],
            )
            .map_err(db_error("interrupt attempt"))?;
            if !attempt_owns_task(&tx, &task_id, &attempt_id)? {
                continue;
            }
            let Some(mut task) = load_task(&tx, &task_id)? else {
                continue;
            };
            if !matches!(task.status, TaskStatus::Active | TaskStatus::LegacyDelegated) {
                continue;
            }
            let from = task.status.clone();
            task.status = TaskStatus::Interrupted;
            task.locked_at = None;
            task.assigned_agent = None;
            task.error = Some("Application exited before the attempt finished".to_string());
            task.state_history.push(TaskStateTransition {
                at: stamp.clone(),
                from: from.clone(),
                to: TaskStatus::Interrupted,
                by: Some("startup_recovery".to_string()),
            });
            upsert_task_tx(&tx, &task)?;
            tx.execute(
                "UPDATE tasks SET current_attempt_id = NULL, assigned_soul_id = NULL, interrupted_at = ?1 WHERE task_id = ?2 AND current_attempt_id = ?3",
                params![stamp, task_id, attempt_id],
            )
            .map_err(db_error("release interrupted ownership"))?;
            insert_transition_tx(
                &tx,
                &task_id,
                Some(&attempt_id),
                &from,
                &TaskStatus::Interrupted,
                Some("startup_recovery"),
                Some("runtime owner process no longer exists"),
                &stamp,
            )?;
            interrupted_tasks.push(task_id);
        }
        tx.commit()
            .map_err(db_error("commit interrupted-run recovery"))?;
        Ok(interrupted_tasks)
    }

    /// Startup referential-integrity sweep: a non-terminal child whose parent
    /// no longer exists (archived/deleted) or is itself terminal is an orphan —
    /// nothing will ever schedule, review, or complete it. Cancel it with an
    /// explicit audit trail instead of letting phase recomputation and the
    /// reviewer lane trip over it forever.
    pub fn repair_orphaned_children(&self) -> CommandResult<Vec<String>> {
        let tasks = self.list_tasks()?;
        let terminal_parents: std::collections::HashMap<&str, bool> = tasks
            .iter()
            .map(|task| (task.task_id.as_str(), is_terminal(&task.status)))
            .collect();
        let orphans: Vec<String> = tasks
            .iter()
            .filter(|task| !is_terminal(&task.status))
            .filter(|task| {
                task.agentic
                    .as_ref()
                    .and_then(|metadata| metadata.parent_task_id.as_deref())
                    .is_some_and(|parent_id| {
                        terminal_parents.get(parent_id).copied().unwrap_or(true)
                    })
            })
            .map(|task| task.task_id.clone())
            .collect();
        if orphans.is_empty() {
            return Ok(orphans);
        }
        let mut conn = self.open_connection()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error("begin orphan repair"))?;
        let stamp = now();
        for task_id in &orphans {
            let Some(mut task) = load_task(&tx, task_id)? else {
                continue;
            };
            if is_terminal(&task.status) {
                continue;
            }
            let from = task.status.clone();
            task.status = TaskStatus::Cancelled;
            task.error = Some(
                "orphaned: parent task is missing or terminal; cancelled by startup integrity sweep"
                    .to_string(),
            );
            task.state_history.push(TaskStateTransition {
                at: stamp.clone(),
                from: from.clone(),
                to: TaskStatus::Cancelled,
                by: Some("startup_recovery".to_string()),
            });
            upsert_task_tx(&tx, &task)?;
            insert_transition_tx(
                &tx,
                task_id,
                None,
                &from,
                &TaskStatus::Cancelled,
                Some("startup_recovery"),
                Some("orphaned child: parent missing or terminal"),
                &stamp,
            )?;
        }
        tx.commit().map_err(db_error("commit orphan repair"))?;
        Ok(orphans)
    }

    pub fn retry_interrupted_task(&self, task_id: &str) -> CommandResult<Option<TaskBoardTask>> {
        let mut conn = self.open_connection()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error("begin interrupted task retry"))?;
        let Some(mut task) = load_task(&tx, task_id)? else {
            return Ok(None);
        };
        if task.status != TaskStatus::Interrupted {
            return Err(CommandError::TaskBoardFailed(
                "only interrupted tasks can be retried".to_string(),
            ));
        }
        let stamp = now();
        let from = task.status.clone();
        task.status = TaskStatus::Queued;
        task.locked_at = None;
        task.assigned_agent = None;
        task.error = None;
        task.state_history.push(TaskStateTransition {
            at: stamp.clone(),
            from: from.clone(),
            to: TaskStatus::Queued,
            by: Some("user_retry".to_string()),
        });
        upsert_task_tx(&tx, &task)?;
        tx.execute(
            "UPDATE tasks SET current_attempt_id = NULL, assigned_soul_id = NULL, queued_at = ?1 WHERE task_id = ?2",
            params![stamp, task_id],
        )
        .map_err(db_error("queue interrupted task retry"))?;
        insert_transition_tx(
            &tx,
            task_id,
            None,
            &from,
            &TaskStatus::Queued,
            Some("user_retry"),
            Some("user retried interrupted attempt"),
            &stamp,
        )?;
        tx.commit()
            .map_err(db_error("commit interrupted task retry"))?;
        Ok(Some(task))
    }

    pub fn submit_interrupted_result(
        &self,
        task_id: &str,
        summary: &str,
    ) -> CommandResult<Option<TaskBoardTask>> {
        let mut conn = self.open_connection()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error("begin interrupted result submission"))?;
        let Some(mut task) = load_task(&tx, task_id)? else {
            return Ok(None);
        };
        if task.status != TaskStatus::Interrupted {
            return Err(CommandError::TaskBoardFailed(
                "only interrupted tasks can submit a recovered result".to_string(),
            ));
        }
        let stamp = now();
        let attempt_number: u32 = tx
            .query_row(
                "SELECT COALESCE(MAX(attempt_number), 0) + 1 FROM task_attempts WHERE task_id = ?1",
                params![task_id],
                |row| row.get(0),
            )
            .map_err(db_error("allocate recovered result attempt"))?;
        let attempt = TaskAttempt {
            attempt_id: Uuid::new_v4().to_string(),
            task_id: task_id.to_string(),
            attempt_number,
            run_id: Uuid::new_v4().to_string(),
            request_id: None,
            worker_instance_id: format!("RECOVERED:{task_id}:{attempt_number}"),
            soul_id: task
                .assigned_agent
                .clone()
                .unwrap_or_else(|| "GENERALIST".to_string()),
            route_kind: "recovered_result".to_string(),
            runtime_substate: RuntimeSubstate::Finished,
            status: "pending_review".to_string(),
            started_at: stamp.clone(),
            inference_expected_at: None,
            request_registered_at: None,
            last_token_at: None,
            ended_at: Some(stamp.clone()),
            cancel_requested_at: None,
            failure_class: None,
            error: None,
        };
        insert_attempt_tx(&tx, &attempt)?;
        let from = task.status.clone();
        task.status = TaskStatus::PendingAgentReview;
        task.agent_summary = Some(summary.trim().to_string());
        task.error = None;
        task.has_unread_activity = Some(true);
        task.state_history.push(TaskStateTransition {
            at: stamp.clone(),
            from: from.clone(),
            to: TaskStatus::PendingAgentReview,
            by: Some("user_recovered_result".to_string()),
        });
        upsert_task_tx(&tx, &task)?;
        tx.execute(
            "UPDATE tasks SET current_attempt_id = ?1, assigned_soul_id = ?2 WHERE task_id = ?3",
            params![attempt.attempt_id, attempt.soul_id, task_id],
        )
        .map_err(db_error("attach recovered result attempt"))?;
        insert_transition_tx(
            &tx,
            task_id,
            Some(&attempt.attempt_id),
            &from,
            &TaskStatus::PendingAgentReview,
            Some("user_recovered_result"),
            Some("user supplied result from interrupted attempt"),
            &stamp,
        )?;
        tx.commit()
            .map_err(db_error("commit interrupted result submission"))?;
        Ok(Some(task))
    }

    pub fn load_workflow(&self, workflow_id: &str) -> CommandResult<Vec<WorkflowPhaseRow>> {
        let conn = self.open_connection()?;
        let mut statement = conn
            .prepare(
                "SELECT workflow_id, phase_id, title, description, state, position, completion_criteria_json FROM workflow_phases WHERE workflow_id = ?1 ORDER BY position ASC, phase_id ASC",
            )
            .map_err(db_error("prepare workflow load"))?;
        let rows = statement
            .query_map(params![workflow_id], |row| {
                Ok(WorkflowPhaseRow {
                    workflow_id: row.get(0)?,
                    phase_id: row.get(1)?,
                    title: row.get(2)?,
                    description: row.get(3)?,
                    state: row.get(4)?,
                    position: row.get(5)?,
                    completion_criteria_json: row.get(6)?,
                    depends_on: Vec::new(),
                })
            })
            .map_err(db_error("query workflow"))?;
        let mut phases = Vec::new();
        for row in rows {
            phases.push(row.map_err(db_error("read workflow phase"))?);
        }
        for phase in &mut phases {
            let mut deps = conn
                .prepare(
                    "SELECT depends_on_phase_id FROM phase_dependencies WHERE workflow_id = ?1 AND phase_id = ?2 ORDER BY depends_on_phase_id ASC",
                )
                .map_err(db_error("prepare workflow dependencies"))?;
            let values = deps
                .query_map(params![workflow_id, phase.phase_id], |row| row.get(0))
                .map_err(db_error("query workflow dependencies"))?;
            for value in values {
                phase
                    .depends_on
                    .push(value.map_err(db_error("read workflow dependency"))?);
            }
        }
        Ok(phases)
    }

    pub fn create_revision(
        &self,
        workflow_id: &str,
        source: &str,
        status: &str,
        base_revision_id: Option<&str>,
        plan: &PlanEnvelope,
        validation: &ValidationResult,
    ) -> CommandResult<WorkflowRevisionRecord> {
        let workspace_root = self.validation_paths.as_ref()
            .map(|paths| paths.source_root.canonicalize())
            .transpose()
            .map_err(|error| CommandError::TaskBoardFailed(format!("revision workspace root is not canonicalizable: {error}")))?
            .ok_or_else(|| CommandError::TaskBoardFailed("revision workspace root is unavailable".to_string()))?;
        if !workspace_root.is_dir() {
            return Err(CommandError::TaskBoardFailed("revision workspace root is not a directory".to_string()));
        }
        let workspace_root = workspace_root.to_string_lossy().to_string();
        if !matches!(source, "caveman" | "user_edit")
            || !matches!(status, "draft" | "accepted" | "rejected" | "superseded")
        {
            return Err(CommandError::TaskBoardFailed(
                "invalid workflow revision source or status".to_string(),
            ));
        }
        let mut conn = self.open_connection()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error("begin create workflow revision"))?;
        let revision_number: i64 = tx
            .query_row(
                "SELECT COALESCE(MAX(revision_number), 0) + 1 FROM workflow_revisions WHERE workflow_id = ?1",
                params![workflow_id],
                |row| row.get(0),
            )
            .map_err(db_error("allocate workflow revision number"))?;
        let revision_id = Uuid::new_v4().to_string();
        let created_at = now();
        let plan_json = serde_json::to_string(plan).map_err(serialization_error("serialize plan revision"))?;
        let validation_json = serde_json::to_string(validation)
            .map_err(serialization_error("serialize plan validation"))?;
        let accepted_at = (status == "accepted").then(|| created_at.clone());
        tx.execute(
            "INSERT INTO workflow_revisions(revision_id, workflow_id, revision_number, source, status, created_at, accepted_at, base_revision_id, plan_json, validation_json, workspace_root) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![revision_id, workflow_id, revision_number, source, status, created_at, accepted_at, base_revision_id, plan_json, validation_json, workspace_root],
        )
        .map_err(db_error("insert workflow revision"))?;
        if validation.valid {
            replace_revision_graph_tx(&tx, &revision_id, plan)?;
        }
        tx.commit().map_err(db_error("commit workflow revision"))?;
        self.get_revision(&revision_id)?.ok_or_else(|| {
            CommandError::TaskBoardFailed("created workflow revision disappeared".to_string())
        })
    }

    pub fn get_revision(&self, revision_id: &str) -> CommandResult<Option<WorkflowRevisionRecord>> {
        let conn = self.open_connection()?;
        conn.query_row(
            "SELECT workflow_id, revision_id, revision_number, source, status, created_at, accepted_at, base_revision_id, plan_json, validation_json, materialized_parent_task_id, workspace_root FROM workflow_revisions WHERE revision_id = ?1",
            params![revision_id],
            workflow_revision_from_row,
        )
        .optional()
        .map_err(db_error("load workflow revision"))?
        .map(parse_workflow_revision)
        .transpose()
    }

    pub fn list_revisions(&self) -> CommandResult<Vec<WorkflowRevisionRecord>> {
        let conn = self.open_connection()?;
        let mut statement = conn
            .prepare(
                "SELECT workflow_id, revision_id, revision_number, source, status, created_at, accepted_at, base_revision_id, plan_json, validation_json, materialized_parent_task_id, workspace_root FROM workflow_revisions WHERE status IN ('draft', 'accepted') ORDER BY created_at DESC, revision_number DESC LIMIT 100",
            )
            .map_err(db_error("prepare workflow revision list"))?;
        let rows = statement
            .query_map([], workflow_revision_from_row)
            .map_err(db_error("query workflow revision list"))?;
        rows.map(|row| {
            row.map_err(db_error("read workflow revision"))
                .and_then(parse_workflow_revision)
        })
        .collect()
    }

    pub fn update_draft_revision(
        &self,
        revision_id: &str,
        plan: &PlanEnvelope,
        validation: &ValidationResult,
    ) -> CommandResult<WorkflowRevisionRecord> {
        let mut conn = self.open_connection()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error("begin update plan draft"))?;
        let status: Option<String> = tx
            .query_row(
                "SELECT status FROM workflow_revisions WHERE revision_id = ?1",
                params![revision_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_error("load plan draft status"))?;
        if status.as_deref() != Some("draft") {
            return Err(CommandError::TaskBoardFailed(
                "only draft revisions are editable".to_string(),
            ));
        }
        let plan_json = serde_json::to_string(plan).map_err(serialization_error("serialize plan draft"))?;
        let validation_json = serde_json::to_string(validation)
            .map_err(serialization_error("serialize draft validation"))?;
        tx.execute(
            "UPDATE workflow_revisions SET plan_json = ?1, validation_json = ?2 WHERE revision_id = ?3",
            params![plan_json, validation_json, revision_id],
        )
        .map_err(db_error("update plan draft"))?;
        // Invalid private drafts are intentionally persistable. Keep their
        // exact JSON+errors while retaining the last normalized valid graph;
        // replace the relational graph only after the draft validates.
        if validation.valid {
            replace_revision_graph_tx(&tx, revision_id, plan)?;
        }
        tx.commit().map_err(db_error("commit plan draft"))?;
        self.get_revision(revision_id)?.ok_or_else(|| {
            CommandError::TaskBoardFailed("updated plan draft disappeared".to_string())
        })
    }

    pub fn set_revision_status(&self, revision_id: &str, status: &str) -> CommandResult<()> {
        if !matches!(status, "draft" | "accepted" | "rejected" | "superseded") {
            return Err(CommandError::TaskBoardFailed(
                "invalid workflow revision status".to_string(),
            ));
        }
        let conn = self.open_connection()?;
        let changed = conn
            .execute(
                "UPDATE workflow_revisions SET status = ?1 WHERE revision_id = ?2 AND status != 'accepted'",
                params![status, revision_id],
            )
            .map_err(db_error("set workflow revision status"))?;
        if changed == 0 {
            return Err(CommandError::TaskBoardFailed(
                "accepted revisions are immutable or revision was not found".to_string(),
            ));
        }
        Ok(())
    }

    pub fn accept_revision(
        &self,
        revision_id: &str,
        materialized_parent_task_id: &str,
    ) -> CommandResult<WorkflowRevisionRecord> {
        let mut conn = self.open_connection()?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_error("begin accept workflow revision"))?;
        let validation_json: Option<String> = tx
            .query_row(
                "SELECT validation_json FROM workflow_revisions WHERE revision_id = ?1 AND status = 'draft'",
                params![revision_id],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_error("load accepted revision validation"))?;
        let Some(validation_json) = validation_json else {
            return Err(CommandError::TaskBoardFailed(
                "only an unaccepted draft can be accepted".to_string(),
            ));
        };
        let validation: ValidationResult = serde_json::from_str(&validation_json)
            .map_err(serialization_error("parse accepted revision validation"))?;
        if !validation.valid {
            return Err(CommandError::TaskBoardFailed(
                "invalid draft cannot be accepted".to_string(),
            ));
        }
        let accepted_at = now();
        tx.execute(
            "UPDATE workflow_revisions SET status = 'accepted', accepted_at = ?1, materialized_parent_task_id = ?2 WHERE revision_id = ?3",
            params![accepted_at, materialized_parent_task_id, revision_id],
        )
        .map_err(db_error("accept workflow revision"))?;
        tx.execute(
            "UPDATE workflow_revisions SET status = 'superseded' WHERE workflow_id = (SELECT workflow_id FROM workflow_revisions WHERE revision_id = ?1) AND revision_id != ?1 AND status = 'draft'",
            params![revision_id],
        )
        .map_err(db_error("supersede workflow drafts"))?;
        tx.commit().map_err(db_error("commit accepted workflow revision"))?;
        self.get_revision(revision_id)?.ok_or_else(|| {
            CommandError::TaskBoardFailed("accepted workflow revision disappeared".to_string())
        })
    }
}

type RevisionSqlRow = (
    String,
    String,
    i64,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    String,
    String,
    Option<String>,
    Option<String>,
);

fn workflow_revision_from_row(row: &Row<'_>) -> rusqlite::Result<RevisionSqlRow> {
    Ok((
        row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?,
        row.get(6)?, row.get(7)?, row.get(8)?, row.get(9)?, row.get(10)?, row.get(11)?,
    ))
}

fn parse_workflow_revision(row: RevisionSqlRow) -> CommandResult<WorkflowRevisionRecord> {
    Ok(WorkflowRevisionRecord {
        workflow_id: row.0,
        revision_id: row.1,
        revision_number: row.2,
        source: row.3,
        status: row.4,
        created_at: row.5,
        accepted_at: row.6,
        base_revision_id: row.7,
        workspace_root: row.11,
        plan: serde_json::from_str(&row.8)
            .map_err(serialization_error("parse workflow revision plan"))?,
        validation: serde_json::from_str(&row.9)
            .map_err(serialization_error("parse workflow revision validation"))?,
        materialized_parent_task_id: row.10,
    })
}

fn replace_revision_graph_tx(
    tx: &Transaction<'_>,
    revision_id: &str,
    plan: &PlanEnvelope,
) -> CommandResult<()> {
    tx.execute("DELETE FROM revision_dependencies WHERE revision_id = ?1", params![revision_id])
        .map_err(db_error("clear revision dependencies"))?;
    tx.execute("DELETE FROM revision_tasks WHERE revision_id = ?1", params![revision_id])
        .map_err(db_error("clear revision tasks"))?;
    tx.execute("DELETE FROM revision_phases WHERE revision_id = ?1", params![revision_id])
        .map_err(db_error("clear revision phases"))?;
    for (phase_position, phase) in plan.phases.iter().enumerate() {
        let completion = serde_json::to_string(&phase.completion_criteria)
            .map_err(serialization_error("serialize revision phase criteria"))?;
        tx.execute(
            "INSERT INTO revision_phases(revision_id, phase_id, position, description, completion_criteria_json) VALUES(?1, ?2, ?3, ?4, ?5)",
            params![revision_id, phase.id, phase_position as i64, phase.description, completion],
        )
        .map_err(db_error("insert revision phase"))?;
        for (task_position, task) in phase.tasks.iter().enumerate() {
            let task_json = serde_json::to_string(task)
                .map_err(serialization_error("serialize revision task"))?;
            let criteria = serde_json::to_string(&task.completion_criteria)
                .map_err(serialization_error("serialize revision task criteria"))?;
            tx.execute(
                "INSERT INTO revision_tasks(revision_id, task_id, phase_id, position, title, description, completion_criteria_json, task_json) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![revision_id, task.id, phase.id, task_position as i64, crate::agentic_plan::task_title(task), task.description, criteria, task_json],
            )
            .map_err(db_error("insert revision task"))?;
        }
    }
    for phase in &plan.phases {
        for dependency in &phase.depends_on {
            tx.execute(
                "INSERT INTO revision_dependencies(revision_id, phase_id, depends_on_phase_id) VALUES(?1, ?2, ?3)",
                params![revision_id, phase.id, dependency],
            )
            .map_err(db_error("insert revision dependency"))?;
        }
    }
    Ok(())
}

pub(crate) fn record_stream_progress(paths: &CodeDwellerPaths, request_id: &str) {
    let flushes = TOKEN_FLUSHES.get_or_init(|| Mutex::new(HashMap::new()));
    let should_flush = {
        let mut flushes = flushes.lock().unwrap();
        let current = Instant::now();
        let due = flushes
            .get(request_id)
            .is_none_or(|last| current.duration_since(*last) >= TOKEN_FLUSH_INTERVAL);
        if due {
            flushes.insert(request_id.to_string(), current);
        }
        due
    };
    if !should_flush {
        return;
    }
    let Ok(store) = TaskBoardStore::open(paths) else {
        return;
    };
    let _ = store.record_last_token(request_id, &now());
}

pub(crate) fn clear_stream_progress(request_id: &str) {
    if let Some(flushes) = TOKEN_FLUSHES.get() {
        flushes.lock().unwrap().remove(request_id);
    }
}

fn apply_migrations(conn: &mut Connection) -> CommandResult<()> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error("begin task board migrations"))?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (version INTEGER PRIMARY KEY, applied_at TEXT NOT NULL);",
    )
    .map_err(db_error("bootstrap task board migrations"))?;
    let current: i64 = tx
        .query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |row| row.get(0),
        )
        .map_err(db_error("read task board schema version"))?;
    if current < 1 {
        tx.execute_batch(SCHEMA_V1)
            .map_err(db_error("apply task board schema v1"))?;
        tx.execute(
            "INSERT INTO schema_migrations(version, applied_at) VALUES(?1, ?2)",
            params![1_i64, now()],
        )
        .map_err(db_error("record task board schema v1"))?;
    }
    if current < 2 {
        tx.execute_batch(SCHEMA_V2)
            .map_err(db_error("apply task board schema v2"))?;
        tx.execute(
            "INSERT OR IGNORE INTO schema_migrations(version, applied_at) VALUES(?1, ?2)",
            params![2_i64, now()],
        )
        .map_err(db_error("record task board schema v2"))?;
    }
    if current < 3 {
        tx.execute_batch(SCHEMA_V3)
            .map_err(db_error("apply task board schema v3"))?;
        tx.execute(
            "INSERT OR IGNORE INTO schema_migrations(version, applied_at) VALUES(?1, ?2)",
            params![3_i64, now()],
        )
        .map_err(db_error("record task board schema v3"))?;
    }
    if current > SCHEMA_VERSION {
        return Err(CommandError::TaskBoardFailed(format!(
            "task board schema version {current} is newer than supported {SCHEMA_VERSION}"
        )));
    }
    tx.commit().map_err(db_error("commit task board migrations"))
}

fn import_legacy_if_needed(
    conn: &mut Connection,
    paths: &CodeDwellerPaths,
) -> CommandResult<()> {
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM tasks", [], |row| row.get(0))
        .map_err(db_error("count task board rows before import"))?;
    if count != 0 {
        return Ok(());
    }
    let legacy_path = paths.tasks.join("tasks.json");
    if !legacy_path.exists() {
        return Ok(());
    }

    let payload = fs::read_to_string(&legacy_path).map_err(|error| {
        CommandError::TaskBoardFailed(format!(
            "read legacy task board {}: {error}",
            legacy_path.display()
        ))
    })?;
    let mut tasks: Vec<TaskBoardTask> = serde_json::from_str(&payload).map_err(|error| {
        CommandError::TaskBoardFailed(format!(
            "parse legacy task board {}: {error}",
            legacy_path.display()
        ))
    })?;

    for task in &mut tasks {
        if matches!(task.status, TaskStatus::LegacyDelegated | TaskStatus::Active) {
            let from = task.status.clone();
            let stamp = now();
            task.status = TaskStatus::Interrupted;
            task.locked_at = None;
            task.assigned_agent = None;
            task.error = Some("Imported active work has no live runtime owner".to_string());
            task.state_history.push(TaskStateTransition {
                at: stamp,
                from,
                to: TaskStatus::Interrupted,
                by: Some("legacy_migration".to_string()),
            });
        }
    }

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error("begin legacy task import"))?;
    for task in &tasks {
        upsert_task_tx(&tx, task)?;
    }
    tx.commit().map_err(db_error("commit legacy task import"))?;

    let stamp = Local::now().format("%Y%m%dT%H%M%S%3f").to_string();
    let backup_path = legacy_path.with_file_name(format!("tasks.json.migrated-{stamp}.bak"));
    fs::rename(&legacy_path, &backup_path).map_err(|error| {
        CommandError::TaskBoardFailed(format!(
            "legacy Task Board imported but backup rename {} -> {} failed: {error}",
            legacy_path.display(),
            backup_path.display()
        ))
    })?;
    Ok(())
}

fn upsert_task_tx(tx: &Transaction<'_>, task: &TaskBoardTask) -> CommandResult<()> {
    let parent_task_id = task
        .agentic
        .as_ref()
        .and_then(|metadata| metadata.parent_task_id.as_deref());
    let phase_id = task
        .agentic
        .as_ref()
        .and_then(|metadata| metadata.phase_id.as_deref());
    let status = status_text(&task.status)?;
    let title = task
        .agentic
        .as_ref()
        .and_then(|metadata| metadata.title.as_deref())
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| fallback_title(&task.description));
    let state_changed_at = task
        .state_history
        .last()
        .map(|transition| transition.at.as_str())
        .unwrap_or(task.created.as_str());
    let queued_at = (task.status == TaskStatus::Queued).then_some(task.created.as_str());
    let completed_at = (task.status == TaskStatus::Completed).then_some(state_changed_at);
    let cancelled_at = (task.status == TaskStatus::Cancelled).then_some(state_changed_at);
    let interrupted_at = (task.status == TaskStatus::Interrupted).then_some(state_changed_at);
    let agentic_json = task
        .agentic
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(serialization_error("serialize agentic task metadata"))?;
    let phase_registry_json = task
        .phase_registry
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(serialization_error("serialize phase registry"))?;
    let task_json = serde_json::to_string(task)
        .map_err(serialization_error("serialize authoritative task payload"))?;

    tx.execute(
        r#"INSERT INTO tasks(
            task_id, parent_task_id, phase_id, title, description, status, source,
            priority, assigned_soul_id, current_attempt_id, host_message_id,
            completion_criteria, agentic_metadata_json, phase_registry_json,
            reviewer_notes, agent_summary, error, created_at, queued_at,
            state_changed_at, completed_at, cancelled_at, interrupted_at,
            has_unread_activity, task_json
        ) VALUES(
            ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL, ?10, ?11, ?12, ?13,
            ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24
        )
        ON CONFLICT(task_id) DO UPDATE SET
            parent_task_id = excluded.parent_task_id,
            phase_id = excluded.phase_id,
            title = excluded.title,
            description = excluded.description,
            status = excluded.status,
            source = excluded.source,
            priority = excluded.priority,
            assigned_soul_id = excluded.assigned_soul_id,
            host_message_id = excluded.host_message_id,
            completion_criteria = excluded.completion_criteria,
            agentic_metadata_json = excluded.agentic_metadata_json,
            phase_registry_json = excluded.phase_registry_json,
            reviewer_notes = excluded.reviewer_notes,
            agent_summary = excluded.agent_summary,
            error = excluded.error,
            created_at = excluded.created_at,
            queued_at = COALESCE(excluded.queued_at, tasks.queued_at),
            state_changed_at = excluded.state_changed_at,
            completed_at = COALESCE(excluded.completed_at, tasks.completed_at),
            cancelled_at = COALESCE(excluded.cancelled_at, tasks.cancelled_at),
            interrupted_at = COALESCE(excluded.interrupted_at, tasks.interrupted_at),
            has_unread_activity = excluded.has_unread_activity,
            task_json = excluded.task_json"#,
        params![
            task.task_id,
            parent_task_id,
            phase_id,
            title,
            task.description,
            status,
            task.source,
            task.priority,
            task.assigned_agent,
            task.host_message_id,
            task.completion_criteria,
            agentic_json,
            phase_registry_json,
            task.reviewer_notes,
            task.agent_summary,
            task.error,
            task.created,
            queued_at,
            state_changed_at,
            completed_at,
            cancelled_at,
            interrupted_at,
            i64::from(task.has_unread_activity.unwrap_or(false)),
            task_json,
        ],
    )
    .map_err(db_error("upsert task"))?;

    for transition in &task.state_history {
        insert_transition_tx(
            tx,
            &task.task_id,
            None,
            &transition.from,
            &transition.to,
            transition.by.as_deref(),
            None,
            &transition.at,
        )?;
    }

    if let Some(metadata) = task.agentic.as_ref() {
        TaskBoardStore::record_deliverables(
            tx,
            &task.task_id,
            None,
            &metadata.deliverables,
        )?;
    }

    if let Some(registry) = task.phase_registry.as_ref() {
        tx.execute(
            "DELETE FROM phase_dependencies WHERE workflow_id = ?1",
            params![task.task_id],
        )
        .map_err(db_error("clear workflow dependencies"))?;
        tx.execute(
            "DELETE FROM workflow_phases WHERE workflow_id = ?1",
            params![task.task_id],
        )
        .map_err(db_error("clear workflow phases"))?;
        for (position, phase) in registry.values().enumerate() {
            let phase_state = serde_enum_text(&phase.state)?;
            tx.execute(
                "INSERT INTO workflow_phases(workflow_id, phase_id, title, description, state, position, completion_criteria_json) VALUES(?1, ?2, ?3, ?4, ?5, ?6, NULL)",
                params![
                    task.task_id,
                    phase.id,
                    fallback_title(&phase.description),
                    phase.description,
                    phase_state,
                    position as i64,
                ],
            )
            .map_err(db_error("insert workflow phase"))?;
            for dependency in &phase.depends_on {
                tx.execute(
                    "INSERT INTO phase_dependencies(workflow_id, phase_id, depends_on_phase_id) VALUES(?1, ?2, ?3)",
                    params![task.task_id, phase.id, dependency],
                )
                .map_err(db_error("insert workflow dependency"))?;
            }
        }
    }
    Ok(())
}

fn insert_attempt_tx(tx: &Transaction<'_>, attempt: &TaskAttempt) -> CommandResult<()> {
    tx.execute(
        "INSERT INTO task_attempts(attempt_id, task_id, attempt_number, run_id, request_id, worker_instance_id, soul_id, route_kind, runtime_substate, status, started_at, inference_expected_at, request_registered_at, last_token_at, ended_at, cancel_requested_at, failure_class, error) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
        params![
            attempt.attempt_id,
            attempt.task_id,
            attempt.attempt_number,
            attempt.run_id,
            attempt.request_id,
            attempt.worker_instance_id,
            attempt.soul_id,
            attempt.route_kind,
            attempt.runtime_substate.as_str(),
            attempt.status,
            attempt.started_at,
            attempt.inference_expected_at,
            attempt.request_registered_at,
            attempt.last_token_at,
            attempt.ended_at,
            attempt.cancel_requested_at,
            attempt.failure_class,
            attempt.error,
        ],
    )
    .map_err(db_error("insert task attempt"))?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn insert_transition_tx(
    tx: &Transaction<'_>,
    task_id: &str,
    attempt_id: Option<&str>,
    from: &TaskStatus,
    to: &TaskStatus,
    actor: Option<&str>,
    reason: Option<&str>,
    occurred_at: &str,
) -> CommandResult<()> {
    let from = status_text(from)?;
    let to = status_text(to)?;
    tx.execute(
        r#"INSERT INTO task_transitions(task_id, attempt_id, from_status, to_status, actor, reason, occurred_at)
           SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7
           WHERE NOT EXISTS (
             SELECT 1 FROM task_transitions
             WHERE task_id = ?1 AND COALESCE(attempt_id, '') = COALESCE(?2, '')
               AND from_status = ?3 AND to_status = ?4 AND occurred_at = ?7
           )"#,
        params![task_id, attempt_id, from, to, actor, reason, occurred_at],
    )
    .map_err(db_error("insert task transition"))?;
    Ok(())
}

fn insert_deliverable_tx(
    tx: &Transaction<'_>,
    task_id: &str,
    attempt_id: Option<&str>,
    deliverable: &DeliverableRecord,
) -> CommandResult<()> {
    let kind = serde_enum_text(&deliverable.kind)?;
    tx.execute(
        "INSERT INTO deliverables(deliverable_id, task_id, attempt_id, kind, path, summary, accepted_at) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7) ON CONFLICT(task_id, deliverable_id) DO UPDATE SET attempt_id = COALESCE(excluded.attempt_id, deliverables.attempt_id), kind = excluded.kind, path = excluded.path, summary = excluded.summary, accepted_at = excluded.accepted_at",
        params![
            deliverable.id,
            task_id,
            attempt_id,
            kind,
            deliverable.path,
            deliverable.summary,
            deliverable.accepted_at,
        ],
    )
    .map_err(db_error("record accepted deliverable"))?;
    Ok(())
}

fn load_tasks(conn: &Connection) -> CommandResult<Vec<TaskBoardTask>> {
    let mut statement = conn
        .prepare("SELECT task_json FROM tasks ORDER BY created_at ASC, task_id ASC")
        .map_err(db_error("prepare task list"))?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(db_error("query task list"))?;
    let mut tasks = Vec::new();
    for row in rows {
        let payload = row.map_err(db_error("read task row"))?;
        tasks.push(parse_task_json(&payload)?);
    }
    Ok(tasks)
}

fn apply_task_delta_tx(
    tx: &Transaction<'_>,
    baseline: &[TaskBoardTask],
    next: &[TaskBoardTask],
) -> CommandResult<()> {
    let baseline_by_id: HashMap<&str, &TaskBoardTask> = baseline
        .iter()
        .map(|task| (task.task_id.as_str(), task))
        .collect();
    let next_by_id: HashMap<&str, &TaskBoardTask> = next
        .iter()
        .map(|task| (task.task_id.as_str(), task))
        .collect();
    for task_id in baseline_by_id
        .keys()
        .filter(|task_id| !next_by_id.contains_key(**task_id))
    {
        tx.execute("DELETE FROM tasks WHERE task_id = ?1", params![task_id])
            .map_err(db_error("delete task"))?;
    }
    for task in next {
        let differs = baseline_by_id
            .get(task.task_id.as_str())
            .map(|before| task_bytes(before) != task_bytes(task))
            .unwrap_or(true);
        if differs {
            upsert_task_tx(tx, task)?;
        }
    }
    Ok(())
}

fn load_task(conn: &Connection, task_id: &str) -> CommandResult<Option<TaskBoardTask>> {
    let payload: Option<String> = conn
        .query_row(
            "SELECT task_json FROM tasks WHERE task_id = ?1",
            params![task_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_error("load task"))?;
    payload.as_deref().map(parse_task_json).transpose()
}

fn attempt_owns_task(conn: &Connection, task_id: &str, attempt_id: &str) -> CommandResult<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM tasks WHERE task_id = ?1 AND current_attempt_id = ?2)",
        params![task_id, attempt_id],
        |row| row.get(0),
    )
    .map_err(db_error("check attempt ownership"))
}

fn dependencies_complete(conn: &Connection, task: &TaskBoardTask) -> CommandResult<bool> {
    let Some(metadata) = task.agentic.as_ref() else {
        return Ok(true);
    };
    let (Some(workflow_id), Some(phase_id)) = (
        metadata.parent_task_id.as_deref(),
        metadata.phase_id.as_deref(),
    ) else {
        return Ok(true);
    };
    let blocked: bool = conn
        .query_row(
            r#"SELECT EXISTS(
                SELECT 1
                FROM phase_dependencies d
                LEFT JOIN workflow_phases predecessor
                  ON predecessor.workflow_id = d.workflow_id
                 AND predecessor.phase_id = d.depends_on_phase_id
                WHERE d.workflow_id = ?1 AND d.phase_id = ?2
                  AND (predecessor.phase_id IS NULL OR predecessor.state != 'completed')
            )"#,
            params![workflow_id, phase_id],
            |row| row.get(0),
        )
        .map_err(db_error("check task dependencies"))?;
    Ok(!blocked)
}

fn task_attempt_from_row(row: &Row<'_>) -> rusqlite::Result<TaskAttempt> {
    let substate: String = row.get(8)?;
    Ok(TaskAttempt {
        attempt_id: row.get(0)?,
        task_id: row.get(1)?,
        attempt_number: row.get(2)?,
        run_id: row.get(3)?,
        request_id: row.get(4)?,
        worker_instance_id: row.get(5)?,
        soul_id: row.get(6)?,
        route_kind: row.get(7)?,
        runtime_substate: parse_runtime_substate(&substate),
        status: row.get(9)?,
        started_at: row.get(10)?,
        inference_expected_at: row.get(11)?,
        request_registered_at: row.get(12)?,
        last_token_at: row.get(13)?,
        ended_at: row.get(14)?,
        cancel_requested_at: row.get(15)?,
        failure_class: row.get(16)?,
        error: row.get(17)?,
    })
}

fn parse_runtime_substate(value: &str) -> RuntimeSubstate {
    match value {
        "starting_inference" => RuntimeSubstate::StartingInference,
        "inferencing" => RuntimeSubstate::Inferencing,
        "running_tool" => RuntimeSubstate::RunningTool,
        "awaiting_permission" => RuntimeSubstate::AwaitingPermission,
        "awaiting_plan_decision" => RuntimeSubstate::AwaitingPlanDecision,
        "retry_backoff" => RuntimeSubstate::RetryBackoff,
        "submitting_result" => RuntimeSubstate::SubmittingResult,
        "cancelling" => RuntimeSubstate::Cancelling,
        "finished" => RuntimeSubstate::Finished,
        _ => RuntimeSubstate::Starting,
    }
}

fn watchdog_substate_eligible(substate: &RuntimeSubstate) -> bool {
    matches!(
        substate,
        RuntimeSubstate::StartingInference | RuntimeSubstate::Inferencing
    )
}

fn timestamp_exceeds_grace(reference: &str, now_at: &str, grace_seconds: i64) -> bool {
    let Ok(reference) = DateTime::parse_from_rfc3339(reference) else {
        return false;
    };
    let Ok(now_at) = DateTime::parse_from_rfc3339(now_at) else {
        return false;
    };
    now_at.signed_duration_since(reference).num_seconds() >= grace_seconds
}

fn is_terminal(status: &TaskStatus) -> bool {
    matches!(
        status,
        TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Cancelled
    )
}

fn fallback_title(description: &str) -> String {
    let compact = description.split_whitespace().collect::<Vec<_>>().join(" ");
    let title: String = compact.chars().take(72).collect();
    if title.is_empty() {
        "Untitled task".to_string()
    } else {
        title
    }
}

fn status_text(status: &TaskStatus) -> CommandResult<String> {
    serde_enum_text(status)
}

fn serde_enum_text<T: Serialize>(value: &T) -> CommandResult<String> {
    let encoded = serde_json::to_string(value)
        .map_err(serialization_error("serialize task board enum"))?;
    Ok(encoded.trim_matches('"').to_string())
}

fn parse_task_json(payload: &str) -> CommandResult<TaskBoardTask> {
    serde_json::from_str(payload).map_err(|error| {
        CommandError::TaskBoardFailed(format!("parse authoritative task payload: {error}"))
    })
}

fn task_bytes(task: &TaskBoardTask) -> Vec<u8> {
    serde_json::to_vec(task).unwrap_or_default()
}

fn now() -> String {
    Local::now().to_rfc3339()
}

fn db_error(context: &'static str) -> impl FnOnce(rusqlite::Error) -> CommandError {
    move |error| CommandError::TaskBoardFailed(format!("{context}: {error}"))
}

fn serialization_error(context: &'static str) -> impl FnOnce(serde_json::Error) -> CommandError {
    move |error| CommandError::TaskBoardFailed(format!("{context}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agentic_types::{AgenticTaskMetadata, ExpectedDeliverableKind};
    use crate::paths::CodeDwellerPaths;
    use serde_json::json;
    use tempfile::TempDir;

    fn paths(temp: &TempDir) -> CodeDwellerPaths {
        let root = temp.path().to_path_buf();
        CodeDwellerPaths {
            data_root: root.clone(),
            source: "test".to_string(),
            source_root: root.join("source"),
            sessions: root.join("sessions"),
            models: root.join("models"),
            memory: root.join("memory"),
            knowledge: root.join("knowledge"),
            skills: root.join("skills"),
            snapshots: root.join("snapshots"),
            logs: root.join("logs"),
            config: root.join("config"),
            boot: root.join("boot"),
            cavemen: root.join("cavemen"),
            cache: root.join("cache"),
            pulse: root.join("pulse"),
            tasks: root.join("tasks"),
            souls: root.join("souls"),
            the_cave: root.join("the_cave"),
        }
    }

    fn task_json(task_id: &str, status: &str, description: &str) -> serde_json::Value {
        json!({
            "id": task_id,
            "taskId": task_id,
            "description": description,
            "status": status,
            "created": "2026-07-15T12:00:00-04:00",
            "source": "test",
            "lockedAt": null,
            "assignedAgent": null,
            "priority": null,
            "error": null,
            "contextInjections": [],
            "rejectionHistory": [],
            "stateHistory": []
        })
    }

    fn task(task_id: &str, description: &str) -> TaskBoardTask {
        serde_json::from_value(task_json(task_id, "queued", description)).unwrap()
    }

    #[test]
    fn migrates_real_legacy_json_and_reopens_idempotently() {
        let temp = TempDir::new().unwrap();
        let paths = paths(&temp);
        fs::create_dir_all(&paths.tasks).unwrap();
        let legacy = paths.tasks.join("tasks.json");
        fs::write(
            &legacy,
            serde_json::to_vec(&vec![
                task_json("queued", "queued", "Queued task"),
                task_json("running", "delegated", "Lost runtime"),
            ])
            .unwrap(),
        )
        .unwrap();

        let store = TaskBoardStore::open(&paths).unwrap();
        assert!(store.db_path().exists());
        let tasks = store.list_tasks().unwrap();
        assert_eq!(tasks.len(), 2);
        assert_eq!(
            tasks
                .iter()
                .find(|task| task.task_id == "running")
                .unwrap()
                .status,
            TaskStatus::Interrupted
        );
        assert!(!legacy.exists());
        assert_eq!(
            fs::read_dir(&paths.tasks)
                .unwrap()
                .filter_map(Result::ok)
                .filter(|entry| entry.file_name().to_string_lossy().starts_with("tasks.json.migrated-"))
                .count(),
            1
        );

        let reopened = TaskBoardStore::open(&paths).unwrap();
        assert_eq!(reopened.list_tasks().unwrap().len(), 2);
    }

    #[test]
    fn failed_legacy_import_keeps_json_and_rolls_back_rows() {
        let temp = TempDir::new().unwrap();
        let paths = paths(&temp);
        fs::create_dir_all(&paths.tasks).unwrap();
        let legacy = paths.tasks.join("tasks.json");
        fs::write(&legacy, b"[{not valid json]").unwrap();

        let error = TaskBoardStore::open(&paths).err().unwrap();
        assert!(format!("{error:?}").contains("parse legacy task board"));
        assert!(legacy.exists());
        let store = TaskBoardStore::at_path(paths.data_root.join(DB_FILE_NAME)).unwrap();
        assert!(store.list_tasks().unwrap().is_empty());
    }

    #[test]
    fn independent_transactional_mutations_cannot_erase_each_other() {
        let temp = TempDir::new().unwrap();
        let db_path = temp.path().join("board.sqlite");
        let store = TaskBoardStore::at_path(db_path.clone()).unwrap();
        store.create_task(&task("one", "One")).unwrap();
        store.create_task(&task("two", "Two")).unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
        let handles = [("one", "One changed"), ("two", "Two changed")].map(
            |(task_id, description)| {
                let barrier = barrier.clone();
                let db_path = db_path.clone();
                std::thread::spawn(move || {
                    let contender = TaskBoardStore::at_path(db_path).unwrap();
                    barrier.wait();
                    contender
                        .mutate_tasks(|tasks| {
                            tasks
                                .iter_mut()
                                .find(|task| task.task_id == task_id)
                                .unwrap()
                                .description = description.to_string();
                            Ok(())
                        })
                        .unwrap();
                })
            },
        );
        barrier.wait();
        for handle in handles {
            handle.join().unwrap();
        }
        let reopened = TaskBoardStore::at_path(store.db_path().to_path_buf()).unwrap();
        let tasks = reopened.list_tasks().unwrap();
        assert_eq!(
            tasks
                .iter()
                .find(|task| task.task_id == "one")
                .unwrap()
                .description,
            "One changed"
        );
        assert_eq!(
            tasks
                .iter()
                .find(|task| task.task_id == "two")
                .unwrap()
                .description,
            "Two changed"
        );
    }

    #[test]
    fn task_mutation_error_rolls_back_the_real_sqlite_transaction() {
        let temp = TempDir::new().unwrap();
        let store = TaskBoardStore::at_path(temp.path().join("board.sqlite")).unwrap();
        store.create_task(&task("rollback", "Before")).unwrap();

        let result: CommandResult<()> = store.mutate_tasks(|tasks| {
            tasks[0].description = "Should not commit".to_string();
            Err(CommandError::TaskBoardFailed("force rollback".to_string()))
        });

        assert!(result.is_err());
        assert_eq!(
            store.get_task("rollback").unwrap().unwrap().description,
            "Before"
        );
    }

    #[test]
    fn reviewer_commit_is_attempt_owned_and_attributes_relational_evidence() {
        let temp = TempDir::new().unwrap();
        let store = TaskBoardStore::at_path(temp.path().join("board.sqlite")).unwrap();
        let mut reviewed = task("reviewed", "Review me");
        reviewed.agentic = Some(AgenticTaskMetadata::default());
        store.create_task(&reviewed).unwrap();
        let claimed = store
            .claim_queued_task("reviewed", "CODING", "local_shared", usize::MAX)
            .unwrap()
            .unwrap();

        let attempt_id = claimed.attempt.attempt_id.clone();
        let committed = store
            .record_reviewer_result("reviewed", &attempt_id, |tasks| {
                let task = tasks
                    .iter_mut()
                    .find(|task| task.task_id == "reviewed")
                    .unwrap();
                let from = task.status.clone();
                task.status = TaskStatus::Completed;
                task.reviewer_notes = Some("accepted with evidence".to_string());
                task.state_history.push(TaskStateTransition {
                    at: now(),
                    from,
                    to: TaskStatus::Completed,
                    by: Some("REVIEWER".to_string()),
                });
                task.agentic
                    .as_mut()
                    .unwrap()
                    .deliverables
                    .push(DeliverableRecord {
                        id: "artifact".to_string(),
                        task_id: "reviewed".to_string(),
                        kind: ExpectedDeliverableKind::File,
                        path: "artifact.txt".to_string(),
                        summary: "verified".to_string(),
                        accepted_at: now(),
                    });
                Ok(task.clone())
            })
            .unwrap();

        assert_eq!(committed.unwrap().status, TaskStatus::Completed);
        let conn = store.open_connection().unwrap();
        let deliverable_attempt: String = conn
            .query_row(
                "SELECT attempt_id FROM deliverables WHERE task_id = 'reviewed' AND deliverable_id = 'artifact'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(deliverable_attempt, attempt_id);
        let owned_transition_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM task_transitions WHERE task_id = 'reviewed' AND attempt_id = ?1 AND to_status = 'completed'",
                params![claimed.attempt.attempt_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(owned_transition_count, 1);
    }

    #[test]
    fn invalid_workspace_roots_block_completion_and_preserve_sqlite_state() {
        let temp = TempDir::new().unwrap();
        let app_paths = paths(&temp);
        fs::create_dir_all(&app_paths.source_root).unwrap();
        let file_root = temp.path().join("not-a-directory.txt");
        fs::write(&file_root, "file").unwrap();
        let cases = vec![
            ("missing", None),
            (
                "nonexistent",
                Some(temp.path().join("does-not-exist").to_string_lossy().to_string()),
            ),
            ("file", Some(file_root.to_string_lossy().to_string())),
            ("relative", Some("relative-workspace".to_string())),
        ];
        let store = TaskBoardStore::open(&app_paths).unwrap();
        for (case, workspace_root) in cases {
            let task_id = format!("invalid-root-{case}");
            let mut reviewed = task(&task_id, "Review invalid workspace");
            let mut metadata = AgenticTaskMetadata::default();
            metadata.workspace_root = workspace_root;
            reviewed.agentic = Some(metadata);
            store.create_task(&reviewed).unwrap();
            let claimed = store
                .claim_queued_task(&task_id, "CODING", "local_shared", usize::MAX)
                .unwrap()
                .unwrap();

            let error = store
                .record_reviewer_result(&task_id, &claimed.attempt.attempt_id, |tasks| {
                    tasks
                        .iter_mut()
                        .find(|task| task.task_id == task_id)
                        .unwrap()
                        .status = TaskStatus::Completed;
                    Ok(())
                })
                .unwrap_err();

            let message = format!("{error:?}");
            assert!(message.contains("workspace root"));
            assert_ne!(store.get_task(&task_id).unwrap().unwrap().status, TaskStatus::Completed);
        }
    }

    #[test]
    fn production_reviewer_completion_uses_the_tasks_workspace_validation_gate() {
        let temp = TempDir::new().unwrap();
        let app_paths = paths(&temp);
        fs::create_dir_all(&app_paths.source_root).unwrap();
        let workspace = temp.path().join("external-workspace");
        fs::create_dir_all(workspace.join(".codedweller")).unwrap();
        fs::write(
            workspace.join(".codedweller").join("project-validation.json"),
            serde_json::to_vec_pretty(&json!({
                "version": 1,
                "packageManager": "bun",
                "rust": { "edition": "2021", "cargoLocked": true, "formattingPolicy": "disabled" },
                "commands": [{
                    "id": "mandatory-check",
                    "label": "Mandatory check",
                    "argv": ["cargo", "check"],
                    "scope": "workspace",
                    "mandatory": true,
                    "runWhen": [],
                    "timeoutMs": 1000
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        let store = TaskBoardStore::open(&app_paths).unwrap();
        let mut reviewed = task("workspace-reviewed", "Review external workspace");
        let mut metadata = AgenticTaskMetadata::default();
        metadata.workspace_root = Some(workspace.to_string_lossy().to_string());
        reviewed.agentic = Some(metadata);
        store.create_task(&reviewed).unwrap();
        let claimed = store
            .claim_queued_task(
                "workspace-reviewed",
                "CODING",
                "local_shared",
                usize::MAX,
            )
            .unwrap()
            .unwrap();

        let error = store
            .record_reviewer_result(
                "workspace-reviewed",
                &claimed.attempt.attempt_id,
                |tasks| {
                    let task = tasks
                        .iter_mut()
                        .find(|task| task.task_id == "workspace-reviewed")
                        .unwrap();
                    task.status = TaskStatus::Completed;
                    Ok(())
                },
            )
            .unwrap_err();

        assert!(matches!(error, CommandError::TaskBoardFailed(_)));
        assert_ne!(
            store.get_task("workspace-reviewed").unwrap().unwrap().status,
            TaskStatus::Completed
        );
    }

    #[test]
    fn stale_reviewer_attempt_cannot_mutate_a_reclaimed_task() {
        let temp = TempDir::new().unwrap();
        let store = TaskBoardStore::at_path(temp.path().join("board.sqlite")).unwrap();
        store.create_task(&task("stale-review", "Original")).unwrap();
        let first = store
            .claim_queued_task("stale-review", "CODING", "parallel", usize::MAX)
            .unwrap()
            .unwrap();
        store
            .requeue_after_attempt(&first.attempt.attempt_id, "retry")
            .unwrap();
        let second = store
            .claim_queued_task("stale-review", "CODING", "parallel", usize::MAX)
            .unwrap()
            .unwrap();

        let stale = store
            .record_reviewer_result(
                "stale-review",
                &first.attempt.attempt_id,
                |tasks| {
                    tasks
                        .iter_mut()
                        .find(|task| task.task_id == "stale-review")
                        .unwrap()
                        .description = "Stale overwrite".to_string();
                    Ok(())
                },
            )
            .unwrap();

        assert!(stale.is_none());
        assert_eq!(
            store.get_task("stale-review").unwrap().unwrap().description,
            "Original"
        );
        assert_eq!(
            store
                .current_attempt_for_task("stale-review")
                .unwrap()
                .unwrap()
                .attempt_id,
            second.attempt.attempt_id
        );
    }

    #[test]
    fn queued_claim_is_atomic_and_persists_attempt() {
        let temp = TempDir::new().unwrap();
        let store = TaskBoardStore::at_path(temp.path().join("board.sqlite")).unwrap();
        store.create_task(&task("claim", "Claim me")).unwrap();

        let first = store
            .claim_queued_task("claim", "CODING", "frontier", usize::MAX)
            .unwrap()
            .unwrap();
        assert_eq!(first.task.status, TaskStatus::Active);
        assert!(store
            .claim_queued_task("claim", "CODING", "frontier", usize::MAX)
            .unwrap()
            .is_none());
        assert_eq!(
            store
                .current_attempt_for_task("claim")
                .unwrap()
                .unwrap()
                .attempt_id,
            first.attempt.attempt_id
        );
    }

    #[test]
    fn concurrent_claimers_create_exactly_one_attempt() {
        let temp = TempDir::new().unwrap();
        let db_path = temp.path().join("board.sqlite");
        let store = TaskBoardStore::at_path(db_path.clone()).unwrap();
        store.create_task(&task("race", "Race me")).unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
        let handles = ["CODING", "GENERALIST"].map(|soul| {
            let barrier = barrier.clone();
            let db_path = db_path.clone();
            std::thread::spawn(move || {
                let contender = TaskBoardStore::at_path(db_path).unwrap();
                barrier.wait();
                contender
                    .claim_queued_task("race", soul, "parallel", usize::MAX)
                    .unwrap()
            })
        });
        barrier.wait();
        let claims = handles
            .into_iter()
            .filter_map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(claims.len(), 1);
        assert_eq!(store.current_attempt_for_task("race").unwrap().is_some(), true);
    }

    #[test]
    fn one_soul_can_own_two_attempt_scoped_workers() {
        let temp = TempDir::new().unwrap();
        let store = TaskBoardStore::at_path(temp.path().join("board.sqlite")).unwrap();
        store.create_task(&task("one", "One")).unwrap();
        store.create_task(&task("two", "Two")).unwrap();
        let one = store.claim_queued_task("one", "CODING", "parallel", usize::MAX).unwrap().unwrap();
        let two = store.claim_queued_task("two", "CODING", "parallel", usize::MAX).unwrap().unwrap();
        assert_eq!(one.attempt.soul_id, two.attempt.soul_id);
        assert_ne!(one.attempt.worker_instance_id, two.attempt.worker_instance_id);
    }

    #[test]
    fn route_capacity_is_enforced_inside_the_claim_transaction() {
        let temp = TempDir::new().unwrap();
        let store = TaskBoardStore::at_path(temp.path().join("board.sqlite")).unwrap();
        for id in ["one", "two", "three", "four"] {
            store.create_task(&task(id, id)).unwrap();
        }
        let one = store
            .claim_queued_task("one", "CODING", "local_shared", 3)
            .unwrap()
            .unwrap();
        store
            .claim_queued_task("two", "CODING", "local_shared", 3)
            .unwrap()
            .unwrap();
        store
            .claim_queued_task("three", "CODING", "local_shared", 3)
            .unwrap()
            .unwrap();
        assert!(store
            .claim_queued_task("four", "CODING", "local_shared", 3)
            .unwrap()
            .is_none());
        store
            .finish_attempt(
                &one.attempt.attempt_id,
                "completed",
                Some(TaskStatus::Completed),
                None,
                None,
            )
            .unwrap();
        assert!(store
            .claim_queued_task("four", "CODING", "local_shared", 3)
            .unwrap()
            .is_some());
    }

    #[test]
    fn stale_attempt_cannot_complete_a_newer_attempt() {
        let temp = TempDir::new().unwrap();
        let store = TaskBoardStore::at_path(temp.path().join("board.sqlite")).unwrap();
        store.create_task(&task("retry", "Retry")).unwrap();
        let first = store.claim_queued_task("retry", "CODING", "parallel", usize::MAX).unwrap().unwrap();
        store.requeue_after_attempt(&first.attempt.attempt_id, "try again").unwrap();
        let second = store.claim_queued_task("retry", "CODING", "parallel", usize::MAX).unwrap().unwrap();

        assert!(!store
            .finish_attempt(
                &first.attempt.attempt_id,
                "completed",
                Some(TaskStatus::Completed),
                None,
                None,
            )
            .unwrap());
        assert_eq!(store.get_task("retry").unwrap().unwrap().status, TaskStatus::Active);
        assert_eq!(
            store.current_attempt_for_task("retry").unwrap().unwrap().attempt_id,
            second.attempt.attempt_id
        );
    }

    #[test]
    fn bounce_requeues_only_after_attempt_cleanup() {
        let temp = TempDir::new().unwrap();
        let store = TaskBoardStore::at_path(temp.path().join("board.sqlite")).unwrap();
        store.create_task(&task("bounce", "Bounce")).unwrap();
        let first = store.claim_queued_task("bounce", "CODING", "parallel", usize::MAX).unwrap().unwrap();
        assert!(store
            .mark_attempt_pending_cleanup(
                &first.task,
                &first.attempt.attempt_id,
                "rework_pending",
                "missing output",
            )
            .unwrap());
        assert!(store.claim_queued_task("bounce", "CODING", "parallel", usize::MAX).unwrap().is_none());
        assert!(store
            .requeue_after_attempt(&first.attempt.attempt_id, "missing output")
            .unwrap());
        let second = store.claim_queued_task("bounce", "CODING", "parallel", usize::MAX).unwrap().unwrap();
        assert_eq!(second.attempt.attempt_number, 2);
    }

    #[test]
    fn scoped_cancellation_closes_dependents_and_prevents_claim() {
        let temp = TempDir::new().unwrap();
        let store = TaskBoardStore::at_path(temp.path().join("board.sqlite")).unwrap();
        store.create_task(&task("root", "Root")).unwrap();
        let mut dependent = task("dependent", "Dependent");
        dependent.waiting_for_prerequisite = Some("root".to_string());
        store.create_task(&dependent).unwrap();
        store.create_task(&task("other", "Other")).unwrap();

        let cancelled = store
            .cancel_task_set(
                "root",
                TaskCancellationScope::TaskAndDependents,
                "stop graph",
            )
            .unwrap();
        assert_eq!(cancelled.task_ids, vec!["dependent".to_string(), "root".to_string()]);
        assert_eq!(store.get_task("other").unwrap().unwrap().status, TaskStatus::Queued);
        assert!(store.claim_queued_task("root", "CODING", "parallel", usize::MAX).unwrap().is_none());
        assert!(store
            .claim_queued_task("dependent", "CODING", "parallel", usize::MAX)
            .unwrap()
            .is_none());
    }

    #[test]
    fn startup_recovery_interrupts_live_attempt_and_retry_creates_next_attempt() {
        let temp = TempDir::new().unwrap();
        let db_path = temp.path().join("board.sqlite");
        let store = TaskBoardStore::at_path(db_path.clone()).unwrap();
        store.create_task(&task("restart", "Restart")).unwrap();
        let first = store
            .claim_queued_task("restart", "CODING", "parallel", usize::MAX)
            .unwrap()
            .unwrap();
        drop(store);

        let reopened = TaskBoardStore::at_path(db_path).unwrap();
        assert_eq!(reopened.mark_interrupted_runs().unwrap(), vec!["restart"]);
        assert_eq!(
            reopened.get_task("restart").unwrap().unwrap().status,
            TaskStatus::Interrupted
        );
        assert!(reopened.current_attempt_for_task("restart").unwrap().is_none());
        let closed = reopened
            .get_attempt(&first.attempt.attempt_id)
            .unwrap()
            .unwrap();
        assert_eq!(closed.status, "interrupted");
        assert!(closed.ended_at.is_some());

        reopened.retry_interrupted_task("restart").unwrap().unwrap();
        let second = reopened
            .claim_queued_task("restart", "CODING", "parallel", usize::MAX)
            .unwrap()
            .unwrap();
        assert_eq!(second.attempt.attempt_number, 2);
    }

    #[test]
    fn recovered_result_enters_normal_review_with_owned_attempt() {
        let temp = TempDir::new().unwrap();
        let store = TaskBoardStore::at_path(temp.path().join("board.sqlite")).unwrap();
        store.create_task(&task("recovered", "Recovered")).unwrap();
        store.claim_queued_task("recovered", "WRITER", "parallel", usize::MAX).unwrap();
        store.mark_interrupted_runs().unwrap();

        let recovered = store
            .submit_interrupted_result("recovered", "The document was written.")
            .unwrap()
            .unwrap();
        assert_eq!(recovered.status, TaskStatus::PendingAgentReview);
        assert_eq!(
            recovered.agent_summary.as_deref(),
            Some("The document was written.")
        );
        let attempt = store.current_attempt_for_task("recovered").unwrap().unwrap();
        assert_eq!(attempt.route_kind, "recovered_result");
        assert_eq!(attempt.status, "pending_review");
    }

    #[test]
    fn watchdog_ignores_every_non_inference_substate() {
        let temp = TempDir::new().unwrap();
        let store = TaskBoardStore::at_path(temp.path().join("board.sqlite")).unwrap();
        store.create_task(&task("watch", "Watch")).unwrap();
        let attempt = store.claim_queued_task("watch", "CODING", "local_shared", usize::MAX).unwrap().unwrap();
        for substate in [
            RuntimeSubstate::Starting,
            RuntimeSubstate::RunningTool,
            RuntimeSubstate::AwaitingPermission,
            RuntimeSubstate::AwaitingPlanDecision,
            RuntimeSubstate::RetryBackoff,
            RuntimeSubstate::SubmittingResult,
            RuntimeSubstate::Cancelling,
            RuntimeSubstate::Finished,
        ] {
            store
                .set_runtime_substate(&attempt.attempt.attempt_id, substate)
                .unwrap();
            assert!(store
                .watchdog_interrupt_if_missing(
                    &attempt.attempt.attempt_id,
                    false,
                    "2099-07-15T12:00:00-04:00",
                    120,
                )
                .unwrap()
                .is_none());
        }
        assert_eq!(store.get_task("watch").unwrap().unwrap().status, TaskStatus::Active);
    }

    #[test]
    fn watchdog_never_touches_matching_request_and_is_idempotent_when_missing() {
        let temp = TempDir::new().unwrap();
        let store = TaskBoardStore::at_path(temp.path().join("board.sqlite")).unwrap();
        store.create_task(&task("watch", "Watch")).unwrap();
        let attempt = store.claim_queued_task("watch", "CODING", "local_shared", usize::MAX).unwrap().unwrap();
        store
            .set_runtime_substate(
                &attempt.attempt.attempt_id,
                RuntimeSubstate::StartingInference,
            )
            .unwrap();
        assert!(store
            .watchdog_interrupt_if_missing(
                &attempt.attempt.attempt_id,
                true,
                "2099-07-15T12:00:00-04:00",
                120,
            )
            .unwrap()
            .is_none());
        assert_eq!(store.get_task("watch").unwrap().unwrap().status, TaskStatus::Active);

        let diagnostic = store
            .watchdog_interrupt_if_missing(
                &attempt.attempt.attempt_id,
                false,
                "2099-07-15T12:00:00-04:00",
                120,
            )
            .unwrap()
            .unwrap();
        assert_eq!(diagnostic.task_id, "watch");
        assert_eq!(store.get_task("watch").unwrap().unwrap().status, TaskStatus::Interrupted);
        assert!(store
            .watchdog_interrupt_if_missing(
                &attempt.attempt.attempt_id,
                false,
                "2099-07-15T12:05:00-04:00",
                120,
            )
            .unwrap()
            .is_none());
    }

    #[test]
    fn real_stream_progress_is_persisted_through_throttle() {
        let temp = TempDir::new().unwrap();
        let paths = paths(&temp);
        let store = TaskBoardStore::open(&paths).unwrap();
        store.create_task(&task("stream", "Stream")).unwrap();
        let attempt = store.claim_queued_task("stream", "CODING", "local_shared", usize::MAX).unwrap().unwrap();
        store
            .register_attempt_request(&attempt.attempt.attempt_id, "request-stream")
            .unwrap();
        record_stream_progress(&paths, "request-stream");
        assert!(store
            .get_attempt(&attempt.attempt.attempt_id)
            .unwrap()
            .unwrap()
            .last_token_at
            .is_some());
        clear_stream_progress("request-stream");
    }
}
