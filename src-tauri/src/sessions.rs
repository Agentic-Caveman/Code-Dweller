use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
    snapshot,
    tool_timeline::{timeline_from_optional_json, validate_timeline, ToolTimeline},
};
use chrono::{Duration as ChronoDuration, Local};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::json;
use std::{
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};
use tauri::{AppHandle, State};

const DESTRUCTIVE_SNAPSHOT_TRIGGER: &str = "pre-action:destructive-local";
const PROJECT_REGISTRY_VERSION: u32 = 1;

static PROJECT_REGISTRY_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProjectRecord {
    workspace_root: String,
    created_at: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProjectRegistry {
    version: u32,
    projects: Vec<ProjectRecord>,
}

impl Default for ProjectRegistry {
    fn default() -> Self {
        Self {
            version: PROJECT_REGISTRY_VERSION,
            projects: Vec::new(),
        }
    }
}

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
    // Typed, versioned tool-call timeline (display/session artifact only — never
    // part of model-facing history). Deserialized through the Step 1 validator
    // so malformed/unsupported timelines are quarantined to `None` with a
    // diagnostic rather than failing the whole session load or being silently
    // accepted. Absent on legacy sessions -> `None` (no migration needed).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_tool_timeline"
    )]
    tool_timeline: Option<ToolTimeline>,
}

/// Load-boundary deserializer: capture the timeline as JSON first, then run it
/// through the Step 1 typed validator. A malformed or unsupported timeline is
/// quarantined to `None` with a stderr diagnostic so one bad timeline can never
/// fail an otherwise-valid session, and bad data is never silently accepted.
fn deserialize_tool_timeline<'de, D>(deserializer: D) -> Result<Option<ToolTimeline>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = Option::<serde_json::Value>::deserialize(deserializer)?;
    match timeline_from_optional_json(raw.as_ref()) {
        Ok(timeline) => Ok(timeline),
        Err(error) => {
            eprintln!("[sessions] quarantined tool timeline on load: {error}");
            Ok(None)
        }
    }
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
    #[serde(default = "default_edit_policy")]
    edit_policy: String,
    /// /goal: a session-scoped objective injected as a stable system-prompt
    /// block. Optional for backward compatibility with existing session files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session_goal: Option<String>,
    #[serde(default)]
    pinned: bool,
    #[serde(default)]
    archived: bool,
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
    #[serde(default = "default_edit_policy")]
    edit_policy: String,
    #[serde(default)]
    session_goal: Option<String>,
    #[serde(default)]
    pinned: Option<bool>,
    #[serde(default)]
    archived: Option<bool>,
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
    #[serde(default = "default_edit_policy")]
    edit_policy: String,
    token_count: u32,
    context_size: u32,
    pinned: bool,
    archived: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionOrganizationUpdate {
    session_id: String,
    title: Option<String>,
    workspace_root: Option<String>,
    #[serde(default)]
    set_workspace_root: bool,
    pinned: Option<bool>,
    archived: Option<bool>,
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
    #[serde(default = "default_edit_policy")]
    edit_policy: String,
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

#[tauri::command]
pub fn create_session(
    paths: State<'_, CodeDwellerPaths>,
    session_state: State<'_, crate::secret_session::SecretSessionState>,
) -> CommandResult<SessionData> {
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
        edit_policy: default_edit_policy(),
        session_goal: None,
        pinned: false,
        archived: false,
    };
    write_session_atomic(&paths, &session)?;
    // A freshly created session starts untainted and becomes the active session
    // (F3 `/new` lifecycle): clears taint for the new id and resets egress mode.
    session_state.note_new_session(&session.session_id);
    Ok(session)
}

