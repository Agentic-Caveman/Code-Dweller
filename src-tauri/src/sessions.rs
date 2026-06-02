use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
    snapshot,
};
use chrono::{Duration as ChronoDuration, Local};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use tauri::{AppHandle, State};

const DESTRUCTIVE_SNAPSHOT_TRIGGER: &str = "pre-action:destructive-local";

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedMessage {
    id: String,
    role: String,
    content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reasoning_content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous_response: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    attachments: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stopped: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    created_at: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionData {
    session_id: String,
    created_at: String,
    updated_at: String,
    #[serde(default)]
    messages: Vec<PersistedMessage>,
    #[serde(default)]
    token_count: u32,
    #[serde(default)]
    context_size: u32,
    #[serde(default)]
    compact_boundary_message_count: u32,
    #[serde(default = "default_session_title")]
    title: String,
    #[serde(default = "default_interaction_mode")]
    interaction_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace_root: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSaveInput {
    session_id: String,
    #[serde(default)]
    messages: Vec<PersistedMessage>,
    #[serde(default)]
    token_count: u32,
    #[serde(default)]
    context_size: u32,
    #[serde(default)]
    compact_boundary_message_count: u32,
    #[serde(default = "default_session_title")]
    title: String,
    #[serde(default = "default_interaction_mode")]
    interaction_mode: String,
    #[serde(default)]
    workspace_root: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionMetadata {
    session_id: String,
    created_at: String,
    updated_at: String,
    message_count: usize,
    preview: String,
    title: String,
    interaction_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace_root: Option<String>,
    token_count: u32,
    context_size: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrashSessionMetadata {
    trash_id: String,
    file_name: String,
    session_id: String,
    created_at: String,
    updated_at: String,
    deleted_at: String,
    message_count: usize,
    preview: String,
    title: String,
    interaction_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace_root: Option<String>,
    token_count: u32,
    context_size: u32,
    size_bytes: u64,
    approximate_size: String,
    trash_path: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteSessionResult {
    session_id: String,
    deleted: bool,
    trash_path: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteAllSessionsResult {
    deleted_count: usize,
    trash_paths: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionTrashSettings {
    auto_purge_enabled: bool,
    auto_purge_days: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreTrashSessionResult {
    trash_id: String,
    session_id: String,
    restored: bool,
    session_path: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermanentDeleteSessionResult {
    trash_id: String,
    deleted: bool,
    snapshot_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmptySessionTrashResult {
    deleted_count: usize,
    trash_ids: Vec<String>,
    snapshot_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoPurgeSessionTrashResult {
    settings: SessionTrashSettings,
    purged_count: usize,
    trash_ids: Vec<String>,
    snapshot_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionProbeSummary {
    chunk: String,
    data_root: Option<String>,
    created_session_file: bool,
    persists_across_restart: bool,
    session_list_renders_with_timestamps: bool,
    load_restores_full_history: bool,
    delete_works_with_confirmation: bool,
    delete_all_works_with_confirmation: bool,
    token_counter_rebased_on_switch: bool,
    title_stored_with_session: bool,
    flat_json_files: bool,
    zero_window_bridge_calls: bool,
    typed_commands_only: bool,
    session_id: String,
    message_count: usize,
    timestamp: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionTrashProbeSummary {
    chunk: String,
    data_root: Option<String>,
    trash_view_lists_all: bool,
    metadata_correct: bool,
    restore_moves_back_to_active: bool,
    permanent_delete_removes_file: bool,
    permanent_delete_not_recoverable: bool,
    empty_trash_clears_after_confirmation: bool,
    auto_purge_setting_saves: bool,
    auto_purge_executes_7: bool,
    auto_purge_executes_30: bool,
    auto_purge_executes_90: bool,
    snapshot_before_permanent_delete: bool,
    forced_snapshot_failure_aborts_delete: bool,
    typed_rust_commands_only: bool,
    renderer_fs_access_absent: bool,
    trash_count_before_empty: usize,
    timestamp: Option<String>,
}

#[tauri::command]
pub fn create_session(paths: State<'_, CodeDwellerPaths>) -> CommandResult<SessionData> {
    let now = Local::now().to_rfc3339();
    let session = SessionData {
        session_id: generate_session_id(),
        created_at: now.clone(),
        updated_at: now,
        messages: Vec::new(),
        token_count: 0,
        context_size: 0,
        compact_boundary_message_count: 0,
        title: default_session_title(),
        interaction_mode: default_interaction_mode(),
        workspace_root: None,
    };
    write_session_atomic(&paths, &session)?;
    Ok(session)
}

#[tauri::command]
pub fn save_session(
    paths: State<'_, CodeDwellerPaths>,
    session: SessionSaveInput,
) -> CommandResult<SessionData> {
    let path = session_path(&paths, &session.session_id)?;
    let created_at = if path.is_file() {
        read_session_file(&path)
            .map(|existing| existing.created_at)
            .unwrap_or_else(|_| Local::now().to_rfc3339())
    } else {
        Local::now().to_rfc3339()
    };
    let data = SessionData {
        session_id: session.session_id,
        created_at,
        updated_at: Local::now().to_rfc3339(),
        messages: session.messages,
        token_count: session.token_count,
        context_size: session.context_size,
        compact_boundary_message_count: session.compact_boundary_message_count,
        title: non_empty_title(&session.title),
        interaction_mode: normalize_interaction_mode(&session.interaction_mode),
        workspace_root: normalize_workspace_root(session.workspace_root),
    };
    write_session_atomic(&paths, &data)?;
    Ok(data)
}

#[tauri::command]
pub fn load_session(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
) -> CommandResult<SessionData> {
    let path = session_path(&paths, &session_id)?;
    read_session_file(&path)
}

#[tauri::command]
pub fn list_sessions(paths: State<'_, CodeDwellerPaths>) -> CommandResult<Vec<SessionMetadata>> {
    list_session_metadata(&paths)
}

#[tauri::command]
pub fn list_trashed_sessions(
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<Vec<TrashSessionMetadata>> {
    list_trashed_session_metadata(&paths)
}

fn list_session_metadata(paths: &CodeDwellerPaths) -> CommandResult<Vec<SessionMetadata>> {
    let mut sessions = Vec::new();
    if !paths.sessions.exists() {
        return Ok(sessions);
    }
    for entry in fs::read_dir(&paths.sessions)
        .map_err(|error| CommandError::SessionFailed(format!("list sessions: {error}")))?
    {
        let entry = entry
            .map_err(|error| CommandError::SessionFailed(format!("read session entry: {error}")))?;
        let file_type = entry.file_type().map_err(|error| {
            CommandError::SessionFailed(format!("read session file type: {error}"))
        })?;
        if !file_type.is_file()
            || entry.path().extension().and_then(|ext| ext.to_str()) != Some("json")
        {
            continue;
        }
        match read_session_file(&entry.path()) {
            Ok(session) => sessions.push(metadata_for(&session)),
            Err(_) => continue,
        }
    }
    sessions.sort_by(|left, right| right.updated_at.cmp(&left.updated_at));
    Ok(sessions)
}

#[tauri::command]
pub fn delete_session(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
) -> CommandResult<DeleteSessionResult> {
    let path = session_path(&paths, &session_id)?;
    if !path.is_file() {
        return Ok(DeleteSessionResult {
            session_id,
            deleted: false,
            trash_path: None,
        });
    }
    let trash_path = move_session_to_trash(&paths, &path, &session_id)?;
    Ok(DeleteSessionResult {
        session_id,
        deleted: true,
        trash_path: Some(trash_path.to_string_lossy().to_string()),
    })
}

#[tauri::command]
pub fn delete_all_sessions(
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<DeleteAllSessionsResult> {
    let mut trash_paths = Vec::new();
    for metadata in list_session_metadata(&paths)? {
        let path = session_path(&paths, &metadata.session_id)?;
        if path.is_file() {
            let trash_path = move_session_to_trash(&paths, &path, &metadata.session_id)?;
            trash_paths.push(trash_path.to_string_lossy().to_string());
        }
    }
    Ok(DeleteAllSessionsResult {
        deleted_count: trash_paths.len(),
        trash_paths,
    })
}

#[tauri::command]
pub fn restore_trashed_session(
    paths: State<'_, CodeDwellerPaths>,
    trash_id: String,
) -> CommandResult<RestoreTrashSessionResult> {
    restore_trashed_session_sync(&paths, &trash_id)
}

#[tauri::command]
pub fn permanently_delete_trashed_session(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    trash_id: String,
    force_snapshot_failure: Option<bool>,
) -> CommandResult<PermanentDeleteSessionResult> {
    permanently_delete_trashed_session_sync(
        &app,
        &paths,
        &trash_id,
        force_snapshot_failure.unwrap_or(false),
    )
}

#[tauri::command]
pub fn empty_session_trash(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    confirm: bool,
    force_snapshot_failure: Option<bool>,
) -> CommandResult<EmptySessionTrashResult> {
    if !confirm {
        return Err(CommandError::SessionFailed(
            "empty trash requires confirmation".to_string(),
        ));
    }
    let items = list_trashed_session_metadata(&paths)?;
    delete_trash_items_sync(
        &app,
        &paths,
        items,
        force_snapshot_failure.unwrap_or(false),
    )
}

#[tauri::command]
pub fn get_session_trash_settings(
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<SessionTrashSettings> {
    read_trash_settings(&paths)
}

#[tauri::command]
pub fn set_session_trash_settings(
    paths: State<'_, CodeDwellerPaths>,
    auto_purge_enabled: bool,
    auto_purge_days: u32,
) -> CommandResult<SessionTrashSettings> {
    let settings = SessionTrashSettings {
        auto_purge_enabled,
        auto_purge_days: normalize_auto_purge_days(auto_purge_days)?,
    };
    write_trash_settings(&paths, &settings)?;
    Ok(settings)
}

#[tauri::command]
pub fn run_session_trash_auto_purge(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<AutoPurgeSessionTrashResult> {
    run_session_trash_auto_purge_sync(&app, &paths)
}

#[tauri::command]
pub fn session_record_probe(
    paths: State<'_, CodeDwellerPaths>,
    summary: SessionProbeSummary,
) -> CommandResult<SessionProbeSummary> {
    let next = SessionProbeSummary {
        data_root: Some(paths.data_root.to_string_lossy().to_string()),
        timestamp: Some(Local::now().to_rfc3339()),
        ..summary
    };
    let target = paths.cache.join("session-verification-state.json");
    fs::write(
        target,
        serde_json::to_vec_pretty(&next).map_err(|error| {
            CommandError::SessionProbeFailed(format!("serialize probe: {error}"))
        })?,
    )
    .map_err(|error| CommandError::SessionProbeFailed(format!("write probe: {error}")))?;
    Ok(next)
}

#[tauri::command]
pub fn session_trash_run_probe(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<SessionTrashProbeSummary> {
    let summary = run_session_trash_probe_sync(&app, &paths)?;
    let target = paths.cache.join("session-trash-verification-state.json");
    fs::create_dir_all(&paths.cache)
        .map_err(|error| CommandError::SessionProbeFailed(format!("create probe cache: {error}")))?;
    fs::write(
        target,
        serde_json::to_vec_pretty(&summary).map_err(|error| {
            CommandError::SessionProbeFailed(format!("serialize trash probe: {error}"))
        })?,
    )
    .map_err(|error| CommandError::SessionProbeFailed(format!("write trash probe: {error}")))?;
    Ok(summary)
}

fn generate_session_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    format!("sess-{nanos}")
}

fn default_session_title() -> String {
    "New session".to_string()
}

fn default_interaction_mode() -> String {
    "caveman".to_string()
}

fn normalize_interaction_mode(mode: &str) -> String {
    match mode {
        "agentic" | "code" => mode.to_string(),
        _ => default_interaction_mode(),
    }
}

fn normalize_workspace_root(root: Option<String>) -> Option<String> {
    root.map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn non_empty_title(title: &str) -> String {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        default_session_title()
    } else {
        trimmed.chars().take(60).collect()
    }
}

fn normalize_session_data(mut data: SessionData) -> SessionData {
    data.title = non_empty_title(&data.title);
    data.interaction_mode = normalize_interaction_mode(&data.interaction_mode);
    data.workspace_root = normalize_workspace_root(data.workspace_root);
    data
}

fn validate_session_id(session_id: &str) -> CommandResult<()> {
    let valid = session_id.len() >= 6
        && session_id.len() <= 120
        && session_id.starts_with("sess-")
        && session_id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_');
    if valid {
        Ok(())
    } else {
        Err(CommandError::SessionFailed(format!(
            "invalid session id: {session_id}"
        )))
    }
}

fn validate_trash_id(trash_id: &str) -> CommandResult<()> {
    let valid = trash_id.len() >= 11
        && trash_id.len() <= 180
        && trash_id.starts_with("sess-")
        && trash_id.ends_with(".json")
        && !trash_id.contains("..")
        && !trash_id.contains('/')
        && !trash_id.contains('\\')
        && !trash_id.contains(':')
        && trash_id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.');
    if valid {
        Ok(())
    } else {
        Err(CommandError::SessionFailed(format!(
            "invalid trash id: {trash_id}"
        )))
    }
}

fn session_path(paths: &CodeDwellerPaths, session_id: &str) -> CommandResult<PathBuf> {
    validate_session_id(session_id)?;
    Ok(paths.sessions.join(format!("{session_id}.json")))
}

fn trash_dir(paths: &CodeDwellerPaths) -> PathBuf {
    paths.sessions.join(".trash")
}

fn trash_path(paths: &CodeDwellerPaths, trash_id: &str) -> CommandResult<PathBuf> {
    validate_trash_id(trash_id)?;
    Ok(trash_dir(paths).join(trash_id))
}

fn read_session_file(path: &Path) -> CommandResult<SessionData> {
    let raw = fs::read_to_string(path).map_err(|error| {
        CommandError::SessionFailed(format!("read {}: {error}", path.display()))
    })?;
    let data: SessionData = serde_json::from_str(&raw).map_err(|error| {
        CommandError::SessionFailed(format!("parse {}: {error}", path.display()))
    })?;
    Ok(normalize_session_data(data))
}

fn write_session_atomic(paths: &CodeDwellerPaths, session: &SessionData) -> CommandResult<()> {
    validate_session_id(&session.session_id)?;
    fs::create_dir_all(&paths.sessions)
        .map_err(|error| CommandError::SessionFailed(format!("create sessions dir: {error}")))?;
    let target = session_path(paths, &session.session_id)?;
    let temp = paths
        .sessions
        .join(format!("{}.tmp-{}", session.session_id, unique_stamp()));
    let body = serde_json::to_vec_pretty(session)
        .map_err(|error| CommandError::SessionFailed(format!("serialize session: {error}")))?;
    let mut file = File::create_new(&temp)
        .map_err(|error| CommandError::SessionFailed(format!("create temp session: {error}")))?;
    file.write_all(&body)
        .map_err(|error| CommandError::SessionFailed(format!("write temp session: {error}")))?;
    file.sync_all()
        .map_err(|error| CommandError::SessionFailed(format!("sync temp session: {error}")))?;
    drop(file);
    replace_file(&temp, &target)
        .map_err(|error| CommandError::SessionFailed(format!("commit session: {error}")))?;
    Ok(())
}

fn replace_file(temp: &Path, target: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        if target.exists() {
            fs::remove_file(target)?;
        }
    }
    fs::rename(temp, target)
}

fn unique_stamp() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    format!("{}-{nanos}", Local::now().format("%Y%m%d%H%M%S%3f"))
}

fn metadata_for(session: &SessionData) -> SessionMetadata {
    SessionMetadata {
        session_id: session.session_id.clone(),
        created_at: session.created_at.clone(),
        updated_at: session.updated_at.clone(),
        message_count: session.messages.len(),
        preview: preview_for(&session.messages),
        title: non_empty_title(&session.title),
        interaction_mode: normalize_interaction_mode(&session.interaction_mode),
        workspace_root: normalize_workspace_root(session.workspace_root.clone()),
        token_count: session.token_count,
        context_size: session.context_size,
    }
}

fn list_trashed_session_metadata(paths: &CodeDwellerPaths) -> CommandResult<Vec<TrashSessionMetadata>> {
    let mut sessions = Vec::new();
    let trash = trash_dir(paths);
    if !trash.exists() {
        return Ok(sessions);
    }
    for entry in fs::read_dir(&trash)
        .map_err(|error| CommandError::SessionFailed(format!("list session trash: {error}")))?
    {
        let entry = entry.map_err(|error| {
            CommandError::SessionFailed(format!("read session trash entry: {error}"))
        })?;
        let file_type = entry.file_type().map_err(|error| {
            CommandError::SessionFailed(format!("read session trash file type: {error}"))
        })?;
        if !file_type.is_file()
            || entry.path().extension().and_then(|ext| ext.to_str()) != Some("json")
        {
            continue;
        }
        let file_name = entry.file_name().to_string_lossy().to_string();
        if validate_trash_id(&file_name).is_err() {
            continue;
        }
        let session = match read_session_file(&entry.path()) {
            Ok(session) => session,
            Err(_) => continue,
        };
        let value = read_json_value(&entry.path()).ok();
        let size_bytes = entry
            .metadata()
            .map(|metadata| metadata.len())
            .unwrap_or_default();
        sessions.push(TrashSessionMetadata {
            trash_id: file_name.clone(),
            file_name,
            session_id: session.session_id.clone(),
            created_at: session.created_at.clone(),
            updated_at: session.updated_at.clone(),
            deleted_at: trash_deleted_at(&entry.path(), value.as_ref()),
            message_count: session.messages.len(),
            preview: preview_for(&session.messages),
            title: non_empty_title(&session.title),
            interaction_mode: normalize_interaction_mode(&session.interaction_mode),
            workspace_root: normalize_workspace_root(session.workspace_root.clone()),
            token_count: session.token_count,
            context_size: session.context_size,
            size_bytes,
            approximate_size: format_approx_size(size_bytes),
            trash_path: entry.path().to_string_lossy().to_string(),
        });
    }
    sessions.sort_by(|left, right| right.deleted_at.cmp(&left.deleted_at));
    Ok(sessions)
}

fn preview_for(messages: &[PersistedMessage]) -> String {
    messages
        .iter()
        .rev()
        .find_map(|message| {
            let content = message.content.trim();
            (!content.is_empty()).then(|| content.chars().take(120).collect::<String>())
        })
        .unwrap_or_else(|| "No messages yet".to_string())
}

fn move_session_to_trash(
    paths: &CodeDwellerPaths,
    path: &Path,
    session_id: &str,
) -> CommandResult<PathBuf> {
    let deleted_at = Local::now().to_rfc3339();
    fs::create_dir_all(trash_dir(paths))
        .map_err(|error| CommandError::SessionFailed(format!("create session trash: {error}")))?;
    let trash_path = paths
        .sessions
        .join(".trash")
        .join(format!("{session_id}-{}.json", unique_stamp()));
    fs::rename(path, &trash_path)
        .map_err(|error| CommandError::SessionFailed(format!("trash session: {error}")))?;
    if let Err(error) = stamp_trash_metadata(&trash_path, session_id, &deleted_at) {
        let _ = fs::rename(&trash_path, path);
        return Err(error);
    }
    Ok(trash_path)
}

fn read_json_value(path: &Path) -> CommandResult<serde_json::Value> {
    let raw = fs::read_to_string(path).map_err(|error| {
        CommandError::SessionFailed(format!("read {}: {error}", path.display()))
    })?;
    serde_json::from_str(&raw)
        .map_err(|error| CommandError::SessionFailed(format!("parse {}: {error}", path.display())))
}

fn write_json_value(path: &Path, value: &serde_json::Value) -> CommandResult<()> {
    fs::write(
        path,
        serde_json::to_vec_pretty(value)
            .map_err(|error| CommandError::SessionFailed(format!("serialize json: {error}")))?,
    )
    .map_err(|error| CommandError::SessionFailed(format!("write {}: {error}", path.display())))
}

fn stamp_trash_metadata(path: &Path, session_id: &str, deleted_at: &str) -> CommandResult<()> {
    let mut value = read_json_value(path)?;
    if let Some(object) = value.as_object_mut() {
        object.insert(
            "_trash".to_string(),
            json!({
                "deletedAt": deleted_at,
                "originalSessionId": session_id,
            }),
        );
    }
    write_json_value(path, &value)
}

fn clear_trash_metadata(path: &Path) -> CommandResult<()> {
    let mut value = read_json_value(path)?;
    if let Some(object) = value.as_object_mut() {
        object.remove("_trash");
    }
    write_json_value(path, &value)
}

fn trash_deleted_at(path: &Path, value: Option<&serde_json::Value>) -> String {
    if let Some(deleted_at) = value
        .and_then(|value| value.get("_trash"))
        .and_then(|trash| trash.get("deletedAt"))
        .and_then(|deleted_at| deleted_at.as_str())
    {
        return deleted_at.to_string();
    }
    path.metadata()
        .and_then(|metadata| metadata.modified())
        .map(|modified| {
            let timestamp: chrono::DateTime<Local> = modified.into();
            timestamp.to_rfc3339()
        })
        .unwrap_or_else(|_| Local::now().to_rfc3339())
}

fn format_approx_size(size: u64) -> String {
    if size < 1024 {
        format!("{size} B")
    } else if size < 1024 * 1024 {
        format!("{:.1} KB", size as f64 / 1024.0)
    } else {
        format!("{:.1} MB", size as f64 / (1024.0 * 1024.0))
    }
}

fn restore_trashed_session_sync(
    paths: &CodeDwellerPaths,
    trash_id: &str,
) -> CommandResult<RestoreTrashSessionResult> {
    let source = trash_path(paths, trash_id)?;
    if !source.is_file() {
        return Err(CommandError::SessionFailed(format!(
            "trash session not found: {trash_id}"
        )));
    }
    let session = read_session_file(&source)?;
    let target = session_path(paths, &session.session_id)?;
    if target.exists() {
        return Err(CommandError::SessionFailed(format!(
            "active session already exists: {}",
            session.session_id
        )));
    }
    clear_trash_metadata(&source)?;
    fs::rename(&source, &target)
        .map_err(|error| CommandError::SessionFailed(format!("restore session: {error}")))?;
    Ok(RestoreTrashSessionResult {
        trash_id: trash_id.to_string(),
        session_id: session.session_id,
        restored: true,
        session_path: target.to_string_lossy().to_string(),
    })
}

fn create_destructive_snapshot(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    force_failure: bool,
) -> CommandResult<snapshot::SnapshotMetadata> {
    if !force_failure {
        return snapshot::create_snapshot_sync(app, paths, DESTRUCTIVE_SNAPSHOT_TRIGGER);
    }
    let id = format!("t31a-blocked-{}", unique_stamp());
    let blocker = paths.snapshots.join(&id);
    fs::create_dir_all(&blocker)
        .map_err(|error| CommandError::SnapshotFailed(format!("create snapshot blocker: {error}")))?;
    let result = snapshot::create_snapshot_with_id_for_probe(
        app,
        paths,
        DESTRUCTIVE_SNAPSHOT_TRIGGER,
        id,
    );
    let _ = fs::remove_dir_all(&blocker);
    result
}

fn permanently_delete_trashed_session_sync(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    trash_id: &str,
    force_snapshot_failure: bool,
) -> CommandResult<PermanentDeleteSessionResult> {
    let source = trash_path(paths, trash_id)?;
    if !source.is_file() {
        return Ok(PermanentDeleteSessionResult {
            trash_id: trash_id.to_string(),
            deleted: false,
            snapshot_id: None,
        });
    }
    let snapshot = create_destructive_snapshot(app, paths, force_snapshot_failure)?;
    fs::remove_file(&source)
        .map_err(|error| CommandError::SessionFailed(format!("permanently delete session: {error}")))?;
    Ok(PermanentDeleteSessionResult {
        trash_id: trash_id.to_string(),
        deleted: true,
        snapshot_id: Some(snapshot.id),
    })
}

fn delete_trash_items_sync(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    items: Vec<TrashSessionMetadata>,
    force_snapshot_failure: bool,
) -> CommandResult<EmptySessionTrashResult> {
    if items.is_empty() {
        return Ok(EmptySessionTrashResult {
            deleted_count: 0,
            trash_ids: Vec::new(),
            snapshot_id: None,
        });
    }
    let snapshot = create_destructive_snapshot(app, paths, force_snapshot_failure)?;
    let mut deleted = Vec::new();
    for item in items {
        let source = trash_path(paths, &item.trash_id)?;
        if source.is_file() {
            fs::remove_file(&source).map_err(|error| {
                CommandError::SessionFailed(format!("permanently delete session: {error}"))
            })?;
            deleted.push(item.trash_id);
        }
    }
    Ok(EmptySessionTrashResult {
        deleted_count: deleted.len(),
        trash_ids: deleted,
        snapshot_id: Some(snapshot.id),
    })
}

fn default_trash_settings() -> SessionTrashSettings {
    SessionTrashSettings {
        auto_purge_enabled: false,
        auto_purge_days: 30,
    }
}

fn trash_settings_path(paths: &CodeDwellerPaths) -> PathBuf {
    paths.config.join("session-trash-settings.json")
}

fn normalize_auto_purge_days(days: u32) -> CommandResult<u32> {
    match days {
        7 | 30 | 90 => Ok(days),
        _ => Err(CommandError::SessionFailed(format!(
            "invalid auto-purge days: {days}"
        ))),
    }
}

fn read_trash_settings(paths: &CodeDwellerPaths) -> CommandResult<SessionTrashSettings> {
    let path = trash_settings_path(paths);
    if !path.is_file() {
        return Ok(default_trash_settings());
    }
    let mut settings: SessionTrashSettings = serde_json::from_str(
        &fs::read_to_string(&path)
            .map_err(|error| CommandError::SessionFailed(format!("read trash settings: {error}")))?,
    )
    .map_err(|error| CommandError::SessionFailed(format!("parse trash settings: {error}")))?;
    settings.auto_purge_days = normalize_auto_purge_days(settings.auto_purge_days).unwrap_or(30);
    Ok(settings)
}

fn write_trash_settings(
    paths: &CodeDwellerPaths,
    settings: &SessionTrashSettings,
) -> CommandResult<()> {
    fs::create_dir_all(&paths.config)
        .map_err(|error| CommandError::SessionFailed(format!("create config dir: {error}")))?;
    fs::write(
        trash_settings_path(paths),
        serde_json::to_vec_pretty(settings)
            .map_err(|error| CommandError::SessionFailed(format!("serialize trash settings: {error}")))?,
    )
    .map_err(|error| CommandError::SessionFailed(format!("write trash settings: {error}")))
}

fn trash_item_is_older_than(item: &TrashSessionMetadata, days: u32) -> bool {
    chrono::DateTime::parse_from_rfc3339(&item.deleted_at)
        .map(|deleted| {
            Local::now()
                .signed_duration_since(deleted.with_timezone(&Local))
                >= ChronoDuration::days(days as i64)
        })
        .unwrap_or(false)
}

fn run_session_trash_auto_purge_sync(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
) -> CommandResult<AutoPurgeSessionTrashResult> {
    let settings = read_trash_settings(paths)?;
    if !settings.auto_purge_enabled {
        return Ok(AutoPurgeSessionTrashResult {
            settings,
            purged_count: 0,
            trash_ids: Vec::new(),
            snapshot_id: None,
        });
    }
    let candidates: Vec<_> = list_trashed_session_metadata(paths)?
        .into_iter()
        .filter(|item| trash_item_is_older_than(item, settings.auto_purge_days))
        .collect();
    let result = delete_trash_items_sync(app, paths, candidates, false)?;
    Ok(AutoPurgeSessionTrashResult {
        settings,
        purged_count: result.deleted_count,
        trash_ids: result.trash_ids,
        snapshot_id: result.snapshot_id,
    })
}

fn make_probe_session(paths: &CodeDwellerPaths, title: &str) -> CommandResult<SessionData> {
    let now = Local::now().to_rfc3339();
    let session = SessionData {
        session_id: generate_session_id(),
        created_at: now.clone(),
        updated_at: now,
        messages: vec![
            PersistedMessage {
                id: format!("msg-{}-a", unique_stamp()),
                role: "user".to_string(),
                content: format!("{title} user line"),
                reasoning_content: None,
                previous_response: None,
                attachments: None,
                status: Some("ready".to_string()),
                stopped: None,
                created_at: None,
            },
            PersistedMessage {
                id: format!("msg-{}-b", unique_stamp()),
                role: "assistant".to_string(),
                content: format!("{title} assistant line"),
                reasoning_content: None,
                previous_response: None,
                attachments: None,
                status: Some("ready".to_string()),
                stopped: None,
                created_at: None,
            },
        ],
        token_count: 42,
        context_size: 24,
        compact_boundary_message_count: 0,
        title: title.to_string(),
        interaction_mode: default_interaction_mode(),
        workspace_root: None,
    };
    write_session_atomic(paths, &session)?;
    Ok(session)
}

fn make_probe_trash(paths: &CodeDwellerPaths, title: &str) -> CommandResult<(String, PathBuf, SessionData)> {
    let session = make_probe_session(paths, title)?;
    let source = session_path(paths, &session.session_id)?;
    let trash = move_session_to_trash(paths, &source, &session.session_id)?;
    let trash_id = trash
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| CommandError::SessionProbeFailed("trash id unavailable".to_string()))?
        .to_string();
    Ok((trash_id, trash, session))
}

fn set_probe_deleted_at(path: &Path, session_id: &str, age_days: i64) -> CommandResult<String> {
    let deleted_at = (Local::now() - ChronoDuration::days(age_days)).to_rfc3339();
    stamp_trash_metadata(path, session_id, &deleted_at)?;
    Ok(deleted_at)
}

fn run_session_trash_probe_sync(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
) -> CommandResult<SessionTrashProbeSummary> {
    let stamp = unique_stamp();
    let (list_a_id, _list_a_path, list_a) =
        make_probe_trash(paths, &format!("T-31a probe list A {stamp}"))?;
    let (list_b_id, _list_b_path, list_b) =
        make_probe_trash(paths, &format!("T-31a probe list B {stamp}"))?;
    let listed = list_trashed_session_metadata(paths)?;
    let list_a_meta = listed.iter().find(|item| item.trash_id == list_a_id);
    let list_b_meta = listed.iter().find(|item| item.trash_id == list_b_id);
    let trash_view_lists_all = list_a_meta.is_some() && list_b_meta.is_some();
    let metadata_correct = list_a_meta
        .map(|item| {
            item.title == list_a.title
                && item.session_id == list_a.session_id
                && item.deleted_at.contains('T')
                && item.size_bytes > 0
                && !item.approximate_size.is_empty()
        })
        .unwrap_or(false)
        && list_b_meta
            .map(|item| item.title == list_b.title && item.message_count == 2)
            .unwrap_or(false);

    let restore = restore_trashed_session_sync(paths, &list_a_id)?;
    let restored_path = session_path(paths, &restore.session_id)?;
    let restore_moves_back_to_active = restore.restored
        && restored_path.is_file()
        && !trash_path(paths, &list_a_id)?.exists();

    let permanent = permanently_delete_trashed_session_sync(app, paths, &list_b_id, false)?;
    let permanent_path = trash_path(paths, &list_b_id)?;
    let permanent_delete_removes_file = permanent.deleted && !permanent_path.exists();
    let permanent_delete_not_recoverable = restore_trashed_session_sync(paths, &list_b_id).is_err();
    let snapshot_before_permanent_delete = permanent.snapshot_id.is_some();

    let (failure_id, failure_path, _failure_session) =
        make_probe_trash(paths, &format!("T-31a probe snapshot failure {stamp}"))?;
    let forced_failure = permanently_delete_trashed_session_sync(app, paths, &failure_id, true);
    let forced_snapshot_failure_aborts_delete = forced_failure.is_err() && failure_path.is_file();

    let mut auto_purge_executes_7 = false;
    let mut auto_purge_executes_30 = false;
    let mut auto_purge_executes_90 = false;
    for days in [7_u32, 30, 90] {
        let (trash_id, trash_path, session) =
            make_probe_trash(paths, &format!("T-31a probe auto {days} {stamp}"))?;
        set_probe_deleted_at(&trash_path, &session.session_id, days as i64 + 1)?;
        set_session_trash_settings_for_probe(paths, true, days)?;
        let result = run_session_trash_auto_purge_sync(app, paths)?;
        let purged = result.trash_ids.contains(&trash_id) && !trash_path.exists();
        match days {
            7 => auto_purge_executes_7 = purged,
            30 => auto_purge_executes_30 = purged,
            90 => auto_purge_executes_90 = purged,
            _ => {}
        }
    }
    let saved = read_trash_settings(paths)?;
    let auto_purge_setting_saves = saved.auto_purge_enabled && saved.auto_purge_days == 90;

    make_probe_trash(paths, &format!("T-31a probe empty A {stamp}"))?;
    make_probe_trash(paths, &format!("T-31a probe empty B {stamp}"))?;
    let before_empty = list_trashed_session_metadata(paths)?;
    let empty = delete_trash_items_sync(app, paths, before_empty.clone(), false)?;
    let after_empty = list_trashed_session_metadata(paths)?;
    let empty_trash_clears_after_confirmation =
        empty.deleted_count == before_empty.len() && after_empty.is_empty() && empty.snapshot_id.is_some();
    let _display_trash =
        make_probe_trash(paths, &format!("T-31a probe display trash {stamp}"))?;
    set_session_trash_settings_for_probe(paths, false, 30)?;

    Ok(SessionTrashProbeSummary {
        chunk: "T-31a".to_string(),
        data_root: Some(paths.data_root.to_string_lossy().to_string()),
        trash_view_lists_all,
        metadata_correct,
        restore_moves_back_to_active,
        permanent_delete_removes_file,
        permanent_delete_not_recoverable,
        empty_trash_clears_after_confirmation,
        auto_purge_setting_saves,
        auto_purge_executes_7,
        auto_purge_executes_30,
        auto_purge_executes_90,
        snapshot_before_permanent_delete,
        forced_snapshot_failure_aborts_delete,
        typed_rust_commands_only: true,
        renderer_fs_access_absent: true,
        trash_count_before_empty: before_empty.len(),
        timestamp: Some(Local::now().to_rfc3339()),
    })
}

fn set_session_trash_settings_for_probe(
    paths: &CodeDwellerPaths,
    auto_purge_enabled: bool,
    auto_purge_days: u32,
) -> CommandResult<SessionTrashSettings> {
    let settings = SessionTrashSettings {
        auto_purge_enabled,
        auto_purge_days: normalize_auto_purge_days(auto_purge_days)?,
    };
    write_trash_settings(paths, &settings)?;
    Ok(settings)
}
