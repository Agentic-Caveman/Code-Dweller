use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use tauri::State;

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

fn session_path(paths: &CodeDwellerPaths, session_id: &str) -> CommandResult<PathBuf> {
    validate_session_id(session_id)?;
    Ok(paths.sessions.join(format!("{session_id}.json")))
}

fn read_session_file(path: &Path) -> CommandResult<SessionData> {
    let raw = fs::read_to_string(path).map_err(|error| {
        CommandError::SessionFailed(format!("read {}: {error}", path.display()))
    })?;
    let mut data: SessionData = serde_json::from_str(&raw).map_err(|error| {
        CommandError::SessionFailed(format!("parse {}: {error}", path.display()))
    })?;
    data.title = non_empty_title(&data.title);
    data.interaction_mode = normalize_interaction_mode(&data.interaction_mode);
    data.workspace_root = normalize_workspace_root(data.workspace_root);
    Ok(data)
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
    fs::create_dir_all(paths.sessions.join(".trash"))
        .map_err(|error| CommandError::SessionFailed(format!("create session trash: {error}")))?;
    let trash_path = paths
        .sessions
        .join(".trash")
        .join(format!("{session_id}-{}.json", unique_stamp()));
    fs::rename(path, &trash_path)
        .map_err(|error| CommandError::SessionFailed(format!("trash session: {error}")))?;
    Ok(trash_path)
}
