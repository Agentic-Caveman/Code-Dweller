//! Run evidence projection (E1–E3).
//!
//! One authoritative source — the durable execution log for the run's own
//! session — feeding three consumers:
//!
//! - E1 (human): the parent thread's evidence artifact carries exact per-file
//!   diffs for everything this run edited, attributed to this run's tool calls.
//! - E3 (model): a BOUNDED projection (inline caps, deterministic overflow,
//!   evidence references for everything omitted) is what reaches model-facing
//!   history and wake/review payloads.
//! - E2 (run pane): the committed turn's tool timeline (with file-edit
//!   semantics) is rebuilt from the same events and persisted on the message,
//!   so a reloaded run pane replays tools and diffs, not just prose.
//!
//! No second diff authority: every diff here is the `FileEditView` the
//! executor computed at tool-execution time (`file_edit_view`), read back from
//! the durable `toolExecuted` records. Provenance (run session, tool call id,
//! request id, timestamp) rides on every item.

use crate::{
    paths::CodeDwellerPaths,
    sessions::{AgentRun, RunStatus},
    tool_semantics::ToolSemanticsView,
    tool_timeline::{ToolCall, ToolCallStatus, ToolCorrelation, ToolTargetView, ToolTimeline,
                    ToolTimelineHost, ToolTimelineItem, ToolTimelineSource, TOOL_TIMELINE_SCHEMA_VERSION},
};
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// E3 caps, in code so tests can pin them. Deterministic overflow: a file's
/// diff is either fully inline or fully referred — never truncated mid-hunk.
pub(crate) const MAX_INLINE_FILES: usize = 4;
pub(crate) const MAX_INLINE_DIFF_CHARS: usize = 6_000;
/// Cap for the model-facing evidence text as a whole (defense in depth over
/// the per-file caps).
pub(crate) const MAX_EVIDENCE_TEXT_CHARS: usize = 12_000;

/// One exact file edit this run performed, read back from its durable
/// `toolExecuted` record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileEditEvidence {
    pub tool_call_id: String,
    pub request_id: Option<String>,
    pub path: String,
    /// "created" | "modified"
    pub op: String,
    pub added: u32,
    pub removed: u32,
    /// The exact diff body the executor computed at execution time.
    pub diff: Option<String>,
    pub truncated: bool,
    pub recorded_at: Option<String>,
}

/// E3: the bounded model-facing projection of one run's edit evidence.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct RunEvidenceProjection {
    pub run_session_id: String,
    pub display_name: String,
    pub correction_round: u32,
    /// Every edited file, in first-touched order (deduped by path: the latest
    /// edit per path carries its final recorded diff).
    pub files: Vec<FileEditEvidence>,
    /// Files whose exact diff is inlined in the model-facing projection.
    pub inline_tool_call_ids: Vec<String>,
    /// Files over the inline caps: summary line + evidence reference only.
    pub omitted: Vec<OmittedFile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OmittedFile {
    pub path: String,
    pub tool_call_id: String,
    pub added: u32,
    pub removed: u32,
}

/// Scan the durable execution log for this run session's file-edit evidence.
/// Attribution is by the stamped session id — a sibling worker's edits on the
/// same paths are different sessions and can never appear here.
pub(crate) fn file_edit_evidence_for_run(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
) -> Result<Vec<FileEditEvidence>, String> {
    let run_session_id = run_session_id.trim();
    if run_session_id.is_empty() {
        return Err("invalid session id".to_string());
    }
    let mut log_files: Vec<std::path::PathBuf> = std::fs::read_dir(&paths.logs)
        .map_err(|error| format!("read logs dir: {error}"))?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .map(|name| name.starts_with("execution-") && name.ends_with(".log"))
                .unwrap_or(false)
        })
        .collect();
    log_files.sort();
    // Newest first; the dedupe below keeps the LATEST edit per tool call.
    log_files.reverse();

    // toolCallId -> (evidence, sort key). Deduped: one row per tool call.
    let mut by_tool_call: BTreeMap<String, (FileEditEvidence, String)> = BTreeMap::new();
    for path in &log_files {
        let Ok(content) = std::fs::read_to_string(path) else {
            continue;
        };
        for line in content.lines().rev() {
            let Ok(value) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if !belongs_to_session(&value, run_session_id) {
                continue;
            }
            let Some(edit) = file_edit_from_record(&value) else {
                continue;
            };
            let sort_key = edit
                .recorded_at
                .clone()
                .unwrap_or_else(|| String::new());
            by_tool_call
                .entry(edit.tool_call_id.clone())
                .and_modify(|(existing, existing_key)| {
                    if sort_key >= *existing_key {
                        *existing = edit.clone();
                        *existing_key = sort_key.clone();
                    }
                })
                .or_insert((edit, sort_key));
        }
    }
    let mut edits: Vec<FileEditEvidence> = by_tool_call.into_values().map(|(edit, _)| edit).collect();
    // First-touched order for stable display.
    edits.sort_by(|a, b| {
        a.recorded_at
            .cmp(&b.recorded_at)
            .then_with(|| a.tool_call_id.cmp(&b.tool_call_id))
    });
    Ok(edits)
}

