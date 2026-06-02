use crate::{
    execution_stream::{
        emit_execution_event, emit_renderer_event, test_error_event, write_renderer_probe_summary,
        ExecutionEvent, RendererProbeSummary,
    },
    paths::CodeDwellerPaths,
};
use chrono::Local;
use serde::Serialize;
use std::{fs, io};
use tauri::{AppHandle, State};

pub type CommandResult<T> = Result<T, CommandError>;

#[derive(Debug, Serialize)]
#[serde(tag = "code", content = "message", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CommandError {
    VerificationWriteFailed(String),
    PingFailed(String),
    RendererEventRejected(String),
    EventEmitFailed(String),
    ExecutionLogWriteFailed(String),
    SerializationFailed(String),
}

impl From<io::Error> for CommandError {
    fn from(error: io::Error) -> Self {
        Self::VerificationWriteFailed(error.to_string())
    }
}

#[derive(Debug, Serialize)]
#[serde(transparent)]
pub struct Pong(&'static str);

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct VerificationState<'a> {
    chunk: &'a str,
    command: &'a str,
    result: &'a str,
    typed_error_code: Option<&'a str>,
    invoked_via: &'a str,
    data_root: String,
    timestamp: String,
}

/// Tauri invoke template for V3 commands:
/// 1. Renderer calls a typed wrapper around `invoke()` from @tauri-apps/api/core.
/// 2. Rust command accepts typed inputs and returns `CommandResult<T>`.
/// 3. `CommandError` is serializable and stable; callers branch on `code`.
/// 4. Privileged work stays inside narrow command handlers, never string IPC channels.
#[tauri::command]
pub fn ping(paths: State<'_, CodeDwellerPaths>) -> CommandResult<Pong> {
    write_verification_state(&paths, "pong", None)?;
    Ok(Pong("pong"))
}

#[tauri::command]
pub fn ping_fail_for_verification(paths: State<'_, CodeDwellerPaths>) -> CommandResult<Pong> {
    write_verification_state(&paths, "pong", Some("PING_FAILED"))?;
    Err(CommandError::PingFailed(
        "Intentional typed ping failure for IPC verification.".to_string(),
    ))
}

#[tauri::command]
pub fn execution_emit_renderer_event(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    event: ExecutionEvent,
) -> CommandResult<ExecutionEvent> {
    emit_renderer_event(&app, &paths, &event)?;
    Ok(event)
}

#[tauri::command]
pub fn execution_emit_test_error(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<ExecutionEvent> {
    let event = test_error_event();
    emit_execution_event(&app, &paths, &event)?;
    Ok(event)
}

#[tauri::command]
pub fn execution_record_renderer_probe(
    paths: State<'_, CodeDwellerPaths>,
    summary: RendererProbeSummary,
) -> CommandResult<()> {
    write_renderer_probe_summary(&paths, summary)
}

fn write_verification_state(
    paths: &CodeDwellerPaths,
    result: &'static str,
    typed_error_code: Option<&'static str>,
) -> CommandResult<()> {
    let state = VerificationState {
        chunk: "T-01b",
        command: "ping",
        result,
        typed_error_code,
        invoked_via: "tauri:invoke",
        data_root: paths.data_root.to_string_lossy().to_string(),
        timestamp: Local::now().to_rfc3339(),
    };
    let target = paths.cache.join("verification-state.json");
    fs::write(target, serde_json::to_vec_pretty(&state)?)?;
    Ok(())
}

impl From<serde_json::Error> for CommandError {
    fn from(error: serde_json::Error) -> Self {
        Self::VerificationWriteFailed(error.to_string())
    }
}
