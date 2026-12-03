//! Runtime Logs index.
//!
//! Execution/provenance JSONL logs are ingested into an incremental SQLite
//! index (`logs/index/runtime-logs.db`). Ingestion is resumable per file
//! (byte-offset tail reads), runs automatically before every query, and never
//! mutates the source logs. Session scoping uses the `sessionId` stamp written
//! by `execution_stream` (LOGS-SESSION-001); for log lines that predate the
//! stamp, correlation ids scraped from the saved session file are used as a
//! legacy fallback. Categories and activity grouping are derived from the
//! typed event names the app itself writes — no substring guessing.

use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
};
use rusqlite::{params, params_from_iter, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File},
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};
use tauri::State;

const SCHEMA_VERSION: &str = "4";
const PREVIEW_CAP_CHARS: usize = 512;
const DETAIL_CAP_CHARS: usize = 4096;
/// Upper bound on rows returned by the related-events query.
const RELATED_EVENT_CAP: usize = 500;
const WARNING_RESPONSE_CAP: usize = 100;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LogsQuery {
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub request_id: Option<String>,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub tool_call_id: Option<String>,
    #[serde(default)]
    pub candidate_id: Option<String>,
    #[serde(default)]
    pub permission_decision_id: Option<String>,
    #[serde(default)]
    pub provenance_id: Option<String>,
    #[serde(default)]
    pub event_type: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub cause: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub log_file: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogsRelatedQuery {
    pub event_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogSourceRef {
    pub log_file_ref: String,
    pub line_number: u64,
    pub byte_offset: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogCorrelationIds {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_decision_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogEventRecord {
    pub event_id: String,
    pub event_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sequence: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_decision_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
    pub summary: String,
    pub raw_preview: String,
    pub log_ref: LogSourceRef,
    pub has_detail: bool,
    pub redaction_state: String,
    pub correlation_ids: LogCorrelationIds,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    safe_detail: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogIndexWarning {
    pub warning_id: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_file_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_number: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogsRebuildReport {
    pub index_path: String,
    pub indexed_records: usize,
    pub source_files: Vec<String>,
    pub warning_count: usize,
    pub warnings: Vec<LogIndexWarning>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogsQueryResult {
    pub events: Vec<LogEventRecord>,
    pub warnings: Vec<LogIndexWarning>,
    pub stale: bool,
    pub index_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogsFacetResult {
    pub categories: Vec<String>,
    pub event_types: Vec<String>,
    pub statuses: Vec<String>,
    pub causes: Vec<String>,
    pub log_files: Vec<String>,
    pub warnings: Vec<LogIndexWarning>,
    pub index_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogEventDetail {
    pub event: LogEventRecord,
    pub safe_event_fields: Value,
    pub payload_preview: String,
    pub provenance: Value,
    pub correlation_ids: LogCorrelationIds,
    pub source_log_ref: LogSourceRef,
    pub redaction_state: String,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogsFileList {
    pub days: Vec<String>,
    pub files: Vec<String>,
    pub index_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LogsActivityQuery {
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub log_file: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "camelCase")]
pub enum RuntimeActivityKind {
    ToolExecution,
    PermissionDecision,
    Error,
    ModelRun,
    FinalAnswer,
    RequestFinalization,
    RawEvent,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceCoverage {
    pub complete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub through: Option<String>,
    pub event_count: usize,
    pub truncated: bool,
    #[serde(default)]
    pub missing_sources: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeRelatedAttempt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    pub relationship: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeNavigationTarget {
    pub kind: String,
    pub target: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeRawEventRef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_number: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub byte_offset: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeActivityItem {
    pub id: String,
    pub kind: RuntimeActivityKind,
    pub category: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    pub title: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_severity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention_state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known_cause: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consequence: Option<String>,
    #[serde(default)]
    pub related_attempts: Vec<RuntimeRelatedAttempt>,
    #[serde(default)]
    pub navigation_targets: Vec<RuntimeNavigationTarget>,
    #[serde(default)]
    pub technical_evidence: Vec<RuntimeRawEventRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_value: Option<String>,
    pub raw_event_refs: Vec<RuntimeRawEventRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionTaskSummary {
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_result: Option<String>,
    #[serde(default)]
    pub unresolved_incidents: Vec<String>,
    #[serde(default)]
    pub recovered_incidents: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_summary: Option<Value>,
    pub attention_state: String,
    #[serde(default)]
    pub current_attention: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_turn_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_event_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_through: Option<String>,
    pub coverage: EvidenceCoverage,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogsActivityFacets {
    pub categories: Vec<String>,
    pub statuses: Vec<String>,
    pub kinds: Vec<RuntimeActivityKind>,
    #[serde(default)]
    pub category_counts: HashMap<String, usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogsActivityResponse {
    pub items: Vec<RuntimeActivityItem>,
    pub count: usize,
    pub limit: usize,
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub facets: LogsActivityFacets,
    pub warnings: Vec<LogIndexWarning>,
    pub index_path: String,
    pub coverage: EvidenceCoverage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<SessionTaskSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeActivityDetail {
    pub activity: RuntimeActivityItem,
    pub what_happened: String,
    pub where_it_happened: Vec<String>,
    pub timeline_summary: Vec<String>,
    pub technical_details: Vec<String>,
    pub raw_events: Vec<LogEventDetail>,
}

#[tauri::command]
pub async fn logs_list_files(paths: State<'_, CodeDwellerPaths>) -> CommandResult<LogsFileList> {
    let paths = paths.inner().clone();
    tauri::async_runtime::spawn_blocking(move || list_log_files_for_paths(&paths))
        .await
        .map_err(|error| {
            CommandError::LogsFailed(format!("list log files worker failed: {error}"))
        })?
}

#[tauri::command]
pub async fn logs_rebuild_index(
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<LogsRebuildReport> {
    let paths = paths.inner().clone();
    tauri::async_runtime::spawn_blocking(move || rebuild_logs_index_for_paths(&paths))
        .await
        .map_err(|error| {
            CommandError::LogsFailed(format!("rebuild logs index worker failed: {error}"))
        })?
}

#[tauri::command]
pub async fn logs_query_events(
    paths: State<'_, CodeDwellerPaths>,
    query: LogsQuery,
) -> CommandResult<LogsQueryResult> {
    let paths = paths.inner().clone();
    tauri::async_runtime::spawn_blocking(move || query_logs_index_for_paths(&paths, query))
        .await
        .map_err(|error| CommandError::LogsFailed(format!("query logs worker failed: {error}")))?
}

#[tauri::command]
pub async fn logs_list_facets(
    paths: State<'_, CodeDwellerPaths>,
    query: LogsQuery,
) -> CommandResult<LogsFacetResult> {
    let paths = paths.inner().clone();
    tauri::async_runtime::spawn_blocking(move || list_log_facets_for_paths(&paths, query))
        .await
        .map_err(|error| {
            CommandError::LogsFailed(format!("list log facets worker failed: {error}"))
        })?
}

#[tauri::command]
pub async fn logs_get_event_detail(
    paths: State<'_, CodeDwellerPaths>,
    event_id: String,
) -> CommandResult<Option<LogEventDetail>> {
    let paths = paths.inner().clone();
    tauri::async_runtime::spawn_blocking(move || get_log_event_detail_for_paths(&paths, &event_id))
        .await
        .map_err(|error| {
            CommandError::LogsFailed(format!("load log detail worker failed: {error}"))
        })?
}

#[tauri::command]
pub async fn logs_query_related(
    paths: State<'_, CodeDwellerPaths>,
    query: LogsRelatedQuery,
) -> CommandResult<LogsQueryResult> {
    let paths = paths.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        query_related_logs_for_paths(&paths, &query.event_id)
    })
    .await
    .map_err(|error| {
        CommandError::LogsFailed(format!("query related logs worker failed: {error}"))
    })?
}

#[tauri::command]
pub async fn logs_list_session_activity(
    paths: State<'_, CodeDwellerPaths>,
    query: LogsActivityQuery,
) -> CommandResult<LogsActivityResponse> {
    let paths = paths.inner().clone();
    tauri::async_runtime::spawn_blocking(move || list_session_activity_for_paths(&paths, query))
        .await
        .map_err(|error| {
            CommandError::LogsFailed(format!("list activity worker failed: {error}"))
        })?
}

#[tauri::command]
pub async fn logs_get_activity_detail(
    paths: State<'_, CodeDwellerPaths>,
    activity_id: String,
) -> CommandResult<Option<RuntimeActivityDetail>> {
    let paths = paths.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        get_activity_detail_for_paths(&paths, &activity_id)
    })
    .await
    .map_err(|error| {
        CommandError::LogsFailed(format!("load activity detail worker failed: {error}"))
    })?
}

// ---------------------------------------------------------------------------
// SQLite store
// ---------------------------------------------------------------------------

const SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS files(
  log_file TEXT PRIMARY KEY,
  byte_offset INTEGER NOT NULL,
  line_number INTEGER NOT NULL,
  file_size INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS events(
  event_id TEXT PRIMARY KEY,
  event_type TEXT NOT NULL,
  category TEXT NOT NULL,
  severity TEXT NOT NULL,
  session_id TEXT,
  request_id TEXT,
  run_id TEXT,
  tool_call_id TEXT,
  candidate_id TEXT,
  permission_id TEXT,
  provenance_id TEXT,
  status TEXT,
  cause TEXT,
  timestamp TEXT,
  timestamp_sort TEXT,
  seq INTEGER,
  summary TEXT NOT NULL,
  raw_preview TEXT NOT NULL,
  log_file TEXT NOT NULL,
  line_number INTEGER NOT NULL,
  byte_offset INTEGER NOT NULL,
  record TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_events_session ON events(session_id);
CREATE INDEX IF NOT EXISTS idx_events_category ON events(category);
CREATE INDEX IF NOT EXISTS idx_events_tool_call ON events(tool_call_id);
CREATE INDEX IF NOT EXISTS idx_events_request ON events(request_id);
CREATE INDEX IF NOT EXISTS idx_events_type ON events(event_type);
CREATE INDEX IF NOT EXISTS idx_events_file ON events(log_file, line_number);
CREATE TABLE IF NOT EXISTS warnings(
  warning_id TEXT PRIMARY KEY,
  message TEXT NOT NULL,
  log_file TEXT,
  line_number INTEGER
);
CREATE TABLE IF NOT EXISTS session_corr(
  session_id TEXT NOT NULL,
  corr_id TEXT NOT NULL,
  PRIMARY KEY(session_id, corr_id)
);
CREATE TABLE IF NOT EXISTS session_files(
  session_id TEXT PRIMARY KEY,
  file_size INTEGER NOT NULL,
  mtime_ms INTEGER NOT NULL
);
";

fn db_path(paths: &CodeDwellerPaths) -> PathBuf {
    paths.logs.join("index").join("runtime-logs.db")
}

fn db_error(context: &'static str) -> impl Fn(rusqlite::Error) -> CommandError {
    move |error| CommandError::LogsFailed(format!("{context}: {error}"))
}

/// Serializes ingest so two concurrent queries cannot tail-read the same file
/// into the index twice.
fn ingest_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// Only cold opens and upgrades need a schema writer. In particular, a query
/// must not execute CREATE statements (or attempt an upgrade) while another
/// query is indexing or reading the same large database.
fn schema_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn open_db(paths: &CodeDwellerPaths) -> CommandResult<Connection> {
    let path = db_path(paths);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| CommandError::LogsFailed(format!("create logs index dir: {error}")))?;
    }
    let mut conn = Connection::open(&path).map_err(db_error("open logs index"))?;
    conn.busy_timeout(std::time::Duration::from_millis(5000))
        .map_err(db_error("logs index busy timeout"))?;
    conn.pragma_update(None, "synchronous", "NORMAL")
        .map_err(db_error("logs index synchronous"))?;
    // user_version is SQLite's cheap per-database migration marker. Existing
    // v3/v4 databases predate it and have user_version=0; initialize those once.
    let user_version: i64 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(db_error("read logs index migration marker"))?;
    if user_version == 4 {
        return Ok(conn);
    }
    let _guard = schema_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // Recheck after the gate: another concurrent request may have migrated it.
    let user_version: i64 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(db_error("read logs index migration marker"))?;
    if user_version == 4 {
        return Ok(conn);
    }
    if user_version != 0 {
        return Err(CommandError::LogsFailed(format!(
            "unsupported logs index migration marker: {user_version}"
        )));
    }
    let journal_mode: String = conn
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .map_err(db_error("read logs index journal mode"))?;
    if !journal_mode.eq_ignore_ascii_case("wal") {
        let _: String = conn
            .pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))
            .map_err(db_error("logs index WAL"))?;
    }

    // BEGIN IMMEDIATE serializes migration with any other process that opens
    // the database. Schema, version and marker commit together, so a crash or
    // competing UI request cannot leave a half-upgraded index.
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_error("begin logs index migration"))?;
    let has_meta: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='meta')",
            [],
            |row| row.get(0),
        )
        .map_err(db_error("inspect logs index metadata"))?;
    let version: Option<String> = if has_meta {
        tx.query_row(
            "SELECT value FROM meta WHERE key = 'schema_version'",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_error("read logs index version"))?
    } else {
        None
    };
    if !matches!(version.as_deref(), None | Some("3") | Some("4")) {
        return Err(CommandError::LogsFailed(format!(
            "unsupported logs index schema version: {}",
            version.unwrap_or_default()
        )));
    }
    tx.execute_batch(SCHEMA_SQL)
        .map_err(db_error("create logs index schema"))?;
    let has_timestamp_sort = {
        let mut statement = tx
            .prepare("PRAGMA table_info(events)")
            .map_err(db_error("inspect logs index schema"))?;
        let names = statement
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(db_error("inspect logs index columns"))?;
        let mut found = false;
        for name in names {
            if name.map_err(db_error("read logs index column"))? == "timestamp_sort" {
                found = true;
                break;
            }
        }
        found
    };
    if !has_timestamp_sort {
        tx.execute_batch("ALTER TABLE events ADD COLUMN timestamp_sort TEXT")
            .map_err(db_error("add logs instant sort column"))?;
    }
    // Existing v3 rows and all file byte offsets are retained. Historical rows
    // with NULL timestamp_sort are sorted by UTC at query time; a bulk backfill
    // would rewrite the entire 1.43 GB index and stall the application.
    tx.execute(
        "INSERT OR REPLACE INTO meta(key, value) VALUES('schema_version', ?1)",
        params![SCHEMA_VERSION],
    )
    .map_err(db_error("write logs index version"))?;
    tx.pragma_update(None, "user_version", 4)
        .map_err(db_error("write logs index migration marker"))?;
    tx.commit()
        .map_err(db_error("commit logs index migration"))?;
    Ok(conn)
}

/// Bring the index up to date with the source logs. Incremental: files are
/// resumed from their last ingested byte offset; shrunk/rotated files are
/// re-ingested from scratch; `force` re-ingests everything.
fn refresh_index(
    conn: &mut Connection,
    paths: &CodeDwellerPaths,
    force: bool,
) -> CommandResult<()> {
    let _guard = ingest_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let disk_files = source_log_files(paths)?;
    let mut known: HashMap<String, (u64, u64, u64)> = HashMap::new();
    {
        let mut statement = conn
            .prepare("SELECT log_file, byte_offset, line_number, file_size FROM files")
            .map_err(db_error("read indexed files"))?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    (
                        row.get::<_, i64>(1)? as u64,
                        row.get::<_, i64>(2)? as u64,
                        row.get::<_, i64>(3)? as u64,
                    ),
                ))
            })
            .map_err(db_error("read indexed files"))?;
        for row in rows {
            let (file, state) = row.map_err(db_error("read indexed files"))?;
            known.insert(file, state);
        }
    }

    for path in &disk_files {
        let file_ref = log_file_ref(paths, path)?;
        let file_size = fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
        let state = known.remove(&file_ref);
        let (resume_offset, resume_line, reset) = match state {
            None => (0, 0, false),
            Some(_) if force => (0, 0, true),
            Some((offset, line, size)) => {
                if file_size < size || file_size < offset {
                    (0, 0, true)
                } else if file_size > offset {
                    (offset, line, false)
                } else {
                    continue;
                }
            }
        };
        if reset {
            forget_file(conn, &file_ref)?;
        }
        let (new_offset, new_line) =
            ingest_file_from(conn, path, &file_ref, resume_offset, resume_line)?;
        conn.execute(
            "INSERT OR REPLACE INTO files(log_file, byte_offset, line_number, file_size)
             VALUES(?1, ?2, ?3, ?4)",
            params![
                file_ref,
                new_offset as i64,
                new_line as i64,
                file_size as i64
            ],
        )
        .map_err(db_error("record ingested file"))?;
    }

    for stale_file in known.keys() {
        forget_file(conn, stale_file)?;
        conn.execute("DELETE FROM files WHERE log_file = ?1", params![stale_file])
            .map_err(db_error("drop removed log file"))?;
    }
    Ok(())
}

fn forget_file(conn: &Connection, file_ref: &str) -> CommandResult<()> {
    conn.execute("DELETE FROM events WHERE log_file = ?1", params![file_ref])
        .map_err(db_error("drop file events"))?;
    conn.execute(
        "DELETE FROM warnings WHERE log_file = ?1",
        params![file_ref],
    )
    .map_err(db_error("drop file warnings"))?;
    Ok(())
}

fn ingest_file_from(
    conn: &mut Connection,
    path: &Path,
    file_ref: &str,
    start_offset: u64,
    start_line: u64,
) -> CommandResult<(u64, u64)> {
    let mut handle = File::open(path)
        .map_err(|error| CommandError::LogsFailed(format!("open log file: {error}")))?;
    handle
        .seek(SeekFrom::Start(start_offset))
        .map_err(|error| CommandError::LogsFailed(format!("seek log file: {error}")))?;
    let mut reader = BufReader::new(handle);
    let tx = conn
        .transaction()
        .map_err(db_error("begin ingest transaction"))?;
    let mut line = String::new();
    let mut line_number = start_line;
    let mut byte_offset = start_offset;
    loop {
        line.clear();
        let read = reader
            .read_line(&mut line)
            .map_err(|error| CommandError::LogsFailed(format!("read log line: {error}")))?;
        if read == 0 {
            break;
        }
        if !line.ends_with('\n') {
            // Partial trailing line: the writer is mid-append. Leave the offset
            // before it so the next refresh re-reads the completed line.
            break;
        }
        line_number += 1;
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            match serde_json::from_str::<Value>(trimmed) {
                Ok(value) => {
                    if is_indexable_log_value(&value) {
                        let record = record_from_value(
                            value,
                            LogSourceRef {
                                log_file_ref: file_ref.to_string(),
                                line_number,
                                byte_offset,
                            },
                        );
                        insert_event(&tx, &record)?;
                    }
                }
                Err(error) => {
                    // Execution logs written before the JSONL migration use:
                    // [timestamp] [event] [component] {payload}
                    // They are an intentionally unsupported legacy format, not
                    // corrupt JSONL, so exclude them without polluting index
                    // health warnings shown by the Runtime Logs UI.
                    if !is_legacy_execution_log_line(trimmed) {
                        tx.execute(
                            "INSERT OR REPLACE INTO warnings(warning_id, message, log_file, line_number)
                             VALUES(?1, ?2, ?3, ?4)",
                            params![
                                format!("logs-warning-{file_ref}-{line_number}"),
                                format!("malformed JSONL line skipped: {error}"),
                                file_ref,
                                line_number as i64
                            ],
                        )
                        .map_err(db_error("record ingest warning"))?;
                    }
                }
            }
        }
        byte_offset += read as u64;
    }
    tx.commit().map_err(db_error("commit ingest transaction"))?;
    Ok((byte_offset, line_number))
}

fn is_legacy_execution_log_line(line: &str) -> bool {
    let Some(after_timestamp) = line.strip_prefix('[').and_then(|line| line.split_once("] [")) else {
        return false;
    };
    let Some(after_event) = after_timestamp.1.split_once("] [") else {
        return false;
    };
    let Some(after_component) = after_event.1.split_once("] ") else {
        return false;
    };

    !after_timestamp.0.is_empty()
        && !after_event.0.is_empty()
        && !after_component.0.is_empty()
        && after_component.1.trim_start().starts_with('{')
}

fn insert_event(tx: &rusqlite::Transaction<'_>, record: &LogEventRecord) -> CommandResult<()> {
    let category = storage_category(&record.event_type);
    let severity = storage_severity(
        &record.event_type,
        record.status.as_deref(),
        record.cause.as_deref(),
    );
    let serialized = serde_json::to_string(record)
        .map_err(|error| CommandError::SerializationFailed(error.to_string()))?;
    tx.execute(
        "INSERT OR REPLACE INTO events(
            event_id, event_type, category, severity, session_id, request_id, run_id,
            tool_call_id, candidate_id, permission_id, provenance_id, status, cause,
            timestamp, timestamp_sort, seq, summary, raw_preview, log_file, line_number, byte_offset, record
         ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22)",
        params![
            record.event_id,
            record.event_type,
            category,
            severity,
            record.session_id,
            record.request_id,
            record.run_id,
            record.tool_call_id,
            record.candidate_id,
            record.permission_decision_id,
            record.provenance_id,
            record.status,
            record.cause,
            record.timestamp,
            timestamp_order_key(record.timestamp.as_deref()),
            record.sequence.map(|value| value as i64),
            record.summary,
            record.raw_preview,
            record.log_ref.log_file_ref,
            record.log_ref.line_number as i64,
            record.log_ref.byte_offset as i64,
            serialized,
        ],
    )
    .map_err(db_error("insert log event"))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Typed category / severity mapping
//
// The app owns every event name it writes, so categories are decided here by
// name — one place, no substring guessing over payload text.
// ---------------------------------------------------------------------------

fn storage_category(event_type: &str) -> &'static str {
    let lower = event_type.to_ascii_lowercase();
    match lower.as_str() {
        "commandran"
        | "codewritten"
        | "malformedtoolcall"
        | "structuredcorrection"
        | "structuredfailure" => return "tools",
        "assistantfinalized" | "runtimenormalized" => return "model_reasoning",
        "erroroccurred" | "securitytamperdetected" | "securityrecovery" | "transactionrecoveryincident" | "workspacerecoverydeferred" => return "errors",
        "chatplaintextsecretapproved" | "chatsecretvaulted" => return "permissions",
        _ => {}
    }
    if lower.starts_with("tool") || lower.starts_with("browser") || lower.starts_with("console") {
        "tools"
    } else if lower.starts_with("permission") {
        "permissions"
    } else if lower.starts_with("model")
        || lower.starts_with("inference")
        || lower.starts_with("compact")
        || lower.starts_with("synthesis")
        || lower.starts_with("segmentanchor")
        || lower.starts_with("finalsynthesis")
    {
        "model_reasoning"
    } else if lower == "rundelegated"
        || lower.starts_with("plan")
        || lower.starts_with("benchmark")
        || lower.starts_with("autonomous")
    {
        // Delegated runs and Code Mode plans. Matched exactly rather than by a
        // "run" prefix, which would swallow runtime events like
        // runStatusChanged. The board/queue/intake/review prefixes went with
        // the events that carried them.
        "planner"
    } else {
        "runtime"
    }
}

fn storage_severity(event_type: &str, status: Option<&str>, cause: Option<&str>) -> &'static str {
    let lower = event_type.to_ascii_lowercase();
    // Runs and assistant finalization can temporarily report "blocked" while
    // the request continues. Only an explicit failure cause makes that state
    // an error; a later terminal failure is classified independently.
    if matches!(lower.as_str(), "runstatuschanged" | "assistantfinalized")
        && status.is_some_and(|value| value.eq_ignore_ascii_case("blocked"))
    {
        return if has_severity_word(
            cause.unwrap_or_default(),
            &[
                "fail", "failed", "failure", "error", "panic", "timeout", "timedout", "denied",
            ],
        ) {
            "error"
        } else {
            "info"
        };
    }
    if lower.ends_with("failed")
        || lower.ends_with("error")
        || lower.ends_with("rejected")
        || lower.ends_with("timedout")
        || lower.ends_with("denied")
        || lower == "securitytamperdetected"
        || lower == "erroroccurred"
        || lower == "taskfailed"
        || lower == "planparseerror"
        || lower == "malformedtoolcall"
        || lower == "transactionrecoveryincident"
    {
        return "error";
    }
    let failure_terms = ["fail", "failed", "failure", "error", "panic", "timeout", "timedout", "denied", "blocked"];
    let warning_terms = ["warn", "warning", "pending", "requested"];
    let status = status.unwrap_or_default();
    if has_severity_word(status, &failure_terms) {
        "error"
    } else if has_severity_word(status, &warning_terms) {
        "warning"
    } else if has_severity_word(status, &["success", "succeeded", "completed", "recovered", "approved", "allowed"]) {
        // An explicit successful outcome wins over historical failure words in
        // a diagnostic cause (e.g. "error_recovered").
        "info"
    } else if has_severity_word(cause.unwrap_or_default(), &failure_terms) {
        "error"
    } else if has_severity_word(cause.unwrap_or_default(), &warning_terms) {
        "warning"
    } else {
        "info"
    }
}

fn has_severity_word(value: &str, words: &[&str]) -> bool {
    let mut current = String::new();
    let mut previous: Option<char> = None;
    let mut chars = value.chars().peekable();
    while let Some(character) = chars.next() {
        let boundary = !character.is_ascii_alphanumeric()
            || (character.is_ascii_uppercase()
                && !current.is_empty()
                && (previous.is_some_and(|last| last.is_ascii_lowercase() || last.is_ascii_digit())
                    || (previous.is_some_and(|last| last.is_ascii_uppercase())
                        && chars.peek().is_some_and(|next| next.is_ascii_lowercase()))));
        if boundary {
            if words.iter().any(|word| current.eq_ignore_ascii_case(word)) {
                return true;
            }
            current.clear();
        }
        if character.is_ascii_alphanumeric() {
            current.push(character);
        }
        previous = Some(character);
    }
    words.iter().any(|word| current.eq_ignore_ascii_case(word))
}

/// Translate a UI category filter into a SQL predicate over the typed columns.
fn category_predicate(category: &str) -> Option<&'static str> {
    match category {
        "tools" | "tool_calls" => Some("category = 'tools'"),
        "permissions" => Some("category = 'permissions'"),
        "errors" => Some("severity = 'error'"),
        "model_reasoning" | "model_inference" => Some("category = 'model_reasoning'"),
        "planner" => Some("category = 'planner'"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Query building
// ---------------------------------------------------------------------------

#[derive(Default, Clone)]
struct SqlFilter {
    clauses: Vec<String>,
    params: Vec<String>,
}

impl SqlFilter {
    fn push(&mut self, clause: &str, param: String) {
        self.clauses.push(clause.to_string());
        self.params.push(param);
    }

    fn push_static(&mut self, clause: &'static str) {
        self.clauses.push(clause.to_string());
    }

    fn where_sql(&self) -> String {
        if self.clauses.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", self.clauses.join(" AND "))
        }
    }
}

fn push_optional(filter: &mut SqlFilter, column: &str, value: &Option<String>) {
    if let Some(value) = value.as_ref().filter(|value| !value.trim().is_empty()) {
        filter.push(&format!("{column} = ?"), value.clone());
    }
}

fn escape_like(needle: &str) -> String {
    needle
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

fn push_text_search(filter: &mut SqlFilter, text: &Option<String>, include_event_type: bool) {
    if let Some(text) = text.as_ref().filter(|value| !value.trim().is_empty()) {
        let needle = format!("%{}%", escape_like(text.trim()));
        if include_event_type {
            filter.clauses.push(
                "(summary LIKE ? ESCAPE '\\' OR raw_preview LIKE ? ESCAPE '\\' OR event_type LIKE ? ESCAPE '\\')"
                    .to_string(),
            );
            filter.params.push(needle.clone());
            filter.params.push(needle.clone());
            filter.params.push(needle);
        } else {
            filter
                .clauses
                .push("(summary LIKE ? ESCAPE '\\' OR raw_preview LIKE ? ESCAPE '\\')".to_string());
            filter.params.push(needle.clone());
            filter.params.push(needle);
        }
    }
}

/// Session scoping: stamped `sessionId` first, correlation-id fallback for log
/// lines that predate the stamp. Returns whether any legacy ids were found so
/// callers can explain empty results for unlinkable sessions.
fn push_session_filter(
    filter: &mut SqlFilter,
    conn: &Connection,
    paths: &CodeDwellerPaths,
    session_id: &Option<String>,
) -> CommandResult<bool> {
    let Some(session_id) = session_id.as_ref().filter(|value| !value.trim().is_empty()) else {
        return Ok(true);
    };
    let corr_ids = session_correlation_ids(conn, paths, session_id)?;
    if corr_ids.is_empty() {
        filter.push("session_id = ?", session_id.clone());
        let has_stamped: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM events WHERE session_id = ?1)",
                params![session_id],
                |row| row.get(0),
            )
            .map_err(db_error("check stamped session events"))?;
        return Ok(has_stamped);
    }
    let placeholders = corr_ids.iter().map(|_| "?").collect::<Vec<_>>().join(",");
    filter.clauses.push(format!(
        "(session_id = ? OR request_id IN ({placeholders}) OR run_id IN ({placeholders}) OR tool_call_id IN ({placeholders}))"
    ));
    filter.params.push(session_id.clone());
    for _ in 0..3 {
        filter.params.extend(corr_ids.iter().cloned());
    }
    Ok(true)
}

/// RFC3339 offsets and fractional precision vary between producers. Converting
/// to fixed-width UTC preserves true chronological order in both SQL and Rust.
fn timestamp_order_key(timestamp: Option<&str>) -> Option<String> {
    chrono::DateTime::parse_from_rfc3339(timestamp?)
        .ok()
        .map(|instant| {
            instant
                .with_timezone(&chrono::Utc)
                .to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)
        })
}

fn compare_timestamps(left: Option<&str>, right: Option<&str>) -> std::cmp::Ordering {
    timestamp_order_key(left).cmp(&timestamp_order_key(right))
}

// Rows written before v4 have no timestamp_sort. SQLite normalizes the date
// and time-zone offset, while the original RFC3339 fractional digits preserve
// nanosecond ordering. This avoids a full-table backfill during migration.
const EVENT_ORDER_SQL: &str = " ORDER BY COALESCE(
    timestamp_sort,
    strftime('%Y-%m-%dT%H:%M:%S', timestamp) || '.' ||
    CASE WHEN substr(timestamp, 20, 1) = '.' THEN
      replace(printf('%-9.9s', substr(timestamp, 21,
        max(0, length(timestamp) - 20 -
          CASE WHEN substr(timestamp, -6, 1) IN ('+', '-') THEN 6 ELSE 1 END))), ' ', '0')
    ELSE '000000000' END || 'Z',
    ''), COALESCE(seq, 0), log_file, line_number, event_id";

