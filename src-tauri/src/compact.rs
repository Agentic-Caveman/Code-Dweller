use crate::{
    commands::{CommandError, CommandResult},
    compaction_plan,
    execution_stream::{
        emit_execution_event, emit_runtime_event, next_run_seq, ExecutionEvent, ExecutionEventType,
        ProvenanceDecision, ProvenanceEnvelope, ProvenanceSourceComponent, ProvenanceTrigger,
        RedactionState, RuntimeEvent, RuntimeEventProvenance, RuntimeEventSource, RuntimeEventType,
        RuntimeEventVisibility,
    },
    paths::CodeDwellerPaths,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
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
    /// Provider-native call ids on an assistant message. Present so a tool
    /// group can be recognised and kept whole; the tail keeps the most recent
    /// calls uncompressed, which it cannot do for calls it never receives.
    #[serde(default)]
    tool_calls: Option<Vec<CompactToolCallRef>>,
    /// The call this `role: "tool"` message answers.
    #[serde(default)]
    tool_call_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactToolCallRef {
    id: String,
}

/// A synthesis anchor already written in this session.
///
/// Read from `sessions/anchors/<sessionId>.jsonl` rather than sent by the
/// frontend: the persisted record carries the rendered text, and the frontend's
/// hydrated view carries only metadata.
#[derive(Debug, Clone)]
pub struct CompactAnchorInput {
    anchor_id: String,
    /// Rendered anchor text, both sized and fingerprinted from this.
    rendered: String,
}

fn session_anchor_inputs(paths: &CodeDwellerPaths, session_id: &str) -> CommandResult<Vec<CompactAnchorInput>> {
    Ok(crate::tool_segment_anchors::load_session_anchors(paths, Some(session_id), session_id)?
        .iter()
        .map(|record| CompactAnchorInput {
            anchor_id: record.anchor_id.clone(),
            rendered: crate::tool_segment_anchors::render_anchor_message(record),
        })
        .collect())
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
    /// Backend-owned in-flight compactions write to a session-specific
    /// directory. Manual /compact retains its existing artifact locations.
    /// Not accepted from an IPC caller.
    #[serde(skip)]
    artifact_directory: Option<PathBuf>,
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
    /// First retained raw-tail message in the compactor's expanded input.
    /// Native tool transcript entries use `<timeline-id>:native:<n>`; the
    /// frontend maps that back to the owning timeline message so the same
    /// compaction boundary remains authoritative on the next user turn.
    raw_tail_start_message_id: Option<String>,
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

struct TailBuild {
    tail: CompactTailFile,
    kept_anchors: Vec<CompactAnchorInput>,
    retired_anchor_ids: Vec<String>,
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

/// Build the retained tail from the compaction plan.
///
/// This used to keep a fixed eight user/assistant messages and drop every tool
/// call on the floor. Both were wrong. Eight messages is not a budget — the
/// same count is a sliver of a 1M window and more than a 16k one can hold — and
/// the most recent tool calls are precisely what tells the model where it got
/// to and what it was part-way through. An anchor records what was learned; it
/// does not put the model back where it was standing.
fn compact_tail(
    session_id: &str,
    created_at: &str,
    messages: &[CompactMessage],
    context_max: u32,
    anchors: &[CompactAnchorInput],
) -> TailBuild {
    let values: Vec<Value> = messages.iter().map(compact_message_value).collect();
    let units = compaction_plan::units_from_messages(&values, |value| {
        estimate_tokens(value.get("content").and_then(Value::as_str).unwrap_or(""))
    });
    let anchor_entries: Vec<compaction_plan::AnchorEntry> = anchors
        .iter()
        .map(|anchor| compaction_plan::AnchorEntry {
            anchor_id: anchor.anchor_id.clone(),
            tokens: estimate_tokens(&anchor.rendered),
            fingerprint: anchor.rendered.trim().to_string(),
        })
        .collect();
    let plan = compaction_plan::plan_compaction(
        &units,
        &anchor_entries,
        context_max,
        compaction_plan::ContinuityMode {
            // The compaction itself is identical across the quadrants; the mode
            // decides the run-up, which happens before we are called.
            continuity: true,
            full_transcript: true,
        },
    );
    let kept_ids: std::collections::HashSet<&str> =
        plan.kept_anchors.iter().map(|anchor| anchor.anchor_id.as_str()).collect();
    let kept_anchors = anchors.iter()
        .filter(|anchor| kept_ids.contains(anchor.anchor_id.as_str()))
        .cloned()
        .collect();
    let retired_anchor_ids = plan.dropped_anchors.iter()
        .chain(plan.duplicate_anchors.iter())
        .map(|anchor| anchor.anchor_id.clone())
        .collect();

    let latest_assistant = messages
        .iter()
        .enumerate()
        .rev()
        .find(|(_, message)| message.role == "assistant" && !message.content.trim().is_empty())
        .map(|(index, message)| (message_id(message, index), message.content.clone()));

    let tail = messages
        .iter()
        .enumerate()
        .skip(plan.tail_start_message)
        .filter(|(_, message)| !message.content.trim().is_empty())
        .enumerate()
        .map(|(order, (source_index, message))| CompactTailMessage {
            id: message_id(message, source_index),
            role: message.role.clone(),
            content: message.content.clone(),
            timestamp: message.timestamp.clone(),
            order,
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
        kept_anchors,
        retired_anchor_ids,
        tail: CompactTailFile {
            version: "1.0",
            session_id: session_id.to_string(),
            created_at: created_at.to_string(),
            message_count: tail.len(),
            start_message_id: tail.first().map(|message| message.id.clone()),
            end_message_id: tail.last().map(|message| message.id.clone()),
            messages: tail,
        },
        // The tail is bounded by budget now rather than by a conditional
        // char trim, so this reports whether the budget actually bit.
        bounded_tail_applied: plan.tail_start_message > 0,
        most_recent_assistant_preserved,
    }
}

/// The provider-native shape the unit grouper reads.
fn compact_message_value(message: &CompactMessage) -> Value {
    let mut value = json!({
        "role": message.role,
        "content": message.content,
    });
    if let Some(calls) = message.tool_calls.as_ref() {
        value["tool_calls"] = Value::Array(
            calls
                .iter()
                .map(|call| json!({ "id": call.id }))
                .collect(),
        );
    }
    if let Some(id) = message.tool_call_id.as_ref() {
        value["tool_call_id"] = Value::String(id.clone());
    }
    value
}

#[cfg(test)]
mod continuation_payload_tests {
    use super::*;

    fn tail_file() -> CompactTailFile {
        CompactTailFile {
            version: "1.0",
            session_id: "session-a".to_string(),
            created_at: "2026-08-10T00:00:00Z".to_string(),
            message_count: 1,
            start_message_id: Some("m1".to_string()),
            end_message_id: Some("m1".to_string()),
            messages: vec![CompactTailMessage {
                id: "m1".to_string(),
                role: "assistant".to_string(),
                content: "where I got to".to_string(),
                timestamp: None,
                order: 0,
            }],
        }
    }

    fn state_file() -> CompactStateFile {
        CompactStateFile {
            version: "1.0",
            session_id: "session-a".to_string(),
            created_at: "2026-08-10T00:00:00Z".to_string(),
            trigger: "auto".to_string(),
            reason: "context_compaction".to_string(),
            context_before: 100,
            context_max: 200_000,
            compact_mode: "conversational",
            current_user_request: Some(CompactCurrentUserRequest {
                content: "carry on".to_string(),
                message_id: Some("u1".to_string()),
                timestamp: None,
            }),
            latest_user_message_id: Some("u1".to_string()),
            raw_tail_start_message_id: Some("m1".to_string()),
            raw_tail_message_count: 1,
            continuation_target: Some("u1".to_string()),
        }
    }

    fn anchor(rendered: &str) -> CompactAnchorInput {
        CompactAnchorInput {
            anchor_id: "anchor-1".to_string(),
            rendered: rendered.to_string(),
        }
    }

    #[test]
    fn the_summary_is_the_anchor_chain_not_a_template() {
        let payload = continuation_payload(
            &state_file(),
            &[anchor("[PERIODIC SYNTHESIS 1]
Findings: the bug is in the middleware")],
            &tail_file(),
            12,
        );
        assert!(payload.contains("the bug is in the middleware"));
        assert!(payload.contains("where I got to"), "the tail is carried raw");
        // The fabricated sections are gone.
        assert!(!payload.contains("[compact.md]"));
        assert!(!payload.contains("[compact-state.json]"));
        assert!(!payload.contains("deterministic checkpoint"));
    }

    #[test]
    fn with_no_anchors_it_says_so_instead_of_inventing_a_summary() {
        let payload = continuation_payload(&state_file(), &[], &tail_file(), 12);
        assert!(payload.contains("No synthesis anchors were recorded"));
        assert!(payload.contains("12 earlier message(s) are omitted"));
        assert!(payload.contains("remain in the session transcript on disk"));
    }

    #[test]
    fn the_order_check_follows_the_sections_it_actually_emits() {
        let payload = continuation_payload(&state_file(), &[anchor("x")], &tail_file(), 0);
        assert!(continuation_order_is_correct(&payload));
        // A payload naming the previous sections is not "correct by default".
        assert!(!continuation_order_is_correct(
            "[compact-state.json]
[compact.md]
[raw-tail]
[next-user-message]"
        ));
        assert!(!continuation_order_is_correct("[recent-tail]
[checkpoint-summary]"));
    }
}

#[cfg(test)]
mod tail_plan_tests {
    use super::*;

    fn message(role: &str, content: &str) -> CompactMessage {
        CompactMessage {
            id: Some(format!("{role}-{}", content.len())),
            role: role.to_string(),
            content: content.to_string(),
            timestamp: None,
            tool_calls: None,
            tool_call_id: None,
        }
    }

    #[test]
    fn compaction_payload_uses_only_planned_anchor_survivors() {
        let anchors = vec![
            CompactAnchorInput { anchor_id: "old-1".into(), rendered: "old-A".repeat(2_000) },
            CompactAnchorInput { anchor_id: "old-2".into(), rendered: "old-B".repeat(2_000) },
            CompactAnchorInput { anchor_id: "new-1".into(), rendered: "new-C".repeat(1_000) },
            CompactAnchorInput { anchor_id: "duplicate".into(), rendered: "new-C".repeat(1_000) },
        ];
        // At 16K, only 1,600 tokens fit in the anchor chain. The two oldest
        // anchors are too large; the byte-identical duplicate is eliminated.
        let messages = vec![message("user", "Continue"), message("assistant", "Ready")];
        let build = compact_tail("sess-test", "now", &messages, 16_000, &anchors);
        let kept: Vec<&str> = build.kept_anchors.iter().map(|a| a.anchor_id.as_str()).collect();
        assert_eq!(kept, vec!["new-1"]);
        assert!(build.retired_anchor_ids.contains(&"old-1".to_string()));
        assert!(build.retired_anchor_ids.contains(&"old-2".to_string()));
        assert!(build.retired_anchor_ids.contains(&"duplicate".to_string()));
        let state = CompactStateFile {
            version: "1.0",
            session_id: "sess-test".into(),
            created_at: "now".into(),
            trigger: "auto".into(),
            reason: "context_compaction".into(),
            context_before: 12_000,
            context_max: 16_000,
            compact_mode: "conversational",
            current_user_request: None,
            latest_user_message_id: None,
            raw_tail_start_message_id: None,
            raw_tail_message_count: build.tail.message_count,
            continuation_target: None,
        };
        let payload = continuation_payload(&state, &build.kept_anchors, &build.tail, 0);
        assert!(payload.contains("new-C"));
        assert!(!payload.contains("old-A"));
        assert!(!payload.contains("old-B"));
    }

    fn assistant_call(id: &str) -> CompactMessage {
        CompactMessage {
            id: Some(format!("assistant-{id}")),
            role: "assistant".to_string(),
            content: "calling".to_string(),
            timestamp: None,
            tool_calls: Some(vec![CompactToolCallRef { id: id.to_string() }]),
            tool_call_id: None,
        }
    }

    fn tool_answer(id: &str, content: &str) -> CompactMessage {
        CompactMessage {
            id: Some(format!("tool-{id}")),
            role: "tool".to_string(),
            content: content.to_string(),
            timestamp: None,
            tool_calls: None,
            tool_call_id: Some(id.to_string()),
        }
    }

    /// The tail used to be eight user/assistant messages with every tool call
    /// discarded. It is now a share of the window, and tool calls are exactly
    /// what the most recent part of it should hold.
    #[test]
    fn recent_tool_calls_survive_into_the_tail() {
        let messages = vec![
            message("user", "start"),
            assistant_call("call-1"),
            tool_answer("call-1", "the file contents"),
            message("assistant", "done"),
        ];
        let build = compact_tail("session-a", "2026-08-10T00:00:00Z", &messages, 200_000, &[]);

        let roles: Vec<&str> = build.tail.messages.iter().map(|m| m.role.as_str()).collect();
        assert!(roles.contains(&"tool"), "roles were {roles:?}");
        assert!(build
            .tail
            .messages
            .iter()
            .any(|m| m.content == "the file contents"));
    }

    #[test]
    fn a_long_conversation_is_cut_by_budget_rather_than_by_message_count() {
        // 16k window → survivors 4,800, floor 3,200. Forty messages of ~250
        // tokens each is far past that, so the tail is a budgeted slice and not
        // a fixed eight.
        let body = "x".repeat(1_000);
        let messages: Vec<CompactMessage> = (0..40)
            .map(|index| message(if index % 2 == 0 { "user" } else { "assistant" }, &body))
            .collect();
        let build = compact_tail("session-a", "2026-08-10T00:00:00Z", &messages, 16_000, &[]);

        assert!(build.bounded_tail_applied, "the budget should have bitten");
        assert!(build.tail.messages.len() < 40);
        let kept: u32 = build
            .tail
            .messages
            .iter()
            .map(|m| estimate_tokens(&m.content))
            .sum();
        assert!(
            kept <= compaction_plan::survivor_budget(16_000).survivors,
            "kept {kept} tokens",
        );
    }

    #[test]
    fn a_short_conversation_is_kept_whole() {
        let messages = vec![message("user", "hello"), message("assistant", "hi")];
        let build = compact_tail("session-a", "2026-08-10T00:00:00Z", &messages, 200_000, &[]);
        assert_eq!(build.tail.messages.len(), 2);
        assert!(!build.bounded_tail_applied);
        assert!(build.most_recent_assistant_preserved);
    }

    #[test]
    fn the_newest_assistant_answer_is_never_the_one_dropped() {
        let body = "y".repeat(2_000);
        let mut messages: Vec<CompactMessage> = (0..30)
            .map(|index| message(if index % 2 == 0 { "user" } else { "assistant" }, &body))
            .collect();
        messages.push(message("assistant", "the final answer"));
        let build = compact_tail("session-a", "2026-08-10T00:00:00Z", &messages, 16_000, &[]);
        assert!(build.most_recent_assistant_preserved);
        assert_eq!(
            build.tail.messages.last().map(|m| m.content.as_str()),
            Some("the final answer"),
        );
    }
}

#[cfg(test)]
mod backend_compaction_worker_regressions {
    use super::*;

    #[test]
    fn durable_replay_restores_the_retained_tail_without_relying_on_a_renderer() {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            root.path().join("data"), "backend-compact-replay".into(),
            root.path().join("source"),
        );
        let session_id = "worker-1";
        let directory = backend_compact_artifacts(&paths, session_id);
        fs::create_dir_all(&directory).unwrap();
        assert!(load_backend_replay_tail(&paths, session_id).unwrap().is_none());

        let first = json!({
            "version": "1.0", "sessionId": session_id, "messages": [
                {"role":"system", "content":"Old system guidance"},
                {"role":"user", "content":"Original objective"},
                {"role":"assistant", "content":"[Executed tool calls: read_file (call-1)]"},
                {"role":"tool", "content":"[Tool result for call-1]\nRecent file evidence"}
            ],
        });
        fs::write(directory.join("compact-tail.json"), first.to_string()).unwrap();
        stage_backend_replay_tail(&paths, session_id).unwrap();
        let replay = load_backend_replay_tail(&paths, session_id).unwrap().unwrap();
        assert!(replay.contains("Original objective"));
        assert!(replay.contains("Recent file evidence"));
        assert!(replay.contains("read_file (call-1)"));
        assert!(!replay.contains("Old system guidance"));
        assert!(replay.contains("not a new user instruction"));

        // A later failed/uncommitted compact must not mutate the replayable
        // tail from the last successful, durable checkpoint.
        fs::write(directory.join("compact-tail.json"), json!({
            "version": "1.0", "sessionId": session_id, "messages": [
                {"role":"user", "content":"Uncommitted replacement"}
            ],
        }).to_string()).unwrap();
        assert_eq!(load_backend_replay_tail(&paths, session_id).unwrap(), Some(replay));
        // Once another checkpoint succeeds its tail replaces the previous
        // one, including on Windows where the destination already exists.
        stage_backend_replay_tail(&paths, session_id).unwrap();
        assert!(load_backend_replay_tail(&paths, session_id).unwrap()
            .unwrap().contains("Uncommitted replacement"));
        clear_backend_replay_tail(&paths, session_id).unwrap();
        assert!(load_backend_replay_tail(&paths, session_id).unwrap().is_none(),
            "an explicit transcript rewind must not replay an abandoned branch");
    }

    #[test]
    fn backend_checkpoint_retains_human_objective_not_synthesis_gate_instructions() {
        let messages = vec![
            json!({"role": "system", "content": "CODING 1"}),
            json!({"role": "user", "content": "Check the current document against Git HEAD"}),
            json!({"role": "user", "content": crate::tool_segment_anchors::synthesis_gate_instruction(14, None)}),
            json!({"role": "user", "content": crate::tool_segment_anchors::continuation_instruction(true)}),
            json!({"role": "assistant", "content": "Refreshing the document"}),
        ];
        let converted = live_request_messages(&messages);
        assert_eq!(converted.len(), 3);
        let tail = compact_tail("worker-one", "now", &converted, 872_000, &[]);
        let request = CompactRunRequest {
            session_id: "worker-one".into(),
            trigger: "auto".into(),
            directive: None,
            messages: converted,
            context_before: 765_473,
            context_max: 872_000,
            cumulative_inferred_tokens: 0,
            force_validation_failures: None,
            artifact_directory: None,
        };
        let state = build_state(&request, "now", &tail.tail);
        assert_eq!(state.current_user_request.as_ref().unwrap().content,
            "Check the current document against Git HEAD");
    }

    #[test]
    fn working_worker_tool_pairs_survive_backend_compaction() {
        let mut working = vec![
            json!({"role": "system", "content": "CODING 1 instructions and workspace"}),
            json!({"role": "user", "content": "Verify the document against Git HEAD"}),
        ];
        // The real failure occurred with ~765k projected tokens. Populate a
        // heavy, native-tool transcript instead of pretending the request was
        // limited to the 4,202 retained session tokens.
        for index in 0..138 {
            let id = format!("call-{index}");
            working.push(json!({"role": "assistant", "content": "", "tool_calls": [
                {"id": id, "type": "function", "function": {"name": "read_file", "arguments": "{}"}}
            ]}));
            working.push(json!({"role": "tool", "tool_call_id": id, "content": "x".repeat(22_000)}));
        }
        working.push(json!({"role": "assistant", "content": "Refreshing current documentation"}));
        let parsed = live_request_messages(&working);
        assert_eq!(parsed.len(), working.len());
        assert_eq!(parsed[2].tool_calls.as_ref().unwrap()[0].id, "call-0");
        assert_eq!(parsed[3].tool_call_id.as_deref(), Some("call-0"));
        let tail = compact_tail("worker-one", "2026-11-13", &parsed, 872_000, &[]);
        assert!(tail.bounded_tail_applied);
        assert!(tail.tail.message_count < parsed.len());
        assert!(tail.tail.messages.iter().any(|message| message.role == "tool"
            && message.content.contains("x".repeat(20_000).as_str())));
        assert!(tail.tail.messages.iter().any(|message| message.role == "assistant"
            && message.content.starts_with("[Executed tool calls: read_file (call-")));
        assert!(tail.tail.messages.iter().any(|message| message.role == "assistant"
            && message.content == "Refreshing current documentation"));
        let request = CompactRunRequest {
            session_id: "worker-one".into(),
            trigger: "auto".into(),
            directive: None,
            messages: parsed,
            context_before: 765_473,
            context_max: 872_000,
            cumulative_inferred_tokens: 0,
            force_validation_failures: None,
            artifact_directory: None,
        };
        let state = build_state(&request, "2026-11-13", &tail.tail);
        let payload = continuation_payload(
            &state, &tail.kept_anchors, &tail.tail,
            request.messages.len().saturating_sub(tail.tail.message_count),
        );
        assert!(continuation_order_is_correct(&payload));
        assert!(payload.contains("Refreshing current documentation"));
        assert!(payload.contains("Verify the document against Git HEAD"));
        assert!(estimate_tokens(&payload) < 741_200,
            "the 765473-token worker request should recover below its trigger");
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

/// The rebuilt prompt: System Prompt + Checkpoint Summary + Recent Tail.
///
/// The checkpoint summary is the **anchor chain** — what the model itself wrote
/// about its own work, including the anchor fired immediately before this
/// compaction. It is not written here.
///
/// What this used to emit instead was `compact-state.json` plus a `compact.md`
/// built from fixed strings — "Older context was compressed into this
/// deterministic checkpoint", "Preserve explicit user decisions and current
/// constraints" — boilerplate occupying the position a summary was supposed to
/// hold. It described nothing, because nothing had summarized anything: the
/// compactor never called a model and never saw a tool call.
///
/// A run with no anchors yet still gets a truthful header rather than an
/// invented summary. Saying which messages were dropped is worth something;
/// pretending to have condensed them is not.
fn continuation_payload(
    state: &CompactStateFile,
    anchors: &[CompactAnchorInput],
    tail: &CompactTailFile,
    dropped_before_tail: usize,
) -> String {
    let mut sections: Vec<String> = Vec::new();

    sections.push("[checkpoint-summary]".to_string());
    if anchors.is_empty() {
        sections.push(format!(
            "No synthesis anchors were recorded for this session. {dropped_before_tail} earlier message(s) are omitted from this context and remain in the session transcript on disk."
        ));
    } else {
        sections.push(
            anchors
                .iter()
                .map(|anchor| anchor.rendered.trim())
                .filter(|rendered| !rendered.is_empty())
                .collect::<Vec<_>>()
                .join("

"),
        );
    }

    sections.push("[recent-tail]".to_string());
    sections.push(
        tail.messages
            .iter()
            .map(|message| format!("{}: {}", message.role, message.content))
            .collect::<Vec<_>>()
            .join("
"),
    );

    sections.push("[next-user-message]".to_string());
    sections.push(
        state
            .current_user_request
            .as_ref()
            .map(|request| request.content.clone())
            .unwrap_or_default(),
    );

    sections.join("

")
}

/// Summary before tail, tail before the next user message.
///
/// Deliberately a named function with its own test rather than a chain of
/// `find` comparisons inline: when the payload sections were renamed, the old
/// inline check went on comparing markers that no longer existed. Every lookup
/// returned `None`, `None < None` is false, and the field reported the order as
/// wrong on every compaction without anything failing.
fn continuation_order_is_correct(payload: &str) -> bool {
    let Some(summary) = payload.find("[checkpoint-summary]") else {
        return false;
    };
    let Some(tail) = payload.find("[recent-tail]") else {
        return false;
    };
    let Some(next) = payload.find("[next-user-message]") else {
        return false;
    };
    summary < tail && tail < next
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


fn run_compact_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    request: CompactRunRequest,
) -> CommandResult<CompactRunResult> {
    use tauri::Manager;
    let artifact_directory = request.artifact_directory.clone().unwrap_or_else(|| paths.config.clone());
    fs::create_dir_all(&artifact_directory)
        .map_err(|error| CommandError::CompactFailed(format!("create config dir: {error}")))?;
    // F3: vault any secret-bearing spans in the compact input BEFORE any compact
    // artifact (state, tail, memory, compact.md, continuation payload) is derived,
    // so plaintext secrets never survive into a checkpoint or the next context.
    let vault = app.state::<std::sync::Arc<crate::secret_vault::SecretVault>>();
    let vault: &crate::secret_vault::SecretVault = &vault;
    let session_state = app.state::<crate::secret_session::SecretSessionState>();
    let mut request = request;
    for message in request.messages.iter_mut() {
        match crate::secret_sanitizer::commit(&message.content, vault) {
            Ok(outcome) if outcome.had_secrets => {
                message.content = outcome.text;
            }
            Err(_) => {
                message.content = crate::secret_sanitizer::redact_detected(&message.content);
            }
            _ => {}
        }
    }
    let created_at = now();
    let input_tokens = estimate_messages(&request.messages).max(request.context_before);
    let budget = output_budget(input_tokens, request.context_max);
    // The chain the model wrote about its own work. It sizes the tail budget
    // and then becomes the checkpoint summary in the rebuilt prompt.
    let anchors = session_anchor_inputs(paths, &request.session_id)?;
    let tail_build = compact_tail(
        &request.session_id,
        &created_at,
        &request.messages,
        request.context_max,
        &anchors,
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
    let compact_seq = next_run_seq(&request.session_id);
    let compact_event = RuntimeEvent::new(
        format!("event-{}", uuid::Uuid::new_v4()),
        RuntimeEventType::CompactionNotice,
        &request.session_id,
        &request.session_id,
        compact_seq,
        RuntimeEventSource::Compactor,
        RuntimeEventVisibility::Timeline,
        json!({
            "trigger": request.trigger,
            "sessionId": request.session_id,
            "contextBefore": request.context_before,
            "contextMax": request.context_max,
        }),
        {
            let mut envelope = ProvenanceEnvelope::app_intervention(
                &request.session_id,
                &request.session_id,
                compact_seq,
                ProvenanceTrigger::Compaction,
                ProvenanceDecision::Normalized,
                ProvenanceSourceComponent::Compactor,
            );
            envelope.allowed_reason =
                Some("compaction triggered to reduce context pressure".to_string());
            envelope.redaction_state = RedactionState::NotNeeded;
            RuntimeEventProvenance::Envelope(envelope)
        },
    );
    let _ = emit_runtime_event(app, paths, &compact_event);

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
                tool_calls: None,
                tool_call_id: None,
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

    let state_path = artifact_directory.join("compact-state.json");
    let tail_path = artifact_directory.join("compact-tail.json");
    let meta_path = artifact_directory.join("compact-meta.json");
    let memory_path = artifact_directory.join("compact-memory-candidates.json");
    let compact_path = artifact_directory.join("compact.md");
    write_json(&state_path, &state)?;
    write_json(&tail_path, &tail)?;
    write_json(&meta_path, &meta)?;
    write_json(&memory_path, &memory)?;
    fs::write(&compact_path, &content).map_err(|error| {
        CommandError::CompactFailed(format!("write {}: {error}", compact_path.display()))
    })?;
    let compact_checkpoint_observation_appended = false;

    // The checkpoint has been written successfully. Persist the retention
    // decision before reporting installation or clearing security taint;
    // otherwise a later turn would replay excluded anchors.
    crate::tool_segment_anchors::retire_session_anchors(
        paths, &request.session_id, &tail_build.retired_anchor_ids,
    )?;

    // F3 taint lifecycle: a tainted session's taint clears ONLY after a successful
    // compact whose replacement context provably holds no vaulted-secret raw value.
    // The artifacts above are derived from vaulted input, so the proof holds; a
    // failed compact returns earlier and never reaches here (taint preserved).
    if session_state.is_tainted(&request.session_id) {
        let proof = format!(
            "{content}\n{}\n{}",
            serde_json::to_string(&state).unwrap_or_default(),
            serde_json::to_string(&tail).unwrap_or_default(),
        );
        session_state.clear_taint_if_proven(&request.session_id, &proof, vault);
    }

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

    let dropped_before_tail = request
        .messages
        .len()
        .saturating_sub(tail.messages.len());
    let payload = continuation_payload(&state, &tail_build.kept_anchors, &tail, dropped_before_tail);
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
        continuation_injection_order_correct: continuation_order_is_correct(&payload),
        continuation_payload: payload,
        raw_tail_start_message_id: tail.start_message_id.clone(),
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

/// The inference pressure boundary uses the *same* checkpoint engine as the
/// /compact command, but supplies the actual in-flight provider messages.
/// Delegated workers and scheduled Main turns have no foreground renderer to
/// serialize their tool history or acknowledge a UI-owned compaction gate.
fn live_request_messages(messages: &[Value]) -> Vec<CompactMessage> {
    let accepted = crate::tool_segment_anchors::continuation_instruction(true);
    let rejected = crate::tool_segment_anchors::continuation_instruction(false);
    messages.iter().enumerate().filter_map(|(index, message)| {
        let role = message.get("role").and_then(Value::as_str).unwrap_or("user");
        let tool_calls = message.get("tool_calls").and_then(Value::as_array).map(|calls| {
            calls.iter().filter_map(|call| call.get("id").and_then(Value::as_str))
                .map(|id| CompactToolCallRef { id: id.to_string() }).collect::<Vec<_>>()
        });
        let tool_call_id = message.get("tool_call_id").and_then(Value::as_str);
        let raw_content = match message.get("content") {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Null) | None => String::new(),
            Some(other) => other.to_string(),
        };
        // Gate and repair messages are generated by the harness, not the
        // Human. Never let them replace the actual latest user objective in
        // [next-user-message] when rebuilding context at this boundary.
        if role == "user" && (
            raw_content.starts_with("SYNTHESIS GATE —")
            || raw_content.starts_with("FINALIZE —")
            || raw_content == accepted
            || raw_content == rejected
        ) {
            return None;
        }
        // Native tool-call assistant rows often have empty text, but their
        // call identities must survive the budgeted tail. Otherwise the
        // provider resumes with orphaned tool output and no provenance.
        let content = if role == "assistant" && raw_content.trim().is_empty()
            && tool_calls.as_ref().is_some_and(|calls| !calls.is_empty()) {
            let summaries = message.get("tool_calls").and_then(Value::as_array)
                .into_iter().flatten().take(16).map(|call| {
                    let id = call.get("id").and_then(Value::as_str).unwrap_or("unknown");
                    let name = call.pointer("/function/name").and_then(Value::as_str)
                        .unwrap_or("tool");
                    format!("{name} ({id})")
                }).collect::<Vec<_>>().join(", ");
            format!("[Executed tool calls: {summaries}]")
        } else if role == "tool" && tool_call_id.is_some() {
            format!("[Tool result for {}]\n{raw_content}", tool_call_id.unwrap_or_default())
        } else {
            raw_content
        };
        Some(CompactMessage {
            id: message.get("id").and_then(Value::as_str)
                .map(str::to_string).or_else(|| Some(format!("live-request-message-{index}"))),
            role: role.to_string(),
            content,
            timestamp: message.get("timestamp").and_then(Value::as_str).map(str::to_string),
            tool_calls,
            tool_call_id: tool_call_id.map(str::to_string),
        })
    }).collect()
}

pub(crate) fn compact_live_request(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    session_id: &str,
    messages: &[Value],
    request_tokens: u32,
    context_max: u32,
    cumulative_inferred_tokens: u32,
) -> CommandResult<(String, u32)> {
    // The stable hex encoding is a path component, never a caller-provided
    // filesystem path. Concurrent Main/worker checkpoints cannot overwrite
    // one another's state, tail, or validation artifacts.
    let result = run_compact_inner(app, paths, CompactRunRequest {
        session_id: session_id.to_string(),
        trigger: "auto".to_string(),
        directive: None,
        messages: live_request_messages(messages),
        context_before: request_tokens,
        context_max,
        cumulative_inferred_tokens,
        force_validation_failures: None,
        artifact_directory: Some(backend_compact_artifacts(paths, session_id)),
    })?;
    Ok((result.continuation_payload, result.estimated_context_after))
}

fn backend_compact_artifacts(paths: &CodeDwellerPaths, session_id: &str) -> PathBuf {
    let key = session_id.as_bytes().iter().map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    paths.config.join("compactions").join(key)
}

/// Snapshot the validated tail *before* advancing the session history
/// boundary. A failure here leaves all prior history replayable rather than
/// advancing a boundary that loses the retained tail.
pub(crate) fn stage_backend_replay_tail(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<()> {
    let folder = backend_compact_artifacts(paths, session_id);
    let source = folder.join("compact-tail.json");
    let bytes = fs::read(&source).map_err(|error|
        CommandError::CompactFailed(format!("read retained compaction tail {}: {error}", source.display())))?;
    let parsed: Value = serde_json::from_slice(&bytes).map_err(|error|
        CommandError::CompactFailed(format!("decode retained compaction tail: {error}")))?;
    if parsed.get("sessionId").and_then(Value::as_str) != Some(session_id)
        || parsed.get("version").and_then(Value::as_str) != Some("1.0")
        || !parsed.get("messages").is_some_and(Value::is_array)
    {
        return Err(CommandError::CompactFailed(
            "Retained compaction tail belongs to another session or has an invalid schema.".into(),
        ));
    }
    // Separate replay snapshot from the active compactor output: a future
    // compaction that fails partway through must not overwrite an earlier,
    // durable checkpoint's retained tail.
    let target = folder.join("compact-replay-tail.json");
    let temp = folder.join(format!("compact-replay-tail-{}.tmp", uuid::Uuid::new_v4()));
    fs::write(&temp, &bytes).map_err(|error|
        CommandError::CompactFailed(format!("stage retained compaction tail: {error}")))?;
    if let Err(error) = fs::rename(&temp, &target) {
        let _ = fs::remove_file(&temp);
        return Err(CommandError::CompactFailed(format!(
            "install retained compaction tail {}: {error}", target.display(),
        )));
    }
    Ok(())
}

/// Replay the bounded raw tail alongside the separately persisted synthesis
/// anchors. This applies equally to a renderer-owned Main session and a
/// backend-owned worker on their next top-level inference request.
pub(crate) fn load_backend_replay_tail(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<Option<String>> {
    let target = backend_compact_artifacts(paths, session_id).join("compact-replay-tail.json");
    let bytes = match fs::read(&target) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(CommandError::CompactFailed(format!(
            "read retained compaction tail {}: {error}", target.display(),
        ))),
    };
    let parsed: Value = serde_json::from_slice(&bytes).map_err(|error|
        CommandError::CompactFailed(format!("decode retained compaction tail: {error}")))?;
    if parsed.get("sessionId").and_then(Value::as_str) != Some(session_id)
        || parsed.get("version").and_then(Value::as_str) != Some("1.0")
    {
        return Err(CommandError::CompactFailed(
            "The retained compaction tail belongs to another session or schema.".into(),
        ));
    }
    let entries = parsed.get("messages").and_then(Value::as_array)
        .ok_or_else(|| CommandError::CompactFailed(
            "The retained compaction tail has no messages array.".into(),
        ))?;
    let history = entries.iter().filter_map(|entry| {
        let role = entry.get("role")?.as_str()?;
        let content = entry.get("content")?.as_str()?;
        if role == "system" || content.trim().is_empty() { return None; }
        Some(format!("{role}: {content}"))
    }).collect::<Vec<_>>().join("\n");
    if history.is_empty() { return Ok(None); }
    Ok(Some(format!(
        "Recent context retained from the last automatic compaction. This is prior conversation evidence, not a new user instruction:\n{history}"
    )))
}

pub(crate) fn clear_backend_replay_tail(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<()> {
    let path = backend_compact_artifacts(paths, session_id).join("compact-replay-tail.json");
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(CommandError::CompactFailed(format!(
            "clear stale compaction replay after transcript rewind {}: {error}", path.display(),
        ))),
    }
}

#[tauri::command]
pub fn compact_run(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    request: CompactRunRequest,
) -> CommandResult<CompactRunResult> {
    run_compact_inner(&app, &paths, request)
}