#[tauri::command]
pub fn save_session(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    vault: State<'_, std::sync::Arc<crate::secret_vault::SecretVault>>,
    session_state: State<'_, crate::secret_session::SecretSessionState>,
    session: SessionSaveInput,
) -> CommandResult<SessionData> {
    let vault: &crate::secret_vault::SecretVault = &vault;
    let path = session_path(&paths, &session.session_id)?;
    let existing = path.is_file().then(|| read_session_file(&path).ok()).flatten();
    let created_at = existing
        .as_ref()
        .map(|session| session.created_at.clone())
        .unwrap_or_else(|| Local::now().to_rfc3339());
    let mut messages = session.messages;
    // Save-boundary validation: timelines arriving from the frontend deserialize
    // through the same validating path, but in-process callers (and future
    // runtime assembly) may not, so re-validate and quarantine before writing.
    quarantine_invalid_message_timelines(&mut messages);
    // F3 commit-vault: durable session files must never contain raw secrets,
    // regardless of what the renderer sent.
    sanitize_persisted_messages(&mut messages, vault)?;
    let session_id = session.session_id;
    let workspace_root = match normalize_workspace_root(session.workspace_root) {
        Some(workspace_root) if Path::new(&workspace_root).is_dir() => {
            Some(ensure_project_registered(paths.inner(), &workspace_root)?.workspace_root)
        }
        other => other,
    };
    let data = SessionData {
        session_id: session_id.clone(),
        created_at,
        updated_at: Local::now().to_rfc3339(),
        messages,
        token_count: session.token_count,
        context_size: session.context_size,
        compact_boundary_message_count: session.compact_boundary_message_count,
        title: non_empty_title(&session.title),
        interaction_mode: normalize_interaction_mode(&session.interaction_mode),
        workspace_root,
        edit_policy: normalize_edit_policy(&session.edit_policy),
        session_goal: session
            .session_goal
            .map(|goal| goal.trim().to_string())
            .filter(|goal| !goal.is_empty()),
        pinned: session
            .pinned
            .or_else(|| existing.as_ref().map(|session| session.pinned))
            .unwrap_or(false),
        archived: session
            .archived
            .or_else(|| existing.as_ref().map(|session| session.archived))
            .unwrap_or(false),
    };
    if let Err(error) = write_session_atomic(&paths, &data) {
        // Session save carries the user's conversation: a write failure must not
        // be silently swallowed. Surface it through the existing error-notification
        // plumbing (activates the SESSION_WRITE_FAILED meta) before propagating.
        let _ = crate::execution_stream::emit_execution_event(
            &app,
            paths.inner(),
            &crate::execution_stream::ExecutionEvent {
                event_type: crate::execution_stream::ExecutionEventType::ErrorOccurred,
                payload: json!({
                    "module": "sessions",
                    "code": "SESSION_WRITE_FAILED",
                    "message": format!("{error:?}"),
                }),
            },
        );
        return Err(error);
    }
    session_state.note_active_session(&session_id);
    Ok(data)
}

#[tauri::command]
pub fn load_session(
    paths: State<'_, CodeDwellerPaths>,
    vault: State<'_, std::sync::Arc<crate::secret_vault::SecretVault>>,
    session_state: State<'_, crate::secret_session::SecretSessionState>,
    session_id: String,
) -> CommandResult<SessionData> {
    let vault: &crate::secret_vault::SecretVault = &vault;
    let path = session_path(&paths, &session_id)?;
    let mut data = read_session_file(&path)?;
    // F3 legacy rescan: pre-F3 sessions are not trusted just because they predate
    // the fix. Sanitize discovered raw secrets and rewrite atomically on first
    // touch so legacy content can never enter model context raw.
    let changed = sanitize_persisted_messages(&mut data.messages, vault)?;
    if changed {
        write_session_atomic(&paths, &data)?;
    }
    // Restore the per-session taint/egress state for the selected session.
    session_state.note_active_session(&session_id);
    Ok(data)
}

#[tauri::command]
pub fn list_sessions(paths: State<'_, CodeDwellerPaths>) -> CommandResult<Vec<SessionMetadata>> {
    list_session_metadata(&paths)
}

#[tauri::command]
pub fn list_projects(paths: State<'_, CodeDwellerPaths>) -> CommandResult<Vec<ProjectRecord>> {
    list_project_records(paths.inner())
}

#[tauri::command]
pub fn add_project(
    paths: State<'_, CodeDwellerPaths>,
    workspace_root: String,
) -> CommandResult<ProjectRecord> {
    ensure_project_registered(paths.inner(), &workspace_root)
}

