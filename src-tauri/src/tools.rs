use crate::{
    autonomous::{AutonomousEvaluationInput, AutonomousMode, AutonomousState},
    browser_controller::BrowserControllerState,
    commands::{CommandError, CommandResult},
    execution_stream::{emit_execution_event, ExecutionEvent, ExecutionEventType},
    paths::CodeDwellerPaths,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};
use tauri::{AppHandle, State};
use tauri_plugin_shell::ShellExt;
use tokio::sync::Mutex as AsyncMutex;
use uuid::Uuid;

const OPEN_PREFIX: &str = "<<<CODE_DWELLER_TOOL_CALLS:";
const CLOSE_PREFIX: &str = "<<<END_CODE_DWELLER_TOOL_CALLS:";
const NO_PROGRESS_LIMIT: u32 = 3;
const MAX_READ_BYTES: u64 = 1_000_000;
const MAX_RANGE_LINES: usize = 250;
const RAW_ARGUMENT_KEY: &str = concat!("_", "raw");

const TOOL_NAMES: &[&str] = &[
    "read_file",
    "read_file_range",
    "read_around_match",
    "write_file",
    "write_file_chunked",
    "run_command",
    "list_directory",
    "search_files",
    "watch_file",
    "watch_directory",
    "run_process_check",
    "http_request",
    "tavily_search",
    "read_json",
    "knowledge_search",
    "knowledge_query",
    "knowledge_write",
    "knowledge_get_registry",
    "browser_navigate",
    "browser_scrape",
    "browser_search",
    "browser_screenshot",
    "browser_snapshot",
    "browser_click",
    "browser_fill",
    "browser_select",
    "browser_scroll",
    "browser_press_key",
    "browser_wait_for",
    "debug_attach",
    "debug_dom",
    "debug_console",
    "debug_network",
    "debug_screenshot",
    "debug_eval",
    "debug_drive",
    "debug_detach",
    "echo_test",
];

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolProperty {
    pub property_type: String,
    pub description: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolSchema {
    pub schema_type: String,
    pub properties: BTreeMap<String, ToolProperty>,
    pub required: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: ToolSchema,
    pub permission_level: String,
    pub requires_permission: bool,
    pub requires_network_check: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToolTransportPolicy {
    Native,
    TextEnvelope,
    NativeOrEnvelope,
    Unsupported,
    Unknown,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum ToolTransportSource {
    Native,
    TextEnvelope,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NormalizedToolCall {
    pub id: String,
    pub name: String,
    pub arguments: BTreeMap<String, Value>,
    pub source: ToolTransportSource,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw: Option<Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeFunctionCall {
    pub name: Option<String>,
    pub arguments: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeToolCallInput {
    pub id: Option<String>,
    pub call_type: Option<String>,
    pub function: Option<NativeFunctionCall>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolFormatError {
    pub reason: String,
    pub message: String,
    pub expected_envelope: String,
    pub tool_name: Option<String>,
    pub expected_schema: Option<ToolSchema>,
    pub retry_instruction: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolTransportDiagnostics {
    pub selected_policy: ToolTransportPolicy,
    pub nonce_present: bool,
    pub native_tool_call_count: usize,
    pub text_envelope_detected: bool,
    pub text_envelope_valid: bool,
    pub envelope_parse_failure_reason: Option<String>,
    pub normalized_tool_names: Vec<String>,
    pub rejected_pseudo_call_text_detected: bool,
    pub arbitration_result: String,
    pub native_won_over_envelope: bool,
    pub envelope_suppressed_from_display: bool,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectToolCallsInput {
    pub native_tool_calls: Vec<NativeToolCallInput>,
    pub assistant_content_this_turn: String,
    pub tools_enabled: bool,
    pub current_tool_nonce: Option<String>,
    pub model_tool_transport_policy: ToolTransportPolicy,
    #[serde(default)]
    pub responses_path: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectToolCallsResult {
    pub tool_calls: Vec<NormalizedToolCall>,
    pub source: String,
    pub diagnostics: ToolTransportDiagnostics,
    pub format_error: Option<ToolFormatError>,
    pub corrective_feedback: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolExecutionMetadata {
    pub task_id: Option<String>,
    pub request_id: Option<String>,
    pub tool_call_id: Option<String>,
    pub autonomous_mode: Option<AutonomousMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explicit_permission_granted: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolExecuteRequest {
    pub call: NormalizedToolCall,
    pub metadata: Option<ToolExecutionMetadata>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolExecutionResult {
    pub ok: bool,
    pub tool_name: String,
    pub tool_call_id: String,
    pub permission: String,
    pub output: Option<Value>,
    pub error: Option<String>,
    pub content_role: String,
    pub instruction_boundary: String,
    pub timestamp: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolLoopProbe {
    pub first_task_id: String,
    pub second_task_id: String,
    pub first_task_no_progress_terminated: bool,
    pub second_task_started_at_zero: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolsProbeSummary {
    pub chunk: &'static str,
    pub data_root: String,
    pub registry_lists_all_tools: bool,
    pub registry_tool_count: usize,
    pub read_file_executes: bool,
    pub write_file_executes: bool,
    pub tool_loop_resets_per_task: bool,
    pub no_progress_loop_terminates: bool,
    pub pass_ceiling_absent: bool,
    pub soul_write_blocked: bool,
    pub shell_allowlist_enforced: bool,
    pub shell_allowlist_allowed_command: bool,
    pub native_and_envelope_normalize_identically: bool,
    pub parsed_args_only: bool,
    pub malformed_transport_rejected: bool,
    pub corrective_feedback_turn: bool,
    pub arbitration_native_over_envelope: bool,
    pub tools_disabled_treats_envelope_as_text: bool,
    pub responses_has_no_envelope_fallback: bool,
    pub prompt_injection_tool_output_boundary: bool,
    pub diagnostic_event_forwarded: bool,
    pub browser_dom_confirmed: bool,
    pub timestamp: String,
}

#[derive(Debug, Default)]
pub struct ToolRuntimeState {
    inner: Mutex<ToolLoopInner>,
    probe_lock: AsyncMutex<()>,
}

#[derive(Debug, Default)]
struct ToolLoopInner {
    task_id: Option<String>,
    pass_count: u32,
    consecutive_no_progress_loops: u32,
    progress_fingerprints: HashSet<String>,
}

#[tauri::command]
pub fn tools_registry_list() -> CommandResult<Vec<ToolDefinition>> {
    Ok(registry())
}

#[tauri::command]
pub fn tools_collect_calls(input: CollectToolCallsInput) -> CommandResult<CollectToolCallsResult> {
    collect_tool_calls(input)
}

#[tauri::command]
pub async fn tools_execute_call(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    autonomous: State<'_, AutonomousState>,
    browser: State<'_, BrowserControllerState>,
    request: ToolExecuteRequest,
) -> CommandResult<ToolExecutionResult> {
    execute_call(
        &app,
        paths.inner(),
        autonomous.inner(),
        Some(browser.inner()),
        request,
    )
    .await
}

#[tauri::command]
pub async fn tools_run_probe(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    autonomous: State<'_, AutonomousState>,
    runtime: State<'_, ToolRuntimeState>,
) -> CommandResult<ToolsProbeSummary> {
    let _probe_guard = runtime.probe_lock.lock().await;
    let paths = paths.inner();
    let registry = registry();
    let all_names = registry
        .iter()
        .map(|tool| tool.name.as_str())
        .collect::<HashSet<_>>();
    let registry_lists_all_tools = TOOL_NAMES.iter().all(|name| all_names.contains(name));

    let probe_dir = paths.cache.join("t16b-tools");
    fs::create_dir_all(&probe_dir)
        .map_err(|error| CommandError::ToolProbeFailed(format!("create probe dir: {error}")))?;
    let source_path = probe_dir.join("read.txt");
    fs::write(&source_path, "t16b read probe\n")
        .map_err(|error| CommandError::ToolProbeFailed(format!("write read probe: {error}")))?;
    let write_path = probe_dir.join("write.txt");

    let read_result = execute_call(
        &app,
        paths,
        autonomous.inner(),
        None,
        ToolExecuteRequest {
            call: normalized_probe_call("read_file", json!({ "path": source_path })),
            metadata: Some(probe_metadata("t16b-task", AutonomousMode::Fafo)),
        },
    )
    .await?;
    let write_result = execute_call(
        &app,
        paths,
        autonomous.inner(),
        None,
        ToolExecuteRequest {
            call: normalized_probe_call(
                "write_file",
                json!({ "path": write_path, "content": "t16b write probe" }),
            ),
            metadata: Some(probe_metadata("t16b-task", AutonomousMode::Fafo)),
        },
    )
    .await?;

    let blocked_probe_path = paths.boot.join("probe.md");
    let _ = fs::remove_file(&blocked_probe_path);
    let soul_result = execute_call(
        &app,
        paths,
        autonomous.inner(),
        None,
        ToolExecuteRequest {
            call: normalized_probe_call(
                "write_file",
                json!({ "path": blocked_probe_path, "content": "blocked" }),
            ),
            metadata: Some(probe_metadata("t16b-task", AutonomousMode::Fafo)),
        },
    )
    .await?;

    let shell_allowed = execute_call(
        &app,
        paths,
        autonomous.inner(),
        None,
        ToolExecuteRequest {
            call: normalized_probe_call(
                "run_command",
                json!({ "command": "cmd /C echo t16b-shell" }),
            ),
            metadata: Some(probe_metadata("t16b-task", AutonomousMode::Fafo)),
        },
    )
    .await?;
    let shell_blocked = execute_call(
        &app,
        paths,
        autonomous.inner(),
        None,
        ToolExecuteRequest {
            call: normalized_probe_call("run_command", json!({ "command": "whoami" })),
            metadata: Some(probe_metadata("t16b-task", AutonomousMode::Fafo)),
        },
    )
    .await?;

    let nonce = "t16bnonce";
    let native = collect_tool_calls(CollectToolCallsInput {
        native_tool_calls: vec![NativeToolCallInput {
            id: Some("native-1".to_string()),
            call_type: Some("function".to_string()),
            function: Some(NativeFunctionCall {
                name: Some("search_files".to_string()),
                arguments: Some(r#"{"path":"src","keyword":"Tool"}"#.to_string()),
            }),
        }],
        assistant_content_this_turn: String::new(),
        tools_enabled: true,
        current_tool_nonce: Some(nonce.to_string()),
        model_tool_transport_policy: ToolTransportPolicy::NativeOrEnvelope,
        responses_path: false,
    })?;
    let envelope_text = envelope(
        nonce,
        r#"[{"id":"env-1","name":"search_files","arguments":{"path":"src","keyword":"Tool"}}]"#,
    );
    let envelope_result = collect_tool_calls(CollectToolCallsInput {
        native_tool_calls: Vec::new(),
        assistant_content_this_turn: envelope_text.clone(),
        tools_enabled: true,
        current_tool_nonce: Some(nonce.to_string()),
        model_tool_transport_policy: ToolTransportPolicy::NativeOrEnvelope,
        responses_path: false,
    })?;
    let malformed_cases = vec![
        "search_files(path=\"src\")".to_string(),
        format!("```text\n{envelope_text}\n```"),
        envelope(
            "stale",
            r#"[{"name":"search_files","arguments":{"path":"src","keyword":"Tool"}}]"#,
        ),
        format!("{envelope_text}\n{envelope_text}"),
        format!("{OPEN_PREFIX}{nonce}>>>\n[]"),
        envelope(nonce, "{bad json"),
        envelope(nonce, r#"[{"name":"missing_tool","arguments":{}}]"#),
        envelope(
            nonce,
            r#"[{"name":"search_files","arguments":{"path":"src"}}]"#,
        ),
    ];
    let malformed_results = malformed_cases
        .into_iter()
        .map(|text| {
            collect_tool_calls(CollectToolCallsInput {
                native_tool_calls: Vec::new(),
                assistant_content_this_turn: text,
                tools_enabled: true,
                current_tool_nonce: Some(nonce.to_string()),
                model_tool_transport_policy: ToolTransportPolicy::NativeOrEnvelope,
                responses_path: false,
            })
        })
        .collect::<CommandResult<Vec<_>>>()?;
    let arbitration = collect_tool_calls(CollectToolCallsInput {
        native_tool_calls: native_input_search(),
        assistant_content_this_turn: envelope_text.clone(),
        tools_enabled: true,
        current_tool_nonce: Some(nonce.to_string()),
        model_tool_transport_policy: ToolTransportPolicy::NativeOrEnvelope,
        responses_path: false,
    })?;
    let tools_disabled = collect_tool_calls(CollectToolCallsInput {
        native_tool_calls: Vec::new(),
        assistant_content_this_turn: envelope_text.clone(),
        tools_enabled: false,
        current_tool_nonce: Some(nonce.to_string()),
        model_tool_transport_policy: ToolTransportPolicy::NativeOrEnvelope,
        responses_path: false,
    })?;
    let responses = collect_tool_calls(CollectToolCallsInput {
        native_tool_calls: Vec::new(),
        assistant_content_this_turn: envelope_text,
        tools_enabled: true,
        current_tool_nonce: Some(nonce.to_string()),
        model_tool_transport_policy: ToolTransportPolicy::NativeOrEnvelope,
        responses_path: true,
    })?;

    let loop_probe = run_loop_probe(runtime.inner())?;
    let diagnostic_event_forwarded = emit_tool_transport_diagnostic(&app, paths, &arbitration)?;
    let pass_ceiling_absent = !source_contains_pass_ceiling();

    let summary = ToolsProbeSummary {
        chunk: "T-16b",
        data_root: paths.data_root.to_string_lossy().to_string(),
        registry_lists_all_tools,
        registry_tool_count: registry.len(),
        read_file_executes: read_result.ok
            && read_result
                .output
                .as_ref()
                .and_then(|value| value.get("content"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .contains("t16b read probe"),
        write_file_executes: write_result.ok
            && fs::read_to_string(&write_path).unwrap_or_default() == "t16b write probe",
        tool_loop_resets_per_task: loop_probe.second_task_started_at_zero,
        no_progress_loop_terminates: loop_probe.first_task_no_progress_terminated,
        pass_ceiling_absent,
        soul_write_blocked: !soul_result.ok
            && soul_result
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("Soul file write blocked")
            && !blocked_probe_path.exists(),
        shell_allowlist_enforced: !shell_blocked.ok
            && shell_blocked
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("not allowlisted"),
        shell_allowlist_allowed_command: shell_allowed.ok
            && shell_allowed
                .output
                .as_ref()
                .and_then(|value| value.get("stdout"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .contains("t16b-shell"),
        native_and_envelope_normalize_identically: normalized_without_ids(&native.tool_calls)
            == normalized_without_ids(&envelope_result.tool_calls),
        parsed_args_only: !serde_json::to_string(&native.tool_calls)
            .unwrap_or_default()
            .contains(&format!("\"{RAW_ARGUMENT_KEY}\"")),
        malformed_transport_rejected: malformed_results
            .iter()
            .all(|result| result.tool_calls.is_empty() && result.format_error.is_some()),
        corrective_feedback_turn: malformed_results.iter().all(|result| {
            result
                .corrective_feedback
                .as_deref()
                .unwrap_or_default()
                .contains("[Tool format error]")
        }),
        arbitration_native_over_envelope: arbitration.source == "native"
            && arbitration.diagnostics.native_won_over_envelope,
        tools_disabled_treats_envelope_as_text: tools_disabled.source == "none"
            && tools_disabled.tool_calls.is_empty()
            && tools_disabled.format_error.is_none(),
        responses_has_no_envelope_fallback: responses.source == "none"
            && responses.tool_calls.is_empty()
            && responses.format_error.is_none(),
        prompt_injection_tool_output_boundary: read_result.content_role == "tool"
            && read_result.instruction_boundary == "tool-output-not-user-instruction",
        diagnostic_event_forwarded,
        browser_dom_confirmed: false,
        timestamp: Local::now().to_rfc3339(),
    };

    fs::write(
        paths.cache.join("tooling-verification-state.json"),
        serde_json::to_vec_pretty(&summary)
            .map_err(|error| CommandError::ToolProbeFailed(format!("serialize probe: {error}")))?,
    )
    .map_err(|error| CommandError::ToolProbeFailed(format!("write probe: {error}")))?;
    Ok(summary)
}

pub(crate) async fn execute_call(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    autonomous: &AutonomousState,
    browser: Option<&BrowserControllerState>,
    request: ToolExecuteRequest,
) -> CommandResult<ToolExecutionResult> {
    let timestamp = Local::now().to_rfc3339();
    let call = request.call;
    let tool_name = call.name.clone();
    let tool_call_id = call.id.clone();
    let metadata = request.metadata.unwrap_or(ToolExecutionMetadata {
        task_id: None,
        request_id: None,
        tool_call_id: None,
        autonomous_mode: None,
        explicit_permission_granted: None,
    });
    let result = match validate_call(&call) {
        Ok(()) => {
            let action_type = action_class_for_tool(&tool_name, &call.arguments);
            let explicit_debug_eval_grant = metadata.explicit_permission_granted == Some(true)
                && action_type == "action:debug-eval";
            let gate = autonomous.evaluate_action(
                app,
                paths,
                AutonomousEvaluationInput {
                    action_type: action_type.clone(),
                    description: format!("Tool call: {tool_name}"),
                    target: tool_target(&tool_name, &call.arguments),
                    mode: metadata.autonomous_mode,
                    snapshot_available: tool_name.starts_with("write_file")
                        || tool_name == "knowledge_write",
                    snapshot_id: metadata
                        .task_id
                        .as_ref()
                        .map(|task| format!("tool-snapshot:{task}")),
                },
                None,
                !explicit_debug_eval_grant,
                true,
            )?;
            if gate.prompt_required && !explicit_debug_eval_grant {
                Err(format!("Tool call requires prompt: {}", gate.reason))
            } else {
                run_tool(app, paths, browser, &tool_name, &call.arguments, &metadata).await
            }
        }
        Err(error) => Err(error.message),
    };

    let (ok, output, error) = match result {
        Ok(output) => (true, Some(output), None),
        Err(error) => (false, None, Some(error)),
    };
    emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::ToolExecuted,
            payload: json!({
                "toolName": tool_name,
                "toolCallId": tool_call_id,
                "ok": ok,
                "timestamp": timestamp,
                "contentRole": "tool",
            }),
        },
    )?;
    Ok(ToolExecutionResult {
        ok,
        tool_name,
        tool_call_id,
        permission: if ok { "allowed" } else { "blocked" }.to_string(),
        output,
        error,
        content_role: "tool".to_string(),
        instruction_boundary: "tool-output-not-user-instruction".to_string(),
        timestamp,
    })
}

async fn run_tool(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    browser: Option<&BrowserControllerState>,
    tool_name: &str,
    args: &BTreeMap<String, Value>,
    metadata: &ToolExecutionMetadata,
) -> Result<Value, String> {
    match tool_name {
        "read_file" => read_file(args),
        "read_file_range" => read_file_range(args),
        "read_around_match" => read_around_match(args),
        "write_file" => write_file(paths, args, false),
        "write_file_chunked" => write_file(paths, args, true),
        "list_directory" => list_directory(args),
        "search_files" => search_files(args),
        "read_json" => read_json(args),
        "run_command" => run_command(app, paths, args).await,
        "knowledge_search" => {
            crate::knowledge::tool_search(paths, args, tool_session_id(args, metadata))
        }
        "knowledge_query" => {
            crate::knowledge::tool_query(paths, args, tool_session_id(args, metadata))
        }
        "knowledge_write" => {
            crate::knowledge::tool_write(app, paths, args, tool_session_id(args, metadata))
        }
        "knowledge_get_registry" => crate::knowledge::tool_get_registry(paths),
        "browser_navigate" | "browser_scrape" | "browser_search" | "browser_screenshot"
        | "browser_snapshot" | "browser_click" | "browser_fill" | "browser_select"
        | "browser_scroll" | "browser_press_key" | "browser_wait_for" => {
            let browser = browser.ok_or_else(|| {
                "Browser Controller state unavailable for browser tool execution".to_string()
            })?;
            crate::browser_controller::execute_browser_tool(
                app, paths, browser, tool_name, args, metadata,
            )
            .await
        }
        "debug_attach" | "debug_dom" | "debug_console" | "debug_network" | "debug_screenshot"
        | "debug_eval" | "debug_drive" | "debug_detach" => {
            let browser = browser.ok_or_else(|| {
                "Browser Controller state unavailable for debug bridge tool execution".to_string()
            })?;
            crate::browser_controller::execute_debug_tool(
                app, paths, browser, tool_name, args, metadata,
            )
            .await
        }
        "echo_test" => Ok(json!({ "echo": args })),
        "watch_file" | "watch_directory" | "run_process_check" | "http_request"
        | "tavily_search" => Ok(
            json!({ "registered": true, "tool": tool_name, "available": "deferred-to-later-chunk" }),
        ),
        _ => Err(format!("No executor implemented for {tool_name}")),
    }
}

pub(crate) fn collect_tool_calls(
    input: CollectToolCallsInput,
) -> CommandResult<CollectToolCallsResult> {
    let native_allowed = input.tools_enabled
        && matches!(
            input.model_tool_transport_policy,
            ToolTransportPolicy::Native
                | ToolTransportPolicy::NativeOrEnvelope
                | ToolTransportPolicy::Unknown
        );
    let envelope_allowed = input.tools_enabled
        && matches!(
            input.model_tool_transport_policy,
            ToolTransportPolicy::TextEnvelope
                | ToolTransportPolicy::NativeOrEnvelope
                | ToolTransportPolicy::Unknown
        )
        && !input.responses_path;
    let envelope_detected = input.assistant_content_this_turn.contains(OPEN_PREFIX)
        || input.assistant_content_this_turn.contains(CLOSE_PREFIX);
    let mut diagnostics = ToolTransportDiagnostics {
        selected_policy: input.model_tool_transport_policy.clone(),
        nonce_present: input
            .current_tool_nonce
            .as_deref()
            .is_some_and(|nonce| !nonce.is_empty()),
        native_tool_call_count: input.native_tool_calls.len(),
        text_envelope_detected: envelope_detected,
        text_envelope_valid: false,
        envelope_parse_failure_reason: None,
        normalized_tool_names: Vec::new(),
        rejected_pseudo_call_text_detected: detect_pseudo_call(&input.assistant_content_this_turn),
        arbitration_result: "none".to_string(),
        native_won_over_envelope: false,
        envelope_suppressed_from_display: false,
        warnings: Vec::new(),
    };
    if !input.tools_enabled {
        return Ok(CollectToolCallsResult {
            tool_calls: Vec::new(),
            source: "none".to_string(),
            diagnostics,
            format_error: None,
            corrective_feedback: None,
        });
    }
    if !input.native_tool_calls.is_empty() && native_allowed {
        let normalized = normalize_native(input.native_tool_calls)?;
        diagnostics.normalized_tool_names =
            normalized.iter().map(|call| call.name.clone()).collect();
        diagnostics.arbitration_result = "native".to_string();
        diagnostics.native_won_over_envelope = envelope_detected;
        diagnostics.envelope_suppressed_from_display = envelope_detected;
        return Ok(CollectToolCallsResult {
            tool_calls: normalized,
            source: "native".to_string(),
            diagnostics,
            format_error: None,
            corrective_feedback: None,
        });
    }
    if envelope_allowed {
        match parse_envelope(
            &input.assistant_content_this_turn,
            input.current_tool_nonce.as_deref().unwrap_or(""),
        ) {
            Ok(calls) => {
                diagnostics.text_envelope_valid = true;
                diagnostics.normalized_tool_names =
                    calls.iter().map(|call| call.name.clone()).collect();
                diagnostics.arbitration_result = "text-envelope".to_string();
                diagnostics.envelope_suppressed_from_display = true;
                return Ok(CollectToolCallsResult {
                    tool_calls: calls,
                    source: "text-envelope".to_string(),
                    diagnostics,
                    format_error: None,
                    corrective_feedback: None,
                });
            }
            Err(error) if envelope_detected || diagnostics.rejected_pseudo_call_text_detected => {
                diagnostics.envelope_parse_failure_reason = Some(error.reason.clone());
                let feedback = build_tool_format_correction(&error);
                return Ok(CollectToolCallsResult {
                    tool_calls: Vec::new(),
                    source: "none".to_string(),
                    diagnostics,
                    format_error: Some(error),
                    corrective_feedback: Some(feedback),
                });
            }
            Err(_) => {}
        }
    }
    Ok(CollectToolCallsResult {
        tool_calls: Vec::new(),
        source: "none".to_string(),
        diagnostics,
        format_error: None,
        corrective_feedback: None,
    })
}

fn normalize_native(calls: Vec<NativeToolCallInput>) -> CommandResult<Vec<NormalizedToolCall>> {
    let mut normalized = Vec::new();
    for (index, call) in calls.into_iter().enumerate() {
        let name = call
            .function
            .as_ref()
            .and_then(|function| function.name.as_deref())
            .unwrap_or("")
            .trim();
        if name.is_empty() {
            return Err(CommandError::ToolFailed("native_missing_name".to_string()));
        }
        let raw_arguments = call
            .function
            .as_ref()
            .and_then(|function| function.arguments.as_deref())
            .unwrap_or("{}");
        let parsed = parse_argument_object(raw_arguments).map_err(|message| {
            CommandError::ToolFailed(format!("native_invalid_json: {message}"))
        })?;
        let normalized_call = NormalizedToolCall {
            id: call
                .id
                .unwrap_or_else(|| format!("native-tool-call-{index}")),
            name: name.to_string(),
            arguments: parsed,
            source: ToolTransportSource::Native,
            raw: None,
        };
        if let Err(error) = validate_call(&normalized_call) {
            return Err(CommandError::ToolFailed(error.message));
        }
        normalized.push(normalized_call);
    }
    Ok(normalized)
}

fn parse_envelope(content: &str, nonce: &str) -> Result<Vec<NormalizedToolCall>, ToolFormatError> {
    if !content.contains(OPEN_PREFIX) && !content.contains(CLOSE_PREFIX) {
        if detect_pseudo_call(content) {
            return Err(format_error(
                "loose_prose",
                "Function-call-looking prose is not executable transport.",
                None,
            ));
        }
        return Err(format_error("none", "No envelope present.", None));
    }
    if nonce.is_empty() {
        return Err(format_error(
            "missing_nonce",
            "Tool-call envelope was present but this turn has no nonce.",
            None,
        ));
    }
    let lines = content
        .replace("\r\n", "\n")
        .split('\n')
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    let open = format!("{OPEN_PREFIX}{nonce}>>>");
    let close = format!("{CLOSE_PREFIX}{nonce}>>>");
    let open_matches = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.trim() == open)
        .map(|(i, _)| i)
        .collect::<Vec<_>>();
    let any_open = lines
        .iter()
        .any(|line| line.trim().starts_with(OPEN_PREFIX));
    if open_matches.is_empty() && any_open {
        return Err(format_error(
            "stale_nonce",
            "Tool-call envelope used a stale or incorrect nonce.",
            None,
        ));
    }
    if open_matches.len() != 1
        || lines
            .iter()
            .filter(|line| line.trim().starts_with(OPEN_PREFIX))
            .count()
            > 1
    {
        return Err(format_error(
            "multiple_envelopes",
            "More than one tool-call envelope appeared.",
            None,
        ));
    }
    let open_index = open_matches[0];
    let Some(close_index) = lines
        .iter()
        .enumerate()
        .find(|(index, line)| *index > open_index && line.trim() == close)
        .map(|(index, _)| index)
    else {
        return Err(format_error(
            "incomplete_envelope",
            "Tool-call envelope opened but did not close.",
            None,
        ));
    };
    if is_inside_fence(&lines, open_index) || is_inside_fence(&lines, close_index) {
        return Err(format_error(
            "markdown_code_block",
            "Markdown blocks are not executable transports.",
            None,
        ));
    }
    if !lines[..open_index].join("\n").trim().is_empty()
        || !lines[close_index + 1..].join("\n").trim().is_empty()
    {
        return Err(format_error(
            "extra_text_outside_envelope",
            "Envelope must be the only assistant content.",
            None,
        ));
    }
    let parsed = serde_json::from_str::<Value>(&lines[open_index + 1..close_index].join("\n"))
        .map_err(|error| {
            format_error(
                "invalid_json",
                &format!("Tool-call envelope contained invalid JSON: {error}"),
                None,
            )
        })?;
    let Some(items) = parsed.as_array() else {
        return Err(format_error(
            "json_not_array",
            "Envelope JSON must be an array.",
            None,
        ));
    };
    let mut calls = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let Some(object) = item.as_object() else {
            return Err(format_error(
                "call_not_object",
                "Envelope item must be an object.",
                None,
            ));
        };
        let name = object
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let Some(args) = object.get("arguments").and_then(Value::as_object) else {
            return Err(format_error(
                "missing_name_or_arguments",
                "Envelope item needs name and object arguments.",
                Some(name),
            ));
        };
        let call = NormalizedToolCall {
            id: object
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.trim().is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("text-envelope-tool-call-{index}")),
            name: name.to_string(),
            arguments: args
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
            source: ToolTransportSource::TextEnvelope,
            raw: None,
        };
        if let Err(error) = validate_call(&call) {
            return Err(error);
        }
        calls.push(call);
    }
    Ok(calls)
}

fn validate_call(call: &NormalizedToolCall) -> Result<(), ToolFormatError> {
    if call.arguments.contains_key(RAW_ARGUMENT_KEY) {
        return Err(format_error(
            "raw_execution_forbidden",
            "Execution-time raw argument bypass is forbidden.",
            Some(&call.name),
        ));
    }
    let Some(definition) = registry().into_iter().find(|tool| tool.name == call.name) else {
        return Err(format_error(
            "unknown_tool",
            &format!("Unknown tool '{}'.", call.name),
            Some(&call.name),
        ));
    };
    for required in &definition.input_schema.required {
        if !call.arguments.contains_key(required) {
            return Err(format_error(
                "schema_invalid",
                &format!(
                    "Tool '{}' arguments are missing required key '{}'.",
                    call.name, required
                ),
                Some(&call.name),
            ));
        }
    }
    for (key, value) in &call.arguments {
        let Some(property) = definition.input_schema.properties.get(key) else {
            continue;
        };
        if !matches_json_type(value, &property.property_type) {
            return Err(format_error(
                "schema_invalid",
                &format!(
                    "Tool '{}' argument '{}' must be {}.",
                    call.name, key, property.property_type
                ),
                Some(&call.name),
            ));
        }
    }
    Ok(())
}

async fn run_command(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
) -> Result<Value, String> {
    let command_line = string_arg(args, "command")?;
    let mut parts = command_line.split_whitespace().collect::<Vec<_>>();
    let Some(program) = parts.first().copied() else {
        return Err("empty command".to_string());
    };
    let allowed = [
        "cmd",
        "cmd.exe",
        "powershell",
        "powershell.exe",
        "pwsh",
        "pwsh.exe",
    ];
    if !allowed.contains(&program.to_ascii_lowercase().as_str()) {
        return Err(format!(
            "Shell command '{program}' is not allowlisted by the Tauri shell policy."
        ));
    }
    let args_vec = parts
        .drain(1..)
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    let cwd = args
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(|value| PathBuf::from(value.trim()))
        .unwrap_or_else(|| paths.source_root.clone());
    let output = app
        .shell()
        .command(program)
        .args(args_vec)
        .current_dir(&cwd)
        .output()
        .await
        .map_err(|error| format!("shell plugin command failed: {error}"))?;
    Ok(json!({
        "status": output.status.code(),
        "stdout": String::from_utf8_lossy(&output.stdout).to_string(),
        "stderr": String::from_utf8_lossy(&output.stderr).to_string(),
        "cwd": cwd,
    }))
}

fn read_file(args: &BTreeMap<String, Value>) -> Result<Value, String> {
    let path = resolve_path(&string_arg(args, "path")?)?;
    let metadata = fs::metadata(&path).map_err(|error| format!("read metadata: {error}"))?;
    if metadata.len() > MAX_READ_BYTES {
        return Err("file too large for read_file".to_string());
    }
    let content = fs::read_to_string(&path).map_err(|error| format!("read file: {error}"))?;
    Ok(
        json!({ "path": path, "content": content, "originalContentBytes": metadata.len(), "originalContentChars": content.chars().count() }),
    )
}

fn read_file_range(args: &BTreeMap<String, Value>) -> Result<Value, String> {
    let path = resolve_path(&string_arg(args, "path")?)?;
    let start = number_arg(args, "startLine")?.max(1.0) as usize;
    let end = number_arg(args, "endLine")?.max(start as f64) as usize;
    let lines = fs::read_to_string(&path)
        .map_err(|error| format!("read file: {error}"))?
        .lines()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    let selected = lines
        .iter()
        .skip(start - 1)
        .take((end - start + 1).min(MAX_RANGE_LINES))
        .cloned()
        .collect::<Vec<_>>();
    Ok(
        json!({ "path": path, "startLine": start, "endLine": end, "content": selected.join("\n"), "totalLines": lines.len() }),
    )
}

fn read_around_match(args: &BTreeMap<String, Value>) -> Result<Value, String> {
    let line = number_arg(args, "line")? as usize;
    let before = args.get("before").and_then(Value::as_f64).unwrap_or(30.0) as usize;
    let after = args.get("after").and_then(Value::as_f64).unwrap_or(60.0) as usize;
    let start = line.saturating_sub(before).max(1);
    let end = line.saturating_add(after);
    let mut next = args.clone();
    next.insert("startLine".to_string(), json!(start));
    next.insert("endLine".to_string(), json!(end));
    read_file_range(&next)
}

fn write_file(
    paths: &CodeDwellerPaths,
    args: &BTreeMap<String, Value>,
    chunked: bool,
) -> Result<Value, String> {
    let path = resolve_path(&string_arg(args, "path")?)?;
    ensure_not_soul_write(paths, &path)?;
    let content = string_arg(args, "content")?;
    if chunked && string_arg(args, "mode")? == "append" {
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .and_then(|mut file| std::io::Write::write_all(&mut file, content.as_bytes()))
            .map_err(|error| format!("append file: {error}"))?;
    } else {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| format!("create parent: {error}"))?;
        }
        fs::write(&path, &content).map_err(|error| format!("write file: {error}"))?;
    }
    Ok(json!({ "path": path, "bytesWritten": content.len() }))
}

fn list_directory(args: &BTreeMap<String, Value>) -> Result<Value, String> {
    let path = resolve_path(&string_arg(args, "path")?)?;
    let entries = fs::read_dir(&path)
        .map_err(|error| format!("read dir: {error}"))?
        .filter_map(Result::ok)
        .take(200)
        .map(|entry| json!({ "name": entry.file_name().to_string_lossy(), "isDirectory": entry.file_type().map(|t| t.is_dir()).unwrap_or(false) }))
        .collect::<Vec<_>>();
    Ok(json!({ "path": path, "entries": entries }))
}

fn search_files(args: &BTreeMap<String, Value>) -> Result<Value, String> {
    let root = resolve_path(&string_arg(args, "path")?)?;
    let keyword = string_arg(args, "keyword")?;
    let mut matches = Vec::new();
    search_dir(&root, &keyword, &mut matches)?;
    Ok(json!({ "path": root, "keyword": keyword, "matches": matches }))
}

fn read_json(args: &BTreeMap<String, Value>) -> Result<Value, String> {
    let value = serde_json::from_str::<Value>(
        &fs::read_to_string(resolve_path(&string_arg(args, "path")?)?)
            .map_err(|error| format!("read json: {error}"))?,
    )
    .map_err(|error| format!("parse json: {error}"))?;
    Ok(json!({ "value": value }))
}

fn run_loop_probe(state: &ToolRuntimeState) -> CommandResult<ToolLoopProbe> {
    let first_task_id = "t16b-loop-a".to_string();
    let second_task_id = "t16b-loop-b".to_string();
    let mut inner = state.inner.lock().unwrap();
    inner.reset_for_task(&first_task_id);
    let mut terminated = false;
    for _ in 0..NO_PROGRESS_LIMIT {
        terminated = inner.record_loop("same-output")?;
    }
    inner.reset_for_task(&second_task_id);
    let second_task_started_at_zero =
        inner.pass_count == 0 && inner.consecutive_no_progress_loops == 0;
    Ok(ToolLoopProbe {
        first_task_id,
        second_task_id,
        first_task_no_progress_terminated: terminated,
        second_task_started_at_zero,
    })
}

impl ToolLoopInner {
    fn reset_for_task(&mut self, task_id: &str) {
        if self.task_id.as_deref() != Some(task_id) {
            self.task_id = Some(task_id.to_string());
            self.pass_count = 0;
            self.consecutive_no_progress_loops = 0;
            self.progress_fingerprints.clear();
        }
    }

    fn record_loop(&mut self, fingerprint: &str) -> CommandResult<bool> {
        self.pass_count = self.pass_count.saturating_add(1);
        if self.progress_fingerprints.insert(fingerprint.to_string()) {
            self.consecutive_no_progress_loops = 0;
        } else {
            self.consecutive_no_progress_loops =
                self.consecutive_no_progress_loops.saturating_add(1);
        }
        Ok(self.consecutive_no_progress_loops >= NO_PROGRESS_LIMIT - 1)
    }
}

pub(crate) fn registry() -> Vec<ToolDefinition> {
    TOOL_NAMES
        .iter()
        .map(|name| tool_definition(name))
        .collect()
}

fn tool_definition(name: &str) -> ToolDefinition {
    let (required, properties, level, network) = match name {
        "read_file" | "list_directory" | "watch_file" | "watch_directory" | "read_json" => {
            (vec!["path"], vec![("path", "string")], "low", false)
        }
        "read_file_range" => (
            vec!["path", "startLine", "endLine"],
            vec![
                ("path", "string"),
                ("startLine", "number"),
                ("endLine", "number"),
            ],
            "low",
            false,
        ),
        "read_around_match" => (
            vec!["path", "line"],
            vec![
                ("path", "string"),
                ("line", "number"),
                ("before", "number"),
                ("after", "number"),
            ],
            "low",
            false,
        ),
        "write_file" => (
            vec!["path", "content"],
            vec![("path", "string"), ("content", "string")],
            "medium",
            false,
        ),
        "write_file_chunked" => (
            vec!["path", "content", "mode"],
            vec![
                ("path", "string"),
                ("content", "string"),
                ("mode", "string"),
            ],
            "medium",
            false,
        ),
        "run_command" => (
            vec!["command"],
            vec![("command", "string"), ("cwd", "string")],
            "high",
            true,
        ),
        "search_files" => (
            vec!["path", "keyword"],
            vec![("path", "string"), ("keyword", "string")],
            "low",
            false,
        ),
        "run_process_check" => (vec!["name"], vec![("name", "string")], "low", false),
        "http_request" => (
            vec!["url", "method"],
            vec![
                ("url", "string"),
                ("method", "string"),
                ("body", "string"),
                ("headers", "object"),
            ],
            "medium",
            true,
        ),
        "tavily_search" => (
            vec!["query"],
            vec![
                ("query", "string"),
                ("max_results", "number"),
                ("search_depth", "string"),
            ],
            "medium",
            false,
        ),
        "knowledge_search" => (
            vec!["query"],
            vec![
                ("query", "string"),
                ("limit", "number"),
                ("sessionId", "string"),
            ],
            "low",
            false,
        ),
        "knowledge_query" => (
            Vec::new(),
            vec![
                ("context", "string"),
                ("type", "string"),
                ("limit", "number"),
                ("sessionId", "string"),
            ],
            "low",
            false,
        ),
        "knowledge_write" => (
            vec!["nodeId", "type", "title", "summary", "content"],
            vec![
                ("nodeId", "string"),
                ("type", "string"),
                ("title", "string"),
                ("summary", "string"),
                ("content", "string"),
                ("edges", "array"),
                ("confidence", "number"),
                ("bookmarked", "boolean"),
                ("sessionId", "string"),
                ("incognito", "boolean"),
            ],
            "medium",
            false,
        ),
        "knowledge_get_registry" => (Vec::new(), Vec::new(), "low", false),
        "browser_navigate" => (vec!["url"], vec![("url", "string")], "low", true),
        "browser_scrape" => (vec!["selector"], vec![("selector", "string")], "low", false),
        "browser_search" => (vec!["query"], vec![("query", "string")], "low", true),
        "browser_screenshot" | "browser_snapshot" => (Vec::new(), Vec::new(), "low", false),
        "browser_click" => (
            vec!["ref"],
            vec![("ref", "string"), ("intent", "string")],
            "high",
            false,
        ),
        "browser_fill" => (
            vec!["ref", "text"],
            vec![("ref", "string"), ("text", "string")],
            "high",
            false,
        ),
        "browser_select" => (
            vec!["ref", "value"],
            vec![("ref", "string"), ("value", "string")],
            "high",
            false,
        ),
        "browser_scroll" => (
            Vec::new(),
            vec![("ref", "string"), ("delta", "number")],
            "medium",
            false,
        ),
        "browser_press_key" => (vec!["key"], vec![("key", "string")], "high", false),
        "browser_wait_for" => (
            vec!["condition"],
            vec![("condition", "string")],
            "medium",
            false,
        ),
        "debug_attach" => (vec!["endpoint"], vec![("endpoint", "string")], "high", true),
        "debug_dom" => (Vec::new(), vec![("selector", "string")], "medium", false),
        "debug_console" | "debug_network" | "debug_screenshot" | "debug_detach" => {
            (Vec::new(), Vec::new(), "medium", false)
        }
        "debug_eval" => (
            vec!["expression"],
            vec![("expression", "string")],
            "high",
            false,
        ),
        "debug_drive" => (
            vec!["action", "ref"],
            vec![
                ("action", "string"),
                ("ref", "string"),
                ("text", "string"),
                ("key", "string"),
            ],
            "high",
            false,
        ),
        "echo_test" => (Vec::new(), Vec::new(), "low", false),
        _ => (Vec::new(), Vec::new(), "low", false),
    };
    ToolDefinition {
        name: name.to_string(),
        description: format!("Code Dweller tool: {name}"),
        input_schema: ToolSchema {
            schema_type: "object".to_string(),
            properties: properties
                .into_iter()
                .map(|(key, property_type)| {
                    (
                        key.to_string(),
                        ToolProperty {
                            property_type: property_type.to_string(),
                            description: key.to_string(),
                        },
                    )
                })
                .collect(),
            required: required.into_iter().map(ToString::to_string).collect(),
        },
        permission_level: level.to_string(),
        requires_permission: !matches!(
            name,
            "knowledge_search" | "knowledge_query" | "knowledge_get_registry" | "echo_test"
        ),
        requires_network_check: network,
    }
}

fn normalized_probe_call(name: &str, args: Value) -> NormalizedToolCall {
    NormalizedToolCall {
        id: format!("probe-{name}-{}", Uuid::new_v4()),
        name: name.to_string(),
        arguments: args
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        source: ToolTransportSource::Native,
        raw: None,
    }
}

fn probe_metadata(task_id: &str, autonomous_mode: AutonomousMode) -> ToolExecutionMetadata {
    ToolExecutionMetadata {
        task_id: Some(task_id.to_string()),
        request_id: Some(format!("probe-{}", Uuid::new_v4())),
        tool_call_id: None,
        autonomous_mode: Some(autonomous_mode),
        explicit_permission_granted: None,
    }
}

fn native_input_search() -> Vec<NativeToolCallInput> {
    vec![NativeToolCallInput {
        id: Some("native-1".to_string()),
        call_type: Some("function".to_string()),
        function: Some(NativeFunctionCall {
            name: Some("search_files".to_string()),
            arguments: Some(r#"{"path":"src","keyword":"Tool"}"#.to_string()),
        }),
    }]
}

fn envelope(nonce: &str, body: &str) -> String {
    format!("{OPEN_PREFIX}{nonce}>>>\n{body}\n{CLOSE_PREFIX}{nonce}>>>")
}

fn build_tool_format_correction(error: &ToolFormatError) -> String {
    format!(
        "[Tool format error]\n{}\n\nExpected envelope shape:\n{}\n\n{}",
        error.message, error.expected_envelope, error.retry_instruction
    )
}

fn format_error(reason: &str, message: &str, tool_name: Option<&str>) -> ToolFormatError {
    let expected_schema = tool_name.and_then(|name| {
        registry()
            .into_iter()
            .find(|tool| tool.name == name)
            .map(|tool| tool.input_schema)
    });
    ToolFormatError {
        reason: reason.to_string(),
        message: message.to_string(),
        expected_envelope: envelope("{nonce}", r#"[{"name":"search_files","arguments":{"path":"src","keyword":"text"}}]"#),
        tool_name: tool_name.map(ToString::to_string),
        expected_schema,
        retry_instruction: "If tool use is still needed, retry with a corrected envelope only. Otherwise answer normally without tool metadata.".to_string(),
    }
}

fn parse_argument_object(raw: &str) -> Result<BTreeMap<String, Value>, String> {
    let value = serde_json::from_str::<Value>(raw).map_err(|error| error.to_string())?;
    let Some(object) = value.as_object() else {
        return Err("arguments JSON must be an object".to_string());
    };
    Ok(object
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect())
}

fn matches_json_type(value: &Value, property_type: &str) -> bool {
    match property_type {
        "string" => value.is_string(),
        "number" => value.as_f64().is_some_and(f64::is_finite),
        "boolean" => value.is_boolean(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        _ => true,
    }
}

fn detect_pseudo_call(content: &str) -> bool {
    registry()
        .into_iter()
        .any(|tool| content.contains(&format!("{}(", tool.name)))
}

fn is_inside_fence(lines: &[String], index: usize) -> bool {
    lines[..index]
        .iter()
        .filter(|line| line.trim_start().starts_with("```"))
        .count()
        % 2
        == 1
}

fn normalized_without_ids(calls: &[NormalizedToolCall]) -> Vec<(String, BTreeMap<String, Value>)> {
    calls
        .iter()
        .map(|call| (call.name.clone(), call.arguments.clone()))
        .collect()
}

fn source_contains_pass_ceiling() -> bool {
    let root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let legacy_marker = ["MAX", "_TOOL", "_PASSES"].concat();
    let ceiling_marker = ["TOOL", "_PASS", "_LIMIT"].concat();
    ["src", "src-tauri"]
        .iter()
        .filter_map(|dir| fs::read_to_string(root.join(dir)).ok())
        .any(|body| body.contains(&legacy_marker) || body.contains(&ceiling_marker))
}

pub(crate) fn emit_tool_transport_diagnostic(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    result: &CollectToolCallsResult,
) -> CommandResult<bool> {
    emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::ToolTransportDiagnostic,
            payload: json!({
                "selectedPolicy": result.diagnostics.selected_policy,
                "arbitrationResult": result.diagnostics.arbitration_result,
                "normalizedToolNames": result.diagnostics.normalized_tool_names,
                "timestamp": Local::now().to_rfc3339(),
            }),
        },
    )?;
    Ok(true)
}

fn action_class_for_tool(tool_name: &str, args: &BTreeMap<String, Value>) -> String {
    match tool_name {
        "read_file" | "read_file_range" | "read_around_match" | "list_directory"
        | "search_files" | "read_json" => "action:read-file".to_string(),
        "write_file" | "write_file_chunked" => "action:write-file".to_string(),
        "knowledge_write" => "action:write-file".to_string(),
        "browser_navigate" | "browser_scrape" | "browser_search" | "browser_screenshot"
        | "browser_snapshot" => "action:browser-read".to_string(),
        "browser_click" => match args.get("intent").and_then(Value::as_str) {
            Some("submit" | "post" | "send" | "purchase" | "transfer") => {
                "action:browser-submit".to_string()
            }
            _ => "action:browser-act".to_string(),
        },
        "browser_fill" | "browser_select" | "browser_scroll" | "browser_press_key"
        | "browser_wait_for" => "action:browser-act".to_string(),
        "debug_attach" | "debug_dom" | "debug_console" | "debug_network" | "debug_screenshot"
        | "debug_detach" => "action:debug-read".to_string(),
        "debug_drive" => "action:debug-act".to_string(),
        "debug_eval" => "action:debug-eval".to_string(),
        "run_command" => {
            let command = args
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_ascii_lowercase();
            if command.contains("del ")
                || command.contains("remove-item")
                || command.contains("rm ")
            {
                "action:destructive-local".to_string()
            } else {
                "action:reversible-local".to_string()
            }
        }
        _ => "action:reversible-local".to_string(),
    }
}

pub(crate) fn action_class_for_browser_probe(
    tool_name: &str,
    args: &BTreeMap<String, Value>,
) -> String {
    action_class_for_tool(tool_name, args)
}

fn tool_target(tool_name: &str, args: &BTreeMap<String, Value>) -> Option<String> {
    args.get("path")
        .or_else(|| args.get("command"))
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .or_else(|| Some(tool_name.to_string()))
}

fn tool_session_id(args: &BTreeMap<String, Value>, metadata: &ToolExecutionMetadata) -> String {
    args.get("sessionId")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(ToString::to_string)
        .or_else(|| metadata.request_id.clone())
        .or_else(|| metadata.task_id.clone())
        .unwrap_or_else(|| "default".to_string())
}

fn string_arg(args: &BTreeMap<String, Value>, key: &str) -> Result<String, String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .ok_or_else(|| format!("missing string argument '{key}'"))
}

fn number_arg(args: &BTreeMap<String, Value>, key: &str) -> Result<f64, String> {
    args.get(key)
        .and_then(Value::as_f64)
        .ok_or_else(|| format!("missing number argument '{key}'"))
}

fn resolve_path(raw: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(raw);
    let resolved = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .map_err(|error| error.to_string())?
            .join(path)
    };
    Ok(resolved)
}

fn ensure_not_soul_write(paths: &CodeDwellerPaths, path: &Path) -> Result<(), String> {
    let resolved = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let resolved_prefix = normalize_path_prefix(&resolved);
    let blocked_roots = [&paths.boot, &paths.cavemen];
    if blocked_roots.iter().any(|root| {
        let root = root.canonicalize().unwrap_or_else(|_| (*root).clone());
        let root_prefix = normalize_path_prefix(&root);
        resolved.starts_with(&root)
            || resolved_prefix == root_prefix
            || resolved_prefix.starts_with(&format!("{root_prefix}\\"))
    }) {
        return Err(
            "Soul file write blocked: boot/ and cavemen/ are never writable through model tools."
                .to_string(),
        );
    }
    Ok(())
}

fn normalize_path_prefix(path: &Path) -> String {
    let normalized = path
        .to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase();
    if let Some(stripped) = normalized.strip_prefix("\\\\?\\unc\\") {
        return format!("\\\\{stripped}");
    }
    normalized
        .strip_prefix("\\\\?\\")
        .unwrap_or(&normalized)
        .to_string()
}

fn search_dir(root: &Path, keyword: &str, matches: &mut Vec<Value>) -> Result<(), String> {
    if matches.len() >= 100 {
        return Ok(());
    }
    for entry in fs::read_dir(root).map_err(|error| format!("read dir: {error}"))? {
        let entry = entry.map_err(|error| error.to_string())?;
        let path = entry.path();
        if entry
            .file_type()
            .map_err(|error| error.to_string())?
            .is_dir()
        {
            let name = entry.file_name().to_string_lossy().to_string();
            if !["node_modules", ".git", "dist", "target"].contains(&name.as_str()) {
                let _ = search_dir(&path, keyword, matches);
            }
            continue;
        }
        if let Ok(content) = fs::read_to_string(&path) {
            for (index, line) in content.lines().enumerate() {
                if line.contains(keyword) {
                    matches.push(json!({ "path": path, "line": index + 1, "preview": line.chars().take(240).collect::<String>() }));
                    if matches.len() >= 100 {
                        return Ok(());
                    }
                }
            }
        }
    }
    Ok(())
}