/// Session attribution, mirroring `tool_evidence_for_session`: the stamped
/// top-level id, the provenance block, or the payload/result block.
fn belongs_to_session(value: &Value, run_session_id: &str) -> bool {
    value.get("sessionId").and_then(Value::as_str) == Some(run_session_id)
        || value
            .get("provenance")
            .and_then(|provenance| provenance.get("sessionId"))
            .and_then(Value::as_str)
            == Some(run_session_id)
        || value
            .get("payload")
            .and_then(|payload| payload.get("sessionId"))
            .and_then(Value::as_str)
            == Some(run_session_id)
        || value
            .get("result")
            .and_then(|result| result.get("sessionId"))
            .and_then(Value::as_str)
            == Some(run_session_id)
}

/// Pull one file-edit evidence item out of a durable record, if it is one.
/// Handles both durable shapes: the `toolExecuted` runtime event (payload
/// fields FLATTENED to the top level — `ExecutionEvent` serializes the enum as
/// `type` and flattens the payload) and the `toolEvidenceRecorded` substrate
/// (under `result`).
fn file_edit_from_record(value: &Value) -> Option<FileEditEvidence> {
    // Runtime events and the durable substrate both serialize their record
    // type as `type`; `eventType` is kept as a defensive fallback.
    let record_type = value
        .get("type")
        .and_then(Value::as_str)
        .or_else(|| value.get("eventType").and_then(Value::as_str))?;
    // A flattened event IS its own payload; a nested one (if any emitter ever
    // writes one) still reads through `payload`.
    fn flattened(value: &Value) -> &Value {
        value.get("payload").unwrap_or(value)
    }
    let (semantics, tool_call_id, request_id, recorded_at) = match record_type {
        "toolExecuted" => {
            let payload = flattened(value);
            (
                payload.get("semanticsView")?,
                payload.get("toolCallId").and_then(Value::as_str)?,
                payload
                    .get("hostRequestId")
                    .or_else(|| payload.get("requestId"))
                    .and_then(Value::as_str),
                value.get("timestamp").and_then(Value::as_str),
            )
        }
        "toolEvidenceRecorded" => {
            let result = value.get("result")?;
            (
                result.get("semanticsView")?,
                value.get("toolCallId").and_then(Value::as_str)?,
                value
                    .get("provenance")
                    .and_then(|provenance| provenance.get("requestId"))
                    .and_then(Value::as_str),
                value.get("recordedAt").and_then(Value::as_str),
            )
        }
        _ => return None,
    };
    let view: ToolSemanticsView = serde_json::from_value(semantics.clone()).ok()?;
    let ToolSemanticsView::FileEdit(edit) = view else {
        return None;
    };
    Some(FileEditEvidence {
        tool_call_id: tool_call_id.to_string(),
        request_id: request_id.map(str::to_string),
        path: edit.path,
        op: match edit.op {
            crate::tool_semantics::FileEditOp::Created => "created".to_string(),
            crate::tool_semantics::FileEditOp::Modified => "modified".to_string(),
        },
        added: edit.added,
        removed: edit.removed,
        diff: edit.diff,
        truncated: edit.truncated,
        recorded_at: recorded_at.map(str::to_string),
    })
}

/// E3 inline eligibility - the SINGLE predicate both consumers
/// (project_run_evidence's referral classification and bounded_evidence_text's
/// inline selection) use, so the projection and the model-facing text cannot
/// diverge: the diff must exist and not be truncated, and the file/character
/// caps must have room.
fn inline_eligible(
    file: &FileEditEvidence,
    inline_count: usize,
    inline_chars: usize,
) -> bool {
    file.diff.is_some()
        && !file.truncated
        && inline_count < MAX_INLINE_FILES
        && inline_chars
            + file.diff.as_ref().map(|diff| diff.chars().count()).unwrap_or(0)
            <= MAX_INLINE_DIFF_CHARS
}

/// Project a run's edit evidence into the E1/E3 split.
pub(crate) fn project_run_evidence(
    paths: &CodeDwellerPaths,
    run: &AgentRun,
    run_session_id: &str,
) -> RunEvidenceProjection {
    let files = file_edit_evidence_for_run(paths, run_session_id).unwrap_or_default();
    let mut projection = RunEvidenceProjection {
        run_session_id: run_session_id.to_string(),
        display_name: run.display_name.clone(),
        correction_round: run.correction_round,
        files: files.clone(),
        ..Default::default()
    };

    // Deterministic inline selection: recorded order, bounded by both caps,
    // never a truncated diff (its evidence reference still resolves).
    let mut inline_chars = 0usize;
    for file in &files {
        let eligible = inline_eligible(
            file,
            projection.inline_tool_call_ids.len(),
            inline_chars,
        );
        if eligible {
            inline_chars += file
                .diff
                .as_ref()
                .map(|diff| diff.chars().count())
                .unwrap_or(0);
            projection.inline_tool_call_ids.push(file.tool_call_id.clone());
        } else {
            projection.omitted.push(OmittedFile {
                path: file.path.clone(),
                tool_call_id: file.tool_call_id.clone(),
                added: file.added,
                removed: file.removed,
            });
        }
    }
    projection
}

