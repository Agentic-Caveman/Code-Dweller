use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs::{self, OpenOptions},
    io::Write,
    time::{SystemTime, UNIX_EPOCH},
};
use tauri::State;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeWriteResult {
    wrote: bool,
    path: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IncognitoTaskCompletionResult {
    task_id: String,
    active_path: String,
    archive_path: String,
    active_exists_after_completion: bool,
    archived_after_completion: bool,
    permanently_deleted: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IncognitoProbeSummary {
    chunk: String,
    data_root: Option<String>,
    no_session_file_written: bool,
    knowledge_write_blocked: bool,
    renderer_memory_blocked: bool,
    rust_memory_rejected: bool,
    task_deleted_not_archived: bool,
    visual_indicator_rendered: bool,
    system_message_injected: bool,
    session_files_before: usize,
    session_files_after: usize,
    zero_window_bridge_calls: bool,
    typed_commands_only: bool,
    timestamp: Option<String>,
}

#[tauri::command]
pub fn incognito_attempt_knowledge_write(
    paths: State<'_, CodeDwellerPaths>,
    fact: String,
    incognito: bool,
) -> CommandResult<KnowledgeWriteResult> {
    if incognito {
        return Err(CommandError::IncognitoBlocked(
            "Knowledge graph writes are blocked during incognito sessions.".to_string(),
        ));
    }
    fs::create_dir_all(&paths.knowledge).map_err(|error| {
        CommandError::IncognitoProbeFailed(format!("create knowledge dir: {error}"))
    })?;
    let path = paths.knowledge.join("incognito-probe.jsonl");
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|error| {
            CommandError::IncognitoProbeFailed(format!("open knowledge probe: {error}"))
        })?;
    writeln!(
        file,
        "{}",
        json!({
            "fact": fact,
            "timestamp": Local::now().to_rfc3339(),
        })
    )
    .map_err(|error| {
        CommandError::IncognitoProbeFailed(format!("write knowledge probe: {error}"))
    })?;
    Ok(KnowledgeWriteResult {
        wrote: true,
        path: path.to_string_lossy().to_string(),
    })
}

#[tauri::command]
pub fn incognito_complete_task_probe(
    paths: State<'_, CodeDwellerPaths>,
    incognito: bool,
) -> CommandResult<IncognitoTaskCompletionResult> {
    fs::create_dir_all(&paths.tasks).map_err(|error| {
        CommandError::IncognitoProbeFailed(format!("create tasks dir: {error}"))
    })?;
    fs::create_dir_all(paths.tasks.join("archive")).map_err(|error| {
        CommandError::IncognitoProbeFailed(format!("create task archive: {error}"))
    })?;

    let task_id = format!("incognito-task-{}", unique_stamp());
    let active_path = paths.tasks.join(format!("{task_id}.json"));
    let archive_path = paths.tasks.join("archive").join(format!("{task_id}.json"));
    fs::write(
        &active_path,
        serde_json::to_vec_pretty(&json!({
            "taskId": task_id,
            "createdAt": Local::now().to_rfc3339(),
            "incognito": incognito,
        }))
        .map_err(|error| {
            CommandError::IncognitoProbeFailed(format!("serialize task probe: {error}"))
        })?,
    )
    .map_err(|error| CommandError::IncognitoProbeFailed(format!("write task probe: {error}")))?;

    if incognito {
        fs::remove_file(&active_path).map_err(|error| {
            CommandError::IncognitoProbeFailed(format!("delete incognito task: {error}"))
        })?;
    } else {
        fs::rename(&active_path, &archive_path).map_err(|error| {
            CommandError::IncognitoProbeFailed(format!("archive task probe: {error}"))
        })?;
    }

    let active_exists = active_path.exists();
    let archived = archive_path.exists();
    Ok(IncognitoTaskCompletionResult {
        task_id,
        active_path: active_path.to_string_lossy().to_string(),
        archive_path: archive_path.to_string_lossy().to_string(),
        active_exists_after_completion: active_exists,
        archived_after_completion: archived,
        permanently_deleted: incognito && !active_exists && !archived,
    })
}

#[tauri::command]
pub fn incognito_record_probe(
    paths: State<'_, CodeDwellerPaths>,
    summary: IncognitoProbeSummary,
) -> CommandResult<IncognitoProbeSummary> {
    let next = IncognitoProbeSummary {
        data_root: Some(paths.data_root.to_string_lossy().to_string()),
        timestamp: Some(Local::now().to_rfc3339()),
        ..summary
    };
    let target = paths.cache.join("incognito-verification-state.json");
    fs::write(
        target,
        serde_json::to_vec_pretty(&next).map_err(|error| {
            CommandError::IncognitoProbeFailed(format!("serialize probe: {error}"))
        })?,
    )
    .map_err(|error| CommandError::IncognitoProbeFailed(format!("write probe: {error}")))?;
    Ok(next)
}

fn unique_stamp() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    format!("{nanos}")
}
