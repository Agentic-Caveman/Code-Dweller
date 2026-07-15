use crate::{
    commands::{CommandError, CommandResult},
    execution_stream::{emit_execution_event, ExecutionEvent, ExecutionEventType},
    paths::CodeDwellerPaths,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, State};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SlashCompactResult {
    compact_fired: bool,
    directive: String,
    timestamp: String,
}

#[tauri::command]
pub fn slash_compact(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    directive: String,
) -> CommandResult<SlashCompactResult> {
    emit_execution_event(
        &app,
        &paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::CompactFired,
            payload: json!({
                "trigger": "manual",
                "source": "slash",
                "directive": directive,
            }),
        },
    )
    .map_err(|error| CommandError::SlashCommandFailed(format!("emit compact: {error:?}")))?;
    Ok(SlashCompactResult {
        compact_fired: true,
        directive,
        timestamp: Local::now().to_rfc3339(),
    })
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlashRuntimeEventInput {
    pub phase: String,
    pub transport: String,
    pub input: Option<String>,
    pub command: Option<String>,
    pub canonical_command: Option<String>,
    pub session_id: Option<String>,
    pub operator_id: Option<String>,
    pub bridge_conversation_id: Option<String>,
    pub allowed: Option<bool>,
    pub outcome: Option<String>,
    pub reason: Option<String>,
    pub metadata: Option<Value>,
}

#[tauri::command]
pub fn slash_record_runtime_event(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    event: SlashRuntimeEventInput,
) -> CommandResult<()> {
    emit_execution_event(
        &app,
        &paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::SlashRuntimeEvent,
            payload: json!({
                "phase": event.phase,
                "transport": event.transport,
                "input": event.input,
                "command": event.command,
                "canonicalCommand": event.canonical_command,
                "sessionId": event.session_id,
                "operatorId": event.operator_id,
                "bridgeConversationId": event.bridge_conversation_id,
                "allowed": event.allowed,
                "outcome": event.outcome,
                "reason": event.reason,
                "metadata": event.metadata,
                "timestamp": Local::now().to_rfc3339(),
            }),
        },
    )
}
