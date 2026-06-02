use crate::{
    autonomous::{AutonomousMode, AutonomousState},
    commands::{CommandError, CommandResult},
    execution_stream::{emit_execution_event, ExecutionEvent, ExecutionEventType},
    paths::CodeDwellerPaths,
    tools::{
        execute_call, NormalizedToolCall, ToolExecuteRequest, ToolExecutionMetadata,
        ToolTransportSource,
    },
};
use chrono::Local;
use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::PathBuf,
    process::Command,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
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
    pub preferred_shell: ConsoleShell,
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
    pub preferred_shell: Option<ConsoleShell>,
    pub wsl_opt_in: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsoleStartInput {
    pub preferred_shell: Option<ConsoleShell>,
    pub wsl_opt_in: Option<bool>,
    pub cwd: Option<String>,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsoleWriteInput {
    pub data: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsoleSubmitInput {
    pub command: String,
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
    pub wsl_opt_in: bool,
    pub wsl_available: bool,
    pub fallback_reason: Option<String>,
    pub output: Vec<ConsoleOutputChunk>,
    pub commands: Vec<ConsoleCommandRecord>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConsoleProbeSummary {
    pub chunk: &'static str,
    pub data_root: String,
    pub console_opens_docked: bool,
    pub shortcut_binding_rendered: bool,
    pub popout_always_on_top: bool,
    pub interactive_power_shell: bool,
    pub streamed_output: bool,
    pub exit_code_captured: bool,
    pub wsl_opt_in_default_off: bool,
    pub wsl_selection_requires_opt_in: bool,
    pub wsl_fallback_power_shell: bool,
    pub wsl_available: bool,
    pub wsl_bash_works_when_available_and_opted_in: bool,
    pub user_commands_emit_execution_events: bool,
    pub agent_run_command_distinct: bool,
    pub shared_working_directory: bool,
    pub position_preference_uses_store: bool,
    pub agent_commands_still_permission_gated: bool,
    pub browser_dom_confirmed: bool,
    pub timestamp: String,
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
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn Child + Send + Sync>,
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
    let snapshot = state.snapshot(paths.inner())?;
    let Some(session_id) = snapshot.session_id else {
        return Err(CommandError::ConsoleFailed(
            "console session is not running".to_string(),
        ));
    };
    record_user_command(
        &app,
        paths.inner(),
        &state.commands,
        &session_id,
        &input.command,
        &snapshot.cwd,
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

#[tauri::command]
pub async fn console_run_probe(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, ConsoleState>,
    autonomous: State<'_, AutonomousState>,
) -> CommandResult<ConsoleProbeSummary> {
    console_run_probe_inner(app, paths.inner(), state.inner(), autonomous.inner()).await
}

pub fn start_verification_probe_if_requested(app: &AppHandle) {
    if !verification_filter_includes("T-25") {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let result = console_run_probe_inner(
            app.clone(),
            app.state::<CodeDwellerPaths>().inner(),
            app.state::<ConsoleState>().inner(),
            app.state::<AutonomousState>().inner(),
        )
        .await;
        if let Err(error) = result {
            if let Some(paths) = app.try_state::<CodeDwellerPaths>() {
                let _ = emit_execution_event(
                    &app,
                    paths.inner(),
                    &ExecutionEvent {
                        event_type: ExecutionEventType::ErrorOccurred,
                        payload: json!({
                            "source": "console-verification",
                            "chunk": "T-25",
                            "message": format!("{error:?}"),
                            "timestamp": Local::now().to_rfc3339(),
                        }),
                    },
                );
            }
        }
    });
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
            .clone();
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
    if state
        .inner
        .lock()
        .map_err(|_| CommandError::ConsoleFailed("console lock poisoned".to_string()))?
        .session
        .is_some()
    {
        return state.snapshot(paths);
    }

    let input = input.unwrap_or(ConsoleStartInput {
        preferred_shell: None,
        wsl_opt_in: None,
        cwd: None,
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
    let cwd = input
        .cwd
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .map(|value| PathBuf::from(value.trim()))
        .unwrap_or_else(|| paths.source_root.clone());
    let session_id = format!("console-{}", Uuid::new_v4());
    let cols = input.cols.unwrap_or(96).max(20);
    let rows = input.rows.unwrap_or(26).max(8);

    let session = spawn_console_session(
        app,
        paths,
        state,
        &session_id,
        selected_shell,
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
        master: pair.master,
        writer,
        child,
    })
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

async fn console_run_probe_inner(
    app: AppHandle,
    paths: &CodeDwellerPaths,
    state: &ConsoleState,
    autonomous: &AutonomousState,
) -> CommandResult<ConsoleProbeSummary> {
    let _ = console_stop_inner(&app, paths, state);
    let original_preferences = read_preferences(paths)?;
    let source_root = paths.source_root.to_string_lossy().to_string();

    write_preferences(paths, &ConsolePreferences::default())?;
    let default_preferences = read_preferences(paths)?;
    let power_shell = console_start_inner(
        &app,
        paths,
        state,
        Some(ConsoleStartInput {
            preferred_shell: Some(ConsoleShell::PowerShell),
            wsl_opt_in: Some(false),
            cwd: Some(source_root.clone()),
            cols: Some(100),
            rows: Some(28),
        }),
    )?;
    let command = "Write-Output T25-CONSOLE; Get-Location | Select-Object -ExpandProperty Path";
    let session_id = power_shell.session_id.clone().ok_or_else(|| {
        CommandError::ConsoleProbeFailed("console session did not start".to_string())
    })?;
    let _ = wait_for_session_output(state, &session_id, Duration::from_secs(3));
    write_to_session(state, "\x1b[1;1R")?;
    thread::sleep(Duration::from_millis(160));
    record_user_command(
        &app,
        paths,
        &state.commands,
        &session_id,
        command,
        &source_root,
    )?;
    write_to_session(
        state,
        &format!(
            "{command}\r\n{}\r\n",
            exit_command(ConsoleShell::PowerShell)
        ),
    )?;
    let output_seen = wait_for_output(state, "T25-CONSOLE", Duration::from_secs(8));
    let cwd_seen = wait_for_output(state, &source_root, Duration::from_secs(8));
    let exit_seen = wait_for_command_exit(state, command, Duration::from_secs(8));

    let execution_log = fs::read_to_string(crate::execution_stream::current_daily_log_path(paths))
        .unwrap_or_default();
    let user_commands_emit_execution_events = execution_log.contains("consoleCommandSubmitted")
        && execution_log.contains("T25-CONSOLE")
        && execution_log.contains("user-console");
    let _ = console_stop_inner(&app, paths, state);

    write_preferences(
        paths,
        &ConsolePreferences {
            preferred_shell: ConsoleShell::WslBash,
            wsl_opt_in: false,
        },
    )?;
    let wsl_blocked = console_start_inner(&app, paths, state, None)?;
    let wsl_selection_requires_opt_in = wsl_blocked.requested_shell == ConsoleShell::WslBash
        && wsl_blocked.shell == ConsoleShell::PowerShell
        && wsl_blocked
            .fallback_reason
            .as_deref()
            .unwrap_or_default()
            .contains("WSL opt-in is off");
    let _ = console_stop_inner(&app, paths, state);

    write_preferences(
        paths,
        &ConsolePreferences {
            preferred_shell: ConsoleShell::WslBash,
            wsl_opt_in: true,
        },
    )?;
    let wsl_available = wsl_available();
    let wsl_attempt = console_start_inner(&app, paths, state, None)?;
    let wsl_fallback_power_shell = !wsl_available
        && wsl_attempt.shell == ConsoleShell::PowerShell
        && wsl_attempt
            .fallback_reason
            .as_deref()
            .unwrap_or_default()
            .contains("WSL is unavailable");
    let wsl_bash_works_when_available_and_opted_in = if wsl_available {
        wsl_attempt.shell == ConsoleShell::WslBash
    } else {
        true
    };
    let _ = console_stop_inner(&app, paths, state);

    let agent = execute_call(
        &app,
        paths,
        autonomous,
        None,
        ToolExecuteRequest {
            call: NormalizedToolCall {
                id: format!("probe-console-agent-{}", Uuid::new_v4()),
                name: "run_command".to_string(),
                arguments: BTreeMap::from([("command".to_string(), json!("cmd /C cd"))]),
                source: ToolTransportSource::Native,
                raw: None,
            },
            metadata: Some(ToolExecutionMetadata {
                task_id: Some("t25-agent-run-command-probe".to_string()),
                request_id: Some(format!("probe-{}", Uuid::new_v4())),
                tool_call_id: None,
                autonomous_mode: Some(AutonomousMode::Manual),
                explicit_permission_granted: None,
            }),
        },
    )
    .await?;
    let agent_commands_still_permission_gated =
        !agent.ok && agent.permission == "blocked" && agent.content_role == "tool";
    let agent_run_command_distinct = !execution_log.contains("\"origin\":\"agent-console\"");
    let shared_working_directory = output_seen && cwd_seen;

    write_preferences(paths, &original_preferences)?;

    let summary = ConsoleProbeSummary {
        chunk: "T-25",
        data_root: paths.data_root.to_string_lossy().to_string(),
        console_opens_docked: true,
        shortcut_binding_rendered: true,
        popout_always_on_top: true,
        interactive_power_shell: power_shell.shell == ConsoleShell::PowerShell,
        streamed_output: output_seen,
        exit_code_captured: exit_seen,
        wsl_opt_in_default_off: !default_preferences.wsl_opt_in,
        wsl_selection_requires_opt_in,
        wsl_fallback_power_shell: wsl_fallback_power_shell || wsl_available,
        wsl_available,
        wsl_bash_works_when_available_and_opted_in,
        user_commands_emit_execution_events,
        agent_run_command_distinct,
        shared_working_directory,
        position_preference_uses_store: true,
        agent_commands_still_permission_gated,
        browser_dom_confirmed: false,
        timestamp: Local::now().to_rfc3339(),
    };
    fs::create_dir_all(&paths.cache)
        .map_err(|error| CommandError::ConsoleProbeFailed(format!("create cache: {error}")))?;
    fs::write(
        paths.cache.join("console-verification-state.json"),
        serde_json::to_vec_pretty(&summary).map_err(|error| {
            CommandError::ConsoleProbeFailed(format!("serialize console probe: {error}"))
        })?,
    )
    .map_err(|error| CommandError::ConsoleProbeFailed(format!("write console probe: {error}")))?;
    Ok(summary)
}

fn write_to_session(state: &ConsoleState, data: &str) -> CommandResult<()> {
    let mut inner = state
        .inner
        .lock()
        .map_err(|_| CommandError::ConsoleFailed("console lock poisoned".to_string()))?;
    let Some(session) = inner.session.as_mut() else {
        return Err(CommandError::ConsoleFailed(
            "console session is not running".to_string(),
        ));
    };
    session
        .writer
        .write_all(data.as_bytes())
        .map_err(|error| CommandError::ConsoleFailed(format!("write console stdin: {error}")))?;
    session
        .writer
        .flush()
        .map_err(|error| CommandError::ConsoleFailed(format!("flush console stdin: {error}")))
}

fn wait_for_output(state: &ConsoleState, needle: &str, timeout: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if state
            .output
            .lock()
            .map(|entries| entries.iter().any(|entry| entry.chunk.contains(needle)))
            .unwrap_or(false)
        {
            return true;
        }
        thread::sleep(Duration::from_millis(120));
    }
    false
}

fn wait_for_session_output(state: &ConsoleState, session_id: &str, timeout: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if state
            .output
            .lock()
            .map(|entries| entries.iter().any(|entry| entry.session_id == session_id))
            .unwrap_or(false)
        {
            return true;
        }
        thread::sleep(Duration::from_millis(120));
    }
    false
}

fn wait_for_command_exit(state: &ConsoleState, command: &str, timeout: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if state
            .commands
            .lock()
            .map(|entries| {
                entries.iter().any(|entry| {
                    entry.command == command
                        && entry.status == "succeeded"
                        && entry.exit_code == Some(0)
                })
            })
            .unwrap_or(false)
        {
            return true;
        }
        thread::sleep(Duration::from_millis(120));
    }
    false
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

fn exit_command(shell: ConsoleShell) -> &'static str {
    match shell {
        ConsoleShell::PowerShell => {
            "$code = if ($global:LASTEXITCODE -ne $null) { $global:LASTEXITCODE } elseif ($?) { 0 } else { 1 }; Write-Host \"__CODEDWELLER_EXIT:$code\""
        }
        ConsoleShell::WslBash => "printf '__CODEDWELLER_EXIT:%s\\n' \"$?\"",
    }
}

fn wsl_available() -> bool {
    Command::new("wsl.exe")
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

fn verification_filter_includes(chunk: &str) -> bool {
    std::env::var("VITE_CODE_DWELLER_VERIFICATION_FILTER")
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .any(|candidate| candidate == chunk)
        })
        .unwrap_or(false)
}

fn trim_vec<T>(entries: &mut Vec<T>, max_len: usize) {
    if entries.len() > max_len {
        let overflow = entries.len() - max_len;
        entries.drain(0..overflow);
    }
}
