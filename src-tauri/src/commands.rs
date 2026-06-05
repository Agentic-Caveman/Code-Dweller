use crate::{boot, paths::CodeDwellerPaths};
use chrono::Local;
use serde::Serialize;
use std::{fs, io};
use tauri::State;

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
    PanelStateWriteFailed(String),
    ErrorProbeFailed(String),
    SnapshotFailed(String),
    SnapshotProbeFailed(String),
    ModelLoadFailed(String),
    SidecarProbeFailed(String),
    ModelControlFailed(String),
    ModelControlProbeFailed(String),
    FrontierProviderFailed(String),
    FrontierProviderProbeFailed(String),
    SubscriptionFailed(String),
    SubscriptionProbeFailed(String),
    PermissionFailed(String),
    PermissionProbeFailed(String),
    AutonomousFailed(String),
    AutonomousProbeFailed(String),
    ToolFailed(String),
    ToolProbeFailed(String),
    InferenceFailed(String),
    InferenceProbeFailed(String),
    ModelProfileFailed(String),
    ModelProfileProbeFailed(String),
    EmbeddingFailed(String),
    ChatFailed(String),
    ChatProbeFailed(String),
    ChatCompletionProbeFailed(String),
    SmartPasteProbeFailed(String),
    TaskBoardFailed(String),
    TaskBoardProbeFailed(String),
    CompactFailed(String),
    CompactProbeFailed(String),
    TokenCounterProbeFailed(String),
    SessionFailed(String),
    SessionProbeFailed(String),
    IncognitoBlocked(String),
    IncognitoProbeFailed(String),
    SlashCommandFailed(String),
    SlashProbeFailed(String),
    BootFailed(String),
    BootProbeFailed(String),
    BootstrapFailed(String),
    PreferencesFailed(String),
    KnowledgeFailed(String),
    KnowledgeProbeFailed(String),
    PulseFailed(String),
    PulseProbeFailed(String),
    SubAgentFailed(String),
    SubAgentProbeFailed(String),
    BrowserFailed(String),
    BrowserProbeFailed(String),
    ConsoleFailed(String),
    ConsoleProbeFailed(String),
    MessagingFailed(String),
    MessagingProbeFailed(String),
    DataPortabilityFailed(String),
    DataPortabilityProbeFailed(String),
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

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelRuntimePaths {
    data_root: String,
    panel_store_path: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CavemanPrompt {
    content: String,
    path: String,
    data_root: String,
    exists: bool,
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
pub fn panel_get_runtime_paths(paths: State<'_, CodeDwellerPaths>) -> PanelRuntimePaths {
    PanelRuntimePaths {
        data_root: paths.data_root.to_string_lossy().to_string(),
        panel_store_path: paths
            .config
            .join("panel-state.json")
            .to_string_lossy()
            .to_string(),
    }
}

#[tauri::command]
pub fn chat_read_caveman(paths: State<'_, CodeDwellerPaths>) -> CommandResult<CavemanPrompt> {
    let context = boot::boot_context_for_paths(paths.inner())
        .map_err(|error| CommandError::ChatFailed(format!("boot context failed: {error:?}")))?;
    Ok(CavemanPrompt {
        exists: context.exists,
        content: context.content,
        path: context.caveman_path,
        data_root: context.data_root,
        timestamp: context.timestamp,
    })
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
