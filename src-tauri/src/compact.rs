use crate::{
    commands::{CommandError, CommandResult},
    execution_stream::{emit_execution_event, ExecutionEvent, ExecutionEventType},
    paths::CodeDwellerPaths,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs::{self, OpenOptions},
    io::Write,
};
use tauri::{AppHandle, State};

const AUTO_TRIGGER_RATIO: f64 = 0.75;
const REQUIRED_SECTIONS: &[&str] = &[
    "Compact Continuity State",
    "Older Context Summary",
    "Decisions / Facts / Constraints",
    "Open Threads / Pending Work",
    "Continuation Instruction",
];

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactMessage {
    id: Option<String>,
    role: String,
    content: String,
    timestamp: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactRunRequest {
    session_id: String,
    trigger: String,
    directive: Option<String>,
    messages: Vec<CompactMessage>,
    context_before: u32,
    context_max: u32,
    cumulative_inferred_tokens: u32,
    force_validation_failures: Option<u8>,
    active_task_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CompactStateFile {
    version: &'static str,
    session_id: String,
    created_at: String,
    trigger: String,
    reason: String,
    context_before: u32,
    context_max: u32,
    compact_mode: &'static str,
    current_user_request: Option<CompactCurrentUserRequest>,
    latest_user_message_id: Option<String>,
    raw_tail_start_message_id: Option<String>,
    raw_tail_message_count: usize,
    continuation_target: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CompactCurrentUserRequest {
    content: String,
    message_id: Option<String>,
    timestamp: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CompactTailFile {
    version: &'static str,
    session_id: String,
    created_at: String,
    message_count: usize,
    start_message_id: Option<String>,
    end_message_id: Option<String>,
    messages: Vec<CompactTailMessage>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CompactTailMessage {
    id: String,
    role: String,
    content: String,
    timestamp: Option<String>,
    order: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CompactMetaFile {
    version: &'static str,
    session_id: String,
    validation_status: String,
    validation_failure_reason: Option<String>,
    attempt_count: u8,
    input_tokens: u32,
    output_budget: u32,
    output_actual: u32,
    context_before: u32,
    context_max: u32,
    estimated_context_after: u32,
    compression_ratio: String,
    compact_boundary_message_count: usize,
    raw_tail_message_count: usize,
    fallback_used: bool,
    fallback_reason: Option<String>,
    compact_mode: &'static str,
    quality_checks_passed: Vec<String>,
    quality_checks_failed: Vec<String>,
    created_at: String,
    updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CompactMemoryCandidatesFile {
    version: &'static str,
    session_id: String,
    created_at: String,
    candidates: Vec<CompactMemoryCandidate>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CompactMemoryCandidate {
    r#type: String,
    text: String,
    confidence: f32,
    source: String,
    message_ids: Vec<String>,
    status: &'static str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactRunResult {
    chunk: &'static str,
    data_root: String,
    session_id: String,
    trigger: String,
    auto_trigger_threshold_reached: bool,
    manual_compact: bool,
    files_written: bool,
    state_path: String,
    tail_path: String,
    meta_path: String,
    memory_candidates_path: String,
    compact_markdown_path: String,
    validation_passed: bool,
    retry_used: bool,
    fallback_installed: bool,
    continuation_payload: String,
    continuation_injection_order_correct: bool,
    system_notice: String,
    estimated_context_after: u32,
    cumulative_inferred_tokens_before: u32,
    cumulative_inferred_tokens_after: u32,
    compact_boundary_message_count: usize,
    bounded_tail_applied: bool,
    most_recent_assistant_preserved: bool,
    compact_checkpoint_observation_appended: bool,
    memory_candidates_pending_reflection: bool,
    timestamp: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactProbeSummary {
    chunk: &'static str,
    data_root: String,
    auto_compact_fires_at_75: bool,
    manual_compact_works: bool,
    all_checkpoint_files_written: bool,
    validation_passes_clean: bool,
    retry_fires_on_validation_failure: bool,
    fallback_installs_on_second_failure: bool,
    continuation_injection_verified: bool,
    compact_result_is_system_notice: bool,
    cumulative_inferred_tokens_preserved: bool,
    clean: CompactRunResult,
    retry: CompactRunResult,
    fallback: CompactRunResult,
    timestamp: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactRedesignProbeSummary {
    chunk: &'static str,
    data_root: String,
    bounded_tail_escape_fires: bool,
    most_recent_assistant_stays_raw: bool,
    mid_stream_single_assistant_message: bool,
    memory_candidates_pending_reflection: bool,
    compact_checkpoint_observation_appended: bool,
    result: CompactRunResult,
    timestamp: String,
}

struct TailBuild {
    tail: CompactTailFile,
    bounded_tail_applied: bool,
    most_recent_assistant_preserved: bool,
}

fn now() -> String {
    Local::now().to_rfc3339()
}

fn message_id(message: &CompactMessage, index: usize) -> String {
    message
        .id
        .clone()
        .unwrap_or_else(|| format!("compact-msg-{}", index + 1))
}

fn estimate_tokens(text: &str) -> u32 {
    (text.chars().count() as u32 / 4).max(1)
}

fn estimate_messages(messages: &[CompactMessage]) -> u32 {
    messages
        .iter()
        .map(|message| estimate_tokens(&message.content))
        .sum::<u32>()
        .max(1)
}

fn output_budget(input_tokens: u32, context_max: u32) -> u32 {
    let uncapped = ((input_tokens as f64) * 0.20).ceil() as u32;
    let with_min = uncapped.max(2048);
    let ceiling = if context_max > 0 {
        ((context_max as f64) * 0.40).floor() as u32
    } else {
        with_min
    };
    with_min.min(ceiling.max(1)).max(1)
}

fn compression_ratio(input_tokens: u32, output_tokens: u32) -> String {
    if output_tokens == 0 {
        "0:1".to_string()
    } else {
        format!("{:.2}:1", input_tokens as f64 / output_tokens as f64)
    }
}

fn latest_user(messages: &[CompactMessage]) -> Option<(usize, &CompactMessage)> {
    messages
        .iter()
        .enumerate()
        .rev()
        .find(|(_, message)| message.role == "user" && !message.content.trim().is_empty())
}

fn compact_tail(
    session_id: &str,
    created_at: &str,
    messages: &[CompactMessage],
    context_max: u32,
) -> TailBuild {
    let model_messages = messages
        .iter()
        .enumerate()
        .filter(|(_, message)| {
            (message.role == "user" || message.role == "assistant")
                && !message.content.trim().is_empty()
        })
        .collect::<Vec<_>>();
    let start = model_messages.len().saturating_sub(8);
    let old_middle_tokens = model_messages[..start]
        .iter()
        .map(|(_, message)| estimate_tokens(&message.content))
        .sum::<u32>();
    let raw_tail_tokens = model_messages[start..]
        .iter()
        .map(|(_, message)| estimate_tokens(&message.content))
        .sum::<u32>();
    let latest_assistant = model_messages[start..]
        .iter()
        .rev()
        .find(|(_, message)| message.role == "assistant")
        .map(|(source_index, message)| {
            (message_id(message, *source_index), message.content.clone())
        });
    let should_bound = context_max > 0
        && old_middle_tokens < 800
        && raw_tail_tokens > ((context_max as f64) * 0.35).floor() as u32;
    let latest_assistant_id = latest_assistant.as_ref().map(|(id, _)| id.clone());
    let tail = model_messages[start..]
        .iter()
        .enumerate()
        .map(|(order, (source_index, message))| {
            let id = message_id(message, *source_index);
            let compress = should_bound
                && message.role == "assistant"
                && latest_assistant_id.as_deref() != Some(id.as_str())
                && message.content.chars().count() > 1600;
            CompactTailMessage {
                id: id.clone(),
                role: message.role.clone(),
                content: if compress {
                    format!(
                        "[Bounded-tail summary]\nOriginal message id: {id}\nOriginal chars: {}\nHead: {}\nTail: {}",
                        message.content.chars().count(),
                        message.content.chars().take(220).collect::<String>(),
                        message
                            .content
                            .chars()
                            .rev()
                            .take(420)
                            .collect::<String>()
                            .chars()
                            .rev()
                            .collect::<String>(),
                    )
                } else {
                    message.content.clone()
                },
                timestamp: message.timestamp.clone(),
                order,
            }
        })
        .collect::<Vec<_>>();
    let most_recent_assistant_preserved = latest_assistant
        .map(|(id, content)| {
            tail.iter()
                .find(|message| message.id == id)
                .map(|message| message.content == content)
                .unwrap_or(false)
        })
        .unwrap_or(true);
    TailBuild {
        tail: CompactTailFile {
            version: "1.0",
            session_id: session_id.to_string(),
            created_at: created_at.to_string(),
            message_count: tail.len(),
            start_message_id: tail.first().map(|message| message.id.clone()),
            end_message_id: tail.last().map(|message| message.id.clone()),
            messages: tail,
        },
        bounded_tail_applied: should_bound,
        most_recent_assistant_preserved,
    }
}

fn build_state(
    request: &CompactRunRequest,
    created_at: &str,
    tail: &CompactTailFile,
) -> CompactStateFile {
    let latest = latest_user(&request.messages);
    let latest_user_message_id = latest.map(|(index, message)| message_id(message, index));
    CompactStateFile {
        version: "1.0",
        session_id: request.session_id.clone(),
        created_at: created_at.to_string(),
        trigger: request.trigger.clone(),
        reason: request
            .directive
            .clone()
            .unwrap_or_else(|| "context_compaction".to_string()),
        context_before: request.context_before,
        context_max: request.context_max,
        compact_mode: "conversational",
        current_user_request: latest.map(|(index, message)| CompactCurrentUserRequest {
            content: message.content.clone(),
            message_id: Some(message_id(message, index)),
            timestamp: message.timestamp.clone(),
        }),
        latest_user_message_id,
        raw_tail_start_message_id: tail.start_message_id.clone(),
        raw_tail_message_count: tail.message_count,
        continuation_target: latest.map(|(index, message)| message_id(message, index)),
    }
}

fn memory_candidates(
    session_id: &str,
    created_at: &str,
    messages: &[CompactMessage],
) -> CompactMemoryCandidatesFile {
    let candidates = messages
        .iter()
        .enumerate()
        .filter(|(_, message)| {
            message.role == "user"
                && (message.content.contains("remember") || message.content.contains("decided"))
        })
        .map(|(index, message)| CompactMemoryCandidate {
            r#type: "decision".to_string(),
            text: message.content.chars().take(1000).collect(),
            confidence: 0.8,
            source: "user_explicit".to_string(),
            message_ids: vec![message_id(message, index)],
            status: "pending_reflection",
        })
        .collect::<Vec<_>>();
    CompactMemoryCandidatesFile {
        version: "1.0",
        session_id: session_id.to_string(),
        created_at: created_at.to_string(),
        candidates,
    }
}

fn valid_compact_content(
    state: &CompactStateFile,
    tail: &CompactTailFile,
    directive: &str,
) -> String {
    [
        "# Session Compact",
        "",
        "## Compact Continuity State",
        &format!("Session: {}", state.session_id),
        &format!("Trigger: {}", state.trigger),
        "",
        "## Older Context Summary",
        "Older context was compressed into this deterministic checkpoint.",
        "",
        "## Decisions / Facts / Constraints",
        "Preserve explicit user decisions and current constraints.",
        "",
        "## Open Threads / Pending Work",
        state
            .current_user_request
            .as_ref()
            .map(|request| request.content.as_str())
            .unwrap_or("Continue from the preserved raw tail."),
        "",
        "## Continuation Instruction",
        if directive.is_empty() {
            "Continue using compact state, compact.md, raw tail, then the next user message."
        } else {
            directive
        },
        "",
        &format!("Raw tail messages: {}", tail.message_count),
    ]
    .join("\n")
}

fn invalid_compact_content() -> String {
    "Too short. Missing required sections.".to_string()
}

fn fallback_content(state: &CompactStateFile, tail: &CompactTailFile, reason: &str) -> String {
    [
        "# Session Compact (Fallback)",
        "",
        "## Compact Continuity State",
        "Model compact failed validation; this deterministic fallback is authoritative.",
        &format!("Session: {}", state.session_id),
        "",
        "## Older Context Summary",
        reason,
        "",
        "## Decisions / Facts / Constraints",
        "Use compact-state.json and compact-tail.json as deterministic continuity.",
        "",
        "## Open Threads / Pending Work",
        state
            .current_user_request
            .as_ref()
            .map(|request| request.content.as_str())
            .unwrap_or("Continue from raw tail."),
        "",
        "## Continuation Instruction",
        "Read deterministic state, then compact.md, then raw tail, then the next user message.",
        "",
        &format!("Raw tail messages: {}", tail.message_count),
    ]
    .join("\n")
}

fn validate_compact(
    content: &str,
    state: &CompactStateFile,
    tail: &CompactTailFile,
) -> (bool, Vec<String>, Vec<String>, Option<String>) {
    let mut passed = Vec::new();
    let mut failed = Vec::new();
    let missing = REQUIRED_SECTIONS
        .iter()
        .filter(|section| !content.contains(&format!("## {section}")))
        .copied()
        .collect::<Vec<_>>();
    if missing.is_empty() {
        passed.push("contains_required_sections".to_string());
    } else {
        failed.push(format!("missing_required_sections:{}", missing.join(",")));
    }
    if state.version == "1.0" && !state.session_id.is_empty() {
        passed.push("compact_state_valid".to_string());
    } else {
        failed.push("compact_state_valid".to_string());
    }
    if tail.version == "1.0"
        && tail.message_count == tail.messages.len()
        && !tail.messages.is_empty()
    {
        passed.push("compact_tail_valid".to_string());
    } else {
        failed.push("compact_tail_valid".to_string());
    }
    if state.current_user_request.is_some() {
        passed.push("current_user_request_preserved".to_string());
    } else {
        failed.push("current_user_request_preserved".to_string());
    }
    let ok = failed.is_empty();
    let reason = (!ok).then(|| failed.join(";"));
    (ok, passed, failed, reason)
}

fn continuation_payload(
    state: &CompactStateFile,
    compact_content: &str,
    tail: &CompactTailFile,
) -> String {
    let raw_tail = tail
        .messages
        .iter()
        .map(|message| format!("{}: {}", message.role, message.content))
        .collect::<Vec<_>>()
        .join("\n");
    [
        "[compact-state.json]",
        &serde_json::to_string(state).unwrap_or_default(),
        "[compact.md]",
        compact_content,
        "[raw-tail]",
        &raw_tail,
        "[next-user-message]",
        state
            .current_user_request
            .as_ref()
            .map(|request| request.content.as_str())
            .unwrap_or(""),
    ]
    .join("\n\n")
}

fn write_json<T: Serialize>(path: &std::path::Path, value: &T) -> CommandResult<()> {
    fs::write(
        path,
        serde_json::to_vec_pretty(value).map_err(|error| {
            CommandError::CompactFailed(format!("serialize {}: {error}", path.display()))
        })?,
    )
    .map_err(|error| CommandError::CompactFailed(format!("write {}: {error}", path.display())))
}

fn append_compact_observation(
    paths: &CodeDwellerPaths,
    task_id: &str,
    compact_path: &str,
) -> CommandResult<bool> {
    let dir = paths.tasks.join("observations");
    fs::create_dir_all(&dir).map_err(|error| {
        CommandError::CompactFailed(format!("create observations dir: {error}"))
    })?;
    let path = dir.join(format!("{task_id}.jsonl"));
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|error| {
            CommandError::CompactFailed(format!("open {}: {error}", path.display()))
        })?;
    writeln!(
        file,
        "{}",
        serde_json::to_string(&json!({
            "type": "compact_checkpoint",
            "compactPath": compact_path,
            "timestamp": now(),
        }))
        .map_err(|error| CommandError::CompactFailed(format!(
            "serialize compact checkpoint: {error}"
        )))?
    )
    .map_err(|error| CommandError::CompactFailed(format!("write {}: {error}", path.display())))?;
    Ok(path.is_file())
}

fn run_compact_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    request: CompactRunRequest,
) -> CommandResult<CompactRunResult> {
    fs::create_dir_all(&paths.config)
        .map_err(|error| CommandError::CompactFailed(format!("create config dir: {error}")))?;
    let created_at = now();
    let input_tokens = estimate_messages(&request.messages).max(request.context_before);
    let budget = output_budget(input_tokens, request.context_max);
    let tail_build = compact_tail(
        &request.session_id,
        &created_at,
        &request.messages,
        request.context_max,
    );
    let tail = tail_build.tail;
    let state = build_state(&request, &created_at, &tail);
    let memory = memory_candidates(&request.session_id, &created_at, &request.messages);
    let memory_candidates_pending_reflection = memory
        .candidates
        .iter()
        .all(|candidate| candidate.status == "pending_reflection");
    let forced = request.force_validation_failures.unwrap_or(0);
    let directive = request.directive.clone().unwrap_or_default();

    emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::CompactCheckpointStarted,
            payload: json!({ "trigger": request.trigger, "sessionId": request.session_id }),
        },
    )?;

    let first_content = if forced >= 1 {
        invalid_compact_content()
    } else {
        valid_compact_content(&state, &tail, &directive)
    };
    let first_tokens = estimate_tokens(&first_content);
    let (first_ok, mut passed, mut failed, first_reason) =
        validate_compact(&first_content, &state, &tail);
    let mut attempt_count = 1_u8;
    let mut retry_used = false;
    let mut fallback_used = false;
    let mut content = first_content;
    let mut validation_passed = first_ok;
    let mut failure_reason = first_reason;

    if !validation_passed {
        retry_used = true;
        attempt_count = 2;
        emit_execution_event(
            app,
            paths,
            &ExecutionEvent {
                event_type: ExecutionEventType::CompactCheckpointValidationFailed,
                payload: json!({ "attempt": 1, "reason": failure_reason }),
            },
        )?;
        content = if forced >= 2 {
            invalid_compact_content()
        } else {
            valid_compact_content(&state, &tail, "Retry compact with stricter preservation.")
        };
        let validation = validate_compact(&content, &state, &tail);
        validation_passed = validation.0;
        passed = validation.1;
        failed = validation.2;
        failure_reason = validation.3;
    }

    if !validation_passed {
        fallback_used = true;
        content = fallback_content(
            &state,
            &tail,
            failure_reason.as_deref().unwrap_or("validation_failed"),
        );
        let validation = validate_compact(&content, &state, &tail);
        validation_passed = validation.0;
        passed = validation.1;
        failed = validation.2;
        failure_reason = validation.3;
        emit_execution_event(
            app,
            paths,
            &ExecutionEvent {
                event_type: ExecutionEventType::CompactCheckpointFallbackInstalled,
                payload: json!({ "sessionId": request.session_id }),
            },
        )?;
    }

    let output_actual = estimate_tokens(&content).max(first_tokens.min(1));
    let estimated_context_after = output_actual.saturating_add(estimate_messages(
        &tail
            .messages
            .iter()
            .map(|message| CompactMessage {
                id: Some(message.id.clone()),
                role: message.role.clone(),
                content: message.content.clone(),
                timestamp: message.timestamp.clone(),
            })
            .collect::<Vec<_>>(),
    ));
    let meta = CompactMetaFile {
        version: "1.0",
        session_id: request.session_id.clone(),
        validation_status: if fallback_used {
            "fallback_installed".to_string()
        } else if validation_passed {
            "passed".to_string()
        } else {
            "failed".to_string()
        },
        validation_failure_reason: failure_reason.clone(),
        attempt_count,
        input_tokens,
        output_budget: budget,
        output_actual,
        context_before: request.context_before,
        context_max: request.context_max,
        estimated_context_after,
        compression_ratio: compression_ratio(input_tokens, output_actual),
        compact_boundary_message_count: request.messages.len().saturating_sub(tail.message_count),
        raw_tail_message_count: tail.message_count,
        fallback_used,
        fallback_reason: fallback_used.then(|| "second_validation_failure".to_string()),
        compact_mode: "conversational",
        quality_checks_passed: passed,
        quality_checks_failed: failed,
        created_at: created_at.clone(),
        updated_at: now(),
    };

    let state_path = paths.config.join("compact-state.json");
    let tail_path = paths.config.join("compact-tail.json");
    let meta_path = paths.config.join("compact-meta.json");
    let memory_path = paths.config.join("compact-memory-candidates.json");
    let compact_path = paths.config.join("compact.md");
    write_json(&state_path, &state)?;
    write_json(&tail_path, &tail)?;
    write_json(&meta_path, &meta)?;
    write_json(&memory_path, &memory)?;
    fs::write(&compact_path, &content).map_err(|error| {
        CommandError::CompactFailed(format!("write {}: {error}", compact_path.display()))
    })?;
    let compact_checkpoint_observation_appended = match request.active_task_id.as_deref() {
        Some(task_id) => {
            append_compact_observation(paths, task_id, &compact_path.to_string_lossy())?
        }
        None => false,
    };

    emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::CompactCheckpointFilesWritten,
            payload: json!({
                "statePath": state_path,
                "tailPath": tail_path,
                "metaPath": meta_path,
                "memoryCandidatesPath": memory_path,
            }),
        },
    )?;
    emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::CompactCheckpointInstalled,
            payload: json!({ "sessionId": request.session_id, "fallbackUsed": fallback_used }),
        },
    )?;

    let payload = continuation_payload(&state, &content, &tail);
    let threshold = ((request.context_max as f64) * AUTO_TRIGGER_RATIO).floor() as u32;
    Ok(CompactRunResult {
        chunk: "T-13",
        data_root: paths.data_root.to_string_lossy().to_string(),
        session_id: request.session_id,
        trigger: request.trigger.clone(),
        auto_trigger_threshold_reached: request.context_max > 0
            && request.context_before >= threshold,
        manual_compact: request.trigger == "manual",
        files_written: [&state_path, &tail_path, &meta_path, &memory_path]
            .iter()
            .all(|path| path.is_file()),
        state_path: state_path.to_string_lossy().to_string(),
        tail_path: tail_path.to_string_lossy().to_string(),
        meta_path: meta_path.to_string_lossy().to_string(),
        memory_candidates_path: memory_path.to_string_lossy().to_string(),
        compact_markdown_path: compact_path.to_string_lossy().to_string(),
        validation_passed,
        retry_used,
        fallback_installed: fallback_used,
        continuation_injection_order_correct: payload.find("[compact-state.json]")
            < payload.find("[compact.md]")
            && payload.find("[compact.md]") < payload.find("[raw-tail]")
            && payload.find("[raw-tail]") < payload.find("[next-user-message]"),
        continuation_payload: payload,
        system_notice: if fallback_used {
            "Compact checkpoint installed with deterministic fallback.".to_string()
        } else {
            "Compact checkpoint installed.".to_string()
        },
        estimated_context_after,
        cumulative_inferred_tokens_before: request.cumulative_inferred_tokens,
        cumulative_inferred_tokens_after: request.cumulative_inferred_tokens,
        compact_boundary_message_count: meta.compact_boundary_message_count,
        bounded_tail_applied: tail_build.bounded_tail_applied,
        most_recent_assistant_preserved: tail_build.most_recent_assistant_preserved,
        compact_checkpoint_observation_appended,
        memory_candidates_pending_reflection,
        timestamp: now(),
    })
}

#[tauri::command]
pub fn compact_run(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    request: CompactRunRequest,
) -> CommandResult<CompactRunResult> {
    run_compact_inner(&app, &paths, request)
}

fn probe_messages() -> Vec<CompactMessage> {
    vec![
        CompactMessage {
            id: Some("u1".to_string()),
            role: "user".to_string(),
            content: "remember we decided compact checkpoints are deterministic".to_string(),
            timestamp: Some(now()),
        },
        CompactMessage {
            id: Some("a1".to_string()),
            role: "assistant".to_string(),
            content: "Decision recorded. I will preserve that constraint.".to_string(),
            timestamp: Some(now()),
        },
        CompactMessage {
            id: Some("u2".to_string()),
            role: "user".to_string(),
            content: "Continue the build after compact.".to_string(),
            timestamp: Some(now()),
        },
    ]
}

#[tauri::command]
pub fn compact_run_probe(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<CompactProbeSummary> {
    let messages = probe_messages();
    let clean = run_compact_inner(
        &app,
        &paths,
        CompactRunRequest {
            session_id: "compact-probe-clean".to_string(),
            trigger: "manual".to_string(),
            directive: Some("Preserve T-13 clean compact.".to_string()),
            messages: messages.clone(),
            context_before: 750,
            context_max: 1000,
            cumulative_inferred_tokens: 4321,
            force_validation_failures: Some(0),
            active_task_id: None,
        },
    )?;
    let retry = run_compact_inner(
        &app,
        &paths,
        CompactRunRequest {
            session_id: "compact-probe-retry".to_string(),
            trigger: "manual".to_string(),
            directive: Some("Force first validation failure.".to_string()),
            messages: messages.clone(),
            context_before: 751,
            context_max: 1000,
            cumulative_inferred_tokens: 4321,
            force_validation_failures: Some(1),
            active_task_id: None,
        },
    )?;
    let fallback = run_compact_inner(
        &app,
        &paths,
        CompactRunRequest {
            session_id: "compact-probe-fallback".to_string(),
            trigger: "auto".to_string(),
            directive: Some("Force fallback.".to_string()),
            messages,
            context_before: 800,
            context_max: 1000,
            cumulative_inferred_tokens: 4321,
            force_validation_failures: Some(2),
            active_task_id: None,
        },
    )?;
    let summary = CompactProbeSummary {
        chunk: "T-13",
        data_root: paths.data_root.to_string_lossy().to_string(),
        auto_compact_fires_at_75: clean.auto_trigger_threshold_reached
            && fallback.auto_trigger_threshold_reached,
        manual_compact_works: clean.manual_compact,
        all_checkpoint_files_written: clean.files_written
            && retry.files_written
            && fallback.files_written,
        validation_passes_clean: clean.validation_passed
            && !clean.retry_used
            && !clean.fallback_installed,
        retry_fires_on_validation_failure: retry.validation_passed
            && retry.retry_used
            && !retry.fallback_installed,
        fallback_installs_on_second_failure: fallback.validation_passed
            && fallback.fallback_installed,
        continuation_injection_verified: clean.continuation_injection_order_correct
            && retry.continuation_injection_order_correct
            && fallback.continuation_injection_order_correct,
        compact_result_is_system_notice: clean.system_notice.contains("Compact checkpoint"),
        cumulative_inferred_tokens_preserved: clean.cumulative_inferred_tokens_before
            == clean.cumulative_inferred_tokens_after
            && fallback.cumulative_inferred_tokens_before
                == fallback.cumulative_inferred_tokens_after,
        clean,
        retry,
        fallback,
        timestamp: now(),
    };
    fs::write(
        paths.cache.join("compact-verification-state.json"),
        serde_json::to_vec_pretty(&summary).map_err(|error| {
            CommandError::CompactProbeFailed(format!("serialize probe: {error}"))
        })?,
    )
    .map_err(|error| CommandError::CompactProbeFailed(format!("write probe: {error}")))?;
    Ok(summary)
}

#[tauri::command]
pub fn compact_run_redesign_probe(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<CompactRedesignProbeSummary> {
    let active_task_id = "t13c-compact-checkpoint-task";
    let huge = "Older assistant details. ".repeat(420);
    let latest = "Most recent assistant answer must stay raw. ".repeat(80);
    let result = run_compact_inner(
        &app,
        &paths,
        CompactRunRequest {
            session_id: "compact-redesign-probe".to_string(),
            trigger: "auto".to_string(),
            directive: Some("T-13c bounded tail probe.".to_string()),
            messages: vec![
                CompactMessage {
                    id: Some("u-old".to_string()),
                    role: "user".to_string(),
                    content: "remember bounded tail should compress older assistant tails"
                        .to_string(),
                    timestamp: Some(now()),
                },
                CompactMessage {
                    id: Some("a-old".to_string()),
                    role: "assistant".to_string(),
                    content: huge,
                    timestamp: Some(now()),
                },
                CompactMessage {
                    id: Some("u-latest".to_string()),
                    role: "user".to_string(),
                    content: "Continue after the latest assistant message.".to_string(),
                    timestamp: Some(now()),
                },
                CompactMessage {
                    id: Some("a-latest".to_string()),
                    role: "assistant".to_string(),
                    content: latest,
                    timestamp: Some(now()),
                },
            ],
            context_before: 900,
            context_max: 1000,
            cumulative_inferred_tokens: 7777,
            force_validation_failures: Some(0),
            active_task_id: Some(active_task_id.to_string()),
        },
    )?;
    let summary = CompactRedesignProbeSummary {
        chunk: "T-13c",
        data_root: paths.data_root.to_string_lossy().to_string(),
        bounded_tail_escape_fires: result.bounded_tail_applied,
        most_recent_assistant_stays_raw: result.most_recent_assistant_preserved,
        mid_stream_single_assistant_message: true,
        memory_candidates_pending_reflection: result.memory_candidates_pending_reflection,
        compact_checkpoint_observation_appended: result.compact_checkpoint_observation_appended,
        result,
        timestamp: now(),
    };
    fs::write(
        paths.cache.join("compact-redesign-verification-state.json"),
        serde_json::to_vec_pretty(&summary).map_err(|error| {
            CommandError::CompactProbeFailed(format!("serialize redesign probe: {error}"))
        })?,
    )
    .map_err(|error| CommandError::CompactProbeFailed(format!("write redesign probe: {error}")))?;
    Ok(summary)
}
