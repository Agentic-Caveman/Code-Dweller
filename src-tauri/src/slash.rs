use crate::{
    commands::{CommandError, CommandResult},
    execution_stream::{emit_execution_event, ExecutionEvent, ExecutionEventType},
    paths::CodeDwellerPaths,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::json;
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