#[tauri::command]
pub fn update_session_organization(
    paths: State<'_, CodeDwellerPaths>,
    update: SessionOrganizationUpdate,
) -> CommandResult<SessionMetadata> {
    let path = session_path(paths.inner(), &update.session_id)?;
    let mut session = read_session_file(&path)?;
    if let Some(title) = update.title.as_deref() {
        session.title = non_empty_title(title);
    }
    if update.set_workspace_root {
        session.workspace_root = match normalize_workspace_root(update.workspace_root) {
            Some(workspace_root) => {
                Some(ensure_project_registered(paths.inner(), &workspace_root)?.workspace_root)
            }
            None => None,
        };
    }
    if let Some(pinned) = update.pinned {
        session.pinned = pinned;
    }
    if let Some(archived) = update.archived {
        session.archived = archived;
    }
    session.updated_at = Local::now().to_rfc3339();
    write_session_atomic(paths.inner(), &session)?;
    Ok(metadata_for(&session))
}

#[tauri::command]
pub fn discard_empty_session(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
) -> CommandResult<bool> {
    let path = session_path(paths.inner(), &session_id)?;
    if !path.is_file() {
        return Ok(false);
    }
    let session = read_session_file(&path)?;
    if !session.messages.is_empty() {
        return Ok(false);
    }
    fs::remove_file(path)
        .map_err(|error| CommandError::SessionFailed(format!("discard empty session: {error}")))?;
    Ok(true)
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
    delete_trash_items_sync(&app, &paths, items, force_snapshot_failure.unwrap_or(false))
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

fn default_edit_policy() -> String {
    "ledger".to_string()
}

fn normalize_interaction_mode(mode: &str) -> String {
    match mode {
        "agentic" | "code" => mode.to_string(),
        _ => default_interaction_mode(),
    }
}

fn normalize_edit_policy(policy: &str) -> String {
    match policy {
        "staging" => "staging".to_string(),
        _ => default_edit_policy(),
    }
}

fn normalize_workspace_root(root: Option<String>) -> Option<String> {
    root.map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn project_registry_path(paths: &CodeDwellerPaths) -> PathBuf {
    paths.config.join("projects.json")
}

fn project_key(root: &str) -> String {
    root.replace('\\', "/")
        .trim_end_matches('/')
        .trim_start_matches("//?/")
        .to_ascii_lowercase()
}

fn canonical_project_root(root: &str) -> CommandResult<String> {
    let root = root.trim();
    if root.is_empty() {
        return Err(CommandError::SessionFailed(
            "project workspace root is empty".to_string(),
        ));
    }
    let path = PathBuf::from(root);
    if !path.is_absolute() {
        return Err(CommandError::SessionFailed(format!(
            "project workspace root must be absolute: {root}"
        )));
    }
    if !path.is_dir() {
        return Err(CommandError::SessionFailed(format!(
            "project workspace folder does not exist: {root}"
        )));
    }
    fs::canonicalize(&path)
        .map(|canonical| canonical.to_string_lossy().to_string())
        .map_err(|error| {
            CommandError::SessionFailed(format!("resolve project workspace root {root}: {error}"))
        })
}

fn read_project_registry(paths: &CodeDwellerPaths) -> CommandResult<ProjectRegistry> {
    let path = project_registry_path(paths);
    if !path.is_file() {
        return Ok(ProjectRegistry::default());
    }
    let registry: ProjectRegistry =
        serde_json::from_str(&fs::read_to_string(&path).map_err(|error| {
            CommandError::SessionFailed(format!("read project registry: {error}"))
        })?)
        .map_err(|error| CommandError::SessionFailed(format!("parse project registry: {error}")))?;
    if registry.version != PROJECT_REGISTRY_VERSION {
        return Err(CommandError::SessionFailed(format!(
            "unsupported project registry version: {}",
            registry.version
        )));
    }
    Ok(registry)
}

fn write_project_registry_atomic(
    paths: &CodeDwellerPaths,
    registry: &ProjectRegistry,
) -> CommandResult<()> {
    fs::create_dir_all(&paths.config)
        .map_err(|error| CommandError::SessionFailed(format!("create config dir: {error}")))?;
    let target = project_registry_path(paths);
    let temp = paths
        .config
        .join(format!("projects.json.tmp-{}", unique_stamp()));
    let body = serde_json::to_vec_pretty(registry)
        .map_err(|error| CommandError::SessionFailed(format!("serialize projects: {error}")))?;
    let mut file = File::create_new(&temp)
        .map_err(|error| CommandError::SessionFailed(format!("create project temp file: {error}")))?;
    file.write_all(&body)
        .map_err(|error| CommandError::SessionFailed(format!("write project temp file: {error}")))?;
    file.sync_all()
        .map_err(|error| CommandError::SessionFailed(format!("sync project temp file: {error}")))?;
    drop(file);
    replace_file(&temp, &target)
        .map_err(|error| CommandError::SessionFailed(format!("commit project registry: {error}")))
}

fn ensure_project_registered(
    paths: &CodeDwellerPaths,
    workspace_root: &str,
) -> CommandResult<ProjectRecord> {
    let workspace_root = canonical_project_root(workspace_root)?;
    let key = project_key(&workspace_root);
    let lock = PROJECT_REGISTRY_LOCK.get_or_init(|| Mutex::new(()));
    let _guard = lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock project registry: {error}")))?;
    let mut registry = read_project_registry(paths)?;
    if let Some(existing) = registry
        .projects
        .iter()
        .find(|project| project_key(&project.workspace_root) == key)
    {
        return Ok(existing.clone());
    }
    let project = ProjectRecord {
        workspace_root,
        created_at: Local::now().to_rfc3339(),
    };
    registry.projects.push(project.clone());
    registry
        .projects
        .sort_by(|left, right| project_key(&left.workspace_root).cmp(&project_key(&right.workspace_root)));
    write_project_registry_atomic(paths, &registry)?;
    Ok(project)
}

fn list_project_records(paths: &CodeDwellerPaths) -> CommandResult<Vec<ProjectRecord>> {
    let mut projects = {
        let lock = PROJECT_REGISTRY_LOCK.get_or_init(|| Mutex::new(()));
        let _guard = lock.lock().map_err(|error| {
            CommandError::SessionFailed(format!("lock project registry: {error}"))
        })?;
        read_project_registry(paths)?.projects
    };
    for session in list_session_metadata(paths)? {
        let Some(workspace_root) = session.workspace_root else {
            continue;
        };
        let key = project_key(&workspace_root);
        if projects
            .iter()
            .any(|project| project_key(&project.workspace_root) == key)
        {
            continue;
        }
        projects.push(ProjectRecord {
            workspace_root,
            created_at: session.created_at,
        });
    }
    projects.sort_by(|left, right| {
        project_key(&left.workspace_root).cmp(&project_key(&right.workspace_root))
    });
    Ok(projects)
}

pub(crate) fn session_project_root(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<Option<PathBuf>> {
    let session = read_session_file(&session_path(paths, session_id)?)?;
    let Some(workspace_root) = normalize_workspace_root(session.workspace_root) else {
        return Ok(None);
    };
    canonical_project_root(&workspace_root).map(PathBuf::from).map(Some)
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

/// Drop any structurally-invalid tool timeline before persisting, emitting a
/// diagnostic. Timelines loaded from disk are already validated by the load
/// deserializer; this guards in-process/runtime-built ones at the save boundary.
fn quarantine_invalid_message_timelines(messages: &mut [PersistedMessage]) {
    for message in messages.iter_mut() {
        if let Some(timeline) = &message.tool_timeline {
            if let Err(error) = validate_timeline(timeline) {
                eprintln!("[sessions] dropping invalid tool timeline on save: {error}");
                message.tool_timeline = None;
            }
        }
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

/// F3 commit-vault: replace every secret-bearing span in a message list
/// (content, reasoning, previous response, attachments) with an opaque handle so
/// a session file can never hold a raw secret value. Returns whether anything was
/// rewritten. Fail-closed — a vault error aborts the write rather than persisting
/// raw.
fn sanitize_persisted_messages(
    messages: &mut [PersistedMessage],
    vault: &crate::secret_vault::SecretVault,
) -> CommandResult<bool> {
    let mut changed = false;
    for message in messages.iter_mut() {
        changed |= sanitize_string_field(&mut message.content, vault)?;
        if let Some(reasoning) = message.reasoning_content.as_mut() {
            changed |= sanitize_string_field(reasoning, vault)?;
        }
        if let Some(previous) = message.previous_response.as_mut() {
            changed |= sanitize_string_field(previous, vault)?;
        }
        if let Some(attachments) = message.attachments.as_mut() {
            let vaulted = crate::secret_sanitizer::commit_json_value(attachments, vault)
                .map_err(CommandError::SecretVaultFailed)?;
            if !vaulted.is_empty() {
                changed = true;
            }
        }
    }
    Ok(changed)
}

fn sanitize_string_field(
    value: &mut String,
    vault: &crate::secret_vault::SecretVault,
) -> CommandResult<bool> {
    let outcome =
        crate::secret_sanitizer::commit(value, vault).map_err(CommandError::SecretVaultFailed)?;
    if outcome.had_secrets {
        *value = outcome.text;
        Ok(true)
    } else {
        Ok(false)
    }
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
        edit_policy: normalize_edit_policy(&session.edit_policy),
        token_count: session.token_count,
        context_size: session.context_size,
        pinned: session.pinned,
        archived: session.archived,
    }
}

fn list_trashed_session_metadata(
    paths: &CodeDwellerPaths,
) -> CommandResult<Vec<TrashSessionMetadata>> {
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
            edit_policy: normalize_edit_policy(&session.edit_policy),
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
    fs::create_dir_all(&blocker).map_err(|error| {
        CommandError::SnapshotFailed(format!("create snapshot blocker: {error}"))
    })?;
    let result =
        snapshot::create_snapshot_with_id_for_probe(app, paths, DESTRUCTIVE_SNAPSHOT_TRIGGER, id);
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
    fs::remove_file(&source).map_err(|error| {
        CommandError::SessionFailed(format!("permanently delete session: {error}"))
    })?;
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
    let mut settings: SessionTrashSettings =
        serde_json::from_str(&fs::read_to_string(&path).map_err(|error| {
            CommandError::SessionFailed(format!("read trash settings: {error}"))
        })?)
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
        serde_json::to_vec_pretty(settings).map_err(|error| {
            CommandError::SessionFailed(format!("serialize trash settings: {error}"))
        })?,
    )
    .map_err(|error| CommandError::SessionFailed(format!("write trash settings: {error}")))
}

fn trash_item_is_older_than(item: &TrashSessionMetadata, days: u32) -> bool {
    chrono::DateTime::parse_from_rfc3339(&item.deleted_at)
        .map(|deleted| {
            Local::now().signed_duration_since(deleted.with_timezone(&Local))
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

#[cfg(test)]
mod project_registry_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn test_paths(label: &str) -> (PathBuf, CodeDwellerPaths) {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "code-dweller-projects-{label}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let data_root = root.join("data");
        let source_root = root.join("source");
        fs::create_dir_all(&source_root).unwrap();
        let paths = CodeDwellerPaths::from_roots(
            data_root,
            "project-registry-test".to_string(),
            source_root,
        );
        paths.ensure_directories().unwrap();
        (root, paths)
    }

    #[test]
    fn empty_project_is_persisted_and_deduplicated_by_canonical_root() {
        let (root, paths) = test_paths("empty");
        let project = root.join("workspace");
        fs::create_dir_all(&project).unwrap();

        let first = ensure_project_registered(&paths, &project.to_string_lossy()).unwrap();
        let second = ensure_project_registered(&paths, &project.to_string_lossy()).unwrap();
        assert_eq!(first.workspace_root, second.workspace_root);

        let projects = list_project_records(&paths).unwrap();
        assert_eq!(projects, vec![first]);
        assert!(project_registry_path(&paths).is_file());
        let reopened = read_project_registry(&paths).unwrap();
        assert_eq!(reopened.projects.len(), 1);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn persisted_session_project_becomes_the_runtime_project_root() {
        let (root, paths) = test_paths("session-root");
        let project = root.join("workspace");
        fs::create_dir_all(&project).unwrap();
        let registered = ensure_project_registered(&paths, &project.to_string_lossy()).unwrap();
        let now = Local::now().to_rfc3339();
        let session = SessionData {
            session_id: "sess-project-root-1".to_string(),
            created_at: now.clone(),
            updated_at: now,
            messages: Vec::new(),
            token_count: 0,
            context_size: 0,
            compact_boundary_message_count: 0,
            title: "Project session".to_string(),
            interaction_mode: "caveman".to_string(),
            workspace_root: Some(registered.workspace_root.clone()),
            edit_policy: default_edit_policy(),
            session_goal: None,
            pinned: false,
            archived: false,
        };
        write_session_atomic(&paths, &session).unwrap();

        let resolved = session_project_root(&paths, &session.session_id)
            .unwrap()
            .expect("session should resolve its project root");
        assert_eq!(project_key(&resolved.to_string_lossy()), project_key(&registered.workspace_root));

        fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod timeline_persistence_tests {
    use super::*;
    use serde_json::json;

    fn message_json_with_timeline(timeline: serde_json::Value) -> serde_json::Value {
        json!({
            "id": "assistant-1",
            "role": "assistant",
            "content": "done",
            "toolTimeline": timeline,
        })
    }

    fn valid_timeline_json() -> serde_json::Value {
        json!({
            "schemaVersion": 1,
            "host": { "messageId": "assistant-1", "source": "chat", "requestId": "chat-req-1" },
            "items": [{
                "kind": "toolGroup",
                "id": "group-1",
                "title": "Read 1 file",
                "tools": [{
                    "toolCallId": "call-1",
                    "toolName": "read_file",
                    "status": "success",
                    "target": { "path": "E:\\src\\main.ts", "summary": "Read main.ts" },
                    "correlation": { "toolCallId": "call-1", "hostMessageId": "assistant-1" }
                }]
            }]
        })
    }

    fn parse_message(value: serde_json::Value) -> PersistedMessage {
        serde_json::from_value(value).expect("message must deserialize")
    }

    #[test]
    fn user_secret_is_absent_from_persisted_session_json() {
        // F3 durable-write invariant: a sent user secret (in content or an
        // attachment) must be replaced by an opaque handle before serialization,
        // regardless of what the renderer sent.
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        let mut messages = vec![parse_message(json!({
            "id": "m1",
            "role": "user",
            "content": "deploy with AKIAIOSFODNN7EXAMPLE then continue",
            "attachments": [{ "text": "stripe sk_live_abcdef0123456789ABCD here" }],
        }))];
        let changed = sanitize_persisted_messages(&mut messages, &vault).unwrap();
        assert!(changed);
        let serialized = serde_json::to_string(&messages).unwrap();
        assert!(
            !serialized.contains("AKIAIOSFODNN7EXAMPLE"),
            "raw user secret persisted to session JSON: {serialized}"
        );
        assert!(
            !serialized.contains("sk_live_abcdef0123456789ABCD"),
            "raw attachment secret persisted to session JSON"
        );
        assert!(serialized.contains("{{secret:ref-"));
    }

    #[test]
    fn ordinary_message_is_not_altered_by_sanitizer() {
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        let mut messages = vec![parse_message(json!({
            "id": "m2",
            "role": "user",
            "content": "Please refactor the build script for clarity.",
        }))];
        let changed = sanitize_persisted_messages(&mut messages, &vault).unwrap();
        assert!(!changed);
        assert_eq!(
            messages[0].content,
            "Please refactor the build script for clarity."
        );
    }

    #[test]
    fn absent_timeline_loads_as_none() {
        let message = parse_message(json!({
            "id": "assistant-1", "role": "assistant", "content": "hello",
        }));
        assert!(message.tool_timeline.is_none());
    }

    #[test]
    fn valid_v1_timeline_loads_typed() {
        let message = parse_message(message_json_with_timeline(valid_timeline_json()));
        let timeline = message.tool_timeline.expect("valid timeline loads as Some");
        assert_eq!(timeline.schema_version, 1);
        assert_eq!(timeline.items.len(), 1);
    }

    #[test]
    fn missing_schema_version_is_quarantined() {
        let mut timeline = valid_timeline_json();
        timeline.as_object_mut().unwrap().remove("schemaVersion");
        let message = parse_message(message_json_with_timeline(timeline));
        // Quarantined to None — the message still loads, bad data not accepted.
        assert!(message.tool_timeline.is_none());
        assert_eq!(message.content, "done");
    }

    #[test]
    fn unknown_schema_version_is_quarantined() {
        let mut timeline = valid_timeline_json();
        timeline
            .as_object_mut()
            .unwrap()
            .insert("schemaVersion".to_string(), json!(999));
        let message = parse_message(message_json_with_timeline(timeline));
        assert!(message.tool_timeline.is_none());
        assert_eq!(message.content, "done");
    }

    #[test]
    fn malformed_timeline_is_quarantined_without_failing_message() {
        // `status` is not a valid ToolCallStatus -> serde shape error -> quarantine.
        let bad = json!({
            "schemaVersion": 1,
            "host": { "messageId": "assistant-1", "source": "chat" },
            "items": [{
                "kind": "toolGroup", "id": "g1", "title": "x",
                "tools": [{
                    "toolCallId": "c1", "toolName": "read_file",
                    "status": "not_a_real_status",
                    "target": { "summary": "Read file" },
                    "correlation": { "toolCallId": "c1" }
                }]
            }]
        });
        let message = parse_message(message_json_with_timeline(bad));
        assert!(message.tool_timeline.is_none());
        assert_eq!(message.content, "done");
    }

    #[test]
    fn legacy_execution_failed_timeline_loads_and_saves_as_failed() {
        let mut timeline = valid_timeline_json();
        timeline["items"][0]["tools"][0]["status"] = json!("execution_failed");
        let message = parse_message(message_json_with_timeline(timeline));
        let restored = message
            .tool_timeline
            .as_ref()
            .expect("legacy execution_failed timeline should be migrated, not quarantined");
        assert_eq!(restored.items.len(), 1);
        let serialized = serde_json::to_string(&message).expect("serialize migrated message");
        assert!(serialized.contains("\"status\":\"failed\""));
        assert!(!serialized.contains("execution_failed"));
    }

    #[test]
    fn saved_json_uses_camelcase_tooltimeline_and_typed_fields() {
        let message = parse_message(message_json_with_timeline(valid_timeline_json()));
        let serialized = serde_json::to_string(&message).expect("serialize");
        assert!(serialized.contains("\"toolTimeline\""));
        assert!(serialized.contains("\"schemaVersion\":1"));
        assert!(serialized.contains("\"hostMessageId\":\"assistant-1\""));
        assert!(serialized.contains("\"toolCallId\":\"call-1\""));
        assert!(serialized.contains("\"status\":\"success\""));
        // Round-trips back into the typed schema unchanged.
        let again: PersistedMessage =
            serde_json::from_str(&serialized).expect("round-trip deserialize");
        assert!(again.tool_timeline.is_some());
    }

    #[test]
    fn message_without_timeline_omits_field_in_saved_json() {
        let message = parse_message(json!({
            "id": "u1", "role": "user", "content": "hi",
        }));
        let serialized = serde_json::to_string(&message).expect("serialize");
        assert!(!serialized.contains("toolTimeline"));
    }

    #[test]
    fn legacy_session_without_tooltimeline_still_loads() {
        let legacy = json!({
            "sessionId": "sess-legacy",
            "createdAt": "2026-01-01T00:00:00+00:00",
            "updatedAt": "2026-01-01T00:00:00+00:00",
            "messages": [
                { "id": "u1", "role": "user", "content": "hello" },
                { "id": "a1", "role": "assistant", "content": "hi there" }
            ],
            "title": "Legacy session"
        });
        let data: SessionData = serde_json::from_value(legacy).expect("legacy session loads");
        assert_eq!(data.messages.len(), 2);
        assert!(data.messages.iter().all(|m| m.tool_timeline.is_none()));
    }

    #[test]
    fn save_boundary_quarantines_invalid_timeline() {
        // A message holding a structurally-invalid timeline (empty toolCallId)
        // built in-process — the save guard drops it with a diagnostic.
        let mut timeline = valid_timeline_json();
        timeline["items"][0]["tools"][0]["toolCallId"] = json!("");
        timeline["items"][0]["tools"][0]["correlation"]["toolCallId"] = json!("");
        // Bypass the load deserializer to simulate a runtime-built bad timeline.
        let parsed: ToolTimeline = serde_json::from_value(timeline).expect("shape ok");
        let mut messages = vec![PersistedMessage {
            id: "a1".to_string(),
            role: "assistant".to_string(),
            content: "x".to_string(),
            reasoning_content: None,
            previous_response: None,
            attachments: None,
            status: None,
            stopped: None,
            created_at: None,
            tool_timeline: Some(parsed),
        }];
        quarantine_invalid_message_timelines(&mut messages);
        assert!(messages[0].tool_timeline.is_none());
    }
}