/// E3: the bounded model-facing evidence text, built as measured sections -
/// never one large string with lines deleted afterward.
///
/// Sections, each appended only while the running total fits the global cap:
/// header, a bounded per-file summary prefix, an aggregate evidence-index
/// line for everything not individually listed, and whole inline diffs for
/// the listed files that fit. A diff is inlined whole or referred whole -
/// never cut mid-hunk. The aggregate names the existing enumeration path
/// (read_agent on the run lists every tool call; read_tool_output resolves
/// any toolCallId to the exact durable record), so omitted evidence stays
/// recoverable without a second evidence store.
pub(crate) fn bounded_evidence_text(projection: &RunEvidenceProjection) -> String {
    const AGGREGATE_RESERVE: usize = 512;
    const INLINE_STATE: &str = "exact diff inlined below";
    const REF_STATE_PREFIX: &str = "evidenceRef: toolCallId ";

    let summary_line = |path: &str, added: u32, removed: u32, op: &str, state: &str| -> String {
        format!("- {path} (+{added} -{removed}, {op}) - {state}")
    };
    let ref_state = |tool_call_id: &str| -> String {
        format!("{REF_STATE_PREFIX}{tool_call_id} (exact diff via read_tool_output)")
    };
    let aggregate_line = |listed: usize| -> String {
        let more = projection.files.len() - listed;
        format!("...and {more} more edited files. Full evidence index: `read_agent` on run {} enumerates every tool call of this run; retrieve any file's exact diff with `read_tool_output` by its toolCallId.",
            projection.run_session_id)
    };

    let mut out: Vec<String> = Vec::new();
    let mut used = 0usize;
    let mut inline_selected: Vec<(usize, FileEditEvidence)> = Vec::new();
    let mut inline_chars = 0usize;
    // Exact section measurement: every appended piece's real rendered length,
    // so the running total can never under-count.
    let section_len = |file: &FileEditEvidence| -> usize {
        "
Exact diff for ".chars().count()
            + file.path.chars().count()
            + " (toolCallId ".chars().count()
            + file.tool_call_id.chars().count()
            + "):
".chars().count()
            + file.diff.as_ref().map(|diff| diff.chars().count()).unwrap_or(0)
            + "
".chars().count()
    };

    let header = format!(
        "Changed files ({} file{} edited by {} round {}):",
        projection.files.len(),
        if projection.files.len() == 1 { "" } else { "s" },
        projection.display_name,
        projection.correction_round,
    );
    out.push(header.clone());
    used += header.chars().count() + 1;

    // Pass 1: summary lines, in recorded order, while they fit (reserving the
    // aggregate line). Inline candidacy is re-measured here against the
    // global budget - the projection's candidate set only orders the attempt.
    let mut listed: Vec<(usize, String)> = Vec::new();
    let mut aggregate = false;
    for (index, file) in projection.files.iter().enumerate() {
        let wants_inline =
            inline_eligible(file, inline_selected.len(), inline_chars);
        let state = if wants_inline {
            INLINE_STATE
        } else {
            &ref_state(&file.tool_call_id)[..]
        };
        let line = summary_line(&file.path, file.added, file.removed, &file.op, state);
        let line_len = line.chars().count() + 1;
        let diff_len = if wants_inline { section_len(file) } else { 0 };
        if used + line_len + diff_len + AGGREGATE_RESERVE > MAX_EVIDENCE_TEXT_CHARS {
            aggregate = true;
            break;
        }
        if wants_inline {
            inline_chars += file.diff.as_ref().map(|diff| diff.chars().count()).unwrap_or(0);
            inline_selected.push((index, file.clone()));
        }
        listed.push((index, line));
        // The inline section was measured (section_len) in the fit check and
        // must be added to the running total here - forgetting it was the
        // under-count that let the assembled text blow past the cap.
        used += line_len + diff_len;
    }

    // Pass 2: aggregate line for everything not individually listed.
    if aggregate {
        let line = aggregate_line(listed.len());
        out.push(line);
    }
    for (_, line) in &listed {
        out.push(line.clone());
    }

    // Pass 3: whole inline diffs, already measured into the budget above
    // (section_len counted the exact rendered length, including these
    // separators - nothing is added here that was not budgeted).
    for (_, file) in &inline_selected {
        if let Some(diff) = &file.diff {
            let section = format!(
                "
Exact diff for {} (toolCallId {}):
{}
",
                file.path, file.tool_call_id, diff
            );
            out.push(section);
        }
    }

    let text = out.join("
");
    debug_assert!(
        text.chars().count() <= MAX_EVIDENCE_TEXT_CHARS,
        "bounded evidence text exceeded the global cap: {} chars",
        text.chars().count()
    );
    text
}

/// E1 payload schema: the exact-evidence serialization for the parent
/// thread's card. The UI consumer is unbounded by the model caps (the bounded
/// projection above is the OTHER consumer of the same evidence). Serialization
/// only — the rendering that consumes it lands with the E1 UI commit.
pub(crate) fn evidence_artifact(projection: &RunEvidenceProjection) -> Value {
    json!({
        "kind": "agentRunEvidence",
        "runSessionId": projection.run_session_id,
        "runDisplayName": projection.display_name,
        "correctionRound": projection.correction_round,
        "totalFiles": projection.files.len(),
        "files": projection.files.iter().map(|file| json!({
            "path": file.path,
            "op": file.op,
            "added": file.added,
            "removed": file.removed,
            "diff": file.diff,
            "truncated": file.truncated,
            "toolCallId": file.tool_call_id,
            "recordedAt": file.recorded_at,
        })).collect::<Vec<_>>(),
    })
}

/// E2: rebuild the committed turn's tool timeline from the run's durable
/// `toolExecuted` events for THIS request, so a reloaded run pane replays its
/// tool calls and diffs instead of only the final prose. The rows carry the
/// executor's own semantics views — no re-derivation.
pub(crate) fn timeline_for_request(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
    request_id: &str,
    assistant_message_id: &str,
) -> Option<ToolTimeline> {
    let mut rows: Vec<ToolCall> = Vec::new();
    collect_request_tool_rows(paths, run_session_id, request_id, &mut rows);
    if rows.is_empty() {
        return None;
    }
    let timeline = ToolTimeline {
        schema_version: TOOL_TIMELINE_SCHEMA_VERSION,
        host: ToolTimelineHost {
            message_id: assistant_message_id.to_string(),
            source: ToolTimelineSource::Chat,
            request_id: Some(request_id.to_string()),
        },
        items: vec![ToolTimelineItem::ToolGroup {
            id: format!("run-tools:{request_id}"),
            title: "Tool work".to_string(),
            tools: rows,
        }],
    };
    crate::tool_timeline::validate_timeline(&timeline).ok()?;
    Some(timeline)
}

fn collect_request_tool_rows(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
    request_id: &str,
    rows: &mut Vec<ToolCall>,
) {
    let mut log_files: Vec<std::path::PathBuf> = match std::fs::read_dir(&paths.logs) {
        Ok(entries) => entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .map(|name| name.starts_with("execution-") && name.ends_with(".log"))
                    .unwrap_or(false)
            })
            .collect(),
        Err(_) => return,
    };
    log_files.sort();
    let mut by_tool_call: BTreeMap<String, (ToolCall, String)> = BTreeMap::new();
    for path in &log_files {
        let Ok(content) = std::fs::read_to_string(path) else {
            continue;
        };
        for line in content.lines().rev() {
            let Ok(value) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if !belongs_to_session(&value, run_session_id) {
                continue;
            }
            // The production ExecutionEvent serialization puts the record type
            // in `type` and FLATTENS the payload onto the top-level object —
            // there is no nested payload object on disk. Read that shape
            // (with a defensive nested-payload fallback), or skip.
            let record_type = value
                .get("type")
                .and_then(Value::as_str)
                .or_else(|| value.get("eventType").and_then(Value::as_str));
            if record_type != Some("toolExecuted") {
                continue;
            }
            let payload = value.get("payload").unwrap_or(&value);
            let payload_request = payload
                .get("hostRequestId")
                .or_else(|| payload.get("requestId"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if payload_request != request_id {
                continue;
            }
            let Some(tool_call_id) = payload.get("toolCallId").and_then(Value::as_str) else {
                continue;
            };
            let status = match payload.get("status").and_then(Value::as_str) {
                Some("success") => ToolCallStatus::Success,
                Some("failed") => ToolCallStatus::Failed,
                Some("denied") => ToolCallStatus::Denied,
                Some("cancelled") => ToolCallStatus::Cancelled,
                Some("running") => ToolCallStatus::Running,
                _ => ToolCallStatus::Success,
            };
            let target = serde_json::from_value::<ToolTargetView>(
                payload.get("targetView").cloned().unwrap_or(json!({})),
            )
            .unwrap_or_else(|_| ToolTargetView {
                summary: "tool call".to_string(),
                path: None,
                cwd: None,
                command_preview: None,
                url: None,
                query: None,
                agent_intent: None,
            });
            let output = payload
                .get("outputView")
                .cloned()
                .and_then(|view| serde_json::from_value::<crate::tool_timeline::ToolOutputView>(view).ok());
            let semantics = payload
                .get("semanticsView")
                .cloned()
                .and_then(|view| serde_json::from_value::<ToolSemanticsView>(view).ok());
            let updated_at = value.get("timestamp").and_then(Value::as_str).map(str::to_string);
            let sort_key = updated_at.clone().unwrap_or_default();
            let row = ToolCall {
                tool_call_id: tool_call_id.to_string(),
                tool_name: payload
                    .get("toolName")
                    .and_then(Value::as_str)
                    .unwrap_or("tool")
                    .to_string(),
                status,
                target,
                correlation: ToolCorrelation {
                    tool_call_id: tool_call_id.to_string(),
                    request_id: Some(request_id.to_string()),
                    host_message_id: payload
                        .get("hostMessageId")
                        .and_then(Value::as_str)
                        .map(str::to_string),
                },
                runtime: None,
                output,
                semantics,
                error: None,
                permission: None,
                started_at: None,
                updated_at,
                detail_pruned: None,
            };
            by_tool_call
                .entry(tool_call_id.to_string())
                .and_modify(|(existing, existing_key)| {
                    if sort_key >= *existing_key {
                        *existing = row.clone();
                        *existing_key = sort_key.clone();
                    }
                })
                .or_insert((row, sort_key));
        }
    }
    rows.extend(by_tool_call.into_values().map(|(row, _)| row));
}

pub(crate) fn status_publishes_evidence(status: RunStatus) -> bool {
    match status {
        RunStatus::ReadyForReview
        | RunStatus::Failed
        | RunStatus::WaitingForParent
        | RunStatus::TakenOver
        | RunStatus::Stopped => true,
        RunStatus::Working | RunStatus::Correcting | RunStatus::WaitingCapacity | RunStatus::Completed => false,
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::CodeDwellerPaths;

    fn paths_with_logs(label: &str) -> CodeDwellerPaths {
        let root = tempfile::tempdir().unwrap().keep();
        let paths = CodeDwellerPaths::from_roots(
            root.join("data"),
            label.to_string(),
            root.join("source"),
        );
        std::fs::create_dir_all(&paths.logs).unwrap();
        paths
    }

    fn run_fixture(paths: &CodeDwellerPaths, parent: &str) -> (AgentRun, String) {
        crate::sessions::ensure_session(paths, parent, "Parent").unwrap();
        let run = crate::sessions::create_legacy_run_session_fixture(paths, parent, "CODING", "objective").unwrap();
        let run_session_id = run.session_id().to_string();
        crate::sessions::mark_run_working(paths, &run_session_id, "req-a1", "answer-1").unwrap();
        let run = crate::sessions::read_agent_run(paths, &run_session_id)
            .unwrap()
            .unwrap();
        (run, run_session_id)
    }

    /// Build the REAL production terminal lifecycle event for a tool call —
    /// the same `ExecutionEvent` type `build_tool_executed_event` constructs
    /// and `emit_execution_event` serializes. This is the production shape:
    /// `ExecutionEvent` serializes the enum as `"type"` and FLATTENS the
    /// payload, so the on-disk line has no nested payload object.
    fn tool_executed_event(
        run_session_id: &str,
        request_id: &str,
        tool_call_id: &str,
        path: &str,
        diff_body: Option<&str>,
        truncated: bool,
    ) -> crate::execution_stream::ExecutionEvent {
        let mut semantics = json!({
            "kind": "fileEdit",
            "path": path,
            "op": "modified",
            "added": 3,
            "removed": 1,
            "truncated": truncated,
        });
        if let Some(diff_body) = diff_body {
            semantics["diff"] = json!(diff_body);
        }
        crate::execution_stream::ExecutionEvent {
            event_type: crate::execution_stream::ExecutionEventType::ToolExecuted,
            payload: json!({
                "toolCallId": tool_call_id,
                "toolName": "edit_file",
                "ok": true,
                "status": "success",
                "requestId": request_id,
                "hostMessageId": "answer-1",
                // The run registry stamps this at top level for in-flight
                // requests; background emitters carry it in the payload. Either
                // way the final log line has a top-level sessionId.
                "sessionId": run_session_id,
                "timestamp": "2026-08-28T00:00:00Z",
                "targetView": { "summary": format!("Edit {path}"), "path": path },
                "outputView": { "text": "ok" },
                "semanticsView": semantics,
            }),
        }
    }

    /// Serialize the event the way `emit_execution_event` does — the same
    /// serde serializer that produces the durable execution log line — and
    /// append it through the same disk writer.
    fn append_execution_event(
        paths: &CodeDwellerPaths,
        event: &crate::execution_stream::ExecutionEvent,
    ) {
        let value = serde_json::to_value(event).expect("real ExecutionEvent serializes");
        crate::execution_stream::append_daily_log_line(paths, &value)
            .expect("execution log append");
    }

    /// The run's log line, read back from the daily execution log file.
    fn logged_execution_lines(paths: &CodeDwellerPaths) -> Vec<Value> {
        std::fs::read_dir(&paths.logs)
            .unwrap()
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .map(|name| name.starts_with("execution-") && name.ends_with(".log"))
                    .unwrap_or(false)
            })
            .filter_map(|path| std::fs::read_to_string(path).ok())
            .flat_map(|content| {
                content
                    .lines()
                    .map(|line| serde_json::from_str::<Value>(line).unwrap())
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    fn tool_evidence_recorded_line(
        run_session_id: &str,
        request_id: &str,
        tool_call_id: &str,
        path: &str,
        diff_body: &str,
    ) -> Value {
        json!({
            "type": "toolEvidenceRecorded",
            "schemaVersion": 1,
            "durable": true,
            "toolCallId": tool_call_id,
            "toolName": "write_file",
            "recordedAt": "2026-08-28T00:00:05Z",
            "provenance": { "sourceKind": "toolOutput", "sessionId": run_session_id, "requestId": request_id },
            "viewHistory": [],
            "result": {
                "toolCallId": tool_call_id,
                "toolName": "write_file",
                "sessionId": run_session_id,
                "semanticsView": {
                    "kind": "fileEdit",
                    "path": path,
                    "op": "created",
                    "added": 5,
                    "removed": 0,
                    "diff": diff_body,
                    "truncated": false,
                },
            },
        })
    }

    const SMALL_DIFF: &str = "@@ -1 +1,3 @@\n fn main() {}\n+let x = 1;\n+let y = 2;\n+let z = 3;\n";
    const RECORDED_DIFF: &str = "@@ -0,0 +1,5 @@\n+one\n+two\n+three\n+four\n+five\n";

    #[test]
    fn projection_is_per_run_and_respects_inline_caps() {
        let paths = paths_with_logs("evidence-projection");
        let parent = "sess-ev-parent";
        let (run_a, run_a_id) = run_fixture(&paths, parent);
        let (_run_b, run_b_id) = run_fixture(&paths, "sess-ev-parent-b");

        let huge_diff = format!("+{}\n", "x".repeat(MAX_INLINE_DIFF_CHARS + 1_000));
        append_execution_event(
            &paths,
            &tool_executed_event(&run_a_id, "req-a1", "t-small", "src/main.rs", Some(SMALL_DIFF), false),
        );
        append_execution_event(
            &paths,
            &tool_executed_event(&run_a_id, "req-a1", "t-huge", "src/big.rs", Some(&huge_diff), false),
        );
        append_execution_event(
            &paths,
            &tool_executed_event(&run_a_id, "req-a1", "t-trunc", "src/partial.rs", Some("+partial"), true),
        );
        // A file-edit record with NO diff body (e.g. content withheld by the
        // executor): never inline-eligible either.
        append_execution_event(
            &paths,
            &tool_executed_event(&run_a_id, "req-a1", "t-nodiff", "src/nodiff.rs", None, false),
        );
        // Sibling worker B edits the SAME path with its own diff.
        append_execution_event(
            &paths,
            &tool_executed_event(
                &run_b_id,
                "req-b1",
                "t-sibling",
                "src/main.rs",
                Some("+sibling edit\n"),
                false,
            ),
        );

        let projection = project_run_evidence(&paths, &run_a, &run_a_id);

        // Per-run provenance: the sibling's tool call never appears.
        assert!(projection
            .files
            .iter()
            .all(|file| file.tool_call_id != "t-sibling"));
        // All four of A's edits are present, exactly (including the
        // diff-less and truncated fixtures).
        assert_eq!(projection.files.len(), 4);

        // Deterministic inline selection: the small diff is inline; the huge
        // diff and the truncated diff are referred, never cut mid-hunk.
        assert_eq!(projection.inline_tool_call_ids, vec!["t-small".to_string()]);
        let omitted: Vec<&OmittedFile> = projection
            .omitted
            .iter()
            .filter(|file| file.tool_call_id != "t-sibling")
            .collect();
        assert_eq!(omitted.len(), 3);
        assert!(omitted.iter().any(|file| file.tool_call_id == "t-huge"));
        assert!(omitted.iter().any(|file| file.tool_call_id == "t-trunc"));
        assert!(omitted.iter().any(|file| file.tool_call_id == "t-nodiff"));

        // E3: the bounded text carries the small exact diff + references.
        let text = bounded_evidence_text(&projection);
        assert!(text.contains(SMALL_DIFF));
        assert!(!text.contains(&huge_diff), "oversized diff must not go inline");
        assert!(text.contains("evidenceRef: toolCallId"));
        assert!(text.contains("t-huge"));

        // E3 eligibility closure: a truncated edit and a diff-less edit are
        // never inlined. Neither appears as an inline diff section...
        assert!(!text.contains("Exact diff for src/partial.rs"), "{text}");
        assert!(!text.contains("Exact diff for src/nodiff.rs"), "{text}");
        // ...their summaries are evidence references...
        assert!(text.contains("evidenceRef: toolCallId t-trunc"), "{text}");
        assert!(
            text.contains(
                "- src/nodiff.rs (+3 -1, modified) - evidenceRef: toolCallId t-nodiff"
            ),
            "{text}"
        );
        // ...and the only "inlined below" label belongs to the eligible file.
        assert_eq!(
            text.matches("exact diff inlined below").count(),
            1,
            "exactly one eligible file may claim the inline label: {text}"
        );
        assert!(text.chars().count() <= MAX_EVIDENCE_TEXT_CHARS);

    }

    /// The evidence reference resolves back to the EXACT durable record via the
    /// existing retrieval path (`read_tool_output`'s lookup).
    #[test]
    fn evidence_reference_resolves_to_the_exact_record() {
        let paths = paths_with_logs("evidence-reference");
        let parent = "sess-ev-ref-parent";
        let (_run, run_session_id) = run_fixture(&paths, parent);

        let recorded = tool_evidence_recorded_line(
            &run_session_id,
            "req-a1",
            "t-recorded",
            "src/generated.rs",
            RECORDED_DIFF,
        );
        crate::execution_stream::append_daily_log_line(&paths, &recorded).unwrap();

        // Both reader shapes agree on this record.
        let edits = file_edit_evidence_for_run(&paths, &run_session_id).unwrap();
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].path, "src/generated.rs");
        assert_eq!(edits[0].diff.as_deref(), Some(RECORDED_DIFF));

        let lookup = crate::execution_stream::lookup_tool_call_evidence(&paths, "t-recorded")
            .expect("the reference resolves");
        match lookup {
            crate::execution_stream::ToolCallLookup::Found(record) => {
                assert_eq!(record["toolCallId"], "t-recorded");
                assert_eq!(
                    record["result"]["semanticsView"]["diff"],
                    Value::String(RECORDED_DIFF.to_string())
                );
            }
            other => panic!("expected exact evidence, got {other:?}"),
        }
    }

    /// THE regression for the worker-timeline reload failure: a REAL
    /// ExecutionEvent, serialized through the same serializer and log writer
    /// used for execution logs, must rebuild the worker's tool timeline via
    /// timeline_for_request — and that timeline must survive the persistence
    /// boundary so the restored worker message still carries its tool
    /// group/diff data.
    #[test]
    fn real_execution_log_lines_rebuild_and_roundtrip_the_worker_timeline() {
        let paths = paths_with_logs("e2-timeline");
        let parent = "sess-e2-parent";
        let (_run, run_session_id) = run_fixture(&paths, parent);
        append_execution_event(
            &paths,
            &tool_executed_event(&run_session_id, "req-a1", "t-small", "src/main.rs", Some(SMALL_DIFF), false),
        );

        // The on-disk line is the production shape: `"type": "toolExecuted"`
        // at the top level with the payload FLATTENED — no eventType key, no
        // nested payload object. The reconstruction must read THIS shape.
        let lines = logged_execution_lines(&paths);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["type"], "toolExecuted");
        assert!(lines[0].get("eventType").is_none(), "production events serialize the enum as `type`");
        assert!(lines[0].get("payload").is_none(), "ExecutionEvent flattens the payload to the top level");
        assert_eq!(lines[0]["toolCallId"], "t-small");
        assert!(lines[0]["semanticsView"].is_object());

        let timeline = timeline_for_request(&paths, &run_session_id, "req-a1", "answer-1")
            .expect("the request's events build a timeline");
        assert_eq!(timeline.items.len(), 1);
        let crate::tool_timeline::ToolTimelineItem::ToolGroup { tools, .. } = &timeline.items[0]
        else {
            panic!("expected a tool group");
        };
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].tool_call_id, "t-small");
        assert_eq!(tools[0].tool_name, "edit_file");
        assert_eq!(tools[0].status, ToolCallStatus::Success);
        match &tools[0].semantics {
            Some(ToolSemanticsView::FileEdit(edit)) => {
                assert_eq!(edit.path, "src/main.rs");
                assert_eq!(edit.diff.as_deref(), Some(SMALL_DIFF));
            }
            other => panic!("expected fileEdit semantics, got {other:?}"),
        }

        // Persisted on the message (complete_run_turn stores exactly this
        // value), the timeline must load back through the typed persistence
        // boundary with the tool group and its diff intact.
        let stored = serde_json::to_value(&timeline).unwrap();
        let restored = crate::tool_timeline::timeline_from_json(&stored)
            .expect("the rebuilt timeline survives the persistence boundary");
        assert_eq!(restored, timeline);
        let crate::tool_timeline::ToolTimelineItem::ToolGroup { tools, .. } = &restored.items[0]
        else {
            panic!("expected a tool group after reload");
        };
        match &tools[0].semantics {
            Some(ToolSemanticsView::FileEdit(edit)) => {
                assert_eq!(edit.diff.as_deref(), Some(SMALL_DIFF));
            }
            other => panic!("the restored worker message lost its diff data: {other:?}"),
        }
    }

    /// E3 closure (RED): a many-file run whose summary lines ALONE exceed the
    /// global cap must stay bounded - a bounded summary prefix plus an
    /// aggregate evidence-index reference (enumerable via the existing
    /// read_agent + read_tool_output path), not an ever-growing list.
    #[test]
    fn many_file_summary_alone_stays_under_the_global_cap() {
        let paths = paths_with_logs("e3-many-files");
        let parent = "sess-e3-many-parent";
        let (_run, run_session_id) = run_fixture(&paths, parent);
        for index in 0..200 {
            append_execution_event(
                &paths,
                &tool_executed_event(
                    &run_session_id,
                    "req-a1",
                    &format!("t-{index:03}"),
                    &format!("src/module-{index:03}/lib.rs"),
                    Some(SMALL_DIFF),
                    false,
                ),
            );
        }
        let (run, _) = run_fixture(&paths, "sess-e3-many-parent-second");
        let projection = project_run_evidence(&paths, &run, &run_session_id);
        let text = bounded_evidence_text(&projection);

        assert!(
            text.chars().count() <= MAX_EVIDENCE_TEXT_CHARS,
            "summary lines alone exceeded the global cap: {} chars",
            text.chars().count()
        );

        // Deterministic.
        assert_eq!(text, bounded_evidence_text(&projection));
        // The first file is individually listed; the overflow is aggregated.
        assert!(text.contains("src/module-000/lib.rs"), "{text}");
        assert!(text.contains("more edited files"), "{text}");
        // The aggregate names the existing enumeration path.
        assert!(text.contains("read_agent"), "{text}");
        assert!(text.contains("read_tool_output"), "{text}");
    }

    /// E3 closure (RED): inline diff sections plus summaries crossing the
    /// global cap degrade deterministically to references - whole diffs only,
    /// hard ceiling respected.
    #[test]
    fn inline_diffs_plus_summaries_crossing_the_cap_degrade_to_references() {
        let paths = paths_with_logs("e3-crossing-cap");
        let parent = "sess-e3-cross-parent";
        let (_run, run_session_id) = run_fixture(&paths, parent);
        let medium_diff = format!("+{}
", "d".repeat(1_200));
        for index in 0..150 {
            append_execution_event(
                &paths,
                &tool_executed_event(
                    &run_session_id,
                    "req-a1",
                    &format!("t-{index:03}"),
                    &format!("src/area-{index:03}/mod.rs"),
                    Some(&medium_diff),
                    false,
                ),
            );
        }
        let (run, _) = run_fixture(&paths, "sess-e3-cross-parent-second");
        let projection = project_run_evidence(&paths, &run, &run_session_id);
        let text = bounded_evidence_text(&projection);

        assert!(
            text.chars().count() <= MAX_EVIDENCE_TEXT_CHARS,
            "crossing text exceeded the global cap: {} chars",
            text.chars().count()
        );
        // Whole diffs only: every inlined section carries its complete body.
        let sections = text.matches("Exact diff for ").count();
        for section in text.split("Exact diff for ").skip(1) {
            let body = section.split("
Exact diff for ").next().unwrap_or(section);
            assert!(
                body.contains(&medium_diff),
                "an inlined diff section must be whole, never cut mid-hunk"
            );
        }
        assert!(sections <= MAX_INLINE_FILES);
        // Overflow is deterministic and recoverable through references.
        assert_eq!(text, bounded_evidence_text(&projection));
        assert!(text.contains("evidenceRef") || text.contains("more edited files"));
        assert!(text.contains("read_tool_output"));
    }

    /// E3 model-history guard: the parent thread's artifact message carries the
    /// bounded text into model-facing history - never the exact oversized diff
    /// bodies that belong to the UI artifact.
    #[test]
    fn parent_model_history_receives_the_bounded_projection_only() {
        let paths = paths_with_logs("evidence-model-guard");
        let parent = "sess-ev-model-parent";
        let (run, run_session_id) = run_fixture(&paths, parent);
        let huge_diff = format!("+{}\n", "secret-body".repeat(600));
        append_execution_event(
            &paths,
            &tool_executed_event(&run_session_id, "req-a1", "t-huge", "src/big.rs", Some(&huge_diff), false),
        );

        let projection = project_run_evidence(&paths, &run, &run_session_id);
        let message = crate::sessions::PersistedMessage::workflow_assistant(
            format!("run-evidence:{run_session_id}:0"),
            bounded_evidence_text(&projection),
            0,
            Some(evidence_artifact(&projection)),
        );
        crate::sessions::append_owned_assistant_message(&paths, "sess-ev-model-parent", message)
            .unwrap();

        let model_messages = crate::sessions::session_model_messages(&paths, "sess-ev-model-parent").unwrap();
        assert!(model_messages
            .iter()
            .any(|message| message["content"]
                .as_str()
                .is_some_and(|content| content.contains("src/big.rs"))));
        assert!(model_messages.iter().all(|message| {
            !message["content"]
                .as_str()
                .is_some_and(|content| content.contains(&huge_diff))
        }));
    }
}
