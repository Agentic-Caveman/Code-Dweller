use crate::{
    boot,
    execution_stream::{
        current_daily_log_path, emit_execution_event, emit_renderer_event, test_error_event,
        test_error_event_with, write_renderer_probe_summary, ExecutionEvent, RendererProbeSummary,
    },
    paths::CodeDwellerPaths,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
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

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelProbeSummary {
    chunk: String,
    data_root: String,
    panel_store_path: String,
    dock_first_header: bool,
    no_think_in_composer: bool,
    incognito_in_composer: bool,
    anchored_task_board: bool,
    detached_always_on_top: bool,
    position_persisted: bool,
    panels: serde_json::Value,
    timestamp: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ErrorBurstResult {
    chunk: &'static str,
    data_root: String,
    codes: Vec<String>,
    execution_log_matches: usize,
    errors_log_matches: usize,
    errors_log_non_error_events: usize,
    events: Vec<ExecutionEvent>,
    timestamp: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ErrorToastProbeSummary {
    chunk: String,
    data_root: String,
    codes: Vec<String>,
    execution_log_matches: usize,
    errors_log_matches: usize,
    errors_log_non_error_events: usize,
    stack_rendered: bool,
    manual_dismissed: bool,
    auto_dismissed: bool,
    independent_dismiss: bool,
    event_system: String,
    timestamp: String,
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

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatProbeSummary {
    chunk: String,
    data_root: String,
    loaded_model_streamed: bool,
    conversation_history_maintained: bool,
    stop_cancels_partial: bool,
    no_model_handled_gracefully: bool,
    caveman_injected: bool,
    zero_window_bridge_calls: bool,
    typed_commands_only: bool,
    first_response_length: usize,
    second_payload_message_count: usize,
    stopped_response_length: usize,
    no_model_message: String,
    timestamp: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatCompletionProbeSummary {
    chunk: String,
    data_root: String,
    copy_edit_regenerate_work: bool,
    copy_worked: bool,
    edit_worked: bool,
    regenerate_worked: bool,
    incognito_toggle_works: bool,
    system_message_injected: bool,
    memory_blocking_active: bool,
    session_title_appeared_immediately: bool,
    title_inference_calls: usize,
    session_title: String,
    right_click_paste_same_sink: bool,
    ctrl_v_paste_triggered: bool,
    right_click_paste_triggered: bool,
    smart_paste_sink_hits: usize,
    zero_window_bridge_calls: bool,
    typed_commands_only: bool,
    timestamp: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SmartPasteProbeSummary {
    chunk: String,
    data_root: Option<String>,
    large_paste_triggers_modal: bool,
    paste_as_is_raw_input: bool,
    attach_card_input_area: bool,
    input_clean_after_attach: bool,
    sent_card_collapsed_timeline: bool,
    card_expands_full_text: bool,
    dismiss_removes_without_sending: bool,
    multiple_cards_attach: bool,
    code_paste_bypasses_card: bool,
    summarize_requires_loaded_model_error: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    summary_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    summary_attachment_created: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    no_loaded_model: Option<bool>,
    filename_generated_correctly: bool,
    zero_window_bridge_calls: bool,
    typed_commands_only: bool,
    timestamp: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SmartPasteRagProbeSummary {
    chunk: String,
    data_root: Option<String>,
    rag_path_activates: bool,
    embedding_sidecar_runs_alongside_inference: bool,
    embedding_args_include_embedding_flag: bool,
    retrieval_top_n_correct: bool,
    card_shows_chunk_count: bool,
    code_paste_bypasses_rag: bool,
    no_embedding_model_fallback_full_injection: bool,
    under_threshold_full_injection: bool,
    retrieved_chunk_count: usize,
    top_retrieved_labels: Vec<String>,
    fallback_payload_contains_full_text: bool,
    rag_payload_omits_full_text: bool,
    zero_window_bridge_calls: bool,
    typed_commands_only: bool,
    timestamp: Option<String>,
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
pub fn execution_emit_rapid_test_errors(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<ErrorBurstResult> {
    let stamp = Local::now().format("%Y%m%d%H%M%S%3f").to_string();
    let mut codes = Vec::new();
    let mut events = Vec::new();

    for index in 1..=3 {
        let code = format!("T03_RAPID_ERROR_{stamp}_{index}");
        let event = test_error_event_with(
            code.clone(),
            format!("T-03 rapid-fire test error {index}"),
            "error-notification",
            format!("test stack line {index}\nsecond line {index}"),
        );
        emit_execution_event(&app, &paths, &event)?;
        codes.push(code);
        events.push(event);
    }

    Ok(ErrorBurstResult {
        chunk: "T-03",
        data_root: paths.data_root.to_string_lossy().to_string(),
        execution_log_matches: count_code_matches(&current_daily_log_path(&paths), &codes)?,
        errors_log_matches: count_code_matches(&paths.logs.join("errors.log"), &codes)?,
        errors_log_non_error_events: count_non_error_lines(&paths.logs.join("errors.log"))?,
        codes,
        events,
        timestamp: Local::now().to_rfc3339(),
    })
}

#[tauri::command]
pub fn execution_record_renderer_probe(
    paths: State<'_, CodeDwellerPaths>,
    summary: RendererProbeSummary,
) -> CommandResult<()> {
    write_renderer_probe_summary(&paths, summary)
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
pub fn panel_record_probe(
    paths: State<'_, CodeDwellerPaths>,
    summary: PanelProbeSummary,
) -> CommandResult<()> {
    let target = paths.cache.join("panel-verification-state.json");
    fs::write(target, serde_json::to_vec_pretty(&summary)?)
        .map_err(|error| CommandError::PanelStateWriteFailed(error.to_string()))
}

#[tauri::command]
pub fn error_record_probe(
    paths: State<'_, CodeDwellerPaths>,
    summary: ErrorToastProbeSummary,
) -> CommandResult<()> {
    let target = paths.cache.join("error-verification-state.json");
    fs::write(target, serde_json::to_vec_pretty(&summary)?)
        .map_err(|error| CommandError::ErrorProbeFailed(error.to_string()))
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

#[tauri::command]
pub fn chat_record_probe(
    paths: State<'_, CodeDwellerPaths>,
    summary: ChatProbeSummary,
) -> CommandResult<()> {
    let target = paths.cache.join("chat-verification-state.json");
    fs::write(target, serde_json::to_vec_pretty(&summary)?)
        .map_err(|error| CommandError::ChatProbeFailed(error.to_string()))
}

#[tauri::command]
pub fn chat_record_completion_probe(
    paths: State<'_, CodeDwellerPaths>,
    summary: ChatCompletionProbeSummary,
) -> CommandResult<()> {
    let target = paths.cache.join("chat-completion-verification-state.json");
    fs::write(target, serde_json::to_vec_pretty(&summary)?)
        .map_err(|error| CommandError::ChatCompletionProbeFailed(error.to_string()))
}

#[tauri::command]
pub fn interaction_mode_record_probe(
    paths: State<'_, CodeDwellerPaths>,
    summary: serde_json::Value,
) -> CommandResult<serde_json::Value> {
    let mut next = summary;
    if let Some(object) = next.as_object_mut() {
        object.insert(
            "dataRoot".to_string(),
            serde_json::Value::String(paths.data_root.to_string_lossy().to_string()),
        );
        object.insert(
            "timestamp".to_string(),
            serde_json::Value::String(Local::now().to_rfc3339()),
        );
    }
    let target = paths.cache.join("interaction-mode-verification-state.json");
    fs::write(
        target,
        serde_json::to_vec_pretty(&next)
            .map_err(|error| CommandError::ChatProbeFailed(error.to_string()))?,
    )
    .map_err(|error| CommandError::ChatProbeFailed(error.to_string()))?;
    Ok(next)
}

#[tauri::command]
pub fn smart_paste_record_probe(
    paths: State<'_, CodeDwellerPaths>,
    summary: SmartPasteProbeSummary,
) -> CommandResult<SmartPasteProbeSummary> {
    let next = SmartPasteProbeSummary {
        data_root: Some(paths.data_root.to_string_lossy().to_string()),
        timestamp: Some(Local::now().to_rfc3339()),
        ..summary
    };
    let target = paths.cache.join("smart-paste-verification-state.json");
    fs::write(
        target,
        serde_json::to_vec_pretty(&next)
            .map_err(|error| CommandError::SmartPasteProbeFailed(error.to_string()))?,
    )
    .map_err(|error| CommandError::SmartPasteProbeFailed(error.to_string()))?;
    Ok(next)
}

#[tauri::command]
pub fn smart_paste_rag_record_probe(
    paths: State<'_, CodeDwellerPaths>,
    summary: SmartPasteRagProbeSummary,
) -> CommandResult<SmartPasteRagProbeSummary> {
    let next = SmartPasteRagProbeSummary {
        data_root: Some(paths.data_root.to_string_lossy().to_string()),
        timestamp: Some(Local::now().to_rfc3339()),
        ..summary
    };
    let target = paths.cache.join("smart-paste-rag-verification-state.json");
    fs::write(
        target,
        serde_json::to_vec_pretty(&next)
            .map_err(|error| CommandError::SmartPasteProbeFailed(error.to_string()))?,
    )
    .map_err(|error| CommandError::SmartPasteProbeFailed(error.to_string()))?;
    Ok(next)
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

fn count_code_matches(path: &std::path::Path, codes: &[String]) -> CommandResult<usize> {
    let body = fs::read_to_string(path)
        .map_err(|error| CommandError::ErrorProbeFailed(format!("{}: {error}", path.display())))?;
    Ok(codes
        .iter()
        .map(|code| body.matches(&format!("\"code\":\"{code}\"")).count())
        .sum())
}

fn count_non_error_lines(path: &std::path::Path) -> CommandResult<usize> {
    let body = fs::read_to_string(path)
        .map_err(|error| CommandError::ErrorProbeFailed(format!("{}: {error}", path.display())))?;
    Ok(body
        .lines()
        .filter(|line| {
            serde_json::from_str::<serde_json::Value>(line)
                .ok()
                .and_then(|value| {
                    value
                        .get("type")
                        .and_then(|event_type| event_type.as_str())
                        .map(str::to_owned)
                })
                .is_some_and(|event_type| event_type != "errorOccurred")
        })
        .count())
}