fn load_records(
    conn: &Connection,
    filter: &SqlFilter,
    limit: Option<usize>,
) -> CommandResult<Vec<LogEventRecord>> {
    let mut sql = format!(
        "SELECT record FROM events{}{}",
        filter.where_sql(),
        EVENT_ORDER_SQL
    );
    if let Some(limit) = limit {
        sql.push_str(&format!(" LIMIT {limit}"));
    }
    let mut statement = conn.prepare(&sql).map_err(db_error("prepare logs query"))?;
    let rows = statement
        .query_map(params_from_iter(filter.params.iter()), |row| {
            row.get::<_, String>(0)
        })
        .map_err(db_error("run logs query"))?;
    let mut records = Vec::new();
    for row in rows {
        let serialized = row.map_err(db_error("read logs row"))?;
        let record = serde_json::from_str::<LogEventRecord>(&serialized)
            .map_err(|error| CommandError::SerializationFailed(error.to_string()))?;
        records.push(record);
    }
    Ok(records)
}

fn load_warnings_for_sources(
    conn: &Connection,
    sources: Option<&HashSet<String>>,
) -> CommandResult<Vec<LogIndexWarning>> {
    let mut source_refs = sources
        .map(|refs| refs.iter().cloned().collect::<Vec<_>>())
        .unwrap_or_default();
    if sources.is_some() && source_refs.is_empty() {
        return Ok(Vec::new());
    }
    source_refs.sort();
    let source_filter = if sources.is_some() {
        format!(
            " WHERE log_file IN ({})",
            vec!["?"; source_refs.len()].join(",")
        )
    } else {
        String::new()
    };
    let mut statement = conn
        .prepare(&format!(
            "SELECT warning_id, message, log_file, line_number FROM warnings{source_filter} ORDER BY log_file, line_number LIMIT {WARNING_RESPONSE_CAP}"
        ))
        .map_err(db_error("prepare warnings query"))?;
    let rows = statement
        .query_map(params_from_iter(source_refs.iter()), |row| {
            Ok(LogIndexWarning {
                warning_id: row.get(0)?,
                message: row.get(1)?,
                log_file_ref: row.get(2)?,
                line_number: row.get::<_, Option<i64>>(3)?.map(|value| value as u64),
            })
        })
        .map_err(db_error("run warnings query"))?;
    let mut warnings = Vec::new();
    for row in rows {
        warnings.push(row.map_err(db_error("read warning row"))?);
    }
    Ok(warnings)
}

fn load_warnings(conn: &Connection) -> CommandResult<Vec<LogIndexWarning>> {
    load_warnings_for_sources(conn, None)
}

fn source_refs_for_filter(conn: &Connection, filter: &SqlFilter) -> CommandResult<HashSet<String>> {
    let sql = format!("SELECT DISTINCT log_file FROM events{}", filter.where_sql());
    let mut statement = conn
        .prepare(&sql)
        .map_err(db_error("prepare session log sources"))?;
    let rows = statement
        .query_map(params_from_iter(filter.params.iter()), |row| row.get::<_, String>(0))
        .map_err(db_error("list session log sources"))?;
    let mut sources = HashSet::new();
    for row in rows {
        sources.insert(row.map_err(db_error("read session log source"))?);
    }
    Ok(sources)
}

// ---------------------------------------------------------------------------
// Public query entry points (used by commands and tests)
// ---------------------------------------------------------------------------

pub fn rebuild_logs_index_for_paths(paths: &CodeDwellerPaths) -> CommandResult<LogsRebuildReport> {
    let mut conn = open_db(paths)?;
    refresh_index(&mut conn, paths, true)?;
    let indexed_records: i64 = conn
        .query_row("SELECT COUNT(*) FROM events", [], |row| row.get(0))
        .map_err(db_error("count indexed events"))?;
    let mut statement = conn
        .prepare("SELECT log_file FROM files ORDER BY log_file")
        .map_err(db_error("list indexed files"))?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(db_error("list indexed files"))?;
    let mut source_files = Vec::new();
    for row in rows {
        source_files.push(row.map_err(db_error("read indexed file row"))?);
    }
    drop(statement);
    let warnings = load_warnings(&conn)?;
    Ok(LogsRebuildReport {
        index_path: db_path(paths).to_string_lossy().to_string(),
        indexed_records: indexed_records as usize,
        source_files,
        warning_count: warnings.len(),
        warnings,
    })
}

pub fn query_logs_index_for_paths(
    paths: &CodeDwellerPaths,
    query: LogsQuery,
) -> CommandResult<LogsQueryResult> {
    validate_log_file_filter(&query.log_file)?;
    let mut conn = open_db(paths)?;
    refresh_index(&mut conn, paths, false)?;

    let mut filter = SqlFilter::default();
    push_session_filter(&mut filter, &conn, paths, &query.session_id)?;
    let selected_session = query
        .session_id
        .as_ref()
        .is_some_and(|value| !value.trim().is_empty());
    // Scope parser warnings using the session's source files before category,
    // text, and event filters narrow the returned rows.
    let warning_sources = if selected_session {
        let mut source_filter = filter.clone();
        if let Some(log_file) = query
            .log_file
            .as_ref()
            .filter(|value| !value.trim().is_empty())
        {
            source_filter.push("log_file = ?", normalize_ref(log_file));
        }
        Some(source_refs_for_filter(&conn, &source_filter)?)
    } else {
        None
    };
    if let Some(category) = query
        .category
        .as_ref()
        .filter(|value| !value.trim().is_empty())
    {
        if let Some(predicate) = category_predicate(category) {
            filter.push_static(predicate);
        }
    }
    push_optional(&mut filter, "request_id", &query.request_id);
    push_optional(&mut filter, "run_id", &query.run_id);
    push_optional(&mut filter, "tool_call_id", &query.tool_call_id);
    push_optional(&mut filter, "candidate_id", &query.candidate_id);
    push_optional(&mut filter, "permission_id", &query.permission_decision_id);
    push_optional(&mut filter, "provenance_id", &query.provenance_id);
    if let Some(event_type) = query
        .event_type
        .as_ref()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
    {
        filter.push("event_type = ? COLLATE NOCASE", event_type.to_string());
    }
    push_optional(&mut filter, "status", &query.status);
    push_optional(&mut filter, "cause", &query.cause);
    if let Some(date) = query.date.as_ref().filter(|value| !value.trim().is_empty()) {
        filter.push(
            "log_file LIKE ? ESCAPE '\\'",
            format!("%{}%", escape_like(date)),
        );
    }
    if let Some(log_file) = query
        .log_file
        .as_ref()
        .filter(|value| !value.trim().is_empty())
    {
        filter.push("log_file = ?", normalize_ref(log_file));
    }
    push_text_search(&mut filter, &query.text, false);

    let events = load_records(&conn, &filter, query.limit)?
        .into_iter()
        .map(row_without_detail)
        .collect::<Vec<_>>();
    let warnings = load_warnings_for_sources(&conn, warning_sources.as_ref())?;
    Ok(LogsQueryResult {
        events,
        warnings,
        stale: false,
        index_path: db_path(paths).to_string_lossy().to_string(),
    })
}

pub fn list_log_facets_for_paths(
    paths: &CodeDwellerPaths,
    query: LogsQuery,
) -> CommandResult<LogsFacetResult> {
    validate_log_file_filter(&query.log_file)?;
    let mut conn = open_db(paths)?;
    refresh_index(&mut conn, paths, false)?;
    let mut filter = SqlFilter::default();
    push_session_filter(&mut filter, &conn, paths, &query.session_id)?;
    if let Some(log_file) = query
        .log_file
        .as_ref()
        .filter(|value| !value.trim().is_empty())
    {
        filter.push("log_file = ?", normalize_ref(log_file));
    }
    let warning_sources = if query
        .session_id
        .as_ref()
        .is_some_and(|value| !value.trim().is_empty())
    {
        Some(source_refs_for_filter(&conn, &filter)?)
    } else {
        None
    };
    let distinct = |column: &str| -> CommandResult<Vec<String>> {
        let sql = format!(
            "SELECT DISTINCT {column} FROM events{} ORDER BY {column}",
            filter.where_sql()
        );
        let mut statement = conn
            .prepare(&sql)
            .map_err(db_error("prepare facet query"))?;
        let rows = statement
            .query_map(params_from_iter(filter.params.iter()), |row| {
                row.get::<_, Option<String>>(0)
            })
            .map_err(db_error("run facet query"))?;
        let mut values = Vec::new();
        for row in rows {
            if let Some(value) = row.map_err(db_error("read facet row"))? {
                if !value.is_empty() {
                    values.push(value);
                }
            }
        }
        Ok(values)
    };
    Ok(LogsFacetResult {
        categories: distinct("category")?,
        event_types: distinct("event_type")?,
        statuses: distinct("status")?,
        causes: distinct("cause")?,
        log_files: distinct("log_file")?,
        warnings: load_warnings_for_sources(&conn, warning_sources.as_ref())?,
        index_path: db_path(paths).to_string_lossy().to_string(),
    })
}

pub fn get_log_event_detail_for_paths(
    paths: &CodeDwellerPaths,
    event_id: &str,
) -> CommandResult<Option<LogEventDetail>> {
    let mut conn = open_db(paths)?;
    refresh_index(&mut conn, paths, false)?;
    Ok(load_record_by_id(&conn, event_id)?.map(detail_from_record))
}

