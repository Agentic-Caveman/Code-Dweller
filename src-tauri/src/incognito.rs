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
};
use tauri::State;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KnowledgeWriteResult {
    wrote: bool,
    path: String,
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

