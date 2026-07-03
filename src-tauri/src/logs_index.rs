use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
};
use tauri::State;
use uuid::Uuid;

const INDEX_VERSION: u32 = 1;
const PREVIEW_CAP_CHARS: usize = 512;
const DETAIL_CAP_CHARS: usize = 4096;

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
pub struct LogsIndexFile {
    pub version: u32,
    pub built_at: String,
    pub source_root: String,
    pub source_files: Vec<String>,
    pub events: Vec<LogEventRecord>,
    pub warnings: Vec<LogIndexWarning>,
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
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "camelCase")]
pub enum RuntimeActivityKind {
    ToolExecution,
    PermissionDecision,
    Error,
    ModelRun,
    FinalAnswer,
    RawEvent,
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
    pub title: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<String>,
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
pub struct LogsActivityFacets {
    pub categories: Vec<String>,
    pub statuses: Vec<String>,
    pub kinds: Vec<RuntimeActivityKind>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogsActivityResponse {
    pub items: Vec<RuntimeActivityItem>,
    pub count: usize,
    pub limit: usize,
    pub has_more: bool,
    pub facets: LogsActivityFacets,
    pub warnings: Vec<LogIndexWarning>,
    pub index_path: String,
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

pub fn rebuild_logs_index_for_paths(paths: &CodeDwellerPaths) -> CommandResult<LogsRebuildReport> {
    let files = source_log_files(paths)?;
    let mut events = Vec::new();
    let mut warnings = Vec::new();
    for file in &files {
        ingest_file(paths, file, &mut events, &mut warnings)?;
    }
    events.sort_by(compare_log_events);
    let source_files = files
        .iter()
        .filter_map(|path| log_file_ref(paths, path).ok())
        .collect::<Vec<_>>();
    let index = LogsIndexFile {
        version: INDEX_VERSION,
        built_at: Local::now().to_rfc3339(),
        source_root: paths.logs.to_string_lossy().to_string(),
        source_files,
        events,
        warnings: warnings.clone(),
    };
    let index_path = index_path(paths);
    if let Some(parent) = index_path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| CommandError::LogsFailed(format!("create logs index dir: {error}")))?;
    }
    fs::write(
        &index_path,
        serde_json::to_vec_pretty(&index)
            .map_err(|error| CommandError::SerializationFailed(error.to_string()))?,
    )
    .map_err(|error| CommandError::LogsFailed(format!("write logs index: {error}")))?;
    Ok(LogsRebuildReport {
        index_path: index_path.to_string_lossy().to_string(),
        indexed_records: index.events.len(),
        source_files: index.source_files,
        warning_count: warnings.len(),
        warnings,
    })
}

pub fn query_logs_index_for_paths(
    paths: &CodeDwellerPaths,
    query: LogsQuery,
) -> CommandResult<LogsQueryResult> {
    validate_log_file_filter(&query.log_file)?;
    let index = read_index(paths)?;
    let session_ids = session_correlation_ids(paths, &query.session_id)?;
    let text = query.text.as_ref().map(|value| value.to_ascii_lowercase());
    let mut events = index
        .events
        .into_iter()
        .filter(|event| matches_session(event, session_ids.as_ref()))
        .filter(|event| matches_category(event, &query.category))
        .filter(|event| matches_option(&event.request_id, &query.request_id))
        .filter(|event| matches_option(&event.run_id, &query.run_id))
        .filter(|event| matches_option(&event.tool_call_id, &query.tool_call_id))
        .filter(|event| matches_option(&event.candidate_id, &query.candidate_id))
        .filter(|event| {
            matches_option(&event.permission_decision_id, &query.permission_decision_id)
        })
        .filter(|event| matches_option(&event.provenance_id, &query.provenance_id))
        .filter(|event| matches_text(&event.event_type, &query.event_type))
        .filter(|event| matches_option(&event.status, &query.status))
        .filter(|event| matches_option(&event.cause, &query.cause))
        .filter(|event| {
            query
                .date
                .as_ref()
                .map(|date| event.log_ref.log_file_ref.contains(date))
                .unwrap_or(true)
        })
        .filter(|event| {
            query
                .log_file
                .as_ref()
                .map(|file| event.log_ref.log_file_ref == normalize_ref(file))
                .unwrap_or(true)
        })
        .filter(|event| {
            text.as_ref()
                .map(|needle| {
                    event.summary.to_ascii_lowercase().contains(needle)
                        || event.raw_preview.to_ascii_lowercase().contains(needle)
                })
                .unwrap_or(true)
        })
        .collect::<Vec<_>>();
    events.sort_by(compare_log_events);
    if let Some(limit) = query.limit {
        events.truncate(limit);
    }
    let warnings = index.warnings;
    let events = events
        .into_iter()
        .map(row_without_detail)
        .collect::<Vec<_>>();
    Ok(LogsQueryResult {
        events,
        warnings,
        stale: false,
        index_path: index_path(paths).to_string_lossy().to_string(),
    })
}

pub fn list_log_facets_for_paths(
    paths: &CodeDwellerPaths,
    query: LogsQuery,
) -> CommandResult<LogsFacetResult> {
    validate_log_file_filter(&query.log_file)?;
    let index = read_index(paths)?;
    let session_ids = session_correlation_ids(paths, &query.session_id)?;
    let mut categories = HashSet::new();
    let mut event_types = HashSet::new();
    let mut statuses = HashSet::new();
    let mut causes = HashSet::new();
    let mut log_files = HashSet::new();

    for event in index
        .events
        .iter()
        .filter(|event| matches_session(event, session_ids.as_ref()))
    {
        categories.insert(category_for_event(event).to_string());
        event_types.insert(event.event_type.clone());
        if let Some(status) = &event.status {
            statuses.insert(status.clone());
        }
        if let Some(cause) = &event.cause {
            causes.insert(cause.clone());
        }
        log_files.insert(event.log_ref.log_file_ref.clone());
    }

    Ok(LogsFacetResult {
        categories: sorted_set(categories),
        event_types: sorted_set(event_types),
        statuses: sorted_set(statuses),
        causes: sorted_set(causes),
        log_files: sorted_set(log_files),
        warnings: index.warnings,
        index_path: index_path(paths).to_string_lossy().to_string(),
    })
}

pub fn get_log_event_detail_for_paths(
    paths: &CodeDwellerPaths,
    event_id: &str,
) -> CommandResult<Option<LogEventDetail>> {
    let index = read_index(paths)?;
    Ok(index
        .events
        .into_iter()
        .find(|event| event.event_id == event_id)
        .map(|event| {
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
        }))
}

pub fn query_related_logs_for_paths(
    paths: &CodeDwellerPaths,
    event_id: &str,
) -> CommandResult<LogsQueryResult> {
    let index = read_index(paths)?;
    let Some(seed) = index
        .events
        .iter()
        .find(|event| event.event_id == event_id)
        .cloned()
    else {
        return Ok(LogsQueryResult {
            events: Vec::new(),
            warnings: index.warnings,
            stale: false,
            index_path: index_path(paths).to_string_lossy().to_string(),
        });
    };
    let mut events = index
        .events
        .into_iter()
        .filter(|event| {
            shares(&event.request_id, &seed.request_id)
                || shares(&event.run_id, &seed.run_id)
                || shares(&event.tool_call_id, &seed.tool_call_id)
                || shares(&event.candidate_id, &seed.candidate_id)
                || shares(&event.permission_decision_id, &seed.permission_decision_id)
                || shares(&event.provenance_id, &seed.provenance_id)
        })
        .collect::<Vec<_>>();
    events.sort_by(compare_log_events);
    let events = events
        .into_iter()
        .map(row_without_detail)
        .collect::<Vec<_>>();
    Ok(LogsQueryResult {
        events,
        warnings: Vec::new(),
        stale: false,
        index_path: index_path(paths).to_string_lossy().to_string(),
    })
}

pub fn list_session_activity_for_paths(
    paths: &CodeDwellerPaths,
    query: LogsActivityQuery,
) -> CommandResult<LogsActivityResponse> {
    validate_log_file_filter(&query.log_file)?;
    let index = read_index(paths)?;
    let session_ids = session_correlation_ids(paths, &query.session_id)?;
    let text = query.text.as_ref().map(|value| value.to_ascii_lowercase());
    let mut events = index
        .events
        .iter()
        .filter(|event| matches_session(event, session_ids.as_ref()))
        .filter(|event| {
            query
                .log_file
                .as_ref()
                .map(|file| event.log_ref.log_file_ref == normalize_ref(file))
                .unwrap_or(true)
        })
        .filter(|event| {
            text.as_ref()
                .map(|needle| {
                    event.summary.to_ascii_lowercase().contains(needle)
                        || event.raw_preview.to_ascii_lowercase().contains(needle)
                        || event.event_type.to_ascii_lowercase().contains(needle)
                })
                .unwrap_or(true)
        })
        .cloned()
        .collect::<Vec<_>>();
    events.sort_by(compare_log_events);

    let session_id = query
        .session_id
        .as_ref()
        .filter(|value| !value.trim().is_empty())
        .cloned();
    let mut items = derive_activity_items(&events, session_id);
    let facets = activity_facets(&items);
    if let Some(category) = query
        .category
        .as_ref()
        .filter(|value| !value.trim().is_empty())
    {
        items.retain(|item| matches_activity_category(item, category));
    } else {
        items.retain(|item| item.kind != RuntimeActivityKind::RawEvent);
    }
    items.sort_by(compare_activity_items);
    let count = items.len();
    let limit = query.limit.unwrap_or(50).max(1);
    let has_more = count > limit;
    items.truncate(limit);
    Ok(LogsActivityResponse {
        items,
        count,
        limit,
        has_more,
        facets,
        warnings: index.warnings,
        index_path: index_path(paths).to_string_lossy().to_string(),
    })
}

pub fn get_activity_detail_for_paths(
    paths: &CodeDwellerPaths,
    activity_id: &str,
) -> CommandResult<Option<RuntimeActivityDetail>> {
    let index = read_index(paths)?;
    let mut events = index.events.clone();
    events.sort_by(compare_log_events);
    let items = derive_activity_items(&events, None);
    let normalized_target = normalize_activity_session_part(activity_id);
    let Some(activity) = items.into_iter().find(|item| {
        item.id == activity_id || normalize_activity_session_part(&item.id) == normalized_target
    }) else {
        return Ok(None);
    };
    let raw_events = activity
        .raw_event_refs
        .iter()
        .filter_map(|event_ref| {
            let event_id = event_ref.event_id.as_ref()?;
            index
                .events
                .iter()
                .find(|event| &event.event_id == event_id)
                .cloned()
        })
        .map(|event| {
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
        })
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

fn derive_activity_items(
    events: &[LogEventRecord],
    session_id: Option<String>,
) -> Vec<RuntimeActivityItem> {
    let mut items = Vec::new();
    let mut consumed = HashSet::new();
    let mut tool_groups: HashMap<String, Vec<LogEventRecord>> = HashMap::new();

    for event in events.iter().filter(|event| is_tool_activity_event(event)) {
        let key = event
            .tool_call_id
            .clone()
            .or_else(|| event.request_id.clone())
            .or_else(|| event.run_id.clone())
            .unwrap_or_else(|| raw_position_key(event));
        tool_groups.entry(key).or_default().push(event.clone());
    }

    for mut group in tool_groups.into_values() {
        group.sort_by(compare_log_events);
        for event in &group {
            consumed.insert(event.event_id.clone());
        }
        items.push(tool_activity_from_events(&group, session_id.clone()));
    }

    for event in events {
        if consumed.contains(&event.event_id) {
            continue;
        }
        if is_permission_event(event) {
            consumed.insert(event.event_id.clone());
            items.push(single_event_activity(
                event,
                session_id.clone(),
                RuntimeActivityKind::PermissionDecision,
                "Permissions",
                "Permission decision",
            ));
        } else if is_error_activity_event(event) {
            consumed.insert(event.event_id.clone());
            items.push(single_event_activity(
                event,
                session_id.clone(),
                RuntimeActivityKind::Error,
                "Errors",
                "Error",
            ));
        } else if is_final_answer_event(event) {
            consumed.insert(event.event_id.clone());
            items.push(single_event_activity(
                event,
                session_id.clone(),
                RuntimeActivityKind::FinalAnswer,
                "Overview",
                "Final answer",
            ));
        } else if is_model_event(event) {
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

    for event in events {
        items.push(single_event_activity(
            event,
            session_id.clone(),
            RuntimeActivityKind::RawEvent,
            "Raw Events",
            &humanize_type(&event.event_type),
        ));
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
            &["payload", "tool_name"],
            &["payload", "tool"],
            &["payload", "name"],
            &["toolName"],
            &["tool"],
            &["name"],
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
    .or_else(|| best_path_from_events(events));
    let permission = permission_status(events);
    let status = activity_status(events).or_else(|| {
        exit_code(events).map(|code| if code == 0 { "success" } else { "failed" }.to_string())
    });
    let result = activity_result(events)
        .or_else(|| exit_code(events).map(|code| format!("exited {code}")))
        .unwrap_or_else(|| "result not recorded".to_string());
    let summary = format!(
        "{}{} · Permission: {} · Status: {} · Result: {}",
        tool_name,
        primary_value
            .as_ref()
            .map(|value| format!(" touched {value}"))
            .unwrap_or_default(),
        permission.unwrap_or_else(|| "not needed".to_string()),
        status.clone().unwrap_or_else(|| "recorded".to_string()),
        result
    );
    RuntimeActivityItem {
        id: stable_activity_id(
            "tool_execution",
            session_id.as_deref(),
            first,
            &first.tool_call_id,
        ),
        kind: RuntimeActivityKind::ToolExecution,
        category: "Tools".to_string(),
        session_id,
        run_id: first.run_id.clone().or_else(|| last.run_id.clone()),
        request_id: first.request_id.clone().or_else(|| last.request_id.clone()),
        tool_call_id: first
            .tool_call_id
            .clone()
            .or_else(|| last.tool_call_id.clone()),
        title: if tool_name == "Tool execution" {
            "Tool execution".to_string()
        } else {
            format!("Tool executed: {tool_name}")
        },
        summary,
        severity: status
            .as_ref()
            .map(|status| severity_for_status(status).to_string()),
        status,
        started_at: first.timestamp.clone(),
        finished_at: last.timestamp.clone(),
        duration_ms: duration_ms(first.timestamp.as_deref(), last.timestamp.as_deref()),
        primary_label: primary_value.as_ref().map(|_| "Command".to_string()),
        primary_value,
        raw_event_refs: events.iter().map(raw_event_ref).collect(),
    }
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
    RuntimeActivityItem {
        id: stable_activity_id(
            &format!("{kind:?}").to_ascii_lowercase(),
            session_id.as_deref(),
            event,
            &event.request_id,
        ),
        kind,
        category: category.to_string(),
        session_id,
        run_id: event.run_id.clone(),
        request_id: event.request_id.clone(),
        tool_call_id: event.tool_call_id.clone(),
        title,
        summary: clean_event_title(event),
        status: event.status.clone(),
        severity: Some(severity_for_log_event(event).to_string()),
        started_at: event.timestamp.clone(),
        finished_at: event.timestamp.clone(),
        duration_ms: None,
        primary_label: Some("Event type".to_string()),
        primary_value: Some(event.event_type.clone()),
        raw_event_refs: vec![raw_event_ref(event)],
    }
}

fn activity_facets(items: &[RuntimeActivityItem]) -> LogsActivityFacets {
    let mut categories = HashSet::new();
    let mut statuses = HashSet::new();
    let mut kinds = HashSet::new();
    for item in items {
        categories.insert(item.category.clone());
        if let Some(status) = &item.status {
            statuses.insert(status.clone());
        }
        kinds.insert(item.kind.clone());
    }
    LogsActivityFacets {
        categories: sorted_set(categories),
        statuses: sorted_set(statuses),
        kinds: kinds.into_iter().collect(),
    }
}

fn matches_activity_category(item: &RuntimeActivityItem, category: &str) -> bool {
    match category {
        "overview" => item.kind != RuntimeActivityKind::RawEvent,
        "tools" | "tool_calls" => item.kind == RuntimeActivityKind::ToolExecution,
        "permissions" => item.kind == RuntimeActivityKind::PermissionDecision,
        "errors" => {
            item.kind == RuntimeActivityKind::Error || item.severity.as_deref() == Some("error")
        }
        "model_reasoning" | "model_inference" => item.kind == RuntimeActivityKind::ModelRun,
        "raw_events" => item.kind == RuntimeActivityKind::RawEvent,
        _ => item.kind != RuntimeActivityKind::RawEvent,
    }
}

fn compare_activity_items(left: &RuntimeActivityItem, right: &RuntimeActivityItem) -> Ordering {
    left.started_at
        .cmp(&right.started_at)
        .then_with(|| left.id.cmp(&right.id))
}

fn is_tool_activity_event(event: &LogEventRecord) -> bool {
    let text = activity_haystack(event);
    event.tool_call_id.is_some()
        || text.contains("tool")
        || text.contains("permission_broker")
        || text.contains("run_command")
        || text.contains("read_file")
}

fn is_permission_event(event: &LogEventRecord) -> bool {
    activity_haystack(event).contains("permission")
}

fn is_error_activity_event(event: &LogEventRecord) -> bool {
    let text = activity_haystack(event);
    text.contains("error")
        || text.contains("fail")
        || text.contains("failed")
        || text.contains("panic")
        || text.contains("timeout")
        || text.contains("denied")
        || text.contains("blocked")
}

fn is_model_event(event: &LogEventRecord) -> bool {
    let text = activity_haystack(event);
    text.contains("model") || text.contains("inference") || text.contains("reasoning")
}

fn is_final_answer_event(event: &LogEventRecord) -> bool {
    let text = activity_haystack(event);
    text.contains("finalanswer") || text.contains("final answer") || text.contains("assistantfinal")
}

fn activity_haystack(event: &LogEventRecord) -> String {
    format!(
        "{} {} {} {} {}",
        event.event_type,
        event.status.as_deref().unwrap_or_default(),
        event.cause.as_deref().unwrap_or_default(),
        event.summary,
        event.raw_preview
    )
    .to_ascii_lowercase()
}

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

fn activity_result(events: &[LogEventRecord]) -> Option<String> {
    first_activity_string(
        events,
        &[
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
    .or_else(|| {
        let text = events
            .iter()
            .map(activity_haystack)
            .collect::<Vec<_>>()
            .join(" ");
        ["denied", "blocked", "allowed", "approved", "requested"]
            .iter()
            .find(|needle| text.contains(**needle))
            .map(|value| (*value).to_string())
    })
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

fn best_path_from_events(events: &[LogEventRecord]) -> Option<String> {
    events.iter().find_map(|event| {
        let text = format!("{} {}", event.summary, event.raw_preview);
        text.match_indices("src\\")
            .next()
            .map(|(index, _)| {
                text[index..]
                    .split(['"', '\'', ',', '}', ' '])
                    .next()
                    .unwrap_or("")
                    .to_string()
            })
            .filter(|value| !value.is_empty())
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

fn stable_activity_id(
    prefix: &str,
    session_id: Option<&str>,
    event: &LogEventRecord,
    correlation: &Option<String>,
) -> String {
    [
        prefix.to_string(),
        session_id.unwrap_or("no-session").to_string(),
        event
            .run_id
            .as_deref()
            .or(event.request_id.as_deref())
            .unwrap_or("no-run")
            .to_string(),
        correlation
            .as_deref()
            .unwrap_or("no-correlation")
            .to_string(),
        raw_position_key(event),
    ]
    .into_iter()
    .map(|part| sanitize_id_part(&part))
    .collect::<Vec<_>>()
    .join(":")
}

fn raw_position_key(event: &LogEventRecord) -> String {
    format!(
        "{}:{}:{}",
        event.log_ref.log_file_ref, event.log_ref.line_number, event.log_ref.byte_offset
    )
}

fn sanitize_id_part(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

fn normalize_activity_session_part(activity_id: &str) -> String {
    let mut parts = activity_id.split(':').collect::<Vec<_>>();
    if parts.len() > 1 {
        parts[1] = "no-session";
    }
    parts.join(":")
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

fn severity_for_log_event(event: &LogEventRecord) -> &'static str {
    if is_error_activity_event(event) {
        "error"
    } else if event
        .status
        .as_deref()
        .map(|status| severity_for_status(status) == "warning")
        .unwrap_or(false)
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
    let reasoning_count = raw_events
        .iter()
        .filter(|detail| activity_haystack(&detail.event).contains("reasoning"))
        .count();
    let tool_event_count = raw_events
        .iter()
        .filter(|detail| is_tool_activity_event(&detail.event))
        .count();
    let mut lines = Vec::new();
    if let Some(started_at) = &activity.started_at {
        lines.push(format!("Started: {started_at}"));
    }
    if let Some(finished_at) = &activity.finished_at {
        lines.push(format!("Finished: {finished_at}"));
    }
    if reasoning_count > 0 {
        lines.push(format!("Reasoning: {reasoning_count} steps recorded"));
    }
    if tool_event_count > 0 {
        lines.push(format!("Tool events: {tool_event_count} raw events"));
    }
    if lines.is_empty() {
        lines.push("No related timeline records were found.".to_string());
    }
    lines
}

fn activity_technical_lines(activity: &RuntimeActivityItem) -> Vec<String> {
    vec![
        format!("Activity id: {}", activity.id),
        format!("Kind: {:?}", activity.kind),
        format!(
            "Status: {}",
            activity.status.as_deref().unwrap_or("not recorded")
        ),
        format!("Raw events: {}", activity.raw_event_refs.len()),
    ]
}

fn row_without_detail(mut event: LogEventRecord) -> LogEventRecord {
    event.safe_detail = Value::Null;
    event
}

fn session_correlation_ids(
    paths: &CodeDwellerPaths,
    session_id: &Option<String>,
) -> CommandResult<Option<HashSet<String>>> {
    let Some(session_id) = session_id.as_ref().filter(|value| !value.trim().is_empty()) else {
        return Ok(None);
    };
    if session_id.contains('/') || session_id.contains('\\') || session_id.contains("..") {
        return Err(CommandError::LogsFailed(
            "session_id must be a saved session identifier".to_string(),
        ));
    }
    let path = paths.sessions.join(format!("{session_id}.json"));
    if !path.exists() {
        return Ok(Some(HashSet::new()));
    }
    let value = serde_json::from_slice::<Value>(
        &fs::read(&path)
            .map_err(|error| CommandError::LogsFailed(format!("read session: {error}")))?,
    )
    .map_err(|error| CommandError::SerializationFailed(error.to_string()))?;
    let mut ids = HashSet::new();
    collect_session_correlation_ids(&value, &mut ids);
    Ok(Some(ids))
}

fn collect_session_correlation_ids(value: &Value, ids: &mut HashSet<String>) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                if matches!(key.as_str(), "requestId" | "runId" | "toolCallId") {
                    if let Some(text) = value.as_str().filter(|text| !text.trim().is_empty()) {
                        ids.insert(text.to_string());
                    }
                }
                collect_session_correlation_ids(value, ids);
            }
        }
        Value::Array(values) => {
            for value in values {
                collect_session_correlation_ids(value, ids);
            }
        }
        _ => {}
    }
}

fn matches_session(event: &LogEventRecord, ids: Option<&HashSet<String>>) -> bool {
    let Some(ids) = ids else {
        return true;
    };
    if ids.is_empty() {
        return false;
    }
    [&event.request_id, &event.run_id, &event.tool_call_id]
        .into_iter()
        .any(|value| {
            value
                .as_ref()
                .map(|value| ids.contains(value))
                .unwrap_or(false)
        })
}

fn matches_category(event: &LogEventRecord, category: &Option<String>) -> bool {
    let Some(category) = category.as_ref().filter(|value| !value.trim().is_empty()) else {
        return true;
    };
    let haystack = format!(
        "{} {} {} {}",
        event.event_type,
        event.status.as_deref().unwrap_or_default(),
        event.cause.as_deref().unwrap_or_default(),
        event.summary
    )
    .to_ascii_lowercase();
    match category.as_str() {
        "errors" => {
            haystack.contains("error")
                || haystack.contains("fail")
                || haystack.contains("panic")
                || haystack.contains("timeout")
        }
        "tools" | "tool_calls" => haystack.contains("tool"),
        "permissions" => haystack.contains("permission"),
        "model_reasoning" | "model_inference" => {
            haystack.contains("model")
                || haystack.contains("inference")
                || haystack.contains("llama")
        }
        "planner_task_board" => {
            haystack.contains("plan")
                || haystack.contains("planner")
                || haystack.contains("taskboard")
                || haystack.contains("task board")
        }
        "raw_events" => true,
        _ => true,
    }
}

fn category_for_event(event: &LogEventRecord) -> &'static str {
    let haystack = format!(
        "{} {} {} {}",
        event.event_type,
        event.status.as_deref().unwrap_or_default(),
        event.cause.as_deref().unwrap_or_default(),
        event.summary
    )
    .to_ascii_lowercase();
    if haystack.contains("permission") {
        "Permissions"
    } else if haystack.contains("model")
        || haystack.contains("inference")
        || haystack.contains("llama")
    {
        "Model / inference"
    } else if haystack.contains("plan")
        || haystack.contains("planner")
        || haystack.contains("taskboard")
        || haystack.contains("task board")
    {
        "Planner / Task Board"
    } else if haystack.contains("error")
        || haystack.contains("fail")
        || haystack.contains("panic")
        || haystack.contains("timeout")
    {
        "Errors"
    } else if haystack.contains("tool") {
        "Tool calls"
    } else {
        "Raw events"
    }
}

fn sorted_set(values: HashSet<String>) -> Vec<String> {
    let mut values = values.into_iter().collect::<Vec<_>>();
    values.sort();
    values
}

fn list_log_files_for_paths(paths: &CodeDwellerPaths) -> CommandResult<LogsFileList> {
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
        index_path: index_path(paths).to_string_lossy().to_string(),
    })
}

fn ingest_file(
    paths: &CodeDwellerPaths,
    file: &Path,
    events: &mut Vec<LogEventRecord>,
    warnings: &mut Vec<LogIndexWarning>,
) -> CommandResult<()> {
    let handle = File::open(file)
        .map_err(|error| CommandError::LogsFailed(format!("open log file: {error}")))?;
    let mut reader = BufReader::new(handle);
    let mut line = String::new();
    let mut line_number = 0_u64;
    let mut byte_offset = 0_u64;
    let file_ref = log_file_ref(paths, file)?;
    loop {
        line.clear();
        let read = reader
            .read_line(&mut line)
            .map_err(|error| CommandError::LogsFailed(format!("read log line: {error}")))?;
        if read == 0 {
            break;
        }
        line_number += 1;
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            match serde_json::from_str::<Value>(trimmed) {
                Ok(value) => {
                    if is_indexable_log_value(&value) {
                        events.push(record_from_value(
                            value,
                            LogSourceRef {
                                log_file_ref: file_ref.clone(),
                                line_number,
                                byte_offset,
                            },
                        ));
                    }
                }
                Err(error) => warnings.push(LogIndexWarning {
                    warning_id: format!("logs-warning-{}", Uuid::new_v4()),
                    message: format!("malformed JSONL line skipped: {error}"),
                    log_file_ref: Some(file_ref.clone()),
                    line_number: Some(line_number),
                }),
            }
        }
        byte_offset += read as u64;
    }
    Ok(())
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
        .or_else(|| payload.get("correlation"));
    let provenance_correlation = provenance.get("correlationIds");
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

fn matches_option(actual: &Option<String>, expected: &Option<String>) -> bool {
    expected
        .as_ref()
        .map(|expected| actual.as_deref() == Some(expected.as_str()))
        .unwrap_or(true)
}

fn matches_text(actual: &str, expected: &Option<String>) -> bool {
    expected
        .as_ref()
        .map(|expected| actual.eq_ignore_ascii_case(expected))
        .unwrap_or(true)
}

fn shares(left: &Option<String>, right: &Option<String>) -> bool {
    left.is_some() && left == right
}

fn compare_log_events(left: &LogEventRecord, right: &LogEventRecord) -> Ordering {
    left.timestamp
        .cmp(&right.timestamp)
        .then_with(|| left.sequence.cmp(&right.sequence))
        .then_with(|| left.log_ref.log_file_ref.cmp(&right.log_ref.log_file_ref))
        .then_with(|| left.log_ref.line_number.cmp(&right.log_ref.line_number))
}

fn index_path(paths: &CodeDwellerPaths) -> PathBuf {
    paths.logs.join("index").join("runtime-log-index.json")
}

fn read_index(paths: &CodeDwellerPaths) -> CommandResult<LogsIndexFile> {
    let path = index_path(paths);
    if !path.exists() {
        return Ok(LogsIndexFile {
            version: INDEX_VERSION,
            built_at: Local::now().to_rfc3339(),
            source_root: paths.logs.to_string_lossy().to_string(),
            source_files: Vec::new(),
            events: Vec::new(),
            warnings: Vec::new(),
        });
    }
    let bytes = fs::read(&path)
        .map_err(|error| CommandError::LogsFailed(format!("read logs index: {error}")))?;
    serde_json::from_slice(&bytes)
        .map_err(|error| CommandError::LogsFailed(format!("parse logs index: {error}")))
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
    fn logs_search_finds_action_log_records() {
        let paths = temp_paths("action-search");
        write_jsonl(
            &paths.logs.join("action-log.jsonl"),
            &[json!({
                "type": "autonomousActionLogged",
                "timestamp": "2026-06-26T12:00:00Z",
                "requestId": "request-action",
                "summary": "permission broker allowed knowledge lookup"
            })],
        );
        rebuild_logs_index_for_paths(&paths).unwrap();

        let results = query_logs_index_for_paths(
            &paths,
            LogsQuery {
                text: Some("knowledge lookup".to_string()),
                ..LogsQuery::default()
            },
        )
        .unwrap();

        assert_eq!(results.events.len(), 1);
    }

    #[test]
    fn logs_search_finds_structured_failure_records() {
        let paths = temp_paths("structured-failure");
        write_jsonl(
            &paths.logs.join("execution-2026-06-26.log"),
            &[sample_runtime_event("event-failure", "StructuredFailure")],
        );
        rebuild_logs_index_for_paths(&paths).unwrap();

        let results = query_logs_index_for_paths(
            &paths,
            LogsQuery {
                text: Some("feedback_barrier".to_string()),
                ..LogsQuery::default()
            },
        )
        .unwrap();

        assert_eq!(results.events.len(), 1);
        assert_eq!(results.events[0].event_type, "StructuredFailure");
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
        let criterion = json!({
            "eventId": "event-criterion",
            "eventType": "ToolCriterionDeclared",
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
            &[criterion, resumed, result],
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
}