fn load_record_by_id(conn: &Connection, event_id: &str) -> CommandResult<Option<LogEventRecord>> {
    let serialized: Option<String> = conn
        .query_row(
            "SELECT record FROM events WHERE event_id = ?1",
            params![event_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_error("load event detail"))?;
    serialized
        .map(|serialized| {
            serde_json::from_str::<LogEventRecord>(&serialized)
                .map_err(|error| CommandError::SerializationFailed(error.to_string()))
        })
        .transpose()
}

fn detail_from_record(event: LogEventRecord) -> LogEventDetail {
    let payload_preview = event.raw_preview.clone();
    let provenance = event
        .safe_detail
        .get("provenance")
        .cloned()
        .unwrap_or_else(|| json!(null));
    LogEventDetail {
        safe_event_fields: event.safe_detail.clone(),
        payload_preview,
        provenance,
        correlation_ids: event.correlation_ids.clone(),
        source_log_ref: event.log_ref.clone(),
        redaction_state: event.redaction_state.clone(),
        warnings: event.warnings.clone(),
        event,
    }
}

pub fn query_related_logs_for_paths(
    paths: &CodeDwellerPaths,
    event_id: &str,
) -> CommandResult<LogsQueryResult> {
    let mut conn = open_db(paths)?;
    refresh_index(&mut conn, paths, false)?;
    let Some(seed) = load_record_by_id(&conn, event_id)? else {
        return Ok(LogsQueryResult {
            events: Vec::new(),
            warnings: load_warnings(&conn)?,
            stale: false,
            index_path: db_path(paths).to_string_lossy().to_string(),
        });
    };
    let mut filter = SqlFilter::default();
    let mut clauses = Vec::new();
    for (column, value) in [
        ("request_id", &seed.request_id),
        ("run_id", &seed.run_id),
        ("tool_call_id", &seed.tool_call_id),
        ("candidate_id", &seed.candidate_id),
        ("permission_id", &seed.permission_decision_id),
        ("provenance_id", &seed.provenance_id),
    ] {
        if let Some(value) = value.as_ref().filter(|value| !value.trim().is_empty()) {
            clauses.push(format!("{column} = ?"));
            filter.params.push(value.clone());
        }
    }
    if clauses.is_empty() {
        filter.push("event_id = ?", seed.event_id.clone());
    } else {
        filter.clauses.push(format!("({})", clauses.join(" OR ")));
    }
    let events = load_records(&conn, &filter, Some(RELATED_EVENT_CAP))?
        .into_iter()
        .map(row_without_detail)
        .collect::<Vec<_>>();
    Ok(LogsQueryResult {
        events,
        warnings: Vec::new(),
        stale: false,
        index_path: db_path(paths).to_string_lossy().to_string(),
    })
}

fn evidence_coverage(
    events: &[LogEventRecord],
    warnings: &[LogIndexWarning],
    selected_session: bool,
    session_linkable: bool,
) -> EvidenceCoverage {
    let mut timestamps = events
        .iter()
        .filter_map(|event| {
            let original = event.timestamp.as_ref()?;
            Some((timestamp_order_key(Some(original))?, original))
        })
        .collect::<Vec<_>>();
    timestamps.sort_unstable();
    let from = timestamps.first().map(|(_, original)| (*original).clone());
    let through = timestamps.last().map(|(_, original)| (*original).clone());
    // A malformed JSONL line means some evidence could not be parsed; its
    // source file still exists. Only actual linkage gaps go in missing_sources.
    let mut missing_sources = Vec::new();
    if selected_session && !session_linkable {
        missing_sources.push("session-correlation".to_string());
    }
    EvidenceCoverage {
        complete: warnings.is_empty() && missing_sources.is_empty(),
        from,
        through,
        event_count: events.len(),
        truncated: false,
        missing_sources,
    }
}

fn encode_activity_cursor(item: &RuntimeActivityItem) -> String {
    let raw = format!("{}\n{}", item.started_at.as_deref().unwrap_or_default(), item.id);
    let encoded = raw
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    format!("v1:{encoded}")
}

fn decode_activity_cursor(cursor: &str) -> Option<(String, String)> {
    let encoded = cursor.strip_prefix("v1:")?;
    if encoded.len() % 2 != 0 {
        return None;
    }
    let mut bytes = Vec::with_capacity(encoded.len() / 2);
    for index in (0..encoded.len()).step_by(2) {
        bytes.push(u8::from_str_radix(&encoded[index..index + 2], 16).ok()?);
    }
    let raw = String::from_utf8(bytes).ok()?;
    let (timestamp, id) = raw.split_once('\n')?;
    Some((timestamp.to_string(), id.to_string()))
}

fn activity_matches_text(
    item: &RuntimeActivityItem,
    events: &[LogEventRecord],
    text: &str,
) -> bool {
    let needle = text.trim().to_ascii_lowercase();
    if needle.is_empty() {
        return true;
    }
    let direct = [
        Some(item.title.as_str()),
        Some(item.summary.as_str()),
        item.action.as_deref(),
        item.target.as_deref(),
        item.known_cause.as_deref(),
        item.consequence.as_deref(),
        item.primary_value.as_deref(),
    ]
    .into_iter()
    .flatten()
    .any(|value| value.to_ascii_lowercase().contains(&needle));
    if direct {
        return true;
    }
    item.raw_event_refs.iter().any(|reference| {
        let Some(event_id) = reference.event_id.as_deref() else {
            return false;
        };
        events.iter().find(|event| event.event_id == event_id).is_some_and(|event| {
            event.summary.to_ascii_lowercase().contains(&needle)
                || event.raw_preview.to_ascii_lowercase().contains(&needle)
                || event.safe_detail.to_string().to_ascii_lowercase().contains(&needle)
        })
    })
}

fn activity_matches_status(item: &RuntimeActivityItem, status: &str) -> bool {
    let status = status.trim();
    if status.is_empty() {
        return true;
    }
    [
        item.task_outcome.as_deref(),
        item.recovery_outcome.as_deref(),
        item.attention_state.as_deref(),
        item.status.as_deref(),
    ]
    .into_iter()
    .flatten()
    .any(|value| value.eq_ignore_ascii_case(status))
}

fn current_attention_for_session(paths: &CodeDwellerPaths, session_id: &str) -> Vec<Value> {
    crate::sessions::read_session_attention(paths, session_id)
        .unwrap_or_default()
        .into_iter()
        .filter(|record| record.resolved_at.is_none())
        .filter_map(|record| serde_json::to_value(record).ok())
        .collect()
}

fn attention_requires_action(record: &Value) -> bool {
    record
        .get("kind")
        .and_then(Value::as_str)
        .is_some_and(|kind| matches!(kind, "workWaiting" | "workFailed" | "permissionRequired"))
}

fn validation_summary_for_session(paths: &CodeDwellerPaths, session_id: &str) -> Option<Value> {
    let mut candidate_roots = Vec::new();
    if let Ok(Some(state)) = crate::sessions::read_session_workspace_state(paths, session_id) {
        if let Some(root) = state
            .workspace_root
            .as_deref()
            .and_then(crate::sessions::canonical_session_root)
        {
            candidate_roots.push(root);
        }
    }
    crate::tool_loop::run_validation_evidence_projection(paths, &candidate_roots, session_id)
        .ok()
        .flatten()
        .and_then(|projection| serde_json::to_value(projection).ok())
}

fn payload_strings(event: &LogEventRecord, key: &str) -> Vec<String> {
    event
        .safe_detail
        .get("payload")
        .and_then(|payload| payload.get(key))
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn build_session_task_summary(
    paths: &CodeDwellerPaths,
    session_id: &str,
    events: &[LogEventRecord],
    coverage: &EvidenceCoverage,
) -> SessionTaskSummary {
    let terminal = events
        .iter()
        .rev()
        .find(|event| event.event_type.eq_ignore_ascii_case("requestFinalized"));
    let current_attention = current_attention_for_session(paths, session_id);
    let current_validation = validation_summary_for_session(paths, session_id);
    let terminal_validation = terminal.and_then(|event| {
        event
            .safe_detail
            .get("payload")
            .and_then(|payload| payload.get("validationSummary"))
            .cloned()
            .filter(|value| !value.is_null())
    });
    let mut unresolved_incidents = terminal
        .map(|event| payload_strings(event, "unresolvedIncidents"))
        .unwrap_or_default();
    for attention_id in current_attention.iter().filter_map(|record| {
        attention_requires_action(record)
            .then(|| record.get("attentionId").and_then(Value::as_str).map(str::to_string))
            .flatten()
    }) {
        if !unresolved_incidents.contains(&attention_id) {
            unresolved_incidents.push(attention_id);
        }
    }
    let mut recovered_incidents = terminal
        .map(|event| payload_strings(event, "recoveredIncidents"))
        .unwrap_or_default();
    for recovered_tool_call in events.iter().filter_map(|event| {
        (repairs_tool_call_id(event).is_some() && event_succeeded(event))
            .then(|| repairs_tool_call_id(event))
            .flatten()
    }) {
        if !recovered_incidents.contains(&recovered_tool_call) {
            recovered_incidents.push(recovered_tool_call);
        }
    }
    let validation_summary = current_validation.or(terminal_validation);
    let validation_requires_attention = validation_summary
        .as_ref()
        .and_then(|summary| summary.get("state"))
        .and_then(Value::as_str)
        .is_some_and(|state| matches!(state, "failed" | "blocked" | "unsettled"));
    if validation_requires_attention && !unresolved_incidents.iter().any(|value| value == "validation") {
        unresolved_incidents.push("validation".to_string());
    }
    let attention_requires_action_now = current_attention.iter().any(attention_requires_action);
    let state = terminal
        .and_then(|event| detail_string(event, &[&["payload", "state"]]))
        .unwrap_or_else(|| "unknown".to_string());
    let terminal_task_result = terminal
        .and_then(|event| detail_string(event, &[&["payload", "taskResult"]]));
    let task_result = if state == "completed"
        && (validation_requires_attention || attention_requires_action_now)
    {
        Some("unknown".to_string())
    } else {
        terminal_task_result
    };
    SessionTaskSummary {
        state,
        reason: terminal
            .and_then(|event| detail_string(event, &[&["payload", "reason"]]))
            .or_else(|| Some("outcome_not_recorded".to_string())),
        task_result,
        unresolved_incidents,
        recovered_incidents,
        validation_summary,
        attention_state: if !attention_requires_action_now && !validation_requires_attention {
            terminal
                .and_then(|event| detail_string(event, &[&["payload", "attentionState"]]))
                .unwrap_or_else(|| "none".to_string())
        } else {
            "needs_attention".to_string()
        },
        current_attention,
        final_turn_id: terminal
            .and_then(|event| detail_string(event, &[&["payload", "finalTurnId"]])),
        terminal_event_id: terminal.map(|event| event.event_id.clone()),
        recorded_from: coverage.from.clone(),
        recorded_through: coverage.through.clone(),
        coverage: coverage.clone(),
    }
}

pub fn list_session_activity_for_paths(
    paths: &CodeDwellerPaths,
    query: LogsActivityQuery,
) -> CommandResult<LogsActivityResponse> {
    validate_log_file_filter(&query.log_file)?;
    let mut conn = open_db(paths)?;
    refresh_index(&mut conn, paths, false)?;

    let mut filter = SqlFilter::default();
    let session_linkable = push_session_filter(&mut filter, &conn, paths, &query.session_id)?;
    if let Some(log_file) = query
        .log_file
        .as_ref()
        .filter(|value| !value.trim().is_empty())
    {
        filter.push("log_file = ?", normalize_ref(log_file));
    }
    // Hydrate the complete known lifecycle first. Readable search/filtering is
    // applied to derived activities so a matching start record never discards
    // its result, duration, or explicitly linked repair.
    let events = load_records(&conn, &filter, None)?;
    let session_id = query
        .session_id
        .as_ref()
        .filter(|value| !value.trim().is_empty())
        .cloned();
    let mut items = derive_activity_items(&events, session_id.clone());
    if let Some(text) = query.text.as_deref().filter(|value| !value.trim().is_empty()) {
        items.retain(|item| activity_matches_text(item, &events, text));
    }
    let facets = activity_facets(&items);
    if let Some(category) = query
        .category
        .as_ref()
        .filter(|value| !value.trim().is_empty())
    {
        items.retain(|item| matches_activity_category(item, category));
    }
    if let Some(status) = query.status.as_deref().filter(|value| !value.trim().is_empty()) {
        items.retain(|item| activity_matches_status(item, status));
    }
    items.sort_by_cached_key(|item| {
        (
            std::cmp::Reverse(timestamp_order_key(item.started_at.as_deref())),
            std::cmp::Reverse(item.id.clone()),
        )
    });
    let count = items.len();
    let limit = query.limit.unwrap_or(50).max(1);
    if let Some((cursor_timestamp, cursor_id)) = query
        .cursor
        .as_deref()
        .and_then(decode_activity_cursor)
    {
        let cursor_key = timestamp_order_key(Some(&cursor_timestamp));
        items.retain(|item| {
            let key = timestamp_order_key(item.started_at.as_deref());
            (key, item.id.as_str()) < (cursor_key.clone(), cursor_id.as_str())
        });
    }
    let mut page_end = limit.min(items.len());
    let mut request_ids = items[..page_end]
        .iter()
        .filter_map(|item| item.request_id.clone())
        .collect::<HashSet<_>>();
    loop {
        let prior_end = page_end;
        for (index, item) in items.iter().enumerate().skip(page_end) {
            if item
                .request_id
                .as_ref()
                .is_some_and(|request_id| request_ids.contains(request_id))
            {
                page_end = index + 1;
            }
        }
        for item in &items[prior_end..page_end] {
            if let Some(request_id) = &item.request_id {
                request_ids.insert(request_id.clone());
            }
        }
        if page_end == prior_end {
            break;
        }
    }
    let has_more = page_end < items.len();
    items.truncate(page_end);
    let next_cursor = has_more.then(|| items.last().map(encode_activity_cursor)).flatten();
    let selected_session = session_id.is_some();
    let source_refs = if selected_session {
        Some(
            events
                .iter()
                .map(|event| event.log_ref.log_file_ref.clone())
                .collect::<HashSet<_>>(),
        )
    } else {
        None
    };
    let mut warnings = load_warnings_for_sources(&conn, source_refs.as_ref())?;
    if count == 0 && !session_linkable {
        warnings.push(LogIndexWarning {
            warning_id: "logs-session-unlinkable".to_string(),
            message: "No log lines are tagged with this session and no correlation ids could be \
                      recovered from the saved session file. Sessions recorded before session \
                      tagging shipped cannot be linked to runtime logs."
                .to_string(),
            log_file_ref: None,
            line_number: None,
        });
    }
    let coverage = evidence_coverage(
        &events,
        &warnings,
        selected_session,
        session_linkable,
    );
    let summary = session_id
        .as_deref()
        .map(|session_id| build_session_task_summary(paths, session_id, &events, &coverage));
    Ok(LogsActivityResponse {
        items,
        count,
        limit,
        has_more,
        next_cursor,
        facets,
        warnings,
        index_path: db_path(paths).to_string_lossy().to_string(),
        coverage,
        summary,
    })
}

pub fn get_activity_detail_for_paths(
    paths: &CodeDwellerPaths,
    activity_id: &str,
) -> CommandResult<Option<RuntimeActivityDetail>> {
    let Some((prefix, anchor_id)) = activity_id.split_once('|') else {
        return Ok(None);
    };
    let mut conn = open_db(paths)?;
    refresh_index(&mut conn, paths, false)?;
    let Some(anchor) = load_record_by_id(&conn, anchor_id)? else {
        return Ok(None);
    };

    let group = match prefix {
        "tool" => {
            if let Some(key) = tool_group_key(&anchor) {
                let request_events = if let Some(request_id) = anchor.request_id.as_ref() {
                    let mut filter = SqlFilter::default();
                    filter.push("request_id = ?", request_id.clone());
                    load_records(&conn, &filter, None)?
                } else {
                    let mut filter = SqlFilter::default();
                    filter.clauses.push(
                        "(tool_call_id = ? OR candidate_id = ? OR candidate_id = ?)".to_string(),
                    );
                    filter.params.push(key.clone());
                    filter.params.push(key.clone());
                    filter.params.push(format!("candidate-{key}"));
                    load_records(&conn, &filter, None)?
                };
                let mut linked_keys = HashSet::from([key]);
                loop {
                    let before = linked_keys.len();
                    for event in &request_events {
                        let event_key = tool_group_key(event);
                        let repairs = repairs_tool_call_id(event);
                        let repaired_by = repaired_by_tool_call_id(event);
                        let links_known = repairs
                            .as_ref()
                            .is_some_and(|value| linked_keys.contains(value))
                            || repaired_by
                                .as_ref()
                                .is_some_and(|value| linked_keys.contains(value))
                            || event_key
                                .as_ref()
                                .is_some_and(|value| linked_keys.contains(value));
                        if links_known {
                            if let Some(value) = event_key {
                                linked_keys.insert(value);
                            }
                            if let Some(value) = repairs {
                                linked_keys.insert(value);
                            }
                            if let Some(value) = repaired_by {
                                linked_keys.insert(value);
                            }
                        }
                    }
                    if linked_keys.len() == before {
                        break;
                    }
                }
                request_events
                    .into_iter()
                    .filter(|event| {
                        storage_category(&event.event_type) == "tools"
                            && (tool_group_key(event)
                                .as_ref()
                                .is_some_and(|value| linked_keys.contains(value))
                                || repairs_tool_call_id(event)
                                    .as_ref()
                                    .is_some_and(|value| linked_keys.contains(value))
                                || repaired_by_tool_call_id(event)
                                    .as_ref()
                                    .is_some_and(|value| linked_keys.contains(value)))
                    })
                    .collect()
            } else {
                vec![anchor.clone()]
            }
        }
        "permission" => {
            if let Some(permission_id) = anchor
                .permission_decision_id
                .as_ref()
                .filter(|value| !value.trim().is_empty())
            {
                let mut filter = SqlFilter::default();
                filter.push("permission_id = ?", permission_id.clone());
                load_records(&conn, &filter, Some(RELATED_EVENT_CAP))?
            } else {
                vec![anchor.clone()]
            }
        }
        _ => vec![anchor.clone()],
    };
    let group = if group.is_empty() {
        vec![anchor.clone()]
    } else {
        group
    };

    let session_id = anchor.session_id.clone();
    let activity = match prefix {
        "tool" => tool_activity_from_events(&group, session_id),
        "permission" => permission_activity_from_events(&group, session_id),
        "final" => single_event_activity(
            &anchor,
            session_id,
            RuntimeActivityKind::FinalAnswer,
            "Overview",
            "Final answer",
        ),
        "request-final" => single_event_activity(
            &anchor,
            session_id,
            RuntimeActivityKind::RequestFinalization,
            "Overview",
            "Request finalized",
        ),
        "model" => single_event_activity(
            &anchor,
            session_id,
            RuntimeActivityKind::ModelRun,
            "Model / Reasoning",
            "Model activity",
        ),
        "error" => single_event_activity(
            &anchor,
            session_id,
            RuntimeActivityKind::Error,
            "Errors",
            "Error",
        ),
        _ => single_event_activity(
            &anchor,
            session_id,
            RuntimeActivityKind::RawEvent,
            "Raw Events",
            &humanize_type(&anchor.event_type),
        ),
    };

    let raw_events = group
        .into_iter()
        .map(detail_from_record)
        .collect::<Vec<_>>();
    Ok(Some(RuntimeActivityDetail {
        what_happened: activity.title.clone(),
        where_it_happened: activity_where_lines(&activity),
        timeline_summary: activity_timeline_lines(&activity, &raw_events),
        technical_details: activity_technical_lines(&activity),
        activity,
        raw_events,
    }))
}

// ---------------------------------------------------------------------------
// Session → correlation-id fallback (legacy logs without a sessionId stamp)
// ---------------------------------------------------------------------------

fn session_correlation_ids(
    conn: &Connection,
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<Vec<String>> {
    if session_id.contains('/') || session_id.contains('\\') || session_id.contains("..") {
        return Err(CommandError::LogsFailed(
            "session_id must be a saved session identifier".to_string(),
        ));
    }
    let path = paths.sessions.join(format!("{session_id}.json"));
    let Ok(metadata) = fs::metadata(&path) else {
        conn.execute(
            "DELETE FROM session_corr WHERE session_id = ?1",
            params![session_id],
        )
        .map_err(db_error("clear session correlation cache"))?;
        conn.execute(
            "DELETE FROM session_files WHERE session_id = ?1",
            params![session_id],
        )
        .map_err(db_error("clear session file cache"))?;
        return Ok(Vec::new());
    };
    let file_size = metadata.len() as i64;
    let mtime_ms = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0);

    let cached: Option<(i64, i64)> = conn
        .query_row(
            "SELECT file_size, mtime_ms FROM session_files WHERE session_id = ?1",
            params![session_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(db_error("read session file cache"))?;
    if cached == Some((file_size, mtime_ms)) {
        let mut statement = conn
            .prepare("SELECT corr_id FROM session_corr WHERE session_id = ?1")
            .map_err(db_error("read session correlation cache"))?;
        let rows = statement
            .query_map(params![session_id], |row| row.get::<_, String>(0))
            .map_err(db_error("read session correlation cache"))?;
        let mut ids = Vec::new();
        for row in rows {
            ids.push(row.map_err(db_error("read session correlation row"))?);
        }
        return Ok(ids);
    }

    let ids = scan_session_correlation_ids(&path)?;
    conn.execute(
        "DELETE FROM session_corr WHERE session_id = ?1",
        params![session_id],
    )
    .map_err(db_error("reset session correlation cache"))?;
    for id in &ids {
        conn.execute(
            "INSERT OR IGNORE INTO session_corr(session_id, corr_id) VALUES(?1, ?2)",
            params![session_id, id],
        )
        .map_err(db_error("write session correlation cache"))?;
    }
    conn.execute(
        "INSERT OR REPLACE INTO session_files(session_id, file_size, mtime_ms) VALUES(?1, ?2, ?3)",
        params![session_id, file_size, mtime_ms],
    )
    .map_err(db_error("write session file cache"))?;
    Ok(ids.into_iter().collect())
}

/// Streaming textual scan for correlation-id keys. Session files can be tens
/// of megabytes, so this never parses the whole JSON document — it reads in
/// chunks with a small carry-over and extracts `"<key>" : "<value>"` pairs.
fn scan_session_correlation_ids(path: &Path) -> CommandResult<HashSet<String>> {
    // Historical runtime-log scans can keep a session file open across
    // multiple 4 MiB reads. They must participate in the same short-lived
    // read/replace gate as normal session loads; otherwise these background
    // readers can make MoveFileExW(REPLACE_EXISTING) fail with Windows error 5.
    crate::sessions::with_session_file_read(path, || scan_session_correlation_ids_open(path))
        .map_err(|error| CommandError::LogsFailed(format!("lock session file scan: {error}")))?
}

fn scan_session_correlation_ids_open(path: &Path) -> CommandResult<HashSet<String>> {
    const CHUNK_BYTES: usize = 4 * 1024 * 1024;
    const CARRY_BYTES: usize = 512;
    let mut handle = File::open(path)
        .map_err(|error| CommandError::LogsFailed(format!("open session file: {error}")))?;
    let mut ids = HashSet::new();
    let mut carry: Vec<u8> = Vec::new();
    let mut buffer = vec![0_u8; CHUNK_BYTES];
    loop {
        let read = handle
            .read(&mut buffer)
            .map_err(|error| CommandError::LogsFailed(format!("read session file: {error}")))?;
        if read == 0 {
            break;
        }
        let mut window = Vec::with_capacity(carry.len() + read);
        window.extend_from_slice(&carry);
        window.extend_from_slice(&buffer[..read]);
        let text = String::from_utf8_lossy(&window);
        scan_correlation_text(&text, &mut ids);
        let keep = window.len().min(CARRY_BYTES);
        carry = window[window.len() - keep..].to_vec();
    }
    Ok(ids)
}

fn scan_correlation_text(text: &str, ids: &mut HashSet<String>) {
    for key in [
        "\"requestId\"",
        "\"runId\"",
        "\"toolCallId\"",
        "\"hostRequestId\"",
    ] {
        let mut cursor = 0;
        while let Some(position) = text[cursor..].find(key) {
            let after_key = cursor + position + key.len();
            cursor = after_key;
            let rest = text[after_key..].trim_start();
            let Some(rest) = rest.strip_prefix(':') else {
                continue;
            };
            let rest = rest.trim_start();
            let Some(rest) = rest.strip_prefix('"') else {
                continue;
            };
            let Some(end) = rest.find('"') else {
                continue;
            };
            let value = &rest[..end];
            if !value.is_empty() && value.len() <= 128 && !value.contains('\\') {
                ids.insert(value.to_string());
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Activity derivation (typed)
// ---------------------------------------------------------------------------

fn tool_group_key(event: &LogEventRecord) -> Option<String> {
    event
        .tool_call_id
        .clone()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            event
                .candidate_id
                .as_ref()
                .filter(|value| !value.trim().is_empty())
                .map(|candidate| {
                    candidate
                        .strip_prefix("candidate-")
                        .unwrap_or(candidate)
                        .to_string()
                })
        })
}

fn detail_string(event: &LogEventRecord, paths: &[&[&str]]) -> Option<String> {
    paths
        .iter()
        .find_map(|path| string_at(&event.safe_detail, path))
        .filter(|value| !value.trim().is_empty())
}

fn repairs_tool_call_id(event: &LogEventRecord) -> Option<String> {
    detail_string(
        event,
        &[
            &["payload", "repairsToolCallId"],
            &["repairsToolCallId"],
        ],
    )
}

fn repaired_by_tool_call_id(event: &LogEventRecord) -> Option<String> {
    detail_string(
        event,
        &[
            &["payload", "repairedByToolCallId"],
            &["repairedByToolCallId"],
        ],
    )
}

fn attempt_id(event: &LogEventRecord) -> Option<String> {
    detail_string(
        event,
        &[
            &["payload", "attemptId"],
            &["attemptId"],
        ],
    )
}

fn event_failed(event: &LogEventRecord) -> bool {
    event
        .safe_detail
        .get("payload")
        .and_then(|payload| payload.get("ok"))
        .and_then(Value::as_bool)
        .is_some_and(|ok| !ok)
        || event
            .status
            .as_deref()
            .is_some_and(|status| severity_for_status(status) == "error")
        || detail_string(
            event,
            &[
                &["payload", "status"],
                &["payload", "executionStatus"],
            ],
        )
        .is_some_and(|status| severity_for_status(&status) == "error")
}

fn event_succeeded(event: &LogEventRecord) -> bool {
    event
        .safe_detail
        .get("payload")
        .and_then(|payload| payload.get("ok"))
        .and_then(Value::as_bool)
        == Some(true)
        || detail_string(event, &[&["payload", "status"]])
            .is_some_and(|status| matches!(status.as_str(), "success" | "completed" | "passed"))
}

fn navigation_targets(
    session_id: Option<&str>,
    request_id: Option<&str>,
    target: Option<&str>,
) -> Vec<RuntimeNavigationTarget> {
    let mut targets = Vec::new();
    if let Some(session_id) = session_id {
        targets.push(RuntimeNavigationTarget {
            kind: "conversation".to_string(),
            target: request_id.unwrap_or(session_id).to_string(),
        });
    }
    if let Some(target) = target.filter(|value| !value.trim().is_empty()) {
        targets.push(RuntimeNavigationTarget {
            kind: "target".to_string(),
            target: target.to_string(),
        });
    }
    targets
}

fn derive_activity_items(
    events: &[LogEventRecord],
    session_id: Option<String>,
) -> Vec<RuntimeActivityItem> {
    let mut items = Vec::new();
    let mut consumed = HashSet::new();

    // Tool executions: every tool-category event that carries a call/candidate
    // correlation joins one activity per tool call.
    let mut tool_groups: BTreeMap<String, Vec<LogEventRecord>> = BTreeMap::new();
    for event in events {
        if storage_category(&event.event_type) != "tools" {
            continue;
        }
        let Some(key) = tool_group_key(event) else {
            continue;
        };
        consumed.insert(event.event_id.clone());
        tool_groups.entry(key).or_default().push(event.clone());
    }
    let repair_links = events
        .iter()
        .filter_map(|event| {
            Some((repairs_tool_call_id(event)?, event.tool_call_id.clone()?))
        })
        .collect::<Vec<_>>();
    for (original, repaired) in repair_links {
        if original == repaired {
            continue;
        }
        if let Some(mut repaired_group) = tool_groups.remove(&repaired) {
            tool_groups.entry(original).or_default().append(&mut repaired_group);
        }
    }
    for group in tool_groups.values_mut() {
        group.sort_by(|left, right| {
            compare_timestamps(left.timestamp.as_deref(), right.timestamp.as_deref())
                .then_with(|| left.sequence.cmp(&right.sequence))
                .then_with(|| left.event_id.cmp(&right.event_id))
        });
        items.push(tool_activity_from_events(group, session_id.clone()));
    }

    // Permission decisions: request + resolution joined by permission id.
    let mut permission_groups: BTreeMap<String, Vec<LogEventRecord>> = BTreeMap::new();
    for event in events {
        if consumed.contains(&event.event_id) {
            continue;
        }
        if storage_category(&event.event_type) != "permissions" {
            continue;
        }
        consumed.insert(event.event_id.clone());
        let key = event
            .permission_decision_id
            .clone()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| event.event_id.clone());
        permission_groups
            .entry(key)
            .or_default()
            .push(event.clone());
    }
    for group in permission_groups.values() {
        items.push(permission_activity_from_events(group, session_id.clone()));
    }

    for event in events {
        if consumed.contains(&event.event_id) {
            continue;
        }
        if event.event_type.eq_ignore_ascii_case("assistantFinalized") {
            consumed.insert(event.event_id.clone());
            items.push(single_event_activity(
                event,
                session_id.clone(),
                RuntimeActivityKind::FinalAnswer,
                "Overview",
                "Final answer",
            ));
        } else if event.event_type.eq_ignore_ascii_case("requestFinalized") {
            consumed.insert(event.event_id.clone());
            items.push(single_event_activity(
                event,
                session_id.clone(),
                RuntimeActivityKind::RequestFinalization,
                "Overview",
                "Request finalized",
            ));
        } else if storage_severity(
            &event.event_type,
            event.status.as_deref(),
            event.cause.as_deref(),
        ) == "error"
        {
            consumed.insert(event.event_id.clone());
            items.push(single_event_activity(
                event,
                session_id.clone(),
                RuntimeActivityKind::Error,
                "Errors",
                "Error",
            ));
        } else if storage_category(&event.event_type) == "model_reasoning" {
            consumed.insert(event.event_id.clone());
            items.push(single_event_activity(
                event,
                session_id.clone(),
                RuntimeActivityKind::ModelRun,
                "Model / Reasoning",
                "Model activity",
            ));
        }
    }

    items
}

fn tool_activity_from_events(
    events: &[LogEventRecord],
    session_id: Option<String>,
) -> RuntimeActivityItem {
    let first = &events[0];
    let last = events.last().unwrap_or(first);
    let tool_name = first_activity_string(
        events,
        &[
            &["payload", "toolName"],
            &["payload", "name"],
            &["payload", "tool"],
            &["toolName"],
            &["tool"],
        ],
    )
    .unwrap_or_else(|| "Tool execution".to_string());
    let primary_value = first_activity_string(
        events,
        &[
            &["payload", "command"],
            &["payload", "arguments", "command"],
            &["payload", "args", "command"],
            &["payload", "path"],
            &["payload", "target"],
            &["payload", "file"],
            &["payload", "arguments", "path"],
            &["payload", "args", "path"],
            &["command"],
            &["path"],
            &["target"],
        ],
    )
    .or_else(|| compact_arguments(events))
    .or_else(|| target_view_summary(events));
    let permission = permission_status(events);
    let runtime = first_activity_string(
        events,
        &[
            &["payload", "runtime"],
            &["runtime"],
            &["payload", "output", "runtime"],
        ],
    );
    // The result's ok flag is authoritative; textual status fields can be a
    // stale "pending" from the started event.
    let status = tool_ok_status(events)
        .or_else(|| activity_status(events))
        .or_else(|| {
            exit_code(events).map(|code| if code == 0 { "success" } else { "failed" }.to_string())
        });
    let result = activity_result(events)
        .or_else(|| exit_code(events).map(|code| format!("exited {code}")))
        .unwrap_or_else(|| "result not recorded".to_string());
    let had_failure = events.iter().any(event_failed);
    let explicitly_recovered = events
        .iter()
        .any(|event| repairs_tool_call_id(event).is_some() && event_succeeded(event));
    let recovery_outcome = if explicitly_recovered {
        Some("recovered".to_string())
    } else if had_failure {
        Some("unresolved".to_string())
    } else {
        Some("not_applicable".to_string())
    };
    let known_cause = first_activity_string(
        events,
        &[
            &["payload", "structuredFailure", "cause"],
            &["payload", "errorKind"],
            &["payload", "cause"],
        ],
    );
    let mut related_attempts = Vec::new();
    for event in events {
        let relationship = if repairs_tool_call_id(event).is_some() {
            "repair"
        } else if repaired_by_tool_call_id(event).is_some() {
            "repaired_by"
        } else {
            "attempt"
        };
        let attempt = RuntimeRelatedAttempt {
            attempt_id: attempt_id(event),
            tool_call_id: event.tool_call_id.clone(),
            relationship: relationship.to_string(),
            outcome: event
                .status
                .clone()
                .or_else(|| detail_string(event, &[&["payload", "status"]])),
        };
        if attempt.attempt_id.is_some()
            || repairs_tool_call_id(event).is_some()
            || repaired_by_tool_call_id(event).is_some()
        {
            related_attempts.push(attempt);
        }
    }
    related_attempts.dedup_by(|left, right| {
        left.attempt_id == right.attempt_id
            && left.tool_call_id == right.tool_call_id
            && left.relationship == right.relationship
    });
    let summary = format!(
        "{}{} · Permission: {} · Status: {} · Result: {}{}",
        tool_name,
        primary_value
            .as_ref()
            .map(|value| format!(" touched {value}"))
            .unwrap_or_default(),
        permission.unwrap_or_else(|| "not needed".to_string()),
        status.clone().unwrap_or_else(|| "recorded".to_string()),
        result,
        if explicitly_recovered {
            " · A linked retry succeeded"
        } else {
            ""
        }
    );
    let started_at = events.iter().find_map(|event| event.timestamp.clone());
    let finished_at = events
        .iter()
        .rev()
        .find_map(|event| event.timestamp.clone());
    let raw_event_refs = events.iter().map(raw_event_ref).collect::<Vec<_>>();
    let request_id = first.request_id.clone().or_else(|| last.request_id.clone());
    let activity_session_id = session_id.clone();
    RuntimeActivityItem {
        id: format!("tool|{}", first.event_id),
        kind: RuntimeActivityKind::ToolExecution,
        category: "Tools".to_string(),
        session_id,
        run_id: first.run_id.clone().or_else(|| last.run_id.clone()),
        request_id: request_id.clone(),
        tool_call_id: tool_group_key(first).or_else(|| tool_group_key(last)),
        runtime,
        title: if tool_name == "Tool execution" {
            "Tool execution".to_string()
        } else {
            format!("Tool executed: {tool_name}")
        },
        summary,
        severity: Some(if had_failure {
            "error".to_string()
        } else {
            status
                .as_ref()
                .map(|status| severity_for_status(status).to_string())
                .unwrap_or_else(|| "info".to_string())
        }),
        event_severity: Some(if had_failure { "error" } else { "info" }.to_string()),
        recovery_outcome,
        task_outcome: None,
        attention_state: Some(if had_failure && !explicitly_recovered {
            "unknown"
        } else {
            "none"
        }
        .to_string()),
        actor: first.source.clone().or_else(|| Some("runtime".to_string())),
        action: Some(tool_name.clone()),
        target: primary_value.clone(),
        known_cause,
        consequence: Some(result.clone()),
        related_attempts,
        navigation_targets: navigation_targets(
            activity_session_id.as_deref(),
            request_id.as_deref(),
            primary_value.as_deref(),
        ),
        technical_evidence: raw_event_refs.clone(),
        status,
        duration_ms: duration_ms(started_at.as_deref(), finished_at.as_deref()),
        started_at,
        finished_at,
        primary_label: primary_value.as_ref().map(|_| "Command".to_string()),
        primary_value,
        raw_event_refs,
    }
}

fn permission_activity_from_events(
    events: &[LogEventRecord],
    session_id: Option<String>,
) -> RuntimeActivityItem {
    let first = &events[0];
    let last = events.last().unwrap_or(first);
    let action = first_activity_string(
        events,
        &[
            &["payload", "toolName"],
            &["toolName"],
            &["payload", "actionType"],
            &["actionType"],
            &["payload", "description"],
            &["description"],
        ],
    )
    .unwrap_or_else(|| clean_event_title(first));
    let decision = first_activity_string(
        events,
        &[
            &["payload", "decision"],
            &["decision"],
            &["payload", "permissionDecision"],
        ],
    )
    .or_else(|| decision_from_event_types(events));
    let reason = first_activity_string(
        events,
        &[
            &["payload", "appAssessmentText"],
            &["appAssessmentText"],
            &["payload", "reason"],
            &["reason"],
        ],
    );
    let summary = format!(
        "{} · Decision: {}{}",
        action,
        decision.clone().unwrap_or_else(|| "recorded".to_string()),
        reason
            .map(|reason| format!(" · {}", capped(&reason, 160)))
            .unwrap_or_default(),
    );
    let started_at = events.iter().find_map(|event| event.timestamp.clone());
    let finished_at = events
        .iter()
        .rev()
        .find_map(|event| event.timestamp.clone());
    let raw_event_refs = events.iter().map(raw_event_ref).collect::<Vec<_>>();
    let request_id = first.request_id.clone().or_else(|| last.request_id.clone());
    let activity_session_id = session_id.clone();
    let waiting = decision.is_none();
    RuntimeActivityItem {
        id: format!("permission|{}", first.event_id),
        kind: RuntimeActivityKind::PermissionDecision,
        category: "Permissions".to_string(),
        session_id,
        run_id: first.run_id.clone().or_else(|| last.run_id.clone()),
        request_id: request_id.clone(),
        tool_call_id: first
            .tool_call_id
            .clone()
            .or_else(|| last.tool_call_id.clone()),
        runtime: None,
        title: format!("Permission: {action}"),
        summary,
        severity: decision
            .as_ref()
            .map(|decision| severity_for_status(decision).to_string()),
        event_severity: decision
            .as_ref()
            .map(|decision| severity_for_status(decision).to_string()),
        recovery_outcome: None,
        task_outcome: None,
        attention_state: Some(if waiting { "needs_attention" } else { "none" }.to_string()),
        actor: first.source.clone().or_else(|| Some("runtime".to_string())),
        action: Some(action.clone()),
        target: Some(action.clone()),
        known_cause: first_activity_string(
            events,
            &[
                &["payload", "appAssessmentText"],
                &["payload", "reason"],
                &["reason"],
            ],
        ),
        consequence: decision.clone(),
        related_attempts: Vec::new(),
        navigation_targets: navigation_targets(
            activity_session_id.as_deref(),
            request_id.as_deref(),
            None,
        ),
        technical_evidence: raw_event_refs.clone(),
        status: decision,
        duration_ms: duration_ms(started_at.as_deref(), finished_at.as_deref()),
        started_at,
        finished_at,
        primary_label: Some("Action".to_string()),
        primary_value: Some(action),
        raw_event_refs,
    }
}

fn decision_from_event_types(events: &[LogEventRecord]) -> Option<String> {
    events.iter().rev().find_map(|event| {
        let lower = event.event_type.to_ascii_lowercase();
        if lower.contains("granted") {
            Some("allowed".to_string())
        } else if lower.contains("denied") {
            Some("denied".to_string())
        } else if lower.contains("timedout") {
            Some("timed out".to_string())
        } else if lower.contains("resolved") {
            Some("resolved".to_string())
        } else {
            None
        }
    })
}

fn single_event_activity(
    event: &LogEventRecord,
    session_id: Option<String>,
    kind: RuntimeActivityKind,
    category: &str,
    title_prefix: &str,
) -> RuntimeActivityItem {
    let title = match kind {
        RuntimeActivityKind::RawEvent => title_prefix.to_string(),
        _ => format!("{title_prefix}: {}", clean_event_title(event)),
    };
    let prefix = kind_prefix(&kind);
    let event_severity = storage_severity(
        &event.event_type,
        event.status.as_deref(),
        event.cause.as_deref(),
    )
    .to_string();
    let task_outcome = if kind == RuntimeActivityKind::RequestFinalization {
        detail_string(event, &[&["payload", "taskResult"], &["payload", "state"]])
    } else {
        None
    };
    let attention_state = if kind == RuntimeActivityKind::RequestFinalization {
        detail_string(event, &[&["payload", "attentionState"]])
    } else {
        None
    };
    let raw_event_refs = vec![raw_event_ref(event)];
    let navigation = navigation_targets(
        session_id.as_deref(),
        event.request_id.as_deref(),
        None,
    );
    RuntimeActivityItem {
        id: format!("{prefix}|{}", event.event_id),
        kind: kind.clone(),
        category: category.to_string(),
        session_id,
        run_id: event.run_id.clone(),
        request_id: event.request_id.clone(),
        tool_call_id: event.tool_call_id.clone(),
        runtime: None,
        title,
        summary: clean_event_title(event),
        status: event.status.clone(),
        severity: Some(event_severity.clone()),
        event_severity: Some(event_severity),
        recovery_outcome: None,
        task_outcome,
        attention_state,
        actor: event.source.clone().or_else(|| Some("runtime".to_string())),
        action: Some(if kind == RuntimeActivityKind::RequestFinalization {
            "finalized_request".to_string()
        } else if kind == RuntimeActivityKind::FinalAnswer {
            "answered".to_string()
        } else {
            event.event_type.clone()
        }),
        target: None,
        known_cause: event
            .cause
            .clone()
            .or_else(|| detail_string(event, &[&["payload", "reason"]])),
        consequence: if kind == RuntimeActivityKind::RequestFinalization {
            detail_string(event, &[&["payload", "taskResult"], &["payload", "state"]])
        } else {
            None
        },
        related_attempts: Vec::new(),
        navigation_targets: navigation,
        technical_evidence: raw_event_refs.clone(),
        started_at: event.timestamp.clone(),
        finished_at: event.timestamp.clone(),
        duration_ms: None,
        primary_label: Some("Event type".to_string()),
        primary_value: Some(event.event_type.clone()),
        raw_event_refs,
    }
}

fn kind_prefix(kind: &RuntimeActivityKind) -> &'static str {
    match kind {
        RuntimeActivityKind::ToolExecution => "tool",
        RuntimeActivityKind::PermissionDecision => "permission",
        RuntimeActivityKind::Error => "error",
        RuntimeActivityKind::ModelRun => "model",
        RuntimeActivityKind::FinalAnswer => "final",
        RuntimeActivityKind::RequestFinalization => "request-final",
        RuntimeActivityKind::RawEvent => "raw",
    }
}

fn activity_facets(items: &[RuntimeActivityItem]) -> LogsActivityFacets {
    let mut categories = HashSet::new();
    let mut statuses = HashSet::new();
    let mut kinds = HashSet::new();
    let mut category_counts: HashMap<String, usize> = HashMap::new();
    for item in items {
        categories.insert(item.category.clone());
        *category_counts.entry(item.category.clone()).or_default() += 1;
        if let Some(status) = &item.status {
            statuses.insert(status.clone());
        }
        if let Some(status) = &item.recovery_outcome {
            statuses.insert(status.clone());
        }
        if let Some(status) = &item.task_outcome {
            statuses.insert(status.clone());
        }
        if let Some(status) = &item.attention_state {
            statuses.insert(status.clone());
        }
        kinds.insert(item.kind.clone());
    }
    LogsActivityFacets {
        categories: sorted_set(categories),
        statuses: sorted_set(statuses),
        kinds: kinds.into_iter().collect(),
        category_counts,
    }
}

fn matches_activity_category(item: &RuntimeActivityItem, category: &str) -> bool {
    match category {
        "overview" => true,
        "tools" | "tool_calls" => item.kind == RuntimeActivityKind::ToolExecution,
        "permissions" => item.kind == RuntimeActivityKind::PermissionDecision,
        "errors" => {
            item.kind == RuntimeActivityKind::Error || item.severity.as_deref() == Some("error")
        }
        "model_reasoning" | "model_inference" => item.kind == RuntimeActivityKind::ModelRun,
        _ => true,
    }
}

// ---------------------------------------------------------------------------
// Activity field extraction (over safe_detail written by this app)
// ---------------------------------------------------------------------------

fn first_activity_string(events: &[LogEventRecord], paths: &[&[&str]]) -> Option<String> {
    events.iter().find_map(|event| {
        paths
            .iter()
            .find_map(|path| string_at(&event.safe_detail, path))
            .filter(|value| !value.trim().is_empty())
    })
}

fn activity_status(events: &[LogEventRecord]) -> Option<String> {
    events.iter().rev().find_map(|event| {
        event
            .status
            .clone()
            .or_else(|| string_at(&event.safe_detail, &["payload", "status"]))
    })
}

/// `toolResult` reports success as `payload.ok: bool`.
fn tool_ok_status(events: &[LogEventRecord]) -> Option<String> {
    events.iter().rev().find_map(|event| {
        event
            .safe_detail
            .get("payload")
            .and_then(|payload| payload.get("ok"))
            .and_then(Value::as_bool)
            .map(|ok| if ok { "success" } else { "failed" }.to_string())
    })
}

fn activity_result(events: &[LogEventRecord]) -> Option<String> {
    first_activity_string(
        events,
        &[
            &["payload", "outputPreview"],
            &["payload", "result"],
            &["payload", "summary"],
            &["payload", "message"],
            &["payload", "error"],
            &["payload", "stderr"],
            &["payload", "stdout"],
        ],
    )
    .map(|value| capped(&redact_text(&value), 180))
}

/// Compact single-line rendering of `payload.arguments` for the tool card.
fn compact_arguments(events: &[LogEventRecord]) -> Option<String> {
    events.iter().find_map(|event| {
        event
            .safe_detail
            .get("payload")
            .and_then(|payload| payload.get("arguments"))
            .filter(|arguments| !arguments.is_null())
            .map(|arguments| capped(&arguments.to_string(), 160))
    })
}

fn target_view_summary(events: &[LogEventRecord]) -> Option<String> {
    first_activity_string(
        events,
        &[
            &["targetView", "summary"],
            &["targetView", "query"],
            &["payload", "targetView", "summary"],
        ],
    )
    .map(|value| capped(&value, 160))
}

fn permission_status(events: &[LogEventRecord]) -> Option<String> {
    first_activity_string(
        events,
        &[
            &["payload", "permission"],
            &["payload", "permissionStatus"],
            &["payload", "decision"],
            &["payload", "permissionDecision"],
        ],
    )
}

fn exit_code(events: &[LogEventRecord]) -> Option<i64> {
    events.iter().rev().find_map(|event| {
        event
            .safe_detail
            .get("payload")
            .and_then(|payload| payload.get("exitCode").or_else(|| payload.get("exit_code")))
            .and_then(Value::as_i64)
    })
}

fn raw_event_ref(event: &LogEventRecord) -> RuntimeRawEventRef {
    RuntimeRawEventRef {
        event_id: Some(event.event_id.clone()),
        log_file: Some(event.log_ref.log_file_ref.clone()),
        line_number: Some(event.log_ref.line_number),
        byte_offset: Some(event.log_ref.byte_offset),
    }
}

fn clean_event_title(event: &LogEventRecord) -> String {
    let prefix = event.event_type.as_str();
    event
        .summary
        .strip_prefix(prefix)
        .map(|value| {
            value
                .trim_start_matches([' ', '·', ':', '-'])
                .trim()
                .to_string()
        })
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| humanize_type(prefix))
}

fn humanize_type(value: &str) -> String {
    let mut out = String::new();
    for (index, ch) in value.replace(['_', '-'], " ").chars().enumerate() {
        if index > 0 && ch.is_ascii_uppercase() {
            out.push(' ');
        }
        out.push(ch);
    }
    out.split_whitespace()
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn severity_for_status(status: &str) -> &'static str {
    let status = status.to_ascii_lowercase();
    if status.contains("fail")
        || status.contains("error")
        || status.contains("denied")
        || status.contains("blocked")
    {
        "error"
    } else if status.contains("warn") || status.contains("pending") || status.contains("requested")
    {
        "warning"
    } else {
        "info"
    }
}

fn duration_ms(started_at: Option<&str>, finished_at: Option<&str>) -> Option<u64> {
    let start = chrono::DateTime::parse_from_rfc3339(started_at?).ok()?;
    let finish = chrono::DateTime::parse_from_rfc3339(finished_at?).ok()?;
    finish
        .signed_duration_since(start)
        .num_milliseconds()
        .try_into()
        .ok()
}

fn activity_where_lines(activity: &RuntimeActivityItem) -> Vec<String> {
    [
        activity
            .session_id
            .as_ref()
            .map(|value| format!("Session: {value}")),
        activity
            .request_id
            .as_ref()
            .map(|value| format!("Request: {value}")),
        activity
            .run_id
            .as_ref()
            .map(|value| format!("Run: {value}")),
        activity
            .tool_call_id
            .as_ref()
            .map(|value| format!("Tool call: {value}")),
        activity.primary_value.as_ref().map(|value| {
            format!(
                "{}: {value}",
                activity.primary_label.as_deref().unwrap_or("Target")
            )
        }),
    ]
    .into_iter()
    .flatten()
    .collect()
}

fn activity_timeline_lines(
    activity: &RuntimeActivityItem,
    raw_events: &[LogEventDetail],
) -> Vec<String> {
    let tool_event_count = raw_events
        .iter()
        .filter(|detail| storage_category(&detail.event.event_type) == "tools")
        .count();
    let mut lines = Vec::new();
    if let Some(started_at) = &activity.started_at {
        lines.push(format!("Started: {started_at}"));
    }
    if let Some(finished_at) = &activity.finished_at {
        lines.push(format!("Finished: {finished_at}"));
    }
    if let Some(duration) = activity.duration_ms {
        lines.push(format!("Duration: {duration} ms"));
    }
    if tool_event_count > 0 {
        lines.push(format!("Tool events: {tool_event_count} raw events"));
    }
    // An empty list stays empty. "No related timeline records were found" is a
    // sentence that fills a panel with the fact that there is nothing to say,
    // and the reader has to read it to discover that.
    lines
}

fn activity_technical_lines(activity: &RuntimeActivityItem) -> Vec<String> {
    let mut lines = vec![
        format!("Activity id: {}", activity.id),
        format!("Kind: {:?}", activity.kind),
    ];
    if let Some(runtime) = &activity.runtime {
        lines.push(format!("Runtime: {runtime}"));
    }
    // Only when there is one. This printed "Status: not recorded" directly
    // beside a badge reading "Recorded", which is the panel disagreeing with
    // itself about the same field.
    if let Some(status) = &activity.status {
        lines.push(format!("Status: {status}"));
    }
    lines.push(format!("Raw events: {}", activity.raw_event_refs.len()));
    lines
}

fn row_without_detail(mut event: LogEventRecord) -> LogEventRecord {
    event.safe_detail = Value::Null;
    event
}

fn sorted_set(values: HashSet<String>) -> Vec<String> {
    let mut values = values.into_iter().collect::<Vec<_>>();
    values.sort();
    values
}

// ---------------------------------------------------------------------------
// Source log discovery and line parsing
// ---------------------------------------------------------------------------

pub fn list_log_files_for_paths(paths: &CodeDwellerPaths) -> CommandResult<LogsFileList> {
    let files = source_log_files(paths)?;
    let mut refs = files
        .iter()
        .filter_map(|file| log_file_ref(paths, file).ok())
        .collect::<Vec<_>>();
    refs.sort();
    let mut days = refs
        .iter()
        .filter_map(|name| {
            name.split(|ch| ch == '-' || ch == '.')
                .collect::<Vec<_>>()
                .windows(3)
                .find_map(|parts| {
                    let day = format!("{}-{}-{}", parts[0], parts[1], parts[2]);
                    if day.chars().filter(|ch| *ch == '-').count() == 2
                        && day.chars().all(|ch| ch.is_ascii_digit() || ch == '-')
                    {
                        Some(day)
                    } else {
                        None
                    }
                })
        })
        .collect::<Vec<_>>();
    days.sort();
    days.dedup();
    Ok(LogsFileList {
        days,
        files: refs,
        index_path: db_path(paths).to_string_lossy().to_string(),
    })
}

fn is_indexable_log_value(value: &Value) -> bool {
    let event_type = string_at(value, &["eventType"])
        .or_else(|| string_at(value, &["type"]))
        .or_else(|| string_at(value, &["event"]));
    !matches!(
        event_type.as_deref(),
        Some(
            "tokenCount"
                | "visibleText"
                | "reasoning"
                | "reasoningStep"
                | "VisibleText"
                | "Reasoning"
        )
    )
}

fn record_from_value(value: Value, log_ref: LogSourceRef) -> LogEventRecord {
    let event_type = string_at(&value, &["eventType"])
        .or_else(|| string_at(&value, &["type"]))
        .or_else(|| string_at(&value, &["event"]))
        .unwrap_or_else(|| "unknown".to_string());
    let provenance = value.get("provenance").cloned().unwrap_or(Value::Null);
    let payload = value.get("payload").unwrap_or(&value);
    let correlation = value
        .get("correlation")
        .or_else(|| payload.get("correlation"))
        .or_else(|| value.get("correlationIds"));
    let provenance_correlation = provenance.get("correlationIds");
    // Session identity comes only from the top-level stamp written by
    // execution_stream — payload fields named `sessionId` belong to tools
    // (e.g. knowledge-graph arguments) and must not be trusted here.
    let session_id = string_at(&value, &["sessionId"]);
    let request_id = first_string(&[
        string_at(&value, &["requestId"]),
        string_at(payload, &["requestId"]),
        string_at(&value, &["hostRequestId"]),
        string_at(&provenance, &["requestId"]),
    ]);
    let run_id = first_string(&[
        string_at(&value, &["runId"]),
        string_at(payload, &["runId"]),
        string_at(&provenance, &["runId"]),
        string_at(&value, &["hostRequestId"]),
    ]);
    let sequence = value
        .get("sequence")
        .or_else(|| value.get("seq"))
        .or_else(|| provenance.get("sequence"))
        .and_then(Value::as_u64);
    let tool_call_id = first_string(&[
        string_at(&value, &["toolCallId"]),
        string_at(payload, &["toolCallId"]),
        correlation.and_then(|v| string_at(v, &["toolCallId"])),
        provenance_correlation.and_then(|v| string_at(v, &["toolCallId"])),
    ]);
    let candidate_id = first_string(&[
        string_at(&value, &["candidateId"]),
        string_at(payload, &["candidateId"]),
        correlation.and_then(|v| string_at(v, &["candidateId"])),
        provenance_correlation.and_then(|v| string_at(v, &["candidateId"])),
    ]);
    let permission_decision_id = first_string(&[
        string_at(&value, &["permissionDecisionId"]),
        string_at(payload, &["permissionDecisionId"]),
        string_at(&value, &["permissionId"]),
        string_at(payload, &["permissionId"]),
        correlation.and_then(|v| string_at(v, &["permissionDecisionId"])),
        correlation.and_then(|v| string_at(v, &["permissionId"])),
        provenance_correlation.and_then(|v| string_at(v, &["permissionDecisionId"])),
        provenance_correlation.and_then(|v| string_at(v, &["permissionId"])),
    ]);
    let provenance_id = string_at(&provenance, &["provenanceId"]);
    let status = first_string(&[
        string_at(&value, &["status"]),
        string_at(payload, &["status"]),
    ]);
    let cause = first_string(&[
        string_at(&value, &["cause"]),
        string_at(payload, &["cause"]),
    ]);
    let redacted_detail = redact_value(&value, DETAIL_CAP_CHARS);
    let redaction_state = if detail_has_redaction(&redacted_detail) {
        "redacted".to_string()
    } else {
        string_at(&provenance, &["redactionState"]).unwrap_or_else(|| "not_needed".to_string())
    };
    let raw_preview = capped(&redact_text(&value.to_string()), PREVIEW_CAP_CHARS);
    let summary = build_summary(&event_type, payload, status.as_deref(), cause.as_deref());
    let correlation_ids = LogCorrelationIds {
        request_id: request_id.clone(),
        run_id: run_id.clone(),
        tool_call_id: tool_call_id.clone(),
        candidate_id: candidate_id.clone(),
        permission_decision_id: permission_decision_id.clone(),
        provenance_id: provenance_id.clone(),
    };
    LogEventRecord {
        event_id: string_at(&value, &["eventId"]).unwrap_or_else(|| {
            format!(
                "indexed-{}-{}-{}",
                log_ref.log_file_ref.replace(['/', '\\', '.'], "_"),
                log_ref.line_number,
                log_ref.byte_offset
            )
        }),
        event_type,
        timestamp: string_at(&value, &["timestamp"]),
        session_id,
        request_id,
        run_id,
        sequence,
        source: string_at(&value, &["source"])
            .or_else(|| string_at(&provenance, &["sourceComponent"])),
        visibility: string_at(&value, &["visibility"]),
        tool_call_id,
        candidate_id,
        permission_decision_id,
        provenance_id,
        status,
        cause,
        summary,
        raw_preview,
        log_ref,
        has_detail: true,
        redaction_state,
        correlation_ids,
        warnings: Vec::new(),
        safe_detail: redacted_detail,
    }
}

fn build_summary(
    event_type: &str,
    payload: &Value,
    status: Option<&str>,
    cause: Option<&str>,
) -> String {
    let explicit = [
        "summary",
        "detail",
        "message",
        "text",
        "appAssessmentText",
        "agentIntentText",
    ]
    .iter()
    .find_map(|key| string_at(payload, &[*key]))
    .map(|value| capped(&redact_text(&value), PREVIEW_CAP_CHARS));
    let mut parts = Vec::new();
    parts.push(event_type.to_string());
    if let Some(status) = status {
        parts.push(format!("status={status}"));
    }
    if let Some(cause) = cause {
        parts.push(format!("cause={cause}"));
    }
    if let Some(explicit) = explicit {
        parts.push(explicit);
    }
    parts.join(" · ")
}

fn redact_value(value: &Value, cap: usize) -> Value {
    match value {
        Value::String(text) => Value::String(capped(&redact_text(text), cap)),
        Value::Array(items) => {
            Value::Array(items.iter().map(|item| redact_value(item, cap)).collect())
        }
        Value::Object(object) => {
            let mut next = Map::new();
            for (key, value) in object {
                if sensitive_key(key) {
                    next.insert(key.clone(), Value::String("[redacted]".to_string()));
                } else if raw_output_key(key) {
                    next.insert(
                        key.clone(),
                        Value::String(capped(&redact_text(&value.to_string()), PREVIEW_CAP_CHARS)),
                    );
                } else {
                    next.insert(key.clone(), redact_value(value, cap));
                }
            }
            Value::Object(next)
        }
        _ => value.clone(),
    }
}

fn redact_text(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    if lower.contains("secret")
        || lower.contains("api_key")
        || lower.contains("apikey")
        || lower.contains("token=")
        || lower.contains("authorization")
    {
        "[redacted]".to_string()
    } else {
        text.to_string()
    }
}

fn sensitive_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower.contains("secret")
        || lower.contains("apikey")
        || lower.contains("api_key")
        || lower == "token"
        || lower.contains("authorization")
}

fn raw_output_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower.contains("commandoutput")
        || lower.contains("rawoutput")
        || lower == "stdout"
        || lower == "stderr"
        || lower == "output"
}

fn detail_has_redaction(value: &Value) -> bool {
    value.to_string().contains("[redacted]")
}

fn capped(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

fn first_string(values: &[Option<String>]) -> Option<String> {
    values
        .iter()
        .flatten()
        .find(|value| !value.trim().is_empty())
        .cloned()
}

fn string_at(value: &Value, path: &[&str]) -> Option<String> {
    let mut current = value;
    for key in path {
        current = current.get(*key)?;
    }
    current.as_str().map(str::to_string)
}

fn source_log_files(paths: &CodeDwellerPaths) -> CommandResult<Vec<PathBuf>> {
    if !paths.logs.exists() {
        return Ok(Vec::new());
    }
    let mut files = Vec::new();
    collect_source_log_files(&paths.logs, &paths.logs, &mut files)?;
    files.sort();
    Ok(files)
}

fn collect_source_log_files(
    root: &Path,
    dir: &Path,
    files: &mut Vec<PathBuf>,
) -> CommandResult<()> {
    for entry in fs::read_dir(dir)
        .map_err(|error| CommandError::LogsFailed(format!("read logs dir: {error}")))?
    {
        let entry =
            entry.map_err(|error| CommandError::LogsFailed(format!("read logs entry: {error}")))?;
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().and_then(|name| name.to_str()) != Some("index") {
                collect_source_log_files(root, &path, files)?;
            }
            continue;
        }
        let relative = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let is_execution = relative.starts_with("execution-") && relative.ends_with(".log");
        let is_errors = relative == "errors.log";
        let is_action_log = relative == "action-log.jsonl";
        let is_provenance = relative.starts_with("provenance/") && relative.ends_with(".jsonl");
        if is_execution || is_errors || is_action_log || is_provenance {
            files.push(path);
        }
    }
    Ok(())
}

fn log_file_ref(paths: &CodeDwellerPaths, path: &Path) -> CommandResult<String> {
    let root = paths
        .logs
        .canonicalize()
        .unwrap_or_else(|_| paths.logs.clone());
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if !canonical.starts_with(&root) && path.is_absolute() {
        return Err(CommandError::LogsFailed(
            "log path outside app log root rejected".to_string(),
        ));
    }
    path.strip_prefix(&paths.logs)
        .map(|relative| relative.to_string_lossy().replace('\\', "/"))
        .map_err(|_| CommandError::LogsFailed("log path outside app log root rejected".to_string()))
}

fn validate_log_file_filter(log_file: &Option<String>) -> CommandResult<()> {
    if let Some(value) = log_file {
        let normalized = normalize_ref(value);
        if normalized.contains("../")
            || normalized.starts_with('/')
            || normalized.contains(':')
            || normalized.starts_with("..")
        {
            return Err(CommandError::LogsFailed(
                "log_file must be a relative app log reference".to_string(),
            ));
        }
    }
    Ok(())
}

fn normalize_ref(value: &str) -> String {
    value.replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::CodeDwellerPaths;
    use serde_json::json;
    use std::{
        fs,
        path::Path,
        sync::Barrier,
        time::{SystemTime, UNIX_EPOCH},
    };

    fn temp_paths(label: &str) -> CodeDwellerPaths {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("cd-logs-index-{label}-{unique}"));
        fs::create_dir_all(root.join("logs")).unwrap();
        CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.join("project"))
    }

    fn write_jsonl(path: &Path, values: &[serde_json::Value]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let body = values
            .iter()
            .map(serde_json::Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(path, format!("{body}\n")).unwrap();
    }

    fn append_jsonl(path: &Path, values: &[serde_json::Value]) {
        use std::io::Write;
        let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
        for value in values {
            writeln!(file, "{value}").unwrap();
        }
    }

    fn sample_runtime_event(event_id: &str, event_type: &str) -> serde_json::Value {
        json!({
            "schemaVersion": 1,
            "eventId": event_id,
            "eventType": event_type,
            "timestamp": "2026-06-26T12:00:00Z",
            "requestId": "request-a",
            "runId": "run-a",
            "sequence": 1,
            "source": "runtime",
            "visibility": "timeline",
            "payload": {
                "summary": "tool failed with structured correction",
                "status": "failed",
                "cause": "feedback_barrier",
                "toolCallId": "tool-a",
                "candidateId": "candidate-a",
                "permissionDecisionId": "permission-a",
                "commandOutput": "secret-token=abc123\n".repeat(200)
            },
            "provenance": {
                "kind": "envelope",
                "provenanceId": "prov-a",
                "requestId": "request-a",
                "runId": "run-a",
                "sequence": 1,
                "trigger": "tool_transcript_integrity",
                "decision": "repaired",
                "sourceComponent": "transcript_validator",
                "correlationIds": {
                    "toolCallId": "tool-a",
                    "candidateId": "candidate-a",
                    "permissionDecisionId": "permission-a"
                },
                "rawInputRef": "ref://raw-input",
                "outputRef": "ref://raw-output",
                "redactionState": "reference_only"
            }
        })
    }

    #[test]
    fn index_rebuild_reads_valid_jsonl_records() {
        let paths = temp_paths("valid");
        write_jsonl(
            &paths.logs.join("execution-2026-06-26.log"),
            &[sample_runtime_event("event-a", "ToolResult")],
        );

        let report = rebuild_logs_index_for_paths(&paths).unwrap();
        let results = query_logs_index_for_paths(&paths, LogsQuery::default()).unwrap();

        assert_eq!(report.indexed_records, 1);
        assert_eq!(results.events.len(), 1);
        assert_eq!(results.events[0].event_id, "event-a");
        assert_eq!(results.events[0].event_type, "ToolResult");
        assert!(results.events[0].summary.contains("tool failed"));
    }

    #[test]
    fn existing_v3_index_adds_utc_sort_column_and_reindexes() {
        let paths = temp_paths("schema-upgrade");
        let db = db_path(&paths);
        fs::create_dir_all(db.parent().unwrap()).unwrap();
        let old_db = Connection::open(&db).unwrap();
        old_db
            .execute_batch(&SCHEMA_SQL.replace("  timestamp_sort TEXT,\n", ""))
            .unwrap();
        old_db
            .execute(
                "INSERT INTO meta(key, value) VALUES('schema_version', '3')",
                [],
            )
            .unwrap();
        drop(old_db);

        let mut event = sample_runtime_event("migrated-event", "toolExecuted");
        event["timestamp"] = json!("2026-08-01T08:00:00-04:00");
        write_jsonl(&paths.logs.join("execution-2026-08-01.log"), &[event]);
        let result = query_logs_index_for_paths(&paths, LogsQuery::default()).unwrap();
        assert_eq!(result.events.len(), 1);
        let db = open_db(&paths).unwrap();
        let sort_key: String = db
            .query_row(
                "SELECT timestamp_sort FROM events WHERE event_id = 'migrated-event'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(sort_key, "2026-08-01T12:00:00.000000000Z");
    }

    #[test]
    fn v3_upgrade_keeps_events_offsets_and_exact_utc_order_without_reingest() {
        let paths = temp_paths("schema-preserves-records");
        let log = paths.logs.join("execution-2026-08-01.log");
        let mut later = sample_runtime_event("later", "toolExecuted");
        later["timestamp"] = json!("2026-08-01T08:00:00.100000002-04:00");
        let mut earlier = sample_runtime_event("earlier", "toolExecuted");
        earlier["timestamp"] = json!("2026-08-01T12:00:00.100000001Z");
        write_jsonl(&log, &[later, earlier]);
        query_logs_index_for_paths(&paths, LogsQuery::default()).unwrap();

        // Simulate a populated v3 database with a completed ingest cursor.
        // Neither the old events nor the cursor can be reset on migration.
        let db = db_path(&paths);
        let old_db = Connection::open(&db).unwrap();
        let saved_cursor: (i64, i64, i64) = old_db
            .query_row(
                "SELECT byte_offset, line_number, file_size FROM files",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        old_db
            .execute_batch(
                "ALTER TABLE events DROP COLUMN timestamp_sort;
                 UPDATE meta SET value = '3' WHERE key = 'schema_version';
                 PRAGMA user_version = 0;",
            )
            .unwrap();
        drop(old_db);

        let result = query_logs_index_for_paths(&paths, LogsQuery::default()).unwrap();
        assert_eq!(
            result.events.iter().map(|event| event.event_id.as_str()).collect::<Vec<_>>(),
            ["earlier", "later"],
            "pre-v4 rows must sort by instant and fractional nanoseconds"
        );
        let new_db = open_db(&paths).unwrap();
        let new_cursor: (i64, i64, i64) = new_db
            .query_row(
                "SELECT byte_offset, line_number, file_size FROM files",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(new_cursor, saved_cursor);
        assert_eq!(
            new_db.query_row("SELECT COUNT(*) FROM events", [], |row| row.get::<_, i64>(0)).unwrap(),
            2
        );
        assert_eq!(
            new_db.query_row("SELECT value FROM meta WHERE key = 'schema_version'", [], |row| row.get::<_, String>(0)).unwrap(),
            "4"
        );
        drop(new_db);

        append_jsonl(&log, &[sample_runtime_event("appended", "toolExecuted")]);
        let after_append = query_logs_index_for_paths(&paths, LogsQuery::default()).unwrap();
        assert_eq!(after_append.events.len(), 3);
        assert_eq!(
            after_append.events.iter().filter(|event| event.event_id == "earlier").count(),
            1,
            "migrated rows cannot be ingested twice"
        );
    }

    #[test]
    fn concurrent_v3_upgrade_is_idempotent_across_connections() {
        let paths = temp_paths("schema-race");
        let log = paths.logs.join("execution-2026-08-01.log");
        write_jsonl(&log, &[sample_runtime_event("kept", "toolExecuted")]);
        query_logs_index_for_paths(&paths, LogsQuery::default()).unwrap();
        let old_db = Connection::open(db_path(&paths)).unwrap();
        old_db
            .execute_batch(
                "ALTER TABLE events DROP COLUMN timestamp_sort;
                 UPDATE meta SET value = '3' WHERE key = 'schema_version';
                 PRAGMA user_version = 0;",
            )
            .unwrap();
        drop(old_db);

        let barrier = Barrier::new(4);
        std::thread::scope(|scope| {
            for worker in 0..3 {
                let barrier = &barrier;
                let paths = &paths;
                scope.spawn(move || {
                    barrier.wait();
                    match worker {
                        0 => assert!(!list_log_facets_for_paths(paths, LogsQuery::default())
                            .unwrap()
                            .event_types
                            .is_empty()),
                        1 => assert!(!list_session_activity_for_paths(paths, LogsActivityQuery::default())
                            .unwrap()
                            .items
                            .is_empty()),
                        _ => assert_eq!(query_logs_index_for_paths(paths, LogsQuery::default())
                            .unwrap()
                            .events
                            .len(), 1),
                    }
                });
            }
            barrier.wait();
        });
        let db = open_db(&paths).unwrap();
        assert_eq!(db.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0)).unwrap(), 4);
        assert_eq!(db.query_row("SELECT COUNT(*) FROM events", [], |row| row.get::<_, i64>(0)).unwrap(), 1);
        assert_eq!(db.query_row("SELECT byte_offset FROM files", [], |row| row.get::<_, i64>(0)).unwrap(), fs::metadata(log).unwrap().len() as i64);
    }

    #[test]
    fn v3_migration_preserves_existing_activity_pagination_cursor() {
        let paths = temp_paths("schema-cursor");
        write_jsonl(
            &paths.logs.join("execution-2026-08-01.log"),
            &[
                finalized_event("first", "sess-cursor", "req-first", "2026-08-01T12:00:00Z", "completed"),
                finalized_event("second", "sess-cursor", "req-second", "2026-08-01T13:00:00Z", "completed"),
                finalized_event("third", "sess-cursor", "req-third", "2026-08-01T14:00:00Z", "completed"),
            ],
        );
        let page = |cursor| {
            list_session_activity_for_paths(
                &paths,
                LogsActivityQuery {
                    session_id: Some("sess-cursor".into()),
                    cursor,
                    limit: Some(1),
                    ..Default::default()
                },
            )
            .unwrap()
        };
        let first = page(None);
        assert_eq!(first.items[0].request_id.as_deref(), Some("req-third"));
        let old_cursor = first.next_cursor.expect("older activity cursor");

        let old_db = Connection::open(db_path(&paths)).unwrap();
        old_db
            .execute_batch(
                "ALTER TABLE events DROP COLUMN timestamp_sort;
                 UPDATE meta SET value = '3' WHERE key = 'schema_version';
                 PRAGMA user_version = 0;",
            )
            .unwrap();
        drop(old_db);

        let second = page(Some(old_cursor));
        assert_eq!(second.items[0].request_id.as_deref(), Some("req-second"));
        let third = page(second.next_cursor);
        assert_eq!(third.items[0].request_id.as_deref(), Some("req-first"));
        assert!(!third.has_more);
    }

    #[test]
    fn transient_run_blocked_does_not_create_incident_but_failed_run_does() {
        let paths = temp_paths("run-transient-blocked");
        let log = paths.logs.join("execution-2026-08-01.log");
        write_jsonl(&log, &[
            json!({
                "eventId": "run-blocked", "eventType": "runStatusChanged",
                "timestamp": "2026-08-01T12:00:00Z", "status": "blocked",
                "sessionId": "sess-run", "requestId": "req-run",
                "payload": {"status": "blocked"}
            }),
            json!({
                "eventId": "run-recovered", "eventType": "runStatusChanged",
                "timestamp": "2026-08-01T12:00:01Z", "status": "executing_tools_parallel",
                "sessionId": "sess-run", "requestId": "req-run"
            }),
            json!({
                "eventId": "assistant-blocked", "eventType": "assistantFinalized",
                "timestamp": "2026-08-01T12:00:01.100Z", "status": "blocked",
                "sessionId": "sess-run", "requestId": "req-run",
                "payload": {"status": "blocked"}
            }),
            json!({
                "eventId": "run-failed", "eventType": "runStatusChanged",
                "timestamp": "2026-08-01T12:00:02Z", "status": "failed",
                "sessionId": "sess-run", "requestId": "req-run"
            })
        ]);
        let response = list_session_activity_for_paths(
            &paths,
            LogsActivityQuery {session_id: Some("sess-run".into()), ..Default::default()},
        ).unwrap();
        assert_eq!(response.items.len(), 2);
        let transient = response.items.iter().find(|item| item.raw_event_refs[0].event_id.as_deref() == Some("assistant-blocked")).unwrap();
        assert_eq!(transient.kind, RuntimeActivityKind::FinalAnswer);
        assert_eq!(transient.severity.as_deref(), Some("info"));
        let failure = response.items.iter().find(|item| item.raw_event_refs[0].event_id.as_deref() == Some("run-failed")).unwrap();
        assert_eq!(failure.kind, RuntimeActivityKind::Error);
        assert_eq!(storage_severity("runStatusChanged", Some("blocked"), None), "info");
        assert_eq!(storage_severity("runStatusChanged", Some("blocked"), Some("model_failed")), "error");
        assert_eq!(storage_severity("assistantFinalized", Some("blocked"), None), "info");
        assert_eq!(storage_severity("assistantFinalized", Some("blocked"), Some("model_failed")), "error");
        assert_eq!(storage_severity("assistantFinalized", Some("failed"), None), "error");
        assert_eq!(storage_severity("toolResult", Some("blocked"), None), "error");
    }

    #[test]
    fn one_error_written_to_two_files_is_one_row() {
        // Every `errorOccurred` is durable, so it lands in the daily execution
        // log AND in errors.log. With no eventId the index minted a synthetic
        // one from the file and line, so the same error arrived twice under two
        // ids — the duplicated row the Runtime Logs timeline showed. The events
        // table already keys on event_id with INSERT OR REPLACE; a real id is
        // the whole fix.
        let paths = temp_paths("double-write");
        let error = json!({
            "type": "errorOccurred",
            "eventId": "evt-1755577600000000000-7",
            "timestamp": "2026-08-19T04:06:40-04:00",
            "sessionId": "sess-1",
            "requestId": "chat-1",
            "code": "MODEL_LOAD_FAILED",
            "message": "llama-server did not become ready",
        });
        write_jsonl(&paths.logs.join("execution-2026-08-19.log"), &[error.clone()]);
        write_jsonl(&paths.logs.join("errors.log"), &[error]);

        rebuild_logs_index_for_paths(&paths).unwrap();
        let results = query_logs_index_for_paths(&paths, LogsQuery::default()).unwrap();
        assert_eq!(results.events.len(), 1, "one error, one row");
        assert_eq!(results.events[0].event_id, "evt-1755577600000000000-7");
        assert_eq!(
            results.events[0].timestamp.as_deref(),
            Some("2026-08-19T04:06:40-04:00"),
        );
    }

    #[test]
    fn two_crashes_that_read_alike_stay_two_rows() {
        // The trap on the other side: 56 llama-server crashes in one file, each
        // a separate process, differing only in the pid inside the message. An
        // index that collapsed them by content would report one blip and hide
        // 55 real crashes. Distinct ids keep them distinct.
        let paths = temp_paths("distinct-crashes");
        let crash = |id: &str, pid: u32| {
            json!({
                "type": "errorOccurred",
                "eventId": id,
                "timestamp": "2026-08-19T04:06:40-04:00",
                "code": "MODEL_LOAD_FAILED",
                "message": format!("llama-server exited unexpectedly (pid={pid})"),
            })
        };
        write_jsonl(
            &paths.logs.join("errors.log"),
            &[crash("evt-a", 21052), crash("evt-b", 21331), crash("evt-c", 21874)],
        );

        rebuild_logs_index_for_paths(&paths).unwrap();
        let results = query_logs_index_for_paths(&paths, LogsQuery::default()).unwrap();
        assert_eq!(results.events.len(), 3);
    }

    #[test]
    fn query_ingests_incrementally_without_manual_rebuild() {
        let paths = temp_paths("incremental");
        let log = paths.logs.join("execution-2026-06-26.log");
        write_jsonl(&log, &[sample_runtime_event("event-a", "ToolResult")]);

        // No rebuild call: the first query must self-index.
        let first = query_logs_index_for_paths(&paths, LogsQuery::default()).unwrap();
        assert_eq!(first.events.len(), 1);

        // Appended lines are picked up by the next query via tail ingest.
        append_jsonl(&log, &[sample_runtime_event("event-b", "ToolResult")]);
        let second = query_logs_index_for_paths(&paths, LogsQuery::default()).unwrap();
        assert_eq!(second.events.len(), 2);
    }

    #[test]
    fn session_stamped_events_are_returned_without_a_session_file() {
        let paths = temp_paths("session-stamp");
        let mut stamped = sample_runtime_event("event-stamped", "ToolResult");
        stamped["sessionId"] = json!("sess-123");
        let other = sample_runtime_event("event-other", "ToolResult");
        write_jsonl(
            &paths.logs.join("execution-2026-06-26.log"),
            &[stamped, other],
        );

        let results = query_logs_index_for_paths(
            &paths,
            LogsQuery {
                session_id: Some("sess-123".to_string()),
                ..LogsQuery::default()
            },
        )
        .unwrap();

        assert_eq!(results.events.len(), 1);
        assert_eq!(results.events[0].event_id, "event-stamped");
        assert_eq!(results.events[0].session_id.as_deref(), Some("sess-123"));
    }

    #[test]
    fn action_log_jsonl_is_indexed() {
        let paths = temp_paths("action-log");
        write_jsonl(
            &paths.logs.join("action-log.jsonl"),
            &[json!({
                "type": "autonomousActionLogged",
                "timestamp": "2026-06-26T12:00:00Z",
                "requestId": "request-action",
                "summary": "autonomous action allowed"
            })],
        );

        let report = rebuild_logs_index_for_paths(&paths).unwrap();
        let results = query_logs_index_for_paths(
            &paths,
            LogsQuery {
                text: Some("autonomous action".to_string()),
                ..LogsQuery::default()
            },
        )
        .unwrap();

        assert!(report
            .source_files
            .iter()
            .any(|file| file == "action-log.jsonl"));
        assert_eq!(results.events.len(), 1);
        assert_eq!(results.events[0].log_ref.log_file_ref, "action-log.jsonl");
    }

    #[test]
    fn logs_index_skips_low_value_stream_chunks_by_default() {
        let paths = temp_paths("stream-skip");
        write_jsonl(
            &paths.logs.join("execution-2026-06-26.log"),
            &[
                json!({ "type": "tokenCount", "requestId": "request-a", "count": 1 }),
                sample_runtime_event("event-visible", "VisibleText"),
                sample_runtime_event("event-reasoning", "Reasoning"),
                json!({ "type": "reasoningStep", "requestId": "request-a", "content": "hidden" }),
                sample_runtime_event("event-permission", "PermissionRequired"),
                sample_runtime_event("event-tool", "ToolResult"),
            ],
        );

        rebuild_logs_index_for_paths(&paths).unwrap();
        let results = query_logs_index_for_paths(&paths, LogsQuery::default()).unwrap();
        let event_types = results
            .events
            .iter()
            .map(|event| event.event_type.as_str())
            .collect::<Vec<_>>();

        assert!(!event_types.contains(&"tokenCount"));
        assert!(!event_types.contains(&"VisibleText"));
        assert!(!event_types.contains(&"Reasoning"));
        assert!(!event_types.contains(&"reasoningStep"));
        assert!(event_types.contains(&"PermissionRequired"));
        assert!(event_types.contains(&"ToolResult"));
    }

    #[test]
    fn index_rebuild_skips_malformed_lines_with_warning() {
        let paths = temp_paths("malformed");
        let path = paths.logs.join("execution-2026-06-26.log");
        fs::write(
            &path,
            format!(
                "{}\n{{not json}}\n",
                sample_runtime_event("event-a", "ToolResult")
            ),
        )
        .unwrap();

        let report = rebuild_logs_index_for_paths(&paths).unwrap();
        let results = query_logs_index_for_paths(&paths, LogsQuery::default()).unwrap();

        assert_eq!(report.indexed_records, 1);
        assert_eq!(report.warning_count, 1);
        assert_eq!(results.warnings.len(), 1);
        assert!(results.warnings[0].message.contains("malformed"));
    }

    #[test]
    fn index_rebuild_silently_excludes_legacy_execution_log_lines() {
        let paths = temp_paths("legacy-excluded");
        let path = paths.logs.join("execution-2026-06-04.log");
        fs::write(
            &path,
            format!(
                "[2026-06-04T21:33:49.698-04:00] [securityTamperDetected] [ExecutionStream] {{\"legacy\":true}}\n{}\n",
                sample_runtime_event("event-a", "ToolResult")
            ),
        )
        .unwrap();

        let report = rebuild_logs_index_for_paths(&paths).unwrap();
        let results = query_logs_index_for_paths(&paths, LogsQuery::default()).unwrap();

        assert_eq!(report.indexed_records, 1);
        assert_eq!(report.warning_count, 0);
        assert!(results.warnings.is_empty());
        assert_eq!(results.events.len(), 1);
        assert_eq!(results.events[0].event_id, "event-a");
    }

    #[test]
    fn index_rebuild_does_not_modify_source_logs() {
        let paths = temp_paths("readonly");
        let path = paths.logs.join("execution-2026-06-26.log");
        write_jsonl(&path, &[sample_runtime_event("event-a", "ToolResult")]);
        let before = fs::read(&path).unwrap();

        rebuild_logs_index_for_paths(&paths).unwrap();
        rebuild_logs_index_for_paths(&paths).unwrap();

        assert_eq!(fs::read(&path).unwrap(), before);
    }

    #[test]
    fn query_by_request_id_returns_related_events() {
        let paths = temp_paths("request");
        write_jsonl(
            &paths.logs.join("execution-2026-06-26.log"),
            &[
                sample_runtime_event("event-a", "ToolResult"),
                json!({ "type": "permissionRequested", "timestamp": "2026-06-26T12:01:00Z", "requestId": "other" }),
            ],
        );
        rebuild_logs_index_for_paths(&paths).unwrap();

        let results = query_logs_index_for_paths(
            &paths,
            LogsQuery {
                request_id: Some("request-a".to_string()),
                ..LogsQuery::default()
            },
        )
        .unwrap();

        assert_eq!(results.events.len(), 1);
        assert_eq!(results.events[0].request_id.as_deref(), Some("request-a"));
    }

    #[test]
    fn query_by_run_id_returns_ordered_events() {
        let paths = temp_paths("run");
        let mut late = sample_runtime_event("event-b", "ToolResult");
        late["sequence"] = json!(2);
        late["timestamp"] = json!("2026-06-26T12:00:02Z");
        let mut early = sample_runtime_event("event-a", "RunStatusChanged");
        early["sequence"] = json!(1);
        early["timestamp"] = json!("2026-06-26T12:00:01Z");
        write_jsonl(&paths.logs.join("execution-2026-06-26.log"), &[late, early]);
        rebuild_logs_index_for_paths(&paths).unwrap();

        let results = query_logs_index_for_paths(
            &paths,
            LogsQuery {
                run_id: Some("run-a".to_string()),
                ..LogsQuery::default()
            },
        )
        .unwrap();

        assert_eq!(
            results
                .events
                .iter()
                .map(|event| event.event_id.as_str())
                .collect::<Vec<_>>(),
            vec!["event-a", "event-b"]
        );
    }

    #[test]
    fn query_by_tool_call_id_returns_tool_events() {
        let paths = temp_paths("tool");
        write_jsonl(
            &paths.logs.join("execution-2026-06-26.log"),
            &[sample_runtime_event("event-a", "ToolResult")],
        );
        rebuild_logs_index_for_paths(&paths).unwrap();

        let results = query_logs_index_for_paths(
            &paths,
            LogsQuery {
                tool_call_id: Some("tool-a".to_string()),
                ..LogsQuery::default()
            },
        )
        .unwrap();

        assert_eq!(results.events[0].tool_call_id.as_deref(), Some("tool-a"));
    }

    #[test]
    fn query_by_event_type_filters_correctly() {
        let paths = temp_paths("event-type");
        write_jsonl(
            &paths.logs.join("execution-2026-06-26.log"),
            &[
                sample_runtime_event("event-a", "ToolResult"),
                sample_runtime_event("event-b", "RunStatusChanged"),
            ],
        );
        rebuild_logs_index_for_paths(&paths).unwrap();

        let results = query_logs_index_for_paths(
            &paths,
            LogsQuery {
                event_type: Some("RunStatusChanged".to_string()),
                ..LogsQuery::default()
            },
        )
        .unwrap();

        assert_eq!(results.events.len(), 1);
        assert_eq!(results.events[0].event_id, "event-b");
    }

    #[test]
    fn query_by_status_or_cause_filters_correctly() {
        let paths = temp_paths("status-cause");
        write_jsonl(
            &paths.logs.join("execution-2026-06-26.log"),
            &[sample_runtime_event("event-a", "ToolResult")],
        );
        rebuild_logs_index_for_paths(&paths).unwrap();

        let by_status = query_logs_index_for_paths(
            &paths,
            LogsQuery {
                status: Some("failed".to_string()),
                ..LogsQuery::default()
            },
        )
        .unwrap();
        let by_cause = query_logs_index_for_paths(
            &paths,
            LogsQuery {
                cause: Some("feedback_barrier".to_string()),
                ..LogsQuery::default()
            },
        )
        .unwrap();

        assert_eq!(by_status.events.len(), 1);
        assert_eq!(by_cause.events.len(), 1);
    }

    #[test]
    fn preview_search_matches_capped_preview() {
        let paths = temp_paths("search");
        write_jsonl(
            &paths.logs.join("execution-2026-06-26.log"),
            &[sample_runtime_event("event-a", "ToolResult")],
        );
        rebuild_logs_index_for_paths(&paths).unwrap();

        let results = query_logs_index_for_paths(
            &paths,
            LogsQuery {
                text: Some("structured correction".to_string()),
                ..LogsQuery::default()
            },
        )
        .unwrap();

        assert_eq!(results.events.len(), 1);
        assert!(results.events[0].raw_preview.len() <= PREVIEW_CAP_CHARS);
    }

    #[test]
    fn event_detail_returns_safe_payload_and_provenance() {
        let paths = temp_paths("detail");
        write_jsonl(
            &paths.logs.join("execution-2026-06-26.log"),
            &[sample_runtime_event("event-a", "ToolResult")],
        );
        rebuild_logs_index_for_paths(&paths).unwrap();

        let detail = get_log_event_detail_for_paths(&paths, "event-a")
            .unwrap()
            .unwrap();

        assert_eq!(detail.event.event_id, "event-a");
        assert_eq!(
            detail.correlation_ids.provenance_id.as_deref(),
            Some("prov-a")
        );
        assert!(detail.provenance.get("rawInputRef").is_some());
        assert!(detail.payload_preview.len() <= PREVIEW_CAP_CHARS);
    }

    #[test]
    fn raw_refs_are_not_expanded_by_default() {
        let paths = temp_paths("refs");
        write_jsonl(
            &paths.logs.join("provenance/provenance-2026-06-26.jsonl"),
            &[sample_runtime_event("event-a", "RuntimeNormalized")],
        );
        rebuild_logs_index_for_paths(&paths).unwrap();

        let detail = get_log_event_detail_for_paths(&paths, "event-a")
            .unwrap()
            .unwrap();

        assert_eq!(detail.provenance["rawInputRef"], "ref://raw-input");
        assert!(!detail.safe_event_fields.to_string().contains("expanded"));
    }

    #[test]
    fn query_rows_do_not_serialize_safe_detail_payloads() {
        let paths = temp_paths("row-detail-separation");
        write_jsonl(
            &paths.logs.join("execution-2026-06-26.log"),
            &[sample_runtime_event("event-a", "ToolResult")],
        );
        rebuild_logs_index_for_paths(&paths).unwrap();

        let results = query_logs_index_for_paths(&paths, LogsQuery::default()).unwrap();
        let serialized = serde_json::to_string(&results.events[0]).unwrap();

        assert!(!serialized.contains("safeDetail"));
        assert!(!serialized.contains("commandOutput"));
        assert!(get_log_event_detail_for_paths(&paths, "event-a")
            .unwrap()
            .unwrap()
            .safe_event_fields
            .get("payload")
            .is_some());
    }

    #[test]
    fn tool_activity_groups_related_raw_tool_events_into_one_readable_item() {
        let paths = temp_paths("tool-activity");
        let tool_start = json!({
            "eventId": "event-start",
            "eventType": "ToolCallStarted",
            "timestamp": "2026-06-26T12:00:00Z",
            "requestId": "request-a",
            "runId": "run-a",
            "payload": {
                "toolCallId": "tool-a",
                "toolName": "run_command",
                "command": "Get-Content src\\App.tsx"
            }
        });
        let resumed = json!({
            "eventId": "event-resumed",
            "eventType": "ToolExecutionResumed",
            "timestamp": "2026-06-26T12:00:01Z",
            "requestId": "request-a",
            "runId": "run-a",
            "payload": {
                "toolCallId": "tool-a",
                "permission": "allowed"
            }
        });
        let result = json!({
            "eventId": "event-result",
            "eventType": "ToolResult",
            "timestamp": "2026-06-26T12:00:02Z",
            "requestId": "request-a",
            "runId": "run-a",
            "payload": {
                "toolCallId": "tool-a",
                "toolName": "run_command",
                "status": "success",
                "exitCode": 0,
                "result": "exited 0"
            }
        });
        write_jsonl(
            &paths.logs.join("execution-2026-06-26.log"),
            &[tool_start, resumed, result],
        );
        rebuild_logs_index_for_paths(&paths).unwrap();

        let response = list_session_activity_for_paths(
            &paths,
            LogsActivityQuery {
                category: Some("tools".to_string()),
                ..LogsActivityQuery::default()
            },
        )
        .unwrap();

        assert_eq!(response.items.len(), 1);
        let item = &response.items[0];
        assert_eq!(item.kind, RuntimeActivityKind::ToolExecution);
        assert_eq!(item.tool_call_id.as_deref(), Some("tool-a"));
        assert_eq!(item.title, "Tool executed: run_command");
        assert_eq!(item.primary_label.as_deref(), Some("Command"));
        assert_eq!(
            item.primary_value.as_deref(),
            Some("Get-Content src\\App.tsx")
        );
        assert_eq!(item.status.as_deref(), Some("success"));
        assert!(item.summary.contains("Permission: allowed"));
        assert_eq!(item.raw_event_refs.len(), 3);
    }

    #[test]
    fn production_shaped_tool_events_pair_started_and_result() {
        let paths = temp_paths("prod-shape");
        // Flat toolCallStarted (permission-broker family) + enveloped toolResult,
        // exactly as production writes them.
        let started = json!({
            "type": "toolCallStarted",
            "timestamp": "2026-07-06T10:00:00-04:00",
            "requestId": "chat-req-1",
            "toolCallId": "call-1",
            "toolName": "knowledge_query",
            "status": "pending",
            "origin": "agent-subprocess",
            "seq": 1
        });
        let result = json!({
            "eventId": "event-result-1",
            "eventType": "toolResult",
            "timestamp": "2026-07-06T10:00:03-04:00",
            "requestId": "chat-req-1",
            "runId": "chat-req-1",
            "seq": 5,
            "payload": {
                "ok": true,
                "toolCallId": "call-1",
                "toolName": "knowledge_query",
                "outputPreview": "output: hits found",
                "permission": "allowed"
            },
            "provenance": { "kind": "not_app_intervention", "reason": "pass_through" }
        });
        write_jsonl(
            &paths.logs.join("execution-2026-07-06.log"),
            &[started, result],
        );

        let response = list_session_activity_for_paths(
            &paths,
            LogsActivityQuery {
                category: Some("tools".to_string()),
                ..LogsActivityQuery::default()
            },
        )
        .unwrap();

        assert_eq!(response.items.len(), 1);
        let item = &response.items[0];
        assert_eq!(item.title, "Tool executed: knowledge_query");
        // payload.ok on the result wins over the started event's "pending".
        assert_eq!(item.status.as_deref(), Some("success"));
        assert!(item.summary.contains("Permission: allowed"));
        assert_eq!(item.raw_event_refs.len(), 2);
        assert_eq!(item.duration_ms, Some(3000));
    }

    #[test]
    fn flint_runtime_is_carried_into_readable_tool_activity() {
        let paths = temp_paths("flint-runtime");
        let executed = json!({
            "eventId": "event-flint-1",
            "eventType": "toolExecuted",
            "timestamp": "2026-07-13T10:00:00-04:00",
            "requestId": "chat-req-flint",
            "payload": {
                "ok": true,
                "toolCallId": "call-flint-1",
                "toolName": "run_command",
                "runtime": "flint",
                "status": "success",
                "targetView": { "summary": "bun test" },
                "output": {
                    "runtime": "flint",
                    "command": "bun test",
                    "exitCode": 0
                }
            }
        });
        write_jsonl(
            &paths.logs.join("execution-2026-07-13.log"),
            &[executed],
        );

        let response = list_session_activity_for_paths(
            &paths,
            LogsActivityQuery {
                category: Some("tools".to_string()),
                ..LogsActivityQuery::default()
            },
        )
        .unwrap();

        assert_eq!(response.items.len(), 1);
        assert_eq!(response.items[0].runtime.as_deref(), Some("flint"));
        assert_eq!(response.items[0].primary_value.as_deref(), Some("bun test"));
    }

    #[test]
    fn activity_detail_roundtrips_from_listed_id() {
        let paths = temp_paths("activity-detail");
        let started = json!({
            "type": "toolCallStarted",
            "timestamp": "2026-07-06T10:00:00-04:00",
            "requestId": "chat-req-1",
            "toolCallId": "call-1",
            "toolName": "read_file",
            "seq": 1
        });
        write_jsonl(&paths.logs.join("execution-2026-07-06.log"), &[started]);

        let response = list_session_activity_for_paths(
            &paths,
            LogsActivityQuery {
                category: Some("tools".to_string()),
                ..LogsActivityQuery::default()
            },
        )
        .unwrap();
        assert_eq!(response.items.len(), 1);

        let detail = get_activity_detail_for_paths(&paths, &response.items[0].id)
            .unwrap()
            .unwrap();
        assert_eq!(detail.activity.kind, RuntimeActivityKind::ToolExecution);
        assert_eq!(detail.raw_events.len(), 1);
        assert!(!detail.where_it_happened.is_empty());
    }

    #[test]
    fn selected_session_returns_only_events_matching_persisted_request_ids() {
        let paths = temp_paths("session-filter");
        let mut session_event = sample_runtime_event("event-session", "ToolResult");
        session_event["requestId"] = json!("request-session");
        session_event["provenance"]["requestId"] = json!("request-session");
        let mut other_event = sample_runtime_event("event-other", "ToolResult");
        other_event["requestId"] = json!("request-other");
        other_event["provenance"]["requestId"] = json!("request-other");
        write_jsonl(
            &paths.logs.join("execution-2026-06-26.log"),
            &[session_event, other_event],
        );
        fs::create_dir_all(&paths.sessions).unwrap();
        fs::write(
            paths.sessions.join("session-a.json"),
            json!({
                "sessionId": "session-a",
                "createdAt": "2026-06-26T19:30:00Z",
                "updatedAt": "2026-06-26T20:02:00Z",
                "title": "Adversarial Audit",
                "messages": [
                    { "id": "assistant-a", "role": "assistant", "content": "Done", "status": "complete", "requestId": "request-session" }
                ],
                "tokenCount": 0,
                "contextSize": 0,
                "compactBoundaryMessageCount": 0,
                "interactionMode": "agent"
            })
            .to_string(),
        )
        .unwrap();
        rebuild_logs_index_for_paths(&paths).unwrap();

        let results = query_logs_index_for_paths(
            &paths,
            LogsQuery {
                session_id: Some("session-a".to_string()),
                ..LogsQuery::default()
            },
        )
        .unwrap();

        assert_eq!(results.events.len(), 1);
        assert_eq!(results.events[0].event_id, "event-session");
    }

    #[test]
    fn unlinkable_session_reports_explanatory_warning() {
        let paths = temp_paths("session-unlinkable");
        write_jsonl(
            &paths.logs.join("execution-2026-06-26.log"),
            &[sample_runtime_event("event-a", "ToolResult")],
        );
        // No session file on disk and no stamped events for this id.
        let response = list_session_activity_for_paths(
            &paths,
            LogsActivityQuery {
                session_id: Some("sess-missing".to_string()),
                ..LogsActivityQuery::default()
            },
        )
        .unwrap();

        assert!(response.items.is_empty());
        assert!(response
            .warnings
            .iter()
            .any(|warning| warning.warning_id == "logs-session-unlinkable"));
    }

    #[test]
    fn missing_log_directory_returns_empty_result_not_error() {
        let paths = temp_paths("missing");
        fs::remove_dir_all(&paths.logs).unwrap();

        let report = rebuild_logs_index_for_paths(&paths).unwrap();
        let results = query_logs_index_for_paths(&paths, LogsQuery::default()).unwrap();

        assert_eq!(report.indexed_records, 0);
        assert!(results.events.is_empty());
    }

    #[test]
    fn repeated_rebuild_is_idempotent() {
        let paths = temp_paths("idempotent");
        write_jsonl(
            &paths.logs.join("execution-2026-06-26.log"),
            &[sample_runtime_event("event-a", "ToolResult")],
        );

        let first = rebuild_logs_index_for_paths(&paths).unwrap();
        let second = rebuild_logs_index_for_paths(&paths).unwrap();
        let results = query_logs_index_for_paths(&paths, LogsQuery::default()).unwrap();

        assert_eq!(first.indexed_records, second.indexed_records);
        assert_eq!(results.events.len(), 1);
    }

    #[test]
    fn related_events_include_runtime_and_provenance_by_correlation() {
        let paths = temp_paths("related");
        let mut provenance = sample_runtime_event("event-b", "RuntimeNormalized");
        provenance["sequence"] = json!(2);
        write_jsonl(
            &paths.logs.join("execution-2026-06-26.log"),
            &[sample_runtime_event("event-a", "ToolResult")],
        );
        write_jsonl(
            &paths.logs.join("provenance/provenance-2026-06-26.jsonl"),
            &[provenance],
        );
        rebuild_logs_index_for_paths(&paths).unwrap();

        let results = query_related_logs_for_paths(&paths, "event-a").unwrap();

        assert_eq!(results.events.len(), 2);
        assert!(results
            .events
            .iter()
            .any(|event| event.event_id == "event-b"));
    }

    #[test]
    fn related_events_sort_by_timestamp_then_sequence() {
        let paths = temp_paths("related-order");
        let mut second = sample_runtime_event("event-b", "ToolResult");
        second["sequence"] = json!(2);
        let mut first = sample_runtime_event("event-a", "ToolResult");
        first["sequence"] = json!(1);
        write_jsonl(
            &paths.logs.join("execution-2026-06-26.log"),
            &[second, first],
        );
        rebuild_logs_index_for_paths(&paths).unwrap();

        let results = query_related_logs_for_paths(&paths, "event-b").unwrap();

        assert_eq!(
            results
                .events
                .iter()
                .map(|event| event.event_id.as_str())
                .collect::<Vec<_>>(),
            vec!["event-a", "event-b"]
        );
    }

    #[test]
    fn candidate_to_tool_call_correlation_is_queryable() {
        let paths = temp_paths("candidate");
        write_jsonl(
            &paths.logs.join("execution-2026-06-26.log"),
            &[sample_runtime_event("event-a", "ToolCallCandidate")],
        );
        rebuild_logs_index_for_paths(&paths).unwrap();

        let results = query_logs_index_for_paths(
            &paths,
            LogsQuery {
                candidate_id: Some("candidate-a".to_string()),
                tool_call_id: Some("tool-a".to_string()),
                ..LogsQuery::default()
            },
        )
        .unwrap();

        assert_eq!(results.events.len(), 1);
    }

    #[test]
    fn permission_decision_correlation_is_queryable() {
        let paths = temp_paths("permission");
        write_jsonl(
            &paths.logs.join("execution-2026-06-26.log"),
            &[sample_runtime_event("event-a", "PermissionRequired")],
        );
        rebuild_logs_index_for_paths(&paths).unwrap();

        let results = query_logs_index_for_paths(
            &paths,
            LogsQuery {
                permission_decision_id: Some("permission-a".to_string()),
                ..LogsQuery::default()
            },
        )
        .unwrap();

        assert_eq!(results.events.len(), 1);
    }

    #[test]
    fn feedback_barrier_events_are_queryable() {
        let paths = temp_paths("barrier");
        write_jsonl(
            &paths.logs.join("execution-2026-06-26.log"),
            &[sample_runtime_event("event-a", "StructuredCorrection")],
        );
        rebuild_logs_index_for_paths(&paths).unwrap();

        let results = query_logs_index_for_paths(
            &paths,
            LogsQuery {
                cause: Some("feedback_barrier".to_string()),
                ..LogsQuery::default()
            },
        )
        .unwrap();

        assert_eq!(results.events[0].event_type, "StructuredCorrection");
    }

    #[test]
    fn previews_are_capped() {
        let paths = temp_paths("cap");
        write_jsonl(
            &paths.logs.join("execution-2026-06-26.log"),
            &[sample_runtime_event("event-a", "ToolResult")],
        );
        rebuild_logs_index_for_paths(&paths).unwrap();
        let results = query_logs_index_for_paths(&paths, LogsQuery::default()).unwrap();

        assert!(results.events[0].raw_preview.len() <= PREVIEW_CAP_CHARS);
        assert!(results.events[0].summary.len() <= PREVIEW_CAP_CHARS + 64);
    }

    #[test]
    fn full_raw_command_output_not_returned_by_default() {
        let paths = temp_paths("raw-output");
        write_jsonl(
            &paths.logs.join("execution-2026-06-26.log"),
            &[sample_runtime_event("event-a", "ToolResult")],
        );
        rebuild_logs_index_for_paths(&paths).unwrap();
        let detail = get_log_event_detail_for_paths(&paths, "event-a")
            .unwrap()
            .unwrap();

        assert!(!detail
            .safe_event_fields
            .to_string()
            .contains(&"secret-token=abc123".repeat(50)));
    }

    #[test]
    fn secret_like_payload_is_redacted_or_marked_redacted() {
        let paths = temp_paths("secret");
        write_jsonl(
            &paths.logs.join("execution-2026-06-26.log"),
            &[sample_runtime_event("event-a", "ToolResult")],
        );
        rebuild_logs_index_for_paths(&paths).unwrap();
        let detail = get_log_event_detail_for_paths(&paths, "event-a")
            .unwrap()
            .unwrap();

        assert_eq!(detail.redaction_state, "redacted");
        assert!(detail.safe_event_fields.to_string().contains("[redacted]"));
    }

    #[test]
    fn query_rejects_paths_outside_app_log_root() {
        let paths = temp_paths("path-reject");

        let err = query_logs_index_for_paths(
            &paths,
            LogsQuery {
                log_file: Some("../outside.log".to_string()),
                ..LogsQuery::default()
            },
        )
        .unwrap_err();

        assert!(matches!(err, crate::commands::CommandError::LogsFailed(_)));
    }

    #[test]
    fn log_category_tools_matches_tool_events() {
        let paths = temp_paths("category-tools");
        write_jsonl(
            &paths.logs.join("execution-2026-06-28.log"),
            &[sample_runtime_event("event-tool", "ToolResult")],
        );
        rebuild_logs_index_for_paths(&paths).unwrap();
        let results = query_logs_index_for_paths(
            &paths,
            LogsQuery {
                category: Some("tools".to_string()),
                ..LogsQuery::default()
            },
        )
        .unwrap();

        assert_eq!(results.events.len(), 1);
        assert_eq!(results.events[0].event_type, "ToolResult");
    }

    fn finalized_event(
        event_id: &str,
        session_id: &str,
        request_id: &str,
        timestamp: &str,
        state: &str,
    ) -> Value {
        json!({
            "schemaVersion": 1,
            "eventId": event_id,
            "eventType": "requestFinalized",
            "timestamp": timestamp,
            "sessionId": session_id,
            "requestId": request_id,
            "runId": request_id,
            "sequence": 9,
            "source": "runtime",
            "visibility": "timeline",
            "payload": {
                "state": state,
                "reason": format!("{state}_reason"),
                "taskResult": state,
                "unresolvedIncidents": [],
                "recoveredIncidents": [],
                "attentionState": "none",
                "currentAttention": [],
                "finalTurnId": request_id
            },
            "provenance": { "kind": "notAppIntervention", "reason": "runtimeStatus" }
        })
    }

    #[test]
    fn activity_pagination_is_newest_first_and_cursor_reaches_older_history() {
        let paths = temp_paths("activity-pagination-newest");
        write_jsonl(
            &paths.logs.join("execution-2026-08-01.log"),
            &[
                finalized_event("old", "sess-page", "req-old", "2026-08-01T10:00:00Z", "completed"),
                finalized_event("new", "sess-page", "req-new", "2026-08-01T11:00:00Z", "completed"),
            ],
        );

        let first = list_session_activity_for_paths(
            &paths,
            LogsActivityQuery {
                session_id: Some("sess-page".to_string()),
                limit: Some(1),
                ..LogsActivityQuery::default()
            },
        )
        .unwrap();
        assert_eq!(first.items.len(), 1);
        assert_eq!(first.items[0].request_id.as_deref(), Some("req-new"));
        assert!(first.has_more);
        let cursor = first.next_cursor.clone().expect("older page cursor");

        let second = list_session_activity_for_paths(
            &paths,
            LogsActivityQuery {
                session_id: Some("sess-page".to_string()),
                limit: Some(1),
                cursor: Some(cursor),
                ..LogsActivityQuery::default()
            },
        )
        .unwrap();
        assert_eq!(second.items.len(), 1);
        assert_eq!(second.items[0].request_id.as_deref(), Some("req-old"));
        assert!(!second.has_more);
    }

    #[test]
    fn mixed_timezone_events_and_activity_pages_use_actual_instant_order() {
        let paths = temp_paths("mixed-offset-time");
        write_jsonl(
            &paths.logs.join("execution-2026-08-01.log"),
            &[
                finalized_event("middle", "sess-offset", "req-middle", "2026-08-01T10:30:00-04:00", "completed"),
                finalized_event("latest", "sess-offset", "req-latest", "2026-08-01T09:00:00-07:00", "completed"),
                finalized_event("earliest", "sess-offset", "req-earliest", "2026-08-01T12:00:00Z", "completed"),
            ],
        );
        let raw = query_logs_index_for_paths(&paths, LogsQuery::default()).unwrap();
        assert_eq!(
            raw.events.iter().map(|event| event.event_id.as_str()).collect::<Vec<_>>(),
            ["earliest", "middle", "latest"],
            "SQL must sort by UTC instant even when text ordering is inverted"
        );

        let query = |cursor: Option<String>| {
            list_session_activity_for_paths(
                &paths,
                LogsActivityQuery {
                    session_id: Some("sess-offset".into()),
                    limit: Some(1),
                    cursor,
                    ..Default::default()
                },
            )
            .unwrap()
        };
        let first = query(None);
        assert_eq!(first.coverage.from.as_deref(), Some("2026-08-01T12:00:00Z"));
        assert_eq!(first.coverage.through.as_deref(), Some("2026-08-01T09:00:00-07:00"));
        assert_eq!(first.items[0].request_id.as_deref(), Some("req-latest"));
        let second = query(first.next_cursor.clone());
        assert_eq!(second.items[0].request_id.as_deref(), Some("req-middle"));
        let third = query(second.next_cursor);
        assert_eq!(third.items[0].request_id.as_deref(), Some("req-earliest"));
        assert!(!third.has_more);

        // A cursor from a removed activity must still use the same comparison
        // as the sort. The phantom cursor is 14:00 UTC, between middle/latest
        // and earliest, despite its lexical value being greater than "09:00".
        let mut phantom = first.items[0].clone();
        phantom.id = "request-final|no-longer-present".to_string();
        phantom.started_at = Some("2026-08-01T14:00:00Z".to_string());
        let fallback = query(Some(encode_activity_cursor(&phantom)));
        assert_eq!(fallback.items.len(), 1);
        assert_eq!(fallback.items[0].request_id.as_deref(), Some("req-earliest"));
        assert!(!fallback.has_more);
    }

    #[test]
    fn mixed_timezone_tool_events_use_instant_order_for_start_finish() {
        let paths = temp_paths("mixed-offset-tool");
        let events = [
            json!({
                "eventId": "tool-start", "eventType": "toolCallStarted",
                "timestamp": "2026-08-01T08:00:00-04:00", "sessionId": "sess-tool-offset",
                "requestId": "req-tool", "runId": "req-tool", "sequence": 1,
                "payload": {"toolCallId":"call-offset","toolName":"read_file"}
            }),
            json!({
                "eventId": "tool-finish", "eventType": "toolExecuted",
                "timestamp": "2026-08-01T11:00:00Z", "sessionId": "sess-tool-offset",
                "requestId": "req-tool", "runId": "req-tool", "sequence": 2,
                "payload": {"toolCallId":"call-offset","toolName":"read_file","status":"success","ok":true}
            }),
        ];
        write_jsonl(&paths.logs.join("execution-2026-08-01.log"), &events);
        let response = list_session_activity_for_paths(
            &paths,
            LogsActivityQuery { session_id: Some("sess-tool-offset".into()), ..Default::default() },
        ).unwrap();
        assert_eq!(response.items.len(), 1);
        let tool = &response.items[0];
        assert_eq!(tool.started_at.as_deref(), Some("2026-08-01T11:00:00Z"));
        assert_eq!(tool.finished_at.as_deref(), Some("2026-08-01T08:00:00-04:00"));
        let detail = get_activity_detail_for_paths(&paths, &tool.id).unwrap().unwrap();
        assert_eq!(
            detail.raw_events.iter().map(|event| event.event.event_id.as_str()).collect::<Vec<_>>(),
            ["tool-finish", "tool-start"]
        );
    }

    #[test]
    fn equal_instants_with_different_offsets_do_not_disappear_between_pages() {
        let paths = temp_paths("equivalent-offset-pagination");
        write_jsonl(
            &paths.logs.join("execution-2026-08-01.log"),
            &[
                finalized_event("event-a", "sess-equal", "req-a", "2026-08-01T12:00:00Z", "completed"),
                finalized_event("event-b", "sess-equal", "req-b", "2026-08-01T08:00:00-04:00", "completed"),
            ],
        );
        let first = list_session_activity_for_paths(
            &paths,
            LogsActivityQuery {
                session_id: Some("sess-equal".into()),
                limit: Some(1),
                ..Default::default()
            },
        ).unwrap();
        assert_eq!(first.items.len(), 1);
        assert_eq!(first.items[0].id, "request-final|event-b");
        assert!(first.has_more);
        let second = list_session_activity_for_paths(
            &paths,
            LogsActivityQuery {
                session_id: Some("sess-equal".into()),
                limit: Some(1),
                cursor: first.next_cursor,
                ..Default::default()
            },
        ).unwrap();
        assert_eq!(second.items.len(), 1);
        assert_eq!(second.items[0].id, "request-final|event-a");
        assert!(!second.has_more);
    }

    #[test]
    fn default_page_of_193_activities_starts_at_true_latest_activity() {
        let paths = temp_paths("activity-193-latest");
        let values = (1..=193)
            .map(|index| {
                let zero = index - 1;
                finalized_event(
                    &format!("terminal-{index:03}"),
                    "sess-193",
                    &format!("req-{index:03}"),
                    &format!(
                        "2026-08-01T10:{:02}:{:02}Z",
                        (zero / 60) % 60,
                        zero % 60
                    ),
                    "completed",
                )
            })
            .collect::<Vec<_>>();
        write_jsonl(&paths.logs.join("execution-2026-08-01.log"), &values);

        let response = list_session_activity_for_paths(
            &paths,
            LogsActivityQuery {
                session_id: Some("sess-193".to_string()),
                ..LogsActivityQuery::default()
            },
        )
        .unwrap();

        assert_eq!(response.count, 193);
        assert_eq!(response.items.len(), 50);
        assert_eq!(response.items[0].request_id.as_deref(), Some("req-193"));
        assert_eq!(response.items[0].id, "request-final|terminal-193");
        assert!(response.has_more);
        assert!(response.next_cursor.is_some());
    }

    #[test]
    fn page_boundary_expands_to_keep_one_request_lifecycle_together() {
        let paths = temp_paths("activity-page-request-boundary");
        let assistant = json!({
            "eventId": "answer-a",
            "eventType": "assistantFinalized",
            "timestamp": "2026-08-02T11:00:00Z",
            "sessionId": "sess-boundary",
            "requestId": "req-a",
            "runId": "req-a",
            "sequence": 8,
            "source": "runtime",
            "visibility": "chat",
            "payload": { "status": "finalized", "content": "done" }
        });
        write_jsonl(
            &paths.logs.join("execution-2026-08-02.log"),
            &[
                finalized_event("older", "sess-boundary", "req-b", "2026-08-02T10:00:00Z", "completed"),
                assistant,
                finalized_event("terminal-a", "sess-boundary", "req-a", "2026-08-02T11:00:01Z", "completed"),
            ],
        );
        let page = list_session_activity_for_paths(
            &paths,
            LogsActivityQuery {
                session_id: Some("sess-boundary".to_string()),
                limit: Some(1),
                ..LogsActivityQuery::default()
            },
        )
        .unwrap();
        assert_eq!(page.items.len(), 2, "request lifecycle should not split at page limit");
        assert!(page.items.iter().all(|item| item.request_id.as_deref() == Some("req-a")));
        assert!(page.has_more);
    }

    #[test]
    fn readable_search_hydrates_linked_repair_and_status_filter_uses_recovery_outcome() {
        let paths = temp_paths("activity-search-repair");
        let values = [
            json!({
                "eventId": "repair-start", "eventType": "toolCallStarted",
                "timestamp": "2026-08-03T10:00:00Z", "sessionId": "sess-repair",
                "requestId": "req-repair", "runId": "req-repair", "sequence": 1,
                "source": "runtime", "payload": {"toolCallId":"call-original","toolName":"edit_file","command":"replace NEEDLE in auth.rs","attemptId":"attempt-1"}
            }),
            json!({
                "eventId": "repair-failed", "eventType": "toolExecuted",
                "timestamp": "2026-08-03T10:00:01Z", "sessionId": "sess-repair",
                "requestId": "req-repair", "runId": "req-repair", "sequence": 2,
                "source": "runtime", "payload": {"toolCallId":"call-original","toolName":"edit_file","ok":false,"status":"failed","attemptId":"attempt-1","repairedByToolCallId":"call-repair","structuredFailure":{"cause":"expected_text_changed"}}
            }),
            json!({
                "eventId": "repair-success", "eventType": "toolExecuted",
                "timestamp": "2026-08-03T10:00:02Z", "sessionId": "sess-repair",
                "requestId": "req-repair", "runId": "req-repair", "sequence": 3,
                "source": "runtime", "payload": {"toolCallId":"call-repair","toolName":"edit_file","ok":true,"status":"success","attemptId":"attempt-2","parentAttemptId":"attempt-1","repairsToolCallId":"call-original","result":"updated auth.rs"}
            }),
        ];
        write_jsonl(&paths.logs.join("execution-2026-08-03.log"), &values);
        let response = list_session_activity_for_paths(
            &paths,
            LogsActivityQuery {
                session_id: Some("sess-repair".to_string()),
                text: Some("NEEDLE".to_string()),
                status: Some("recovered".to_string()),
                ..LogsActivityQuery::default()
            },
        )
        .unwrap();
        assert_eq!(response.items.len(), 1);
        let item = &response.items[0];
        assert_eq!(item.recovery_outcome.as_deref(), Some("recovered"));
        assert_eq!(item.event_severity.as_deref(), Some("error"));
        assert_eq!(item.attention_state.as_deref(), Some("none"));
        assert_eq!(item.raw_event_refs.len(), 3);
        assert!(item.related_attempts.iter().any(|attempt| attempt.attempt_id.as_deref() == Some("attempt-2")));
        assert!(response
            .summary
            .as_ref()
            .unwrap()
            .recovered_incidents
            .iter()
            .any(|incident| incident == "call-original"));

        let detail = get_activity_detail_for_paths(&paths, &item.id).unwrap().unwrap();
        assert_eq!(detail.activity.recovery_outcome.as_deref(), Some("recovered"));
        assert!(detail.raw_events.iter().any(|event| event.event.event_id == "repair-success"));
    }

    #[test]
    fn unrelated_success_does_not_mark_failed_tool_recovered() {
        let paths = temp_paths("activity-unrelated-success");
        write_jsonl(
            &paths.logs.join("execution-2026-08-04.log"),
            &[
                json!({
                    "eventId":"failed-a","eventType":"toolExecuted","timestamp":"2026-08-04T10:00:00Z",
                    "sessionId":"sess-unrelated","requestId":"req-u","runId":"req-u","sequence":1,"source":"runtime",
                    "payload":{"toolCallId":"call-a","toolName":"edit_file","ok":false,"status":"failed","attemptId":"attempt-a"}
                }),
                json!({
                    "eventId":"success-b","eventType":"toolExecuted","timestamp":"2026-08-04T10:00:01Z",
                    "sessionId":"sess-unrelated","requestId":"req-u","runId":"req-u","sequence":2,"source":"runtime",
                    "payload":{"toolCallId":"call-b","toolName":"read_file","ok":true,"status":"success","attemptId":"attempt-b"}
                }),
            ],
        );
        let response = list_session_activity_for_paths(
            &paths,
            LogsActivityQuery { session_id: Some("sess-unrelated".into()), ..Default::default() },
        )
        .unwrap();
        let failed = response.items.iter().find(|item| item.tool_call_id.as_deref() == Some("call-a")).unwrap();
        assert_eq!(failed.recovery_outcome.as_deref(), Some("unresolved"));
        assert!(!failed.related_attempts.iter().any(|attempt| attempt.tool_call_id.as_deref() == Some("call-b")));
    }

    #[test]
    fn session_summary_uses_terminal_record_and_missing_terminal_is_unknown() {
        let completed_paths = temp_paths("summary-terminal");
        write_jsonl(
            &completed_paths.logs.join("execution-2026-08-05.log"),
            &[finalized_event("terminal", "sess-summary", "req-summary", "2026-08-05T10:00:00Z", "cancelled")],
        );
        let completed = list_session_activity_for_paths(
            &completed_paths,
            LogsActivityQuery { session_id: Some("sess-summary".into()), ..Default::default() },
        )
        .unwrap();
        let summary = completed.summary.unwrap();
        assert_eq!(summary.state, "cancelled");
        assert_eq!(summary.task_result.as_deref(), Some("cancelled"));
        assert_eq!(summary.final_turn_id.as_deref(), Some("req-summary"));
        assert!(summary.coverage.complete);

        let missing_paths = temp_paths("summary-missing-terminal");
        write_jsonl(
            &missing_paths.logs.join("execution-2026-08-05.log"),
            &[json!({
                "eventId":"answer-only","eventType":"assistantFinalized","timestamp":"2026-08-05T11:00:00Z",
                "sessionId":"sess-missing-terminal","requestId":"req-answer","runId":"req-answer","sequence":1,"source":"runtime",
                "payload":{"status":"finalized"}
            })],
        );
        let missing = list_session_activity_for_paths(
            &missing_paths,
            LogsActivityQuery { session_id: Some("sess-missing-terminal".into()), ..Default::default() },
        )
        .unwrap();
        let summary = missing.summary.unwrap();
        assert_eq!(summary.state, "unknown");
        assert_eq!(summary.reason.as_deref(), Some("outcome_not_recorded"));
        assert!(summary.task_result.is_none());
    }

    #[test]
    fn global_parser_warning_does_not_become_selected_session_failure_or_incomplete_coverage() {
        let paths = temp_paths("warning-scope");
        let path = paths.logs.join("execution-2026-08-06.log");
        let good = finalized_event("terminal", "sess-warning", "req-warning", "2026-08-06T10:00:00Z", "completed");
        fs::write(&path, format!("{good}\n")).unwrap();
        let unrelated = paths.logs.join("execution-2026-08-07.log");
        fs::write(&unrelated, "{broken-json\n").unwrap();

        let selected = list_session_activity_for_paths(
            &paths,
            LogsActivityQuery { session_id: Some("sess-warning".into()), ..Default::default() },
        )
        .unwrap();
        assert!(selected.warnings.is_empty());
        assert!(selected.coverage.complete);
        assert!(selected.coverage.missing_sources.is_empty());

        let global = list_session_activity_for_paths(&paths, LogsActivityQuery::default()).unwrap();
        assert!(!global.warnings.is_empty());
        assert!(!global.coverage.complete);
        assert!(global.coverage.missing_sources.is_empty(), "malformed lines are not missing files");

        // A malformed line in a file containing the selected session is
        // relevant source coverage evidence, although its session is unknown.
        fs::write(&path, format!("{good}\n{{broken-json\n")).unwrap();
        let selected = list_session_activity_for_paths(
            &paths,
            LogsActivityQuery { session_id: Some("sess-warning".into()), ..Default::default() },
        ).unwrap();
        assert_eq!(selected.warnings.len(), 1);
        assert!(selected.warnings[0].log_file_ref.as_deref().unwrap().contains("execution-2026-08-06.log"));
        assert!(!selected.coverage.complete);
        assert!(selected.coverage.missing_sources.is_empty());

        let raw = query_logs_index_for_paths(
            &paths,
            LogsQuery { session_id: Some("sess-warning".into()), ..Default::default() },
        ).unwrap();
        assert_eq!(raw.warnings.len(), 1);
        let facets = list_log_facets_for_paths(
            &paths,
            LogsQuery { session_id: Some("sess-warning".into()), ..Default::default() },
        ).unwrap();
        assert_eq!(facets.warnings.len(), 1);
    }

    #[test]
    fn request_finalization_detail_keeps_terminal_kind_and_large_history_is_reachable() {
        let paths = temp_paths("large-history");
        let values = (0..2_000)
            .map(|index| {
                finalized_event(
                    &format!("terminal-{index}"),
                    "sess-large",
                    &format!("req-{index}"),
                    &format!("2026-08-07T{:02}:{:02}:{:02}Z", (index / 3600) % 24, (index / 60) % 60, index % 60),
                    "completed",
                )
            })
            .collect::<Vec<_>>();
        write_jsonl(&paths.logs.join("execution-2026-08-07.log"), &values);
        let started = std::time::Instant::now();
        let response = list_session_activity_for_paths(
            &paths,
            LogsActivityQuery { session_id: Some("sess-large".into()), limit: Some(50), ..Default::default() },
        )
        .unwrap();
        assert_eq!(response.count, 2_000);
        assert_eq!(response.coverage.event_count, 2_000);
        assert!(response.has_more);
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        let detail = get_activity_detail_for_paths(&paths, &response.items[0].id).unwrap().unwrap();
        assert_eq!(detail.activity.kind, RuntimeActivityKind::RequestFinalization);
    }

    /// Manual timing probe. Point it at a real data root with
    /// `CODE_DWELLER_PROBE_ROOT=<path>`; it defaults to `~/.codedweller` on the
    /// machine running it and does nothing when that root is absent. Set
    /// `CODE_DWELLER_PROBE_SESSION` to time a specific session's tools query.
    #[test]
    #[ignore = "manual probe against a local production data root"]
    fn real_data_probe() {
        let root = match std::env::var("CODE_DWELLER_PROBE_ROOT") {
            Ok(value) if !value.trim().is_empty() => std::path::PathBuf::from(value.trim()),
            _ => match std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")) {
                Ok(home) if !home.trim().is_empty() => {
                    std::path::PathBuf::from(home.trim()).join(".codedweller")
                }
                _ => return,
            },
        };
        if !root.exists() {
            return;
        }
        let paths =
            CodeDwellerPaths::from_roots(root.clone(), "probe".to_string(), root.join("project"));
        let start = std::time::Instant::now();
        let report = rebuild_logs_index_for_paths(&paths).unwrap();
        eprintln!(
            "rebuild: {} events from {} files in {:?} ({} warnings)",
            report.indexed_records,
            report.source_files.len(),
            start.elapsed(),
            report.warning_count
        );

        if let Ok(session_id) = std::env::var("CODE_DWELLER_PROBE_SESSION") {
            let start = std::time::Instant::now();
            let response = list_session_activity_for_paths(
                &paths,
                LogsActivityQuery {
                    session_id: Some(session_id),
                    category: Some("tools".to_string()),
                    ..LogsActivityQuery::default()
                },
            )
            .unwrap();
            eprintln!(
                "session tools query: {} items (count {}) in {:?}",
                response.items.len(),
                response.count,
                start.elapsed()
            );
            for item in response.items.iter().take(5) {
                eprintln!("  - {} | {} | {:?}", item.title, item.summary, item.status);
            }
        }

        let start = std::time::Instant::now();
        let all = list_session_activity_for_paths(
            &paths,
            LogsActivityQuery {
                category: Some("overview".to_string()),
                limit: Some(50),
                ..LogsActivityQuery::default()
            },
        )
        .unwrap();
        eprintln!(
            "all-session overview: {} of {} in {:?}; category counts {:?}",
            all.items.len(),
            all.count,
            start.elapsed(),
            all.facets.category_counts
        );

        // Incremental follow-up query should be near-instant.
        let start = std::time::Instant::now();
        let _ = query_logs_index_for_paths(&paths, LogsQuery::default()).unwrap();
        eprintln!("warm re-query in {:?}", start.elapsed());
    }

    #[test]
    fn category_mapping_is_typed_not_substring_based() {
        // A planner event whose *summary text* mentions tools must not land in
        // the tools category — the event name decides.
        assert_eq!(storage_category("runDelegated"), "planner");
        assert_eq!(storage_category("toolCallStarted"), "tools");
        assert_eq!(storage_category("permissionGranted"), "permissions");
        assert_eq!(storage_category("modelRequestPrepared"), "model_reasoning");
        assert_eq!(storage_category("assistantFinalized"), "model_reasoning");
        assert_eq!(storage_category("errorOccurred"), "errors");
        assert_eq!(storage_category("runStatusChanged"), "runtime");
        assert_eq!(storage_category("browserNavigated"), "tools");
        assert_eq!(
            storage_severity("toolResult", Some("failed"), None),
            "error"
        );
        assert_eq!(storage_severity("toolResult", None, None), "info");
        assert_eq!(storage_severity("toolResult", Some("fulfilled"), None), "info");
        assert_eq!(storage_severity("toolResult", Some("unblocked"), None), "info");
        assert_eq!(storage_severity("toolResult", Some("success"), Some("error_recovered")), "info");
        assert_eq!(storage_severity("toolResult", None, Some("errorless")), "info");
        assert_eq!(storage_severity("toolResult", Some("validationFailed"), None), "error");
        assert_eq!(storage_severity("toolResult", None, Some("APIError")), "error");
        assert_eq!(storage_severity("toolResult", None, Some("requester_pending")), "warning");
        assert_eq!(storage_severity("toolResult", Some("blocked"), None), "error");
        assert_eq!(storage_severity("permissionDenied", None, None), "error");
    }
}
