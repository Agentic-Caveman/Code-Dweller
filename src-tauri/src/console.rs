use crate::{
    commands::{CommandError, CommandResult},
    execution_stream::{emit_execution_event, ExecutionEvent, ExecutionEventType},
    paths::CodeDwellerPaths,
};
use chrono::Local;
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs,
    io::{Read, Write},
    path::PathBuf,
    process::Command,
    sync::{Arc, Mutex},
    thread,
};
use tauri::{AppHandle, Emitter, Manager, State};
use uuid::Uuid;

pub const CONSOLE_OUTPUT_EVENT_NAME: &str = "console-output";
const EXIT_MARKER: &str = "__CODEDWELLER_EXIT:";
const MAX_OUTPUT_CHUNKS: usize = 600;
const MAX_COMMANDS: usize = 120;

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ConsoleShell {
    PowerShell,
    WslBash,
}

impl Default for ConsoleShell {
    fn default() -> Self {
        Self::PowerShell
    }
}

impl ConsoleShell {
    fn as_str(self) -> &'static str {
        match self {
            Self::PowerShell => "powerShell",
            Self::WslBash => "wslBash",
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsolePreferences {
    #[serde(rename = "shell", alias = "preferredShell")]
    pub preferred_shell: ConsoleShell,
    #[serde(rename = "wslEnabled", alias = "wslOptIn")]
    pub wsl_opt_in: bool,
}

impl Default for ConsolePreferences {
    fn default() -> Self {
        Self {
            preferred_shell: ConsoleShell::PowerShell,
            wsl_opt_in: false,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsolePreferencePatch {
    #[serde(alias = "shell")]
    pub preferred_shell: Option<ConsoleShell>,
    #[serde(alias = "wslEnabled")]
    pub wsl_opt_in: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsoleStartInput {
    #[serde(alias = "shell")]
    pub preferred_shell: Option<ConsoleShell>,
    #[serde(alias = "wslEnabled")]
    pub wsl_opt_in: Option<bool>,
    pub cwd: Option<String>,
    /// Owning Main/session context. When present, the backend resolves cwd
    /// from the authoritative workspace assignment rather than trusting the
    /// renderer's physical path.
    #[serde(default)]
    pub session_id: Option<String>,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsoleWriteInput {
    pub data: String,
    #[serde(default)]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsoleSubmitInput {
    pub command: String,
    #[serde(default)]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsoleResizeInput {
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsoleOutputChunk {
    pub session_id: String,
    pub chunk: String,
    pub timestamp: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsoleCommandRecord {
    pub id: String,
    pub session_id: String,
    pub command: String,
    pub cwd: String,
    pub origin: String,
    pub status: String,
    pub exit_code: Option<i32>,
    pub submitted_at: String,
    pub completed_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsoleStateSnapshot {
    pub running: bool,
    pub session_id: Option<String>,
    pub shell: ConsoleShell,
    pub requested_shell: ConsoleShell,
    pub cwd: String,
    #[serde(rename = "wslEnabled")]
    pub wsl_opt_in: bool,
    #[serde(rename = "wslAvailable")]
    pub wsl_available: bool,
    pub fallback_reason: Option<String>,
    pub output: String,
    pub commands: Vec<ConsoleCommandRecord>,
}

pub struct ConsoleState {
    inner: Mutex<ConsoleInner>,
    output: Arc<Mutex<Vec<ConsoleOutputChunk>>>,
    commands: Arc<Mutex<Vec<ConsoleCommandRecord>>>,
}

impl Default for ConsoleState {
    fn default() -> Self {
        Self {
            inner: Mutex::new(ConsoleInner::default()),
            output: Arc::new(Mutex::new(Vec::new())),
            commands: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

#[derive(Default)]
struct ConsoleInner {
    session: Option<ConsoleSession>,
    requested_shell: ConsoleShell,
    fallback_reason: Option<String>,
}

struct ConsoleSession {
    id: String,
    shell: ConsoleShell,
    cwd: PathBuf,
    owner: Option<ConsoleOwner>,
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn Child + Send + Sync>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ConsoleOwner {
    session_id: String,
    workspace: Option<crate::workspace_assignment::WorkspaceRef>,
    effective_root: PathBuf,
}

#[tauri::command]
pub fn console_get_preferences(
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<ConsolePreferences> {
    read_preferences(paths.inner())
}

#[tauri::command]
pub fn console_set_preferences(
    paths: State<'_, CodeDwellerPaths>,
    patch: ConsolePreferencePatch,
) -> CommandResult<ConsolePreferences> {
    let mut preferences = read_preferences(paths.inner())?;
    if let Some(shell) = patch.preferred_shell {
        preferences.preferred_shell = shell;
    }
    if let Some(wsl_opt_in) = patch.wsl_opt_in {
        preferences.wsl_opt_in = wsl_opt_in;
    }
    write_preferences(paths.inner(), &preferences)?;
    Ok(preferences)
}

#[tauri::command]
pub fn console_state_snapshot(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, ConsoleState>,
) -> CommandResult<ConsoleStateSnapshot> {
    Ok(state.snapshot(paths.inner())?)
}

#[tauri::command]
pub fn console_start(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, ConsoleState>,
    input: Option<ConsoleStartInput>,
) -> CommandResult<ConsoleStateSnapshot> {
    console_start_inner(&app, paths.inner(), state.inner(), input)
}

#[tauri::command]
pub fn console_write(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, ConsoleState>,
    input: ConsoleWriteInput,
) -> CommandResult<()> {
    let mut inner = state
        .inner
        .lock()
        .map_err(|_| CommandError::ConsoleFailed("console lock poisoned".to_string()))?;
    let Some(session) = inner.session.as_mut() else {
        return Err(CommandError::ConsoleFailed(
            "console session is not running".to_string(),
        ));
    };
    validate_console_access(paths.inner(), session, input.session_id.as_deref())?;
    session
        .writer
        .write_all(input.data.as_bytes())
        .map_err(|error| CommandError::ConsoleFailed(format!("write console stdin: {error}")))?;
    session
        .writer
        .flush()
        .map_err(|error| CommandError::ConsoleFailed(format!("flush console stdin: {error}")))?;
    Ok(())
}

#[tauri::command]
pub fn console_submit_command(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, ConsoleState>,
    input: ConsoleSubmitInput,
) -> CommandResult<ConsoleCommandRecord> {
    let (session_id, cwd) = {
        let inner = state
            .inner
            .lock()
            .map_err(|_| CommandError::ConsoleFailed("console lock poisoned".to_string()))?;
        let Some(session) = inner.session.as_ref() else {
            return Err(CommandError::ConsoleFailed(
                "console session is not running".to_string(),
            ));
        };
        validate_console_access(paths.inner(), session, input.session_id.as_deref())?;
        (
            session.id.clone(),
            session.cwd.to_string_lossy().to_string(),
        )
    };
    record_user_command(
        &app,
        paths.inner(),
        &state.commands,
        &session_id,
        &input.command,
        &cwd,
    )
}

#[tauri::command]
pub fn console_resize(
    state: State<'_, ConsoleState>,
    input: ConsoleResizeInput,
) -> CommandResult<()> {
    let inner = state
        .inner
        .lock()
        .map_err(|_| CommandError::ConsoleFailed("console lock poisoned".to_string()))?;
    let Some(session) = inner.session.as_ref() else {
        return Ok(());
    };
    session
        .master
        .resize(PtySize {
            rows: input.rows.max(8),
            cols: input.cols.max(20),
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|error| CommandError::ConsoleFailed(format!("resize console: {error}")))?;
    Ok(())
}

#[tauri::command]
pub fn console_stop(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, ConsoleState>,
) -> CommandResult<ConsoleStateSnapshot> {
    console_stop_inner(&app, paths.inner(), state.inner())
}

impl ConsoleState {
    fn snapshot(&self, paths: &CodeDwellerPaths) -> CommandResult<ConsoleStateSnapshot> {
        let preferences = read_preferences(paths)?;
        let inner = self
            .inner
            .lock()
            .map_err(|_| CommandError::ConsoleFailed("console lock poisoned".to_string()))?;
        let output = self
            .output
            .lock()
            .map_err(|_| CommandError::ConsoleFailed("console output lock poisoned".to_string()))?
            .iter()
            .map(|chunk| chunk.chunk.as_str())
            .collect::<String>();
        let commands = self
            .commands
            .lock()
            .map_err(|_| CommandError::ConsoleFailed("console command lock poisoned".to_string()))?
            .clone();
        Ok(ConsoleStateSnapshot {
            running: inner.session.is_some(),
            session_id: inner.session.as_ref().map(|session| session.id.clone()),
            shell: inner
                .session
                .as_ref()
                .map(|session| session.shell)
                .unwrap_or(preferences.preferred_shell),
            requested_shell: inner.requested_shell,
            cwd: inner
                .session
                .as_ref()
                .map(|session| session.cwd.to_string_lossy().to_string())
                .unwrap_or_else(|| paths.source_root.to_string_lossy().to_string()),
            wsl_opt_in: preferences.wsl_opt_in,
            wsl_available: wsl_available(),
            fallback_reason: inner.fallback_reason.clone(),
            output,
            commands,
        })
    }
}

fn console_start_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &ConsoleState,
    input: Option<ConsoleStartInput>,
) -> CommandResult<ConsoleStateSnapshot> {
    let input = input.unwrap_or(ConsoleStartInput {
        preferred_shell: None,
        wsl_opt_in: None,
        cwd: None,
        session_id: None,
        cols: None,
        rows: None,
    });
    let mut preferences = read_preferences(paths)?;
    if let Some(shell) = input.preferred_shell {
        preferences.preferred_shell = shell;
    }
    if let Some(wsl_opt_in) = input.wsl_opt_in {
        preferences.wsl_opt_in = wsl_opt_in;
    }

    let requested_shell = preferences.preferred_shell;
    let wsl_is_available = wsl_available();
    let (selected_shell, fallback_reason) =
        select_shell(requested_shell, preferences.wsl_opt_in, wsl_is_available);
    let owner_session_id = input
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let requested_cwd = input
        .cwd
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .map(|value| value.trim().to_string())
        .or_else(|| {
            owner_session_id.as_deref().and_then(|session_id| {
                crate::sessions::session_workspace_root(paths, session_id)
                    .ok()
                    .flatten()
            })
        });
    let owner = if let Some(owner_session_id) = owner_session_id.as_deref() {
        if let Some(requested) = requested_cwd.as_deref() {
            crate::workspace_assignment::bind_session_for_project_operation(
                paths,
                owner_session_id,
                Some(requested),
                crate::workspace_assignment::ProjectOperation::MainTurn,
            )
            .map_err(|error| CommandError::ConsoleFailed(format!("bind console workspace: {error}")))?;
        }
        match crate::workspace_assignment::resolve_effective_workspace(paths, owner_session_id, None)
            .map_err(|error| CommandError::ConsoleFailed(format!("resolve console workspace: {error}")))?
        {
            crate::workspace_assignment::EffectiveWorkspace::Assigned(resolved) => Some(ConsoleOwner {
                session_id: owner_session_id.to_string(),
                workspace: Some(resolved.effective_workspace),
                effective_root: PathBuf::from(resolved.effective_root),
            }),
            crate::workspace_assignment::EffectiveWorkspace::Rootless
            | crate::workspace_assignment::EffectiveWorkspace::NotApplicable => Some(ConsoleOwner {
                session_id: owner_session_id.to_string(),
                workspace: None,
                effective_root: paths.source_root.clone(),
            }),
            crate::workspace_assignment::EffectiveWorkspace::Unassigned(reason) => {
                return Err(CommandError::ConsoleFailed(format!(
                    "console workspace is not assigned ({reason:?}); refusing renderer cwd"
                )));
            }
        }
    } else {
        None
    };
    let cwd = owner
        .as_ref()
        .map(|owner| owner.effective_root.clone())
        .unwrap_or_else(|| {
            requested_cwd
                .map(PathBuf::from)
                .unwrap_or_else(|| paths.source_root.clone())
        });

    let should_reuse = {
        let inner = state
            .inner
            .lock()
            .map_err(|_| CommandError::ConsoleFailed("console lock poisoned".to_string()))?;
        inner
            .session
            .as_ref()
            .is_some_and(|session| console_context_matches(session, owner.as_ref(), &cwd))
    };
    if should_reuse {
        return state.snapshot(paths);
    }
    let has_existing = state
        .inner
        .lock()
        .map_err(|_| CommandError::ConsoleFailed("console lock poisoned".to_string()))?
        .session
        .is_some();
    if has_existing {
        // A singleton console may only be reused by the same authoritative
        // owner/workspace. Re-home it deliberately instead of allowing an
        // unowned utility or another Main to inherit the old shell.
        console_stop_inner(app, paths, state)?;
    }
    let session_id = format!("console-{}", Uuid::new_v4());
    let cols = input.cols.unwrap_or(96).max(20);
    let rows = input.rows.unwrap_or(26).max(8);

    let session = spawn_console_session(
        app,
        paths,
        state,
        &session_id,
        selected_shell,
        owner.clone(),
        cwd.clone(),
        cols,
        rows,
    )?;

    {
        let mut inner = state
            .inner
            .lock()
            .map_err(|_| CommandError::ConsoleFailed("console lock poisoned".to_string()))?;
        inner.requested_shell = requested_shell;
        inner.fallback_reason = fallback_reason.clone();
        inner.session = Some(session);
    }

    emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::ConsoleSessionStarted,
            payload: json!({
                "origin": "user-console",
                "sessionId": session_id,
                "shell": selected_shell.as_str(),
                "requestedShell": requested_shell.as_str(),
                "cwd": cwd,
                "fallbackReason": fallback_reason,
                "timestamp": Local::now().to_rfc3339(),
            }),
        },
    )?;
    state.snapshot(paths)
}

/// Kill any live console PTY child on app exit so the spawned shell does not
/// linger after the window closes. Best-effort and synchronous — the app is on
/// its way out, so no events are emitted.
pub fn terminate_console_on_exit(app: &AppHandle) {
    let state = app.state::<ConsoleState>();
    let session = {
        let Ok(mut inner) = state.inner.lock() else {
            return;
        };
        inner.session.take()
    };
    if let Some(mut session) = session {
        let _ = session.child.kill();
    }
}

fn console_stop_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &ConsoleState,
) -> CommandResult<ConsoleStateSnapshot> {
    let stopped = {
        let mut inner = state
            .inner
            .lock()
            .map_err(|_| CommandError::ConsoleFailed("console lock poisoned".to_string()))?;
        inner.session.take()
    };
    if let Some(mut session) = stopped {
        let session_id = session.id.clone();
        let shell = session.shell;
        let _ = session.child.kill();
        drop(session);
        emit_execution_event(
            app,
            paths,
            &ExecutionEvent {
                event_type: ExecutionEventType::ConsoleSessionStopped,
                payload: json!({
                    "origin": "user-console",
                    "sessionId": session_id,
                    "shell": shell.as_str(),
                    "timestamp": Local::now().to_rfc3339(),
                }),
            },
        )?;
    }
    state.snapshot(paths)
}

fn spawn_console_session(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &ConsoleState,
    session_id: &str,
    shell: ConsoleShell,
    owner: Option<ConsoleOwner>,
    cwd: PathBuf,
    cols: u16,
    rows: u16,
) -> CommandResult<ConsoleSession> {
    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|error| CommandError::ConsoleFailed(format!("open pty: {error}")))?;
    let mut command = shell_command(shell);
    command.cwd(&cwd);
    let child = pair
        .slave
        .spawn_command(command)
        .map_err(|error| CommandError::ConsoleFailed(format!("spawn console shell: {error}")))?;
    drop(pair.slave);
    let mut reader = pair
        .master
        .try_clone_reader()
        .map_err(|error| CommandError::ConsoleFailed(format!("clone pty reader: {error}")))?;
    let writer = pair
        .master
        .take_writer()
        .map_err(|error| CommandError::ConsoleFailed(format!("take pty writer: {error}")))?;
    let app_for_thread = app.clone();
    let paths_for_thread = paths.clone();
    let output_for_thread = state.output.clone();
    let commands_for_thread = state.commands.clone();
    let session_id_for_thread = session_id.to_string();
    let _reader_thread = thread::spawn(move || {
        read_console_output(
            &app_for_thread,
            &paths_for_thread,
            &output_for_thread,
            &commands_for_thread,
            &session_id_for_thread,
            &mut reader,
        );
    });

    Ok(ConsoleSession {
        id: session_id.to_string(),
        shell,
        cwd,
        owner,
        master: pair.master,
        writer,
        child,
    })
}

fn console_context_matches(
    session: &ConsoleSession,
    requested_owner: Option<&ConsoleOwner>,
    requested_cwd: &std::path::Path,
) -> bool {
    console_context_values_match(
        session.owner.as_ref(),
        &session.cwd,
        requested_owner,
        requested_cwd,
    )
}

fn console_context_values_match(
    existing_owner: Option<&ConsoleOwner>,
    existing_cwd: &std::path::Path,
    requested_owner: Option<&ConsoleOwner>,
    requested_cwd: &std::path::Path,
) -> bool {
    existing_owner == requested_owner && existing_cwd == requested_cwd
}

fn validate_console_access(
    paths: &CodeDwellerPaths,
    session: &ConsoleSession,
    requested_session_id: Option<&str>,
) -> CommandResult<()> {
    let requested_session_id = requested_session_id
        .map(str::trim)
        .filter(|value| !value.is_empty());
    match (session.owner.as_ref(), requested_session_id) {
        (None, None) => Ok(()),
        (None, Some(requested)) => Err(CommandError::ConsoleFailed(format!(
            "console is unowned; refusing access from Main session {requested}"
        ))),
        (Some(owner), None) => Err(CommandError::ConsoleFailed(format!(
            "console belongs to Main session {}; refusing unowned access",
            owner.session_id
        ))),
        (Some(owner), Some(requested)) if owner.session_id != requested => {
            Err(CommandError::ConsoleFailed(format!(
                "console belongs to Main session {}; refusing access from {requested}",
                owner.session_id
            )))
        }
        (Some(owner), Some(requested)) => {
            let current = match crate::workspace_assignment::resolve_effective_workspace(
                paths,
                requested,
                None,
            )
            .map_err(|error| {
                CommandError::ConsoleFailed(format!(
                    "revalidate console workspace for {requested}: {error}"
                ))
            })? {
                crate::workspace_assignment::EffectiveWorkspace::Assigned(resolved) => ConsoleOwner {
                    session_id: requested.to_string(),
                    workspace: Some(resolved.effective_workspace),
                    effective_root: PathBuf::from(resolved.effective_root),
                },
                crate::workspace_assignment::EffectiveWorkspace::Rootless
                | crate::workspace_assignment::EffectiveWorkspace::NotApplicable => ConsoleOwner {
                    session_id: requested.to_string(),
                    workspace: None,
                    effective_root: paths.source_root.clone(),
                },
                crate::workspace_assignment::EffectiveWorkspace::Unassigned(reason) => {
                    return Err(CommandError::ConsoleFailed(format!(
                        "console workspace for {requested} is not assigned ({reason:?})"
                    )));
                }
            };
            if &current != owner || current.effective_root != session.cwd {
                return Err(CommandError::ConsoleFailed(format!(
                    "console workspace ownership changed for {requested}; refusing stale shell access"
                )));
            }
            Ok(())
        }
    }
}

fn read_console_output(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    output: &Arc<Mutex<Vec<ConsoleOutputChunk>>>,
    commands: &Arc<Mutex<Vec<ConsoleCommandRecord>>>,
    session_id: &str,
    reader: &mut Box<dyn Read + Send>,
) {
    let mut buffer = [0_u8; 4096];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => {
                let text = String::from_utf8_lossy(&buffer[..count]).to_string();
                let text = handle_exit_markers(app, paths, commands, session_id, &text);
                if text.is_empty() {
                    continue;
                }
                let chunk = ConsoleOutputChunk {
                    session_id: session_id.to_string(),
                    chunk: text,
                    timestamp: Local::now().to_rfc3339(),
                };
                if let Ok(mut entries) = output.lock() {
                    entries.push(chunk.clone());
                    trim_vec(&mut entries, MAX_OUTPUT_CHUNKS);
                }
                let _ = app.emit(CONSOLE_OUTPUT_EVENT_NAME, &chunk);
            }
            Err(_) => break,
        }
    }
}

fn handle_exit_markers(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    commands: &Arc<Mutex<Vec<ConsoleCommandRecord>>>,
    session_id: &str,
    text: &str,
) -> String {
    let mut visible = Vec::new();
    for line in text.split_inclusive(['\n', '\r']) {
        if let Some(index) = line.find(EXIT_MARKER) {
            let tail = &line[index + EXIT_MARKER.len()..];
            let code_text = tail
                .chars()
                .take_while(|ch| ch.is_ascii_digit() || *ch == '-')
                .collect::<String>();
            if let Ok(code) = code_text.parse::<i32>() {
                if let Some(record) = complete_latest_command(commands, code) {
                    let _ = emit_execution_event(
                        app,
                        paths,
                        &ExecutionEvent {
                            event_type: ExecutionEventType::ConsoleCommandCompleted,
                            payload: json!({
                                "origin": "user-console",
                                "sessionId": session_id,
                                "command": record.command,
                                "cwd": record.cwd,
                                "status": record.status,
                                "exitCode": code,
                                "timestamp": Local::now().to_rfc3339(),
                            }),
                        },
                    );
                }
            }
        } else {
            visible.push(line);
        }
    }
    visible.concat()
}

fn record_user_command(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    commands: &Arc<Mutex<Vec<ConsoleCommandRecord>>>,
    session_id: &str,
    command: &str,
    cwd: &str,
) -> CommandResult<ConsoleCommandRecord> {
    let record = ConsoleCommandRecord {
        id: format!("console-command-{}", Uuid::new_v4()),
        session_id: session_id.to_string(),
        command: command.trim().to_string(),
        cwd: cwd.to_string(),
        origin: "user-console".to_string(),
        status: "running".to_string(),
        exit_code: None,
        submitted_at: Local::now().to_rfc3339(),
        completed_at: None,
    };
    {
        let mut entries = commands.lock().map_err(|_| {
            CommandError::ConsoleFailed("console command lock poisoned".to_string())
        })?;
        entries.push(record.clone());
        trim_vec(&mut entries, MAX_COMMANDS);
    }
    emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::ConsoleCommandSubmitted,
            payload: json!({
                "origin": "user-console",
                "sessionId": session_id,
                "command": record.command,
                "cwd": record.cwd,
                "status": record.status,
                "timestamp": record.submitted_at,
            }),
        },
    )?;
    Ok(record)
}

fn complete_latest_command(
    commands: &Arc<Mutex<Vec<ConsoleCommandRecord>>>,
    exit_code: i32,
) -> Option<ConsoleCommandRecord> {
    let mut entries = commands.lock().ok()?;
    let record = entries
        .iter_mut()
        .rev()
        .find(|record| record.status == "running")?;
    record.status = if exit_code == 0 {
        "succeeded".to_string()
    } else {
        "failed".to_string()
    };
    record.exit_code = Some(exit_code);
    record.completed_at = Some(Local::now().to_rfc3339());
    Some(record.clone())
}

fn select_shell(
    requested: ConsoleShell,
    wsl_opt_in: bool,
    wsl_available: bool,
) -> (ConsoleShell, Option<String>) {
    match requested {
        ConsoleShell::PowerShell => (ConsoleShell::PowerShell, None),
        ConsoleShell::WslBash if !wsl_opt_in => (
            ConsoleShell::PowerShell,
            Some("WSL opt-in is off; using PowerShell.".to_string()),
        ),
        ConsoleShell::WslBash if !wsl_available => (
            ConsoleShell::PowerShell,
            Some("WSL is unavailable; using PowerShell.".to_string()),
        ),
        ConsoleShell::WslBash => (ConsoleShell::WslBash, None),
    }
}

fn shell_command(shell: ConsoleShell) -> CommandBuilder {
    match shell {
        ConsoleShell::PowerShell => {
            let mut command = CommandBuilder::new("powershell.exe");
            command.args(["-NoLogo", "-NoProfile", "-NoExit"]);
            command
        }
        ConsoleShell::WslBash => {
            let mut command = CommandBuilder::new("wsl.exe");
            command.args(["-e", "bash", "-l"]);
            command
        }
    }
}

fn wsl_available() -> bool {
    let mut command = Command::new("wsl.exe");
    crate::windows_spawn::mark_no_window(&mut command);
    command
        .arg("--status")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

fn preference_path(paths: &CodeDwellerPaths) -> PathBuf {
    paths.config.join("console-preferences.json")
}

fn read_preferences(paths: &CodeDwellerPaths) -> CommandResult<ConsolePreferences> {
    let path = preference_path(paths);
    if !path.exists() {
        return Ok(ConsolePreferences::default());
    }
    let body = fs::read_to_string(&path).map_err(|error| {
        CommandError::ConsoleFailed(format!("read console preferences: {error}"))
    })?;
    serde_json::from_str(&body)
        .map_err(|error| CommandError::ConsoleFailed(format!("parse console preferences: {error}")))
}

fn write_preferences(
    paths: &CodeDwellerPaths,
    preferences: &ConsolePreferences,
) -> CommandResult<()> {
    fs::create_dir_all(&paths.config)
        .map_err(|error| CommandError::ConsoleFailed(format!("create config dir: {error}")))?;
    fs::write(
        preference_path(paths),
        serde_json::to_vec_pretty(preferences).map_err(|error| {
            CommandError::ConsoleFailed(format!("serialize console preferences: {error}"))
        })?,
    )
    .map_err(|error| CommandError::ConsoleFailed(format!("write console preferences: {error}")))
}

fn trim_vec<T>(entries: &mut Vec<T>, max_len: usize) {
    if entries.len() > max_len {
        let overflow = entries.len() - max_len;
        entries.drain(0..overflow);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner(session_id: &str, workspace_id: &str, root: &str) -> ConsoleOwner {
        ConsoleOwner {
            session_id: session_id.to_string(),
            workspace: Some(crate::workspace_assignment::WorkspaceRef {
                workspace_id: workspace_id.to_string(),
                incarnation: format!("{workspace_id}-incarnation"),
            }),
            effective_root: PathBuf::from(root),
        }
    }

    #[test]
    fn f4_console_reuse_rejects_unowned_root_for_isolated_main() {
        let requested_owner = owner("main-a", "workspace-main-a", "M_A");
        assert!(!console_context_values_match(
            None,
            std::path::Path::new("R"),
            Some(&requested_owner),
            std::path::Path::new("M_A"),
        ));
    }

    #[test]
    fn f4_console_reuse_rejects_other_main_workspace() {
        let existing_owner = owner("main-a", "workspace-main-a", "M_A");
        let requested_owner = owner("main-b", "workspace-main-b", "M_B");
        assert!(!console_context_values_match(
            Some(&existing_owner),
            std::path::Path::new("M_A"),
            Some(&requested_owner),
            std::path::Path::new("M_B"),
        ));
        assert!(console_context_values_match(
            Some(&existing_owner),
            std::path::Path::new("M_A"),
            Some(&existing_owner),
            std::path::Path::new("M_A"),
        ));
    }
}
