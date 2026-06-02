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

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SlashProbeSummary {
    chunk: String,
    data_root: Option<String>,
    all_existing_commands_work: bool,
    autocomplete_renders: bool,
    new_starts_fresh_session: bool,
    new_rebases_token_counter: bool,
    compact_triggers_compact_system: bool,
    model_opens_model_center: bool,
    interrupt_dispatches: bool,
    help_renders_command_list: bool,
    zero_window_bridge_calls: bool,
    typed_commands_only: bool,
    timestamp: Option<String>,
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

#[tauri::command]
pub fn slash_record_probe(
    paths: State<'_, CodeDwellerPaths>,
    summary: SlashProbeSummary,
) -> CommandResult<SlashProbeSummary> {
    let next = SlashProbeSummary {
        data_root: Some(paths.data_root.to_string_lossy().to_string()),
        timestamp: Some(Local::now().to_rfc3339()),
        ..summary
    };
    let target = paths.cache.join("slash-verification-state.json");
    std::fs::write(
        target,
        serde_json::to_vec_pretty(&next)
            .map_err(|error| CommandError::SlashProbeFailed(format!("serialize probe: {error}")))?,
    )
    .map_err(|error| CommandError::SlashProbeFailed(format!("write probe: {error}")))?;
    Ok(next)
}
