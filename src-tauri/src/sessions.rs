use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
    tool_timeline::{timeline_from_optional_json, validate_timeline, ToolTimeline},
};
use chrono::{Duration as ChronoDuration, Local};
use serde::{de::{IgnoredAny, SeqAccess, Visitor}, Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Instant, SystemTime, UNIX_EPOCH},
};
use tauri::{AppHandle, Manager, State};

const PROJECT_REGISTRY_VERSION: u32 = 1;

static PROJECT_REGISTRY_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static MAIN_AGENT_IDENTITY_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static SESSION_WRITE_LOCKS: OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();
// A writer's session mutex protects against other WRITERS, but ordinary
// read_session_file() callers do not take it. On Windows, MoveFileExW with
// REPLACE_EXISTING can return ERROR_ACCESS_DENIED (5) while a reader holds the
// destination open, even with FILE_SHARE_DELETE. Coordinate only the short
// filesystem read/replacement windows; NEVER hold this gate during JSON
// migration or while calling a session mutation, which already holds the
// independent SESSION_WRITE_LOCKS mutex.
#[cfg(windows)]
static SESSION_FILE_IO_LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<std::sync::RwLock<()>>>>> =
    OnceLock::new();
static RUN_PARENT_INDEXES: OnceLock<Mutex<HashMap<PathBuf, RunParentIndex>>> = OnceLock::new();

#[cfg(all(test, windows))]
#[path = "session_persistence_tests.rs"]
pub(crate) mod session_persistence_tests;

/// Collect stages on the worker thread, never through the Tauri window event
/// loop. Only slow calls emit durable timing diagnostics; no session content
/// or agent output is included.
struct SessionIpcStages<'a> {
    paths: &'a CodeDwellerPaths,
    operation: &'static str,
    session_id: &'a str,
    started: Instant,
    stage_started: Instant,
    stages: Vec<(&'static str, u128)>,
}

impl<'a> SessionIpcStages<'a> {
    fn new(paths: &'a CodeDwellerPaths, operation: &'static str, session_id: &'a str) -> Self {
        let now = Instant::now();
        Self {
            paths, operation, session_id, started: now, stage_started: now, stages: Vec::new(),
        }
    }

    fn next(&mut self, name: &'static str) {
        self.stages.push((name, self.stage_started.elapsed().as_millis()));
        self.stage_started = Instant::now();
    }
}

impl Drop for SessionIpcStages<'_> {
    fn drop(&mut self) {
        let total_ms = self.started.elapsed().as_millis();
        if total_ms < 250 {
            return;
        }
        self.next("finalization");
        let _ = crate::execution_stream::append_daily_log_line(self.paths, &json!({
            "type": "sessionIpcStageTiming",
            "operation": self.operation,
            "sessionId": self.session_id,
            "totalMs": total_ms,
            "stagesMs": self.stages.iter().map(|(name, ms)| json!({
                "stage": name,
                "durationMs": ms,
            })).collect::<Vec<_>>(),
            "timestamp": chrono::Utc::now().to_rfc3339(),
        }));
    }
}

struct LiveRunTurn {
    session_id: String,
    message: PersistedMessage,
    insert_after_message_ids: Vec<String>,
    pending_render_roll: Option<PendingRenderRoll>,
    last_write: std::time::Instant,
    committed_content: usize,
    committed_reasoning: usize,
    committed_items: usize,
    /// Monotonic replay-safety marker. A provider reset can empty the visible
    /// segment, but it cannot make earlier streamed words or attempted tool
    /// effects safe to rerun on another model.
    had_progress: bool,
}

#[cfg(all(test, windows))]
mod session_replace_read_gate_tests {
    use super::*;
    use std::sync::{mpsc, Arc};
    use std::time::Duration;

    #[test]
    fn session_replace_waits_for_an_open_reader_without_error_five() {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            root.path().join("data"),
            "session-reader-gate-test".to_string(),
            root.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        let session_id = "sess-read-replace-gate";
        ensure_session(&paths, session_id, "Before").unwrap();
        let target = session_path(&paths, session_id).unwrap();
        let mut session = read_session_file(&target).unwrap();
        session.title = "After".to_string();
        let revision = session.revision;

        // Model the exact File::open/read lifetime held by session readers.
        // Without the shared gate, MoveFileExW returns ERROR_ACCESS_DENIED (5).
        let gate = session_file_io_lock(&target).unwrap();
        let reader_guard = gate.read().unwrap();
        let open_reader = File::open(&target).unwrap();
        let (started_tx, started_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let writer_paths = paths.clone();
        let writer = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            let result = write_session_atomic(&writer_paths, &mut session);
            done_tx.send(result).unwrap();
        });
        started_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(
            done_rx.recv_timeout(Duration::from_millis(80)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ), "a session replacement must wait until its reader closes");

        drop(open_reader);
        drop(reader_guard);
        done_rx.recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
        writer.join().unwrap();

        let persisted = read_session_file(&target).unwrap();
        assert_eq!(persisted.title, "After");
        assert_eq!(persisted.revision, revision + 1);
    }

    #[test]
    fn concurrent_session_reads_and_replacements_keep_every_revision_decodable() {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            root.path().join("data"),
            "session-read-stress".to_string(),
            root.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        let id = "sess-read-stress";
        ensure_session(&paths, id, "Initial").unwrap();
        let target = session_path(&paths, id).unwrap();
        let initial_revision = read_session_file(&target).unwrap().revision;
        let writers_finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut readers = Vec::new();
        for _ in 0..4 {
            let target = target.clone();
            let writers_finished = writers_finished.clone();
            readers.push(std::thread::spawn(move || {
                while !writers_finished.load(std::sync::atomic::Ordering::Acquire) {
                    let session = read_session_file(&target).expect("concurrent read must be decodable");
                    assert!(!session.title.is_empty());
                    std::thread::yield_now();
                }
            }));
        }
        for ordinal in 0..40 {
            let mut data = read_session_file(&target).unwrap();
            data.title = format!("Revision {ordinal}");
            write_session_atomic(&paths, &mut data).unwrap();
        }
        writers_finished.store(true, std::sync::atomic::Ordering::Release);
        for reader in readers {
            reader.join().unwrap();
        }
        let final_session = read_session_file(&target).unwrap();
        assert_eq!(final_session.title, "Revision 39");
        assert_eq!(final_session.revision, initial_revision + 40);
    }
}

#[derive(Clone)]
struct PendingRenderRoll {
    prior_message: PersistedMessage,
    prior_insert_after_message_ids: Vec<String>,
    prior_last_write: std::time::Instant,
    prior_committed_content: usize,
    prior_committed_reasoning: usize,
    prior_committed_items: usize,
    segment_id: String,
}

static LIVE_RUN_TURNS: OnceLock<Mutex<HashMap<String, LiveRunTurn>>> = OnceLock::new();

#[cfg(test)]
static FAIL_LIVE_RUN_FLUSH_FOR: OnceLock<Mutex<Option<String>>> = OnceLock::new();
#[cfg(test)]
static FAIL_RUN_STATUS_WRITE_FOR: OnceLock<Mutex<Option<String>>> = OnceLock::new();

/// Only delegated requests register here. Main keeps its existing persistence.
pub(crate) fn register_live_run_turn(session_id: &str, request_id: &str, message_id: &str) {
    let mut message = PersistedMessage::agent_turn(message_id, "assistant", "");
    message.status = Some("streaming".to_string());
    message.tool_timeline = Some(crate::tool_timeline::ToolTimeline {
        schema_version: crate::tool_timeline::TOOL_TIMELINE_SCHEMA_VERSION,
        host: crate::tool_timeline::ToolTimelineHost {
            message_id: message_id.to_string(), source: crate::tool_timeline::ToolTimelineSource::Chat,
            request_id: Some(request_id.to_string()),
        },
        items: Vec::new(),
    });
    LIVE_RUN_TURNS.get_or_init(Default::default).lock().unwrap().insert(request_id.to_string(), LiveRunTurn {
        session_id: session_id.to_string(),
        message,
        insert_after_message_ids: Vec::new(),
        pending_render_roll: None,
        last_write: std::time::Instant::now(),
        committed_content: 0, committed_reasoning: 0, committed_items: 0,
        had_progress: false,
    });
}

/// `None` means the request has no live delegated owner, not "no progress".
/// Fallback callers must require `Some(false)` before replaying a request.
pub(crate) fn live_run_turn_has_progress(request_id: &str) -> Option<bool> {
    LIVE_RUN_TURNS.get_or_init(Default::default).lock().unwrap()
        .get(request_id).map(|turn| turn.had_progress)
}

#[cfg(test)]
mod pulse_fallback_replay_safety_tests {
    use super::*;

    #[test]
    fn generated_progress_cannot_be_erased_by_a_stream_reset() {
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"), "fallback-safety-test".into(), temp.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        ensure_session(&paths, "sess-fallback-progress", "Progress").unwrap();
        let request_id = "req-fallback-progress";
        register_live_run_turn("sess-fallback-progress", request_id, "assistant-fallback-progress");
        assert_eq!(live_run_turn_has_progress(request_id), Some(false));
        checkpoint_run_token(&paths, request_id, "content", "partial answer").unwrap();
        assert_eq!(live_run_turn_has_progress(request_id), Some(true));
        checkpoint_run_token(&paths, request_id, "streamReset", "").unwrap();
        assert_eq!(live_run_turn_has_progress(request_id), Some(true));
        LIVE_RUN_TURNS.get().unwrap().lock().unwrap().remove(request_id);
        assert_eq!(live_run_turn_has_progress(request_id), None);
    }

    #[test]
    fn attempted_tool_call_blocks_a_replayed_model_pass() {
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"), "fallback-tools-test".into(), temp.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        ensure_session(&paths, "sess-fallback-tool", "Tools").unwrap();
        let request_id = "req-fallback-tool";
        register_live_run_turn("sess-fallback-tool", request_id, "assistant-fallback-tool");
        assert_eq!(live_run_turn_has_progress(request_id), Some(false));
        checkpoint_run_tool_event(&paths, &json!({
            "type": "toolCallStarted", "requestId": request_id,
            "toolCallId": "attempted", "toolName": "run_command",
        })).unwrap();
        assert_eq!(live_run_turn_has_progress(request_id), Some(true));
        LIVE_RUN_TURNS.get().unwrap().lock().unwrap().remove(request_id);
    }
}

// A provider outage does not mean a delegated worker failed. Keep only a
// narrow durable *waiting intent* here; it is not a model/tool checkpoint.
// After process death, an interrupted waiting worker is paused for safe review,
// never automatically re-run against unknown external effects.
fn provider_wait_marker_path(
    paths: &CodeDwellerPaths,
    session_id: &str,
    request_id: &str,
) -> CommandResult<std::path::PathBuf> {
    let valid = |part: &str| {
        !part.is_empty()
            && part.len() <= 160
            && part.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    };
    if !valid(session_id) || !valid(request_id) {
        return Err(CommandError::SessionFailed(
            "invalid provider recovery marker identity".to_string(),
        ));
    }
    Ok(paths.logs.join("provider-waits").join(session_id).join(request_id))
}

pub(crate) fn provider_wait_marker_exists(
    paths: &CodeDwellerPaths,
    session_id: &str,
    request_id: &str,
) -> bool {
    provider_wait_marker_path(paths, session_id, request_id)
        .is_ok_and(|path| std::fs::read(path).is_ok_and(|bytes| bytes == b"provider_wait_v1\n"))
}

pub(crate) fn retire_provider_wait_marker(
    paths: &CodeDwellerPaths,
    session_id: &str,
    request_id: &str,
) -> CommandResult<()> {
    let path = provider_wait_marker_path(paths, session_id, request_id)?;
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(CommandError::SessionFailed(format!("retire provider wait: {error}"))),
    }
}

pub(crate) fn note_live_run_provider_wait(
    paths: &CodeDwellerPaths,
    request_id: &str,
    waiting: bool,
) -> CommandResult<()> {
    use std::io::Write;
    let session_id = {
        let turns = LIVE_RUN_TURNS.get_or_init(Default::default).lock().unwrap();
        turns.get(request_id).map(|turn| turn.session_id.clone())
    };
    let Some(session_id) = session_id else { return Ok(()); };
    let path = provider_wait_marker_path(paths, &session_id, request_id)?;
    if !waiting {
        return retire_provider_wait_marker(paths, &session_id, request_id);
    }
    // Fail closed when the current request was retired before this event:
    // never leave a provider-wait marker for a superseded turn.
    if !read_agent_run(paths, &session_id)?
        .is_some_and(|run| run.active_request_id.as_deref() == Some(request_id))
    {
        return Ok(());
    }
    let parent = path.parent().expect("validated marker has a parent");
    std::fs::create_dir_all(parent).map_err(|error| {
        CommandError::SessionFailed(format!("create provider wait directory: {error}"))
    })?;
    let temp = parent.join(format!("{}.tmp-{}", request_id, uuid::Uuid::new_v4()));
    let result = (|| -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&temp)?;
        file.write_all(b"provider_wait_v1\n")?;
        file.sync_all()?;
        std::fs::rename(&temp, &path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result.map_err(|error| CommandError::SessionFailed(format!("persist provider wait: {error}")))
}

fn write_live_run_turn(paths: &CodeDwellerPaths, request_id: &str, turn: &mut LiveRunTurn) -> CommandResult<()> {
    let lock = session_write_lock(&turn.session_id)?;
    let _guard = lock.lock().map_err(|error| CommandError::SessionFailed(error.to_string()))?;
    let mut session = read_session_file(&session_path(paths, &turn.session_id)?)?;
    if !session
        .run
        .as_ref()
        .is_some_and(|run| run.active_request_id.as_deref() == Some(request_id))
    {
        return Ok(()); // retired requests cannot overwrite a successor or change lifecycle
    }
    if let Some(run) = session.run.as_mut() {
        run.active_assistant_message_id = Some(turn.message.id.clone());
    }
    if let Some(message) = session.messages.iter_mut().find(|message| message.id == turn.message.id) {
        let created_at = message.created_at.clone();
        *message = turn.message.clone();
        message.created_at = created_at;
        write_session_atomic(paths, &mut session)?;
        turn.last_write = std::time::Instant::now();
    } else {
        let insert_at = turn
            .insert_after_message_ids
            .iter()
            .filter_map(|message_id| {
                session
                    .messages
                    .iter()
                    .position(|message| message.id == *message_id)
            })
            .max()
            .map(|index| index + 1)
            .unwrap_or(session.messages.len());
        session.messages.insert(insert_at, turn.message.clone());
        write_session_atomic(paths, &mut session)?;
        turn.last_write = std::time::Instant::now();
    }
    Ok(())
}

pub(crate) fn checkpoint_run_render_segment_roll(
    paths: &CodeDwellerPaths,
    request_id: &str,
    prior_message_id: &str,
    segment_id: &str,
    insert_after_message_ids: &[String],
) -> CommandResult<()> {
    let mut turns = LIVE_RUN_TURNS.get_or_init(Default::default).lock().unwrap();
    let Some(turn) = turns.get_mut(request_id) else {
        // Main-agent requests do not register delegated live turns here.
        return Ok(());
    };
    if turn.message.id != prior_message_id {
        return Err(CommandError::SessionFailed(format!(
            "render segment roll for request {request_id} expected live host {}, got {prior_message_id}",
            turn.message.id
        )));
    }
    if turn.pending_render_roll.is_some() {
        return Err(CommandError::SessionFailed(format!(
            "render segment roll for request {request_id} started before the prior visible-input boundary was consumed"
        )));
    }

    // The prior segment is durable before the request is allowed to continue.
    write_live_run_turn(paths, request_id, turn)?;
    let pending_roll = PendingRenderRoll {
        prior_message: turn.message.clone(),
        prior_insert_after_message_ids: turn.insert_after_message_ids.clone(),
        prior_last_write: turn.last_write,
        prior_committed_content: turn.committed_content,
        prior_committed_reasoning: turn.committed_reasoning,
        prior_committed_items: turn.committed_items,
        segment_id: segment_id.to_string(),
    };

    let mut message = PersistedMessage::agent_turn(segment_id, "assistant", "");
    message.status = Some("streaming".to_string());
    message.request_id = Some(request_id.to_string());
    message.tool_timeline = Some(crate::tool_timeline::ToolTimeline {
        schema_version: crate::tool_timeline::TOOL_TIMELINE_SCHEMA_VERSION,
        host: crate::tool_timeline::ToolTimelineHost {
            message_id: segment_id.to_string(),
            source: crate::tool_timeline::ToolTimelineSource::Chat,
            request_id: Some(request_id.to_string()),
        },
        items: Vec::new(),
    });
    turn.message = message;
    turn.insert_after_message_ids = insert_after_message_ids.to_vec();
    turn.last_write = std::time::Instant::now();
    turn.committed_content = 0;
    turn.committed_reasoning = 0;
    turn.committed_items = 0;

    // Persist the empty shell at the chronology boundary itself. Subsequent
    // tokens/tool rows can therefore target the new host immediately, and a
    // restart cannot collapse A1 -> visible input -> A2 back into one message.
    if let Err(error) = write_live_run_turn(paths, request_id, turn) {
        // Keep the in-memory checkpoint aligned with the host identity the
        // caller will restore on failure. Otherwise a failed A2 persistence
        // leaves LIVE_RUN_TURNS pointing at A2 while inference correctly rolls
        // back to A1, and the next checkpoint cannot recover.
        turn.message = pending_roll.prior_message;
        turn.insert_after_message_ids = pending_roll.prior_insert_after_message_ids;
        turn.last_write = pending_roll.prior_last_write;
        turn.committed_content = pending_roll.prior_committed_content;
        turn.committed_reasoning = pending_roll.prior_committed_reasoning;
        turn.committed_items = pending_roll.prior_committed_items;
        return Err(error);
    }
    turn.pending_render_roll = Some(pending_roll);
    Ok(())
}

pub(crate) fn commit_run_render_segment_roll(request_id: &str) {
    if let Some(turn) = LIVE_RUN_TURNS
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .get_mut(request_id)
    {
        turn.pending_render_roll = None;
    }
}

pub(crate) fn rollback_pending_run_render_segment_roll(
    paths: &CodeDwellerPaths,
    request_id: &str,
) -> CommandResult<()> {
    let mut turns = LIVE_RUN_TURNS.get_or_init(Default::default).lock().unwrap();
    let Some(turn) = turns.get_mut(request_id) else {
        return Ok(());
    };
    let Some(pending) = turn.pending_render_roll.clone() else {
        return Ok(());
    };

    let lock = session_write_lock(&turn.session_id)?;
    let _guard = lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock render-roll rollback: {error}")))?;
    let mut session = read_session_file(&session_path(paths, &turn.session_id)?)?;
    if !session
        .run
        .as_ref()
        .is_some_and(|run| run.active_request_id.as_deref() == Some(request_id))
    {
        return Ok(());
    }
    session.messages.retain(|message| message.id != pending.segment_id);
    if let Some(existing) = session
        .messages
        .iter_mut()
        .find(|message| message.id == pending.prior_message.id)
    {
        let created_at = existing.created_at.clone();
        *existing = pending.prior_message.clone();
        existing.created_at = created_at;
    } else {
        session.messages.push(pending.prior_message.clone());
    }
    if let Some(run) = session.run.as_mut() {
        run.active_assistant_message_id = Some(pending.prior_message.id.clone());
    }
    write_session_atomic(paths, &mut session)?;

    turn.message = pending.prior_message;
    turn.insert_after_message_ids = pending.prior_insert_after_message_ids;
    turn.last_write = pending.prior_last_write;
    turn.committed_content = pending.prior_committed_content;
    turn.committed_reasoning = pending.prior_committed_reasoning;
    turn.committed_items = pending.prior_committed_items;
    turn.pending_render_roll = None;
    Ok(())
}

pub(crate) fn live_run_turn_completion_snapshot(
    request_id: &str,
) -> Option<(String, String, Option<String>)> {
    LIVE_RUN_TURNS
        .get_or_init(Default::default)
        .lock()
        .unwrap()
        .get(request_id)
        .map(|turn| {
            (
                turn.message.id.clone(),
                turn.message.content.clone(),
                turn.message.reasoning_content.clone(),
            )
        })
}

pub(crate) fn checkpoint_run_token(paths: &CodeDwellerPaths, request_id: &str, kind: &str, token: &str) -> CommandResult<()> {
    use crate::tool_timeline::ToolTimelineItem;
    let mut turns = LIVE_RUN_TURNS.get_or_init(Default::default).lock().unwrap();
    let Some(turn) = turns.get_mut(request_id) else { return Ok(()); };
    if matches!(kind, "content" | "reasoning") && !token.is_empty() {
        turn.had_progress = true;
    }
    let timeline = turn.message.tool_timeline.as_mut().unwrap();
    match kind {
        "content" => {
            turn.message.content.push_str(token);
            if let Some(ToolTimelineItem::Progress { content, .. }) = timeline.items.last_mut() {
                content.push_str(token);
            } else {
                timeline.items.push(ToolTimelineItem::Progress {
                    id: format!("{request_id}:text:{}", timeline.items.len()), content: token.to_string(),
                });
            }
        }
        "reasoning" => {
            // The renderer displays reasoning as an ordered timeline row.
            // Persist that row alongside the raw reasoning text so a restart
            // does not erase the visible progress or its position among tools.
            turn.message.reasoning_content.get_or_insert_with(String::new).push_str(token);
            if let Some(ToolTimelineItem::Reasoning { content, .. }) = timeline.items.last_mut() {
                content.push_str(token);
            } else if !token.is_empty() {
                timeline.items.push(ToolTimelineItem::Reasoning {
                    id: format!("{request_id}:reasoning:{}", timeline.items.len()),
                    content: token.to_string(),
                });
            }
        }
        "streamReset" => {
            turn.message.content.truncate(turn.committed_content);
            if let Some(reasoning) = turn.message.reasoning_content.as_mut() { reasoning.truncate(turn.committed_reasoning); }
            timeline.items.truncate(turn.committed_items);
        }
        _ => return Ok(()),
    }
    if kind == "streamReset" || turn.last_write.elapsed() >= std::time::Duration::from_millis(200) {
        write_live_run_turn(paths, request_id, turn)?;
    }
    Ok(())
}

/// Persist each tool lifecycle change immediately, before publishing it to UI.
pub(crate) fn checkpoint_run_tool_event(paths: &CodeDwellerPaths, value: &Value) -> CommandResult<()> {
    use crate::tool_timeline::{
        DiffCardLifecycle, PermissionDetail, ToolCall, ToolCallStatus, ToolTimelineItem,
    };
    let Some(request_id) = value.get("hostRequestId").or_else(|| value.get("requestId")).and_then(Value::as_str) else { return Ok(()); };
    let mut turns = LIVE_RUN_TURNS.get_or_init(Default::default).lock().unwrap();
    let Some(turn) = turns.get_mut(request_id) else { return Ok(()); };
    let event_type = value.get("type").and_then(Value::as_str).unwrap_or_default();
    if matches!(event_type, "toolCallStarted" | "toolExecuted" | "codeWritten") {
        turn.had_progress = true;
    }
    let timeline = turn.message.tool_timeline.as_mut().unwrap();

    // Code-mode mutation events are first-class turn evidence, not transient
    // renderer state. Delegated runs can finish long after the live event was
    // painted; if the card is not checkpointed here, reopening the completed
    // worker shows no diff even though the execution log proves edits happened.
    if event_type == "codeWritten" {
        let code_mode_event = value
            .get("codeModeEvent")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let lifecycle = match code_mode_event {
            "codeModePendingDiff" => Some(DiffCardLifecycle::Pending),
            "codeModeDiffApplied" => Some(DiffCardLifecycle::Applied),
            "codeModeDiffUndone" => Some(DiffCardLifecycle::Undone),
            "codeModeDiffRejected" => Some(DiffCardLifecycle::Rejected),
            _ => None,
        };
        let payload = value.get("payload").and_then(Value::as_object);
        let path = payload
            .and_then(|payload| payload.get("path"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|path| !path.is_empty());
        if let (Some(lifecycle), Some(path)) = (lifecycle, path) {
            let added = payload
                .and_then(|payload| payload.get("added"))
                .and_then(Value::as_u64)
                .map(|value| value.min(u32::MAX as u64) as u32);
            let removed = payload
                .and_then(|payload| payload.get("removed"))
                .and_then(Value::as_u64)
                .map(|value| value.min(u32::MAX as u64) as u32);
            let evidence_id = value
                .get("evidenceId")
                .or_else(|| payload.and_then(|payload| payload.get("evidenceId")))
                .and_then(Value::as_str)
                .map(str::to_string);
            let coverage = payload
                .and_then(|payload| payload.get("coverage"))
                .and_then(Value::as_str)
                .map(str::to_string);

            let existing = timeline.items.iter_mut().find(|item| {
                matches!(item, ToolTimelineItem::DiffCard { path: existing_path, .. } if existing_path == path)
            });
            if let Some(ToolTimelineItem::DiffCard {
                added: existing_added,
                removed: existing_removed,
                lifecycle: existing_lifecycle,
                evidence_id: existing_evidence_id,
                coverage: existing_coverage,
                ..
            }) = existing
            {
                if let Some(added) = added {
                    *existing_added = added;
                }
                if let Some(removed) = removed {
                    *existing_removed = removed;
                }
                *existing_lifecycle = lifecycle;
                if evidence_id.is_some() {
                    *existing_evidence_id = evidence_id;
                }
                if coverage.is_some() {
                    *existing_coverage = coverage;
                }
            } else {
                timeline.items.push(ToolTimelineItem::DiffCard {
                    id: format!("{request_id}:diff:{}", timeline.items.len()),
                    path: path.to_string(),
                    added: added.unwrap_or(0),
                    removed: removed.unwrap_or(0),
                    lifecycle,
                    evidence_id,
                    coverage,
                });
            }
            turn.committed_content = turn.message.content.len();
            turn.committed_reasoning = turn.message.reasoning_content.as_ref().map_or(0, String::len);
            turn.committed_items = timeline.items.len();
            return write_live_run_turn(paths, request_id, turn);
        }
        return Ok(());
    }

    let Some(id) = value.get("toolCallId").and_then(Value::as_str) else { return Ok(()); };
    let existing = timeline.items.iter_mut().find_map(|item| match item {
        ToolTimelineItem::ToolGroup { tools, .. } => tools.iter_mut().find(|row| row.tool_call_id == id),
        _ => None,
    });
    let mut row = existing.as_deref().cloned().unwrap_or(serde_json::from_value::<ToolCall>(json!({
        "toolCallId": id, "toolName": value.get("toolName").and_then(Value::as_str).unwrap_or("tool"),
        "status": "running", "target": {"summary": "tool call"},
        "correlation": {"toolCallId": id, "requestId": request_id, "hostMessageId": turn.message.id},
        "startedAt": value.get("timestamp"),
    })).map_err(|error| CommandError::SerializationFailed(error.to_string()))?);
    let candidate_status = match event_type {
        "toolCallStarted" => Some(
            value.get("status")
                .and_then(|value| serde_json::from_value(value.clone()).ok())
                .unwrap_or(ToolCallStatus::Pending),
        ),
        "permissionRequested" => Some(ToolCallStatus::PermissionRequired),
        "toolExecutionResumed" | "permissionGranted" => Some(ToolCallStatus::Running),
        "permissionResolved" if value.get("allowed").and_then(Value::as_bool) == Some(true) => Some(ToolCallStatus::Running),
        "permissionResolved" => Some(match value.get("decision").and_then(Value::as_str) {
            Some("timeout" | "cancelled") => ToolCallStatus::Cancelled,
            _ => ToolCallStatus::Denied,
        }),
        "toolExecutionDenied" => Some(ToolCallStatus::Denied),
        "permissionTimedOut" => Some(ToolCallStatus::Cancelled),
        "toolExecuted" => Some(
            value.get("status")
                .and_then(|value| serde_json::from_value(value.clone()).ok())
                .unwrap_or_else(|| if value.get("ok").and_then(Value::as_bool) == Some(true) { ToolCallStatus::Success } else { ToolCallStatus::Failed }),
        ),
        _ => None,
    };
    if let Some(status) = candidate_status {
        if !row.status.is_terminal() || event_type == "toolExecuted" {
            if status != ToolCallStatus::Pending || row.status == ToolCallStatus::Pending {
                row.status = status;
            }
        }
    }
    if let Some(target) = value.get("targetView").and_then(|value| serde_json::from_value(value.clone()).ok()) { row.target = target; }
    if let Some(output) = value.get("outputView").and_then(|value| serde_json::from_value(value.clone()).ok()) { row.output = Some(output); }
    if let Some(semantics) = value.get("semanticsView").and_then(|value| serde_json::from_value(value.clone()).ok()) { row.semantics = Some(semantics); }
    if event_type == "permissionRequested" {
        row.permission = Some(PermissionDetail {
            action_class: value.get("actionClass").or_else(|| value.get("actionType")).and_then(Value::as_str).unwrap_or_default().to_string(),
            decision: None,
            scope: None,
            user_facing_title: value.get("userFacingTitle").and_then(Value::as_str).map(str::to_string),
            user_facing_risk: value.get("userFacingRisk").and_then(Value::as_str).map(str::to_string),
            reason: value.get("reason").and_then(Value::as_str).map(str::to_string),
        });
    }
    row.updated_at = value.get("timestamp").and_then(Value::as_str).map(str::to_string);
    row.runtime = value.get("runtime").and_then(Value::as_str).map(str::to_string).or(row.runtime);
    row.error = value.get("error").and_then(Value::as_str).map(str::to_string).or(row.error);
    if let Some(existing) = existing { *existing = row; }
    else if let Some(ToolTimelineItem::ToolGroup { tools, .. }) = timeline.items.last_mut() { tools.push(row); }
    else { timeline.items.push(ToolTimelineItem::ToolGroup {
        id: format!("{request_id}:tools:{}", timeline.items.len()), title: "Tool work".to_string(), tools: vec![row],
    }); }
    turn.committed_content = turn.message.content.len();
    turn.committed_reasoning = turn.message.reasoning_content.as_ref().map_or(0, String::len);
    turn.committed_items = timeline.items.len();
    write_live_run_turn(paths, request_id, turn)
}

pub(crate) fn flush_live_run_turn(paths: &CodeDwellerPaths, request_id: &str, retire: bool) -> CommandResult<()> {
    #[cfg(test)]
    if let Ok(mut fail_for) = FAIL_LIVE_RUN_FLUSH_FOR.get_or_init(Default::default).lock() {
        if fail_for.as_deref() == Some(request_id) {
            *fail_for = None;
            return Err(CommandError::SessionFailed(
                "injected live-run flush failure".to_string(),
            ));
        }
    }
    let mut turns = LIVE_RUN_TURNS.get_or_init(Default::default).lock().unwrap();
    if let Some(turn) = turns.get_mut(request_id) { write_live_run_turn(paths, request_id, turn)?; }
    if retire { turns.remove(request_id); }
    Ok(())
}

#[cfg(test)]
pub(crate) fn fail_live_run_flush_for_test(request_id: &str) {
    *FAIL_LIVE_RUN_FLUSH_FOR.get_or_init(Default::default).lock().unwrap() =
        Some(request_id.to_string());
}

#[cfg(test)]
pub(crate) fn fail_run_status_write_for_test(session_id: &str) {
    *FAIL_RUN_STATUS_WRITE_FOR.get_or_init(Default::default).lock().unwrap() =
        Some(session_id.to_string());
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProjectRecord {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project_id: Option<String>,
    workspace_root: String,
    created_at: String,
}

#[cfg(test)]
mod pulse_owned_session_roster_tests {
    use super::*;

    #[test]
    fn ordinary_roster_excludes_explicit_pulse_session() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("source");
        fs::create_dir_all(&source).unwrap();
        let paths = CodeDwellerPaths::from_roots(temp.path().join("data"), "test".to_string(), source);
        fs::create_dir_all(&paths.sessions).unwrap();
        fs::create_dir_all(&paths.pulse).unwrap();
        ensure_session(&paths, "sess-ordinary-session", "Ordinary").unwrap();
        ensure_session(&paths, "sess-pulse-home", "Pulse home").unwrap();
        let timestamp = Local::now().to_rfc3339();
        fs::write(paths.pulse.join("pulses.json"), serde_json::to_vec_pretty(&json!({
            "schemaVersion": 3,
            "pulseSeq": 1,
            "pulses": [{
                "id": "pulse-one", "sessionId": "sess-pulse-home", "title": "Pulse", "behavior": "custom_task",
                "taskDescription": "check", "intervalSeconds": 60, "intervalCount": 1, "intervalUnit": "minutes",
                "startAtHour": 0, "startAtMinute": 0, "missedRunBehavior": "skip", "enabled": true,
                "requireUserReview": false, "notifyOnFailure": true, "deferWhenBusy": true, "deferRetrySeconds": 60,
                "failureThreshold": 3, "lastRunAt": null, "nextRunAt": timestamp, "consecutiveFailures": 0,
                "pausedReason": null, "createdAt": timestamp, "updatedAt": timestamp
            }]
        })).unwrap()).unwrap();
        let roster = list_session_metadata(&paths).unwrap();
        assert_eq!(roster.len(), 1);
        assert_eq!(roster[0].session_id, "sess-ordinary-session");
        assert!(session_exists(&paths, "sess-pulse-home"));
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ProjectRegistry {
    version: u32,
    projects: Vec<ProjectRecord>,
}

impl Default for ProjectRegistry {
    fn default() -> Self {
        Self {
            version: PROJECT_REGISTRY_VERSION,
            projects: Vec::new(),
        }
    }
}

/// `record_kind` for a genuine truncated model turn captured at cancellation.
pub(crate) const PARTIAL_MODEL_OUTPUT_RECORD_KIND: &str = "partial_model_output";

/// `record_kind` for a host-synthesized evidence record. Never worker-authored
/// output; excluded from model-facing history.
pub(crate) const HOST_RECOVERED_RECORD_KIND: &str = "host_recovered_evidence";
/// The renderer's supported host-evidence discriminator. Pulse failure
/// diagnostics use it so reopened sessions display a distinct host card
/// instead of mistaking this diagnostic for a user/assistant message.
const SCHEDULED_FAILURE_RECORD_KIND: &str = "hostRecoveredEvidence";
/// Host-owned program approval audit events, never model-authored conversation.
pub(crate) const PROGRAM_APPROVAL_RECORD_KIND: &str = "programApproval";

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PersistedProvisionalContent {
    kind: String,
    version: u32,
    text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    request_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedMessage {
    id: String,
    role: String,
    content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reasoning_content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous_response: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    attachments: Option<serde_json::Value>,
    /// Optional model-facing expansion of a visible message (for example, its
    /// attachment context). The transcript keeps `content` concise while the
    /// Subagent receives the same prepared context as a normal chat send.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model_content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bridge_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bridge_sender_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stopped: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    created_at: Option<u64>,
    /// Durable request identity for the exact assistant render segment. One
    /// request can own several segments, so this is correlation evidence, not
    /// the turn's display identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    request_id: Option<String>,
    /// Interruption text is recovery UI, not authored prose. Persisting the
    /// marker keeps that distinction across a restart; it is valid only while
    /// `content` still equals `provisional_content.text`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    provisional_content: Option<PersistedProvisionalContent>,
    // Typed, versioned tool-call timeline (display/session artifact only — never
    // part of model-facing history). Deserialized through the Step 1 validator
    // so malformed/unsupported timelines are quarantined to `None` with a
    // diagnostic rather than failing the whole session load or being silently
    // accepted. Absent on legacy sessions -> `None` (no migration needed).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_tool_timeline"
    )]
    tool_timeline: Option<ToolTimeline>,
    /// Display-only interactive OpenUI state, keyed by block index. Never
    /// replayed to the model and absent on sessions created before OpenUI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    openui_state: Option<serde_json::Value>,
    /// Bounded, session-owned file creation evidence attached to a completed
    /// assistant message. This remains when its older tool rows are compacted;
    /// an ordinary session reload may restore its Artifacts presentation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    produced_artifact_paths: Vec<String>,
    /// Delivered workflow artifact (plan link, repair-exhausted or failed
    /// terminal panel). Held only in memory until now, so a terminal panel
    /// vanished on reload — exactly when the user most needs it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workflow_artifact: Option<serde_json::Value>,
    /// Durable plan-intake lifecycle for an assistant planning turn. This is
    /// the recovery signal: a message reloaded still in `pending` is the
    /// genuine interrupted case, which content shape could only ever guess at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    plan_intake: Option<serde_json::Value>,
    /// Spec §6.4 "Keep full tool transcript": the exact provider-native
    /// tool-call/tool-result messages this turn produced, captured at
    /// execution time. Persisted because the setting's contract is *durable*
    /// retention — a reload must not be the thing that silently downgrades a
    /// verbatim session to a compact one.
    ///
    /// Absent on every session written before the setting existed, and on
    /// every turn recorded while it was off, which restores to `None`. That is
    /// the forward-only rule from §6.4 falling out of the storage shape rather
    /// than being enforced separately: nothing retroactively hydrates an
    /// older turn, because a faithful reconstruction from the rendered
    /// timeline is impossible (§3 non-goal) and a partial one is worse than an
    /// honest gap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    native_tool_transcript: Option<serde_json::Value>,
    /// Provenance kind for recovered/interrupted run-turn records. `None` on
    /// ordinary turns.
    ///
    /// - `partial_model_output`: a genuine model turn captured at cancellation
    ///   (stop/takeover). Content/reasoning/tool transcript are the actual
    ///   truncated model output; it remains an assistant turn and remains in
    ///   model-facing history.
    /// - `host_recovered_evidence`: a HOST-SYNTHESIZED evidence record built
    ///   from durable execution records after the inference died without
    ///   usable model output. It is NOT worker-authored output: it carries a
    ///   dedicated role, is excluded from model-facing history, and every
    ///   consumer must surface the provenance distinction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    record_kind: Option<String>,
    /// Human-readable supplement to `record_kind` (why this record exists).
    /// Provenance itself rides on `record_kind`, never on this text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    record_note: Option<String>,
    /// Backend-measured per-turn performance (rounds / model / tools / TTFT /
    /// decode), as the assistant footer renders it.
    ///
    /// This DTO is the whole storage contract: `SessionSaveInput.messages` is
    /// `Vec<PersistedMessage>`, so a field the struct does not declare is
    /// dropped by serde the moment the save payload is deserialized — before
    /// anything reaches disk. The frontend has been sending all four of these
    /// since the footer shipped; none of them were ever written. That is why
    /// switching sessions kept the footer (the values were still in the
    /// renderer's memory) and restarting the app lost it.
    ///
    /// Held as raw JSON rather than a typed mirror of `TurnPerformance`: this
    /// module stores the session, it does not interpret turn metrics, and a
    /// second typed copy here would be one more thing to keep in step with the
    /// producer. Absent on every session written before this field existed,
    /// which restores to `None` and renders the legacy line exactly as it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    turn_performance: Option<serde_json::Value>,
    /// Wall-clock ms from generation start to settle, for the legacy footer
    /// and as the fallback when no `turn_performance` was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    generation_elapsed_ms: Option<u64>,
    /// Output tokens the tracker settled on for this turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    output_tokens: Option<u64>,
    /// The turn's decode throughput, as measured at settle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tokens_per_second: Option<f64>,
    /// Opt-in quota retry metadata for a failed assistant turn; contains only
    /// provider/model identity and the provider-reported reset time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    quota_retry: Option<serde_json::Value>,
}

impl PersistedMessage {
    /// Build the small assistant record used when background work finishes for
    /// a session that is not currently loaded in the renderer.  Keeping this
    /// constructor here prevents sibling modules from reaching into the
    /// persistence fields and gives every owner-delivery path the same shape.
    /// Test-only since run evidence stopped being published as its own
    /// assistant turn. Production evidence is stored against its report by
    /// `store_run_report_evidence` instead.
    #[cfg(test)]
    pub(crate) fn workflow_assistant(
        id: impl Into<String>,
        content: impl Into<String>,
        created_at: u64,
        artifact: Option<serde_json::Value>,
    ) -> Self {
        Self {
            id: id.into(),
            role: "assistant".to_string(),
            content: content.into(),
            reasoning_content: None,
            previous_response: None,
            attachments: None,
            model_content: None,
            bridge_source: None,
            bridge_sender_id: None,
            status: Some("ready".to_string()),
            stopped: None,
            created_at: Some(created_at),
            request_id: None,
            provisional_content: None,
            tool_timeline: None,
            openui_state: None,
            produced_artifact_paths: Vec::new(),
            workflow_artifact: artifact,
            plan_intake: None,
            native_tool_transcript: None,
            record_kind: None,
            record_note: None,
            // Owner-delivery record for work the renderer never displayed:
            // there was no turn in this session to measure.
            turn_performance: None,
            generation_elapsed_ms: None,
            output_tokens: None,
            tokens_per_second: None,
            quota_retry: None,
        }
    }

    /// One turn in a delegated run's conversation, in either direction: the
    /// objective, a correction from the parent, or the run's own answer.
    /// Same shape as any other message because a run transcript is a real
    /// conversation, not a rendering of activity records.
    pub(crate) fn agent_turn(
        id: impl Into<String>,
        role: &str,
        content: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            role: role.to_string(),
            content: content.into(),
            reasoning_content: None,
            previous_response: None,
            attachments: None,
            model_content: None,
            bridge_source: None,
            bridge_sender_id: None,
            status: Some("ready".to_string()),
            stopped: None,
            created_at: Some(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|elapsed| elapsed.as_millis() as u64)
                    .unwrap_or_default(),
            ),
            request_id: None,
            provisional_content: None,
            tool_timeline: None,
            openui_state: None,
            produced_artifact_paths: Vec::new(),
            workflow_artifact: None,
            plan_intake: None,
            native_tool_transcript: None,
            record_kind: None,
            record_note: None,
            // Set by `with_turn_performance` on the paths that have measured a
            // turn; a user turn or a correction legitimately has none.
            turn_performance: None,
            generation_elapsed_ms: None,
            output_tokens: None,
            tokens_per_second: None,
            quota_retry: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    #[cfg(test)]
    pub(crate) fn role(&self) -> &str {
        &self.role
    }

    #[cfg(test)]
    pub(crate) fn content(&self) -> &str {
        &self.content
    }

    #[cfg(test)]
    pub(crate) fn message_status(&self) -> Option<&str> {
        self.status.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn is_stopped(&self) -> bool {
        self.stopped == Some(true)
    }

    #[cfg(test)]
    pub(crate) fn created_at(&self) -> Option<u64> {
        self.created_at
    }

    pub(crate) fn with_request_id(mut self, request_id: Option<String>) -> Self {
        self.request_id = request_id.filter(|value| !value.trim().is_empty());
        self
    }

    /// True only for the exact durable recovery placeholder. A message whose
    /// content moved on keeps no authority to suppress a real final answer.
    pub(crate) fn carries_provisional_content(&self) -> bool {
        self.provisional_content.as_ref().is_some_and(|provisional| {
            provisional.kind == "toolTimelineDigest"
                && provisional.version == 1
                && provisional.text == self.content
        })
    }

    /// A user turn authored by the host rather than relayed from the renderer.
    ///
    /// Parked input takes this path: the bubble has to be durable from the
    /// instant the person presses Enter, not from whenever the renderer next
    /// happens to save.
    pub(crate) fn user_turn(id: impl Into<String>, content: impl Into<String>) -> Self {
        Self::agent_turn(id, "user", content)
    }

    /// A run turn carries the execution-time evidence that made the answer
    /// possible.  The native transcript is the exact provider payload; it is
    /// deliberately stored beside the rendered message rather than rebuilt
    /// from activity events after the fact.
    pub(crate) fn agent_turn_with_execution(
        id: impl Into<String>,
        role: &str,
        content: impl Into<String>,
        reasoning_content: Option<String>,
        native_tool_transcript: Option<Vec<Value>>,
    ) -> Self {
        let mut message = Self::agent_turn(id, role, content);
        message.reasoning_content = reasoning_content.filter(|value| !value.trim().is_empty());
        message.native_tool_transcript = native_tool_transcript
            .filter(|entries| !entries.is_empty())
            .map(Value::Array);
        message
    }

    /// Attach the completed turn's measured performance.
    ///
    /// A delegated run's turn is a real assistant turn — same recorder, same
    /// figures, same footer — and its completion path (`complete_run_turn`)
    /// simply never carried them, so every subagent turn persisted blank while
    /// main-agent turns persisted (once the DTO above declared the fields).
    /// Parity is the contract: a spawned session behaves like a standalone one.
    pub(crate) fn with_turn_performance(
        mut self,
        performance: Option<&crate::turn_performance::TurnPerformance>,
    ) -> Self {
        self.turn_performance = performance.and_then(|value| serde_json::to_value(value).ok());
        self
    }

    pub(crate) fn agent_user_turn(
        id: impl Into<String>,
        content: impl Into<String>,
        attachments: Option<Value>,
        model_content: Option<String>,
    ) -> Self {
        let mut message = Self::agent_turn(id, "user", content);
        message.attachments = attachments;
        message.model_content = model_content.filter(|value| !value.trim().is_empty());
        message
    }

    /// Case A recovered record: the genuine truncated model output captured
    /// when a run's turn was cancelled by stop/takeover. The content,
    /// reasoning, and native tool transcript are the run's actual output —
    /// marked partial via `record_kind`, never rewritten by the host.
    pub(crate) fn agent_turn_partial(
        id: impl Into<String>,
        content: impl Into<String>,
        reasoning_content: Option<String>,
        native_tool_transcript: Option<Vec<Value>>,
        note: impl Into<String>,
    ) -> Self {
        let mut message = Self::agent_turn_with_execution(
            id,
            "assistant",
            content,
            reasoning_content,
            native_tool_transcript,
        );
        message.record_kind = Some(PARTIAL_MODEL_OUTPUT_RECORD_KIND.to_string());
        message.record_note = Some(note.into());
        message
    }

    /// Case B recovered record: durable tool evidence preserved after the
    /// inference died without usable model output. This is host-synthesized
    /// evidence about what happened — never worker-authored prose — so it
    /// carries a dedicated role and record kind and is excluded from
    /// model-facing history (`model_messages_for_session`).
    pub(crate) fn host_recovered_record(
        id: impl Into<String>,
        summary: impl Into<String>,
        note: impl Into<String>,
    ) -> Self {
        let mut message = Self::agent_turn(id, "host", summary);
        message.record_kind = Some(HOST_RECOVERED_RECORD_KIND.to_string());
        message.record_note = Some(note.into());
        message
    }

    /// Visible installation-wide program authorization evidence, stored in
    /// the requesting session but explicitly excluded from model history.
    #[cfg(test)]
    pub(crate) fn program_approval_record(
        id: impl Into<String>,
        content: impl Into<String>,
        note: impl Into<String>,
    ) -> Self {
        let mut message = Self::agent_turn(id, "host", content);
        message.record_kind = Some(PROGRAM_APPROVAL_RECORD_KIND.to_string());
        message.record_note = Some(note.into());
        message
    }
}

/// Load-boundary deserializer: capture the timeline as JSON first, then run it
/// through the Step 1 typed validator. A malformed or unsupported timeline is
/// quarantined to `None` with a stderr diagnostic so one bad timeline can never
/// fail an otherwise-valid session, and bad data is never silently accepted.
fn deserialize_tool_timeline<'de, D>(deserializer: D) -> Result<Option<ToolTimeline>, D::Error>
where
    D: Deserializer<'de>,
{
    let raw = Option::<serde_json::Value>::deserialize(deserializer)?;
    match timeline_from_optional_json(raw.as_ref()) {
        Ok(timeline) => Ok(timeline),
        Err(error) => {
            eprintln!("[sessions] quarantined tool timeline on load: {error}");
            Ok(None)
        }
    }
}

/// A session's persisted model choice (§12).
///
/// Stored as identity rather than as a resolved route: the provider may be
/// disconnected at load time, and §12 requires the binding be "preserved and
/// rendered unavailable rather than silently replaced".
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PersistedModelBinding {
    /// "local" | "frontier" | "subscription".
    pub kind: String,
    pub provider_id: String,
    pub model_id: String,
    #[serde(default)]
    pub context_max: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SessionExecutionHoldKind {
    TerminalProvider,
    UserStopped,
}

/// Backend-owned session execution fence. Unlike an in-memory cancel flag, it
/// survives app restart and prevents any inbox wake from relaunching inference.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionExecutionHold {
    pub kind: SessionExecutionHoldKind,
    pub reason: String,
    pub recorded_at: String,
    pub model: Option<PersistedModelBinding>,
    #[serde(default)]
    pub is_subagent: bool,
}

pub(crate) const RUN_CAPABILITY_LEASE_SCHEMA_VERSION: u32 = 1;
pub(crate) const RUN_TARGET_BINDING_SCHEMA_VERSION: u32 = 1;
pub(crate) const RUN_CAPABILITY_TRANSITION_SCHEMA_VERSION: u32 = 1;

/// Backend-owned target identity captured before a delegated run is created.
/// Every target has an effective workspace. Git identity is optional so a
/// shared read-only run on a non-Git project never fabricates repository state.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RunTargetBinding {
    pub schema_version: u32,
    pub effective_workspace_root: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_relative_scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
}

/// The workspace placement a run's authority resolves to. This is PLACEMENT,
/// not authority (four-mode plan §4.3, F2): it is derived from the semantic
/// capability ceiling TOGETHER with the captured session policy and the
/// per-delegation isolation request — never from the capability alone.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RunWorkspaceRequirement {
    /// Member of the parent's effective workspace with no source-write
    /// authority. The legacy shared-read routing.
    SharedProjectReadOnly,
    /// Member of the parent's effective workspace whose semantic capability
    /// permits source mutation: edits land directly in the shared parent
    /// workspace. No private checkout is allocated for this requirement.
    SharedProjectReadWrite,
    /// A private child checkout derived from the parent's effective workspace.
    Isolated,
}

/// Durable per-run authority ceiling. The full tool ceiling is host state, not
/// a model grant; active admission may only shrink it through current user
/// revocation. Widening requires a new persisted revision.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RunCapabilityLease {
    pub schema_version: u32,
    pub revision: u32,
    pub requested_profile: String,
    #[serde(default)]
    pub requested_requirements: Vec<String>,
    #[serde(default)]
    pub spawn_tool_ceiling: Vec<String>,
    #[serde(default)]
    pub authority_summary: Vec<String>,
    pub workspace_requirement: RunWorkspaceRequirement,
    pub matrix_fingerprint: String,
    pub manifest_fingerprint_at_revision: String,
    /// Stable backend-owned reference. The physical pending root is resolved by
    /// the worker-results subsystem and is never accepted from model arguments.
    pub pending_artifact_ref: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RunCapabilityTransitionState {
    Requested,
    Paused,
    WorkspacePrepared,
    LeaseCommitted,
    Resumed,
    Failed,
}

impl RunCapabilityTransitionState {
    pub fn is_pending(self) -> bool {
        !matches!(self, Self::Resumed | Self::Failed)
    }
}

/// Durable journal for an explicit authority change on one existing AgentRun.
/// The old lease remains authoritative until `LeaseCommitted`. Keeping the
/// terminal record gives restart recovery an exact transition boundary instead
/// of forcing it to infer authority from whatever workspace directories exist.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RunCapabilityTransition {
    pub schema_version: u32,
    pub transition_id: String,
    pub from_revision: u32,
    pub to_revision: u32,
    pub requested_profile: String,
    #[serde(default)]
    pub requested_requirements: Vec<String>,
    /// Exact validated successor authority captured when the transition starts.
    /// Restart recovery must not recompute this from later manifest/matrix state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub successor_lease: Option<RunCapabilityLease>,
    pub prior_status: RunStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_workspace_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepared_workspace_root: Option<String>,
    pub state: RunCapabilityTransitionState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RunCreationAuthority {
    pub target: RunTargetBinding,
    pub lease: RunCapabilityLease,
}

/// A delegated sub-agent run. A run *is* a session: it owns its transcript,
/// composer, and model binding, and points back at the chat that spawned it.
/// Absent on every ordinary session, which is what lets the roster be a filter
/// over `list_sessions` rather than a second store to keep in step.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AgentRun {
    pub parent_session_id: String,
    pub soul_id: String,
    /// Monotonic within this Main Agent and soul. Never reused.
    #[serde(default)]
    pub ordinal: u32,
    /// Stable product identity derived by the backend: e.g. "RESEARCH 3".
    /// Kept as stored data so existing API consumers do not have to reconstruct
    /// labels and legacy session files remain readable.
    pub display_name: String,
    /// What this run was delegated to do. Its first user turn, kept here so the
    /// roster and the handoff can name the work without reading the transcript.
    pub objective: String,
    /// Absent only for legacy runs created before P6.5. New delegated runs bind
    /// target and authority before this durable record exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_binding: Option<RunTargetBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability_lease: Option<RunCapabilityLease>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability_transition: Option<RunCapabilityTransition>,
    pub status: RunStatus,
    /// Backend-owned. The model never gets to claim which round it is on.
    #[serde(default)]
    pub correction_round: u32,
    /// Exact immutable Worker Result revision currently presented for review.
    /// New P6.5+ runs must bind this before entering ReadyForReview. Legacy runs
    /// may omit it and remain readable, but execution/acceptance must never
    /// synthesize a revision from the current live workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_result_revision: Option<u32>,
    /// Exact immutable Worker Result revision frozen when a taken-over worker
    /// checkout is finalized. This is distinct from `review_result_revision`:
    /// takeover gives the parent custody of the private checkout and the user
    /// may change it after the last worker review result was published.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takeover_result_revision: Option<u32>,
    /// The in-flight inference, when there is one. Both what makes the roster
    /// say "is working" and what a mid-run message steers into.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_request_id: Option<String>,
    /// Stable assistant message that owns live prose, reasoning, and tool events
    /// for the active turn. This lets any mounted ChatSurface attach to work the
    /// backend started before that surface became visible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_assistant_message_id: Option<String>,
    pub last_activity_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
}

/// Durable Main Agent outbox for completed Subagent runs. Report messages are
/// idempotent by their stable ids; this small ledger only records whether a
/// parent still needs a wake-up or has already accepted that report.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AgentRunDelivery {
    #[serde(default)]
    pub pending_report_ids: Vec<String>,
    #[serde(default)]
    pub delivered_report_ids: Vec<String>,
    #[serde(default)]
    pub pending_payloads: std::collections::HashMap<String, String>,
    #[serde(default)]
    pub review_blocked_report_ids: Vec<String>,
    /// Exact per-file diffs for a report, kept for the UI card, the detailed
    /// run view and audit.
    ///
    /// This used to be published as its own assistant message in the parent
    /// thread, which put a second Caveman turn full of provenance prose under
    /// every answer and repeated evidence the run report already carried.
    /// Durable storage and timeline rendering are different jobs: the evidence
    /// lives here, and the timeline attaches it to the answer that reports it.
    #[serde(default)]
    pub report_evidence: std::collections::HashMap<String, serde_json::Value>,
}

/// A run's lifecycle. Deliberately small: there is no attempt, no retry state,
/// no deliverable contract, and no dependency state. A correction is not a new
/// attempt — it is the next turn in the same Subagent session.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    /// Spawned, but the model route has no capacity for it yet.
    WaitingCapacity,
    Working,
    /// Asked the parent a question and cannot proceed until it is answered.
    WaitingForParent,
    ReadyForReview,
    Correcting,
    Completed,
    Failed,
    /// Paused; message_agent resumes the same run with a new request.
    Stopped,
    /// The parent took the work back. The transcript stays readable.
    TakenOver,
}

impl RunStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            RunStatus::WaitingCapacity => "waiting_capacity",
            RunStatus::Working => "working",
            RunStatus::WaitingForParent => "waiting_for_parent",
            RunStatus::ReadyForReview => "ready_for_review",
            RunStatus::Correcting => "correcting",
            RunStatus::Completed => "completed",
            RunStatus::Failed => "failed",
            RunStatus::Stopped => "stopped",
            RunStatus::TakenOver => "taken_over",
        }
    }

    /// No further worker inference. Failed work remains recoverable by takeover.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            RunStatus::Completed | RunStatus::Failed | RunStatus::TakenOver
        )
    }

    /// A pause is not a scheduling obligation, even if older inbox input remains.
    pub fn can_schedule(self) -> bool {
        !self.is_terminal() && self != RunStatus::Stopped
    }

    /// Whether this state still needs a parent decision. Pausing the worker
    /// does not settle the delegated objective or release its retained work.
    /// The worker itself remains unschedulable until explicitly resumed.
    pub fn is_actionable(self) -> bool {
        matches!(
            self,
            RunStatus::ReadyForReview | RunStatus::Failed | RunStatus::WaitingForParent
                | RunStatus::Stopped
        )
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionData {
    session_id: String,
    created_at: String,
    updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    main_agent_ordinal: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    main_agent_display_name: Option<String>,
    #[serde(default)]
    messages: Vec<PersistedMessage>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    attention: Vec<crate::session_attention::AttentionRecord>,
    #[serde(default)]
    token_count: u32,
    #[serde(default)]
    context_size: u32,
    #[serde(default)]
    compact_boundary_message_count: u32,
    /// The System / Tools / Messages breakdown of the last prepared
    /// request, and the session's cumulative model usage.
    ///
    /// Both are measured in memory during a turn and were lost on restart,
    /// so a reopened session showed a correct occupancy headline with
    /// nothing beneath it: the figures that explain the headline vanished
    /// while the headline itself survived. They are stored beside
    /// `context_size` because they describe exactly that number.
    ///
    /// Raw JSON: this module stores sessions, it does not interpret
    /// accounting, and a typed mirror here would be one more thing to keep
    /// in step with the producer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    context_composition: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session_usage: Option<serde_json::Value>,
    #[serde(default = "default_session_title")]
    title: String,
    /// A model-generated title or explicit user rename is final. No generic
    /// transcript save or later title inference may overwrite it.
    #[serde(default)]
    title_locked: bool,
    #[serde(default = "default_interaction_mode")]
    interaction_mode: String,
    #[serde(default = "default_session_permission_mode")]
    permission_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace_root: Option<String>,
    /// User-facing workspace choice. `None` exists only on legacy records;
    /// those retain the pre-picker behavior (root => project, no root =>
    /// Just Chatting). New sessions are explicitly `unselected` until the
    /// user chooses a project or Just Chatting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace_selection: Option<WorkspaceSelection>,
    /// Stable association independent of the currently selected filesystem root.
    /// Legacy sessions without a root remain private (`None`); rooted sessions
    /// receive one during the explicit load/save migration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project_id: Option<String>,
    #[serde(default = "default_edit_policy")]
    edit_policy: String,
    /// §12 durable state — the session's model and reasoning bindings. Absent
    /// on every session written before this existed, which `serde(default)`
    /// makes an idempotent migration: a session that never chose reads None and
    /// falls back to the defaults exactly as it did before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    main_model_binding: Option<PersistedModelBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    subagent_model_binding: Option<PersistedModelBinding>,
    /// A manual composer selection for Both overrides any worker Soul default
    /// in this session. An unconfigured Soul never sets this authority bit;
    /// changing a Soul preference cannot retroactively retarget a session.
    #[serde(default, skip_serializing_if = "bool_is_false")]
    pub(crate) composer_shared_subagent_override: bool,
    /// The initial model/reasoning was chosen on a Soul. Preserve that
    /// session-local reasoning choice on restore rather than replacing it
    /// with the user's unrelated global per-model remembered effort.
    #[serde(default, skip_serializing_if = "bool_is_false")]
    soul_reasoning_preference_seeded: bool,
    /// The ordered Soul models copied at session creation. Never follows
    /// subsequent Soul edits or a different session's composer selection.
    /// Cleared when this session chooses its own Main model in the composer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) soul_model_fallback: Vec<crate::soul_registry::SoulModelPreference>,
    /// Explicit user Unbind is distinct from a legacy session that has never
    /// selected a model. It must not inherit a resident primary model again.
    #[serde(default, skip_serializing_if = "bool_is_false")]
    model_explicitly_unbound: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    caveman_reasoning_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    subagent_reasoning_effort: Option<String>,
    /// Set only on a delegated sub-agent run; `None` on every ordinary chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    run: Option<AgentRun>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    execution_hold: Option<SessionExecutionHold>,
    /// Backend-owned high-water marks for soul ordinals. Persisting the counter
    /// on the Main Agent means deleting or completing a Subagent cannot recycle
    /// its visible identity.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    subagent_ordinals: HashMap<String, u32>,
    /// Custody marker for takeover: the run whose isolated workspace this
    /// parent chat is currently operating in. Backend-owned, never accepted
    /// from a save payload. `None` = the session works in its own workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    active_takeover_run_id: Option<String>,
    /// Four-mode workspace policy of an ordinary session (plan §11, F1): the
    /// "Isolate Main Agent" / "Isolate mutating subagents" choices and their
    /// binding state. Backend-owned exactly like `active_takeover_run_id`: a
    /// renderer save carries it forward from disk and can never author it.
    /// Raw JSON interpreted only by `workspace_assignment`, so a record from a
    /// newer schema keeps the session loadable while every consumer that would
    /// act on it is refused. `None` on delegated runs, whose policy belongs to
    /// their Main Agent session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace_policy: Option<Value>,
    /// Backend-owned effective workspace assignment of this session or run
    /// (workspace identity/incarnation, placement and reason, custody overlay).
    /// Same ownership and interpretation rules as `workspace_policy`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace_assignment: Option<Value>,
    /// Main-Agent-owned delivery state for Subagent completion reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent_run_delivery: Option<AgentRunDelivery>,
    /// Durable unread input for this session: human messages parked while a
    /// turn was busy, agent-to-agent messages, and runtime workflow facts.
    ///
    /// Backend-owned exactly like `agent_run_delivery` — a renderer save
    /// carries it forward from disk and can never author it. It has to outlive
    /// any inference request, which is the entire reason it is stored here
    /// rather than on `ActiveRequest`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    inbox: Option<crate::session_inbox::SessionInbox>,
    /// /goal: a session-scoped objective injected as a stable system-prompt
    /// block. Optional for backward compatibility with existing session files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session_goal: Option<String>,
    /// Persisted active-work clock and pause state for the session goal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session_goal_timer: Option<Value>,
    #[serde(default)]
    pinned: bool,
    #[serde(default)]
    archived: bool,
    /// `/plan` armed but not yet consumed. In-memory-only arming meant a
    /// restart silently downgraded the next message to an ordinary turn.
    #[serde(default)]
    plan_first_armed: bool,
    /// Frontier Cache and Token Accounting Spec v0.2 — rebuilt from the
    /// per-session pass ledger on load (§15.4). `None` for a legacy session
    /// with no ledger file; never fabricated as zero history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    frontier_token_usage: Option<crate::frontier_usage::FrontierSessionTokenUsage>,
    /// §16/§17.3 — session cost projection over the same ledger. Rebuilt on
    /// load next to `frontier_token_usage`; `None` for legacy sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    frontier_cost: Option<crate::frontier_usage::FrontierSessionCost>,
    /// Chat Run Ownership and Save Integrity §3.6 / §6.1 — the model this
    /// session's `token_count` / `context_size` were produced under.
    ///
    /// Without it, reopening a session rebases its occupancy against whatever
    /// model happens to be loaded, which is both the wrong ceiling and (token
    /// counts not being portable across tokenizers) the wrong numerator. See
    /// §6.1 for why this is stamped with the accounting rather than at session
    /// creation: `None` here must mean "no accounting to interpret", so the
    /// model-change gate cannot fire on a session that has nothing to
    /// invalidate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model_route: Option<String>,
    /// The context window the recorded `context_size` is measured against.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model_context_max: Option<u32>,
    /// Monotonic write counter, incremented on every successful save. A saver
    /// states the revision it read (`SessionSaveInput::expected_revision`) and
    /// the write is rejected if this has moved since — turning a cross-session
    /// last-writer-wins overwrite into a detectable conflict. Legacy session
    /// files deserialize as 0.
    #[serde(default)]
    revision: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSaveInput {
    session_id: String,
    #[serde(default)]
    messages: Vec<PersistedMessage>,
    /// Explicit edit/regeneration of an existing Human turn. Only this operation
    /// may retire unread Human input from the discarded transcript suffix.
    /// Ordinary saves still preserve every pending inbox message.
    #[serde(default)]
    rewind_from_message_id: Option<String>,
    #[serde(default)]
    token_count: u32,
    #[serde(default)]
    context_size: u32,
    #[serde(default)]
    compact_boundary_message_count: u32,
    /// The System / Tools / Messages breakdown of the last prepared
    /// request, and the session's cumulative model usage.
    ///
    /// Both are measured in memory during a turn and were lost on restart,
    /// so a reopened session showed a correct occupancy headline with
    /// nothing beneath it: the figures that explain the headline vanished
    /// while the headline itself survived. They are stored beside
    /// `context_size` because they describe exactly that number.
    ///
    /// Raw JSON: this module stores sessions, it does not interpret
    /// accounting, and a typed mirror here would be one more thing to keep
    /// in step with the producer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    context_composition: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session_usage: Option<serde_json::Value>,
    #[serde(default = "default_session_title")]
    title: String,
    #[serde(default = "default_interaction_mode")]
    interaction_mode: String,
    #[serde(default)]
    workspace_root: Option<String>,
    #[serde(default)]
    workspace_selection: Option<WorkspaceSelection>,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default = "default_edit_policy")]
    edit_policy: String,
    #[serde(default)]
    session_goal: Option<String>,
    #[serde(default)]
    session_goal_timer: Option<Value>,
    #[serde(default)]
    pinned: Option<bool>,
    #[serde(default)]
    archived: Option<bool>,
    #[serde(default)]
    plan_first_armed: bool,
    /// §6.1 — stamped only when this save carries accounting the model
    /// produced. A save with no spend and no context must leave these `None`.
    #[serde(default)]
    model_id: Option<String>,
    #[serde(default)]
    model_route: Option<String>,
    #[serde(default)]
    model_context_max: Option<u32>,
    /// The `revision` the caller last read for this session. `Some` opts the
    /// caller into conflict detection; the write is rejected if the on-disk
    /// revision has moved. `None` keeps the pre-existing last-writer-wins
    /// behaviour for callers not yet converted (and for first-write callers
    /// that have no revision to state).
    #[serde(default)]
    expected_revision: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkspaceSelection {
    Unselected,
    JustChatting,
    Project,
}

/// Ephemeral, never-persisted roster view of a delegated run (P9.1): the
/// durable [`AgentRun`] flattened verbatim plus worker-truth projection fields
/// enriched from worker-owned records at listing time. The durable record
/// stays free of UI-derived fields; React renders this projection instead of
/// inferring durable worker state. When [`Self::worker_truth`] is absent,
/// [`Self::worker_truth_unavailable`] distinguishes a failed durable projection
/// from the legitimate no-workspace case. Normal worker fields are omitted in
/// both cases rather than fabricated as prepared/contained/cleaned.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRunProjection {
    #[serde(flatten)]
    pub run: AgentRun,
    #[serde(flatten)]
    pub worker_truth: Option<crate::worker_workspace::RunWorkerTruth>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_truth_unavailable:
        Option<crate::worker_workspace::WorkerTruthUnavailableProjection>,
    /// P9.3 bounded run-detail projection (capability/workspace/result/
    /// environment/actions). The roster builds this without the validation
    /// facet: `run_view` is the validation-evidence surface.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<crate::worker_workspace::RunDetailProjection>,
}

impl AgentRunProjection {
    pub(crate) fn durable(run: AgentRun) -> Self {
        Self {
            run,
            worker_truth: None,
            worker_truth_unavailable: None,
            detail: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionMetadata {
    session_id: String,
    created_at: String,
    updated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    main_agent_ordinal: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    main_agent_display_name: Option<String>,
    message_count: usize,
    preview: String,
    title: String,
    interaction_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project_id: Option<String>,
    #[serde(default = "default_edit_policy")]
    edit_policy: String,
    token_count: u32,
    context_size: u32,
    pinned: bool,
    archived: bool,
    /// §12 — surfaced so the picker can render a binding whose provider is
    /// gone as unavailable instead of quietly showing something else.
    #[serde(skip_serializing_if = "Option::is_none")]
    main_model_binding: Option<PersistedModelBinding>,
    #[serde(skip_serializing_if = "Option::is_none")]
    subagent_model_binding: Option<PersistedModelBinding>,
    #[serde(skip_serializing_if = "Option::is_none")]
    caveman_reasoning_effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    subagent_reasoning_effort: Option<String>,
    /// Surfaced so the roster is a filter over `list_sessions`, not a command.
    /// The roster projection wraps the durable record with ephemeral worker
    /// truth; `list_agent_runs` consumers read `projection.run` for lifecycle.
    #[serde(default, skip_deserializing, skip_serializing_if = "Option::is_none")]
    run: Option<AgentRunProjection>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionOrganizationUpdate {
    session_id: String,
    title: Option<String>,
    #[serde(default)]
    generated_title: bool,
    #[serde(default)]
    expected_title: Option<String>,
    workspace_root: Option<String>,
    #[serde(default)]
    set_workspace_root: bool,
    pinned: Option<bool>,
    archived: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrashSessionMetadata {
    trash_id: String,
    file_name: String,
    session_id: String,
    created_at: String,
    updated_at: String,
    deleted_at: String,
    message_count: usize,
    preview: String,
    title: String,
    interaction_mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project_id: Option<String>,
    #[serde(default = "default_edit_policy")]
    edit_policy: String,
    token_count: u32,
    context_size: u32,
    size_bytes: u64,
    approximate_size: String,
    trash_path: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteSessionResult {
    session_id: String,
    deleted: bool,
    trash_path: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteAllSessionsResult {
    deleted_count: usize,
    trash_paths: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionTrashSettings {
    auto_purge_enabled: bool,
    auto_purge_days: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreTrashSessionResult {
    trash_id: String,
    session_id: String,
    restored: bool,
    session_path: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermanentDeleteSessionResult {
    trash_id: String,
    deleted: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmptySessionTrashResult {
    deleted_count: usize,
    trash_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoPurgeSessionTrashResult {
    settings: SessionTrashSettings,
    purged_count: usize,
    trash_ids: Vec<String>,
}

/// An empty, unsaved session. Shared by `/new` and by run spawning so a run
/// session is an ordinary session in every respect except the `run` field.
fn blank_session_with_permission_mode(permission_mode: &str) -> SessionData {
    let mut session = blank_session();
    session.permission_mode = crate::boot::normalize_permission_mode(permission_mode);
    session
}

fn bool_is_false(value: &bool) -> bool { !*value }

fn blank_session() -> SessionData {
    let now = Local::now().to_rfc3339();
    SessionData {
        session_id: generate_session_id(),
        created_at: now.clone(),
        updated_at: now,
        main_agent_ordinal: None,
        main_agent_display_name: None,
        messages: Vec::new(),
        attention: Vec::new(),
        token_count: 0,
        context_size: 0,
        context_composition: None,
        session_usage: None,
        compact_boundary_message_count: 0,
        title: default_session_title(),
        title_locked: false,
        interaction_mode: default_interaction_mode(),
        permission_mode: default_session_permission_mode(),
        workspace_root: None,
        workspace_selection: Some(WorkspaceSelection::Unselected),
        project_id: None,
        edit_policy: default_edit_policy(),
        session_goal: None,
        session_goal_timer: None,
        pinned: false,
        archived: false,
        plan_first_armed: false,
        frontier_token_usage: None,
        frontier_cost: None,
        revision: 0,
        // §6.1 — a new session has no accounting, therefore no model stamp.
        model_id: None,
        model_route: None,
        model_context_max: None,
        // §5.3/§12 — a new session starts unbound and is seeded from the
        // defaults when it first resolves, never by copying a live session.
        main_model_binding: None,
        subagent_model_binding: None,
        composer_shared_subagent_override: false,
        soul_reasoning_preference_seeded: false,
        soul_model_fallback: Vec::new(),
        model_explicitly_unbound: false,
        caveman_reasoning_effort: None,
        subagent_reasoning_effort: None,
        run: None,
        execution_hold: None,
        subagent_ordinals: HashMap::new(),
        agent_run_delivery: None,
        inbox: None,
        active_takeover_run_id: None,
        // Every new ordinary session is created with explicit no-isolation
        // defaults (Main OFF / Subagents OFF, unbound).
        workspace_policy: Some(crate::workspace_assignment::new_session_policy_value()),
        workspace_assignment: None,
    }
}

#[cfg(test)]
mod session_goal_clock_storage_tests {
    use super::*;

    #[test]
    fn goal_timer_and_pause_survive_session_json_round_trip() {
        let mut session = blank_session();
        session.session_goal = Some("finish Flint LSP".into());
        session.session_goal_timer = Some(serde_json::json!({
            "elapsedMs": 65123,
            "runningSinceMs": null,
            "paused": true,
        }));
        let encoded = serde_json::to_value(&session).expect("serialize");
        let restored: SessionData = serde_json::from_value(encoded).expect("deserialize");
        assert_eq!(restored.session_goal.as_deref(), Some("finish Flint LSP"));
        assert_eq!(restored.session_goal_timer.unwrap()["elapsedMs"], 65123);
    }
}

/// Create the session that backs a delegated run. Giving a run its own session
/// is what buys the transcript, the composer, and takeover for free: opening it
/// is opening a chat, and typing into it is an ordinary turn.
///
/// The workspace root is inherited from the parent so a run resolves paths
/// against the same project the delegating chat is working in.
///
/// Legacy test fixture: manufactures a pre-P6.5 run without the authority
/// seam. Production must call [`create_run_session_with_authority`].
#[cfg(test)]
pub(crate) fn create_legacy_run_session_fixture(
    paths: &CodeDwellerPaths,
    parent_session_id: &str,
    soul_id: &str,
    objective: &str,
) -> CommandResult<SessionData> {
    create_run_session_with_authority(paths, parent_session_id, soul_id, objective, None)
}

/// P6.5 run creation seam. Production delegation resolves and authorizes the
/// effective target and lease before calling this function. The Option exists
/// only so legacy/internal fixtures can keep constructing pre-P6.5 records for
/// migration coverage while call sites are converted incrementally.
pub(crate) fn create_run_session_with_authority(
    paths: &CodeDwellerPaths,
    parent_session_id: &str,
    soul_id: &str,
    objective: &str,
    mut authority: Option<RunCreationAuthority>,
) -> CommandResult<SessionData> {
    let parent_lock = session_write_lock(parent_session_id)?;
    let _parent_guard = parent_lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock Subagent identity: {error}")))?;
    let parent_path = session_path(paths, parent_session_id)?;
    let mut parent = read_session_file(&parent_path)?;
    if parent.run.is_some() {
        return Err(CommandError::SessionFailed(
            "delegated runs cannot create nested delegated runs".to_string(),
        ));
    }
    let soul_id = soul_id.trim().to_ascii_uppercase();
    let ordinal = parent
        .subagent_ordinals
        .entry(soul_id.clone())
        .and_modify(|ordinal| *ordinal = ordinal.saturating_add(1))
        .or_insert(1)
        .to_owned();
    let display_name = format!("{soul_id} {ordinal}");
    let mut session = blank_session();
    if let Some(binding) = authority.as_mut() {
        let pending = crate::worker_results::PendingArtifactStore::create(
            paths,
            session.session_id(),
        )
        .map_err(|error| {
            CommandError::SessionFailed(format!(
                "create pending artifact store for delegated run: {error}"
            ))
        })?;
        // The reference is generated and persisted by the backend-owned store
        // after the run identity exists. Callers cannot supply or redirect it.
        binding.lease.pending_artifact_ref = pending.reference().to_string();
    }
    // Do not burn a parent ordinal until every pre-child authority resource
    // that can still fail has been created successfully.
    write_session_side_channel(paths, &mut parent)?;
    session.title = display_name.clone();
    // A run never owns a workspace policy: it captures its Main Agent's policy
    // on its assignment, and its pane must not override the parent's choices.
    session.workspace_policy = None;
    session.workspace_root = authority
        .as_ref()
        .map(|binding| Some(binding.target.effective_workspace_root.clone()))
        .unwrap_or_else(|| parent.workspace_root.clone());
    session.project_id = authority
        .as_ref()
        .map(|binding| binding.target.project_id.clone())
        .unwrap_or_else(|| parent.project_id.clone());
    session.edit_policy = parent.edit_policy.clone();
    session.interaction_mode = normalize_interaction_mode(&parent.interaction_mode);
    session.context_size = 0;
    session.token_count = 0;
    session.model_id = parent.model_id.clone();
    session.model_route = parent.model_route.clone();
    session.model_context_max = parent.model_context_max;
    // A run inherits the Main Agent's Subagent binding as its own main binding:
    // prefer the explicit sub-agent choice, but let the ordinary parent model
    // serve as the safe default when the Main Agent never chose a separate Subagent
    // route. Without that fallback a freshly delegated run resolves against
    // an unbound session and fails before its first tool call.
    // A specific worker Soul can supply its own model if the parent has not
    // overridden Sub-agent routing in this session. A manual composer choice
    // for Sub-agent (or Both) is always stronger than a Soul preference.
    let soul_preferences = if parent.subagent_model_binding.is_none()
        && !parent.composer_shared_subagent_override
        && !parent.model_explicitly_unbound
    {
        crate::soul_registry::soul_model_preferences(paths, &soul_id)?
    } else {
        Vec::new()
    };
    let soul_preference = soul_preferences.first().cloned();
    session.soul_model_fallback = if !soul_preferences.is_empty() {
        soul_preferences
    } else if parent.subagent_model_binding.is_none() && !parent.composer_shared_subagent_override {
        // With no separate worker Soul preference, worker model inheritance
        // also inherits the parent's fallback, unless the parent composer
        // explicitly replaced that model.
        parent.soul_model_fallback.clone()
    } else { Vec::new() };
    session.main_model_binding = parent
        .subagent_model_binding
        .clone()
        .or_else(|| soul_preference.as_ref().map(|preference| preference.model_binding.clone()))
        .or_else(|| parent.main_model_binding.clone());
    session.soul_reasoning_preference_seeded = soul_preference.is_some() || parent.soul_reasoning_preference_seeded;
    // REASONING FOLLOWS THE MODEL IT WAS CHOSEN FOR.
    //
    // The binding above already has this rule: an explicit sub-agent model
    // wins, and the Main Agent's own model is the fallback when the user never
    // chose a separate one ("BOTH"/shared). The reasoning level did not follow
    // it, and only ever read `subagent_reasoning_effort`.
    //
    // In BOTH mode there is one shared model row and therefore ONE reasoning
    // control, which writes `caveman_reasoning_effort`; `subagent_reasoning_effort`
    // is never set. So the spawn copied `None`, generation fell through to the
    // global role default, and a shared configuration set to (say) Max spawned
    // workers running Medium — a level the user never chose anywhere.
    //
    // Reading the shared value in that case is not a fallback: in BOTH mode it
    // IS the sub-agent's authoritative user selection, because it is the only
    // selection the UI offers for that shared row.
    let inherited_reasoning = if parent.subagent_model_binding.is_some() {
        parent.subagent_reasoning_effort.clone()
    } else if let Some(preference) = soul_preference {
        Some(preference.reasoning_effort.unwrap_or_default())
    } else {
        parent
            .subagent_reasoning_effort
            .clone()
            .or_else(|| parent.caveman_reasoning_effort.clone())
    };
    session.caveman_reasoning_effort = inherited_reasoning.clone();
    // The run EXECUTES as a subagent (is_subagent=true), so its generation
    // resolves the session-owned reasoning level from the SUBAGENT role field
    // of its own bindings. The caveman field above is the value the worker
    // surface's own composer displays and edits, so both role fields are
    // seeded with the same authoritative inherited choice.
    //
    // Seeded, not owned by the parent: from here the run is an ordinary
    // session. Changing its reasoning later changes this session and nothing
    // else, which is why the worker composer's control is editable.
    session.subagent_reasoning_effort = inherited_reasoning;
    session.run = Some(AgentRun {
        parent_session_id: parent_session_id.to_string(),
        soul_id,
        ordinal,
        display_name,
        objective: objective.to_string(),
        target_binding: authority.as_ref().map(|binding| binding.target.clone()),
        capability_lease: authority.as_ref().map(|binding| binding.lease.clone()),
        capability_transition: None,
        status: RunStatus::WaitingCapacity,
        correction_round: 0,
        review_result_revision: None,
        takeover_result_revision: None,
        active_request_id: None,
        active_assistant_message_id: None,
        last_activity_at: session.created_at.clone(),
        finished_at: None,
    });
    write_session_atomic(paths, &mut session)?;
    Ok(session)
}

/// Move a run through its lifecycle under the session write lock.
///
/// Entering `Correcting` is what a correction round *is*, so the counter moves
/// here rather than through a second call a caller could forget to make.
/// A session with no `run` is an error: a status write that silently landed on
/// an ordinary chat would leave the roster showing a run that never advanced.
/// Stamp the run as live and record the request its messages steer into.
/// Separate from `set_run_status` only because it is the one transition that
/// carries a payload; every other state clears the request id instead.
pub(crate) fn mark_run_working(
    paths: &CodeDwellerPaths,
    session_id: &str,
    request_id: &str,
    assistant_message_id: &str,
) -> CommandResult<()> {
    let session_lock = session_write_lock(session_id)?;
    let _guard = session_lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock run start: {error}")))?;
    let path = session_path(paths, session_id)?;
    let mut session = read_session_file(&path)?;
    let Some(run) = session.run.as_mut() else {
        return Err(CommandError::SessionFailed(format!(
            "not a delegated run: {session_id}"
        )));
    };
    if matches!(
        run.status,
        RunStatus::Completed | RunStatus::Failed | RunStatus::Stopped | RunStatus::TakenOver
    ) {
        return Err(CommandError::SessionFailed(format!(
            "run {session_id} cannot start a worker turn while it is {:?}",
            run.status
        )));
    }
    run.status = RunStatus::Working;
    run.active_request_id = Some(request_id.to_string());
    run.active_assistant_message_id = Some(assistant_message_id.to_string());
    run.last_activity_at = Local::now().to_rfc3339();
    run.finished_at = None;
    // Reserve the assistant's chronological slot BEFORE this request runs.
    // Human B can be persisted while A is working; without this shell B was
    // appended first and A's eventual assistant record landed after it,
    // rewriting the conversation into USER B -> ASSISTANT A. Empty shells are
    // filtered from model history until completion fills them.
    if !session
        .messages
        .iter()
        .any(|message| message.id == assistant_message_id)
    {
        let mut shell = PersistedMessage::agent_turn(assistant_message_id, "assistant", "")
            .with_request_id(Some(request_id.to_string()));
        shell.status = Some("streaming".to_string());
        session.messages.push(shell);
    }
    write_session_side_channel(paths, &mut session)?;
    Ok(())
}

/// Atomically retire one delegated turn that a previous application process
/// left in-flight.
///
/// Restart recovery must not first mark the run Stopped and then separately
/// repair its assistant shell/evidence: another crash between those writes
/// would leave a paused run whose message still claims to be
/// streaming, and the next boot would no longer select it for recovery. This
/// helper commits the lifecycle, shell retirement, and surviving evidence in
/// one session-file transaction.
pub(crate) fn commit_restart_interrupted_run_turn(
    paths: &CodeDwellerPaths,
    session_id: &str,
    expected_request_id: Option<&str>,
    recovered: Option<AbandonedTurnRecord>,
    fallback_message: &str,
    paused_provider_wait: bool,
) -> CommandResult<bool> {
    let tool_timeline = expected_request_id.and_then(|request_id| {
        crate::run_evidence::timeline_for_request(
            paths,
            session_id,
            request_id,
            &format!("run-abandoned:{request_id}"),
        )
    });
    let session_lock = session_write_lock(session_id)?;
    let _guard = session_lock.lock().map_err(|error| {
        CommandError::SessionFailed(format!("lock restart-interrupted run commit: {error}"))
    })?;
    let path = session_path(paths, session_id)?;
    let mut session = read_session_file(&path)?;

    let (request_id, assistant_message_id) = {
        let run = session.run.as_ref().ok_or_else(|| {
            CommandError::SessionFailed(format!("not a delegated run: {session_id}"))
        })?;
        if !matches!(run.status, RunStatus::Working | RunStatus::Correcting) {
            return Ok(false);
        }
        if run.active_request_id.as_deref() != expected_request_id {
            // A live/racing successor changed the request identity after the
            // boot scan. The winner owns this run; never retire its turn.
            return Ok(false);
        }
        (
            run.active_request_id.clone(),
            run.active_assistant_message_id.clone(),
        )
    };

    let mut shell_has_surviving_output = false;
    if let Some(message_id) = assistant_message_id.as_deref() {
        if let Some(message) = session.messages.iter_mut().find(|message| message.id == message_id) {
            shell_has_surviving_output = !message.content.is_empty()
                || message
                    .reasoning_content
                    .as_ref()
                    .is_some_and(|reasoning| !reasoning.is_empty())
                || message
                    .tool_timeline
                    .as_ref()
                    .is_some_and(|timeline| !timeline.items.is_empty());
            // Genuine partial bytes remain verbatim, but nothing in this file
            // may continue to claim the previous process is streaming them.
            message.status = Some("stopped".to_string());
            message.stopped = Some(true);
            if message.request_id.is_none() {
                message.request_id = request_id.clone();
            }
            // Recover terminal receipts before classifying unfinished calls.
            // No process from the previous application can still own this turn.
            reconcile_logged_tool_calls(paths, session_id, std::slice::from_mut(message));
            retire_stopped_tool_rows(std::slice::from_mut(message), &HashSet::new());
            shell_has_surviving_output |= message.tool_timeline.as_ref().is_some_and(|timeline| !timeline.items.is_empty());
        }
    }

    // The notice is host-authored and never enters model-facing history.
    // Append it before any recovered tool record so the handoff summary
    // still prefers the actual recovered execution evidence when available.
    let (notice_prefix, notice_summary) = if paused_provider_wait {
        ("provider-wait-interrupted", "Provider wait interrupted by application restart; worker paused.")
    } else {
        ("run-restart-interrupted", "Application restart interrupted the current turn; worker paused.")
    };
    let notice_id = format!("{notice_prefix}:{}", request_id.as_deref().unwrap_or(session_id));
    if !session.messages.iter().any(|message| message.id == notice_id) {
        session.messages.push(PersistedMessage::host_recovered_record(
            notice_id, notice_summary, fallback_message,
        ));
    }

    if !shell_has_surviving_output {
        if let (Some(request_id), Some(record)) = (request_id.as_deref(), recovered) {
            let message_id = format!("run-abandoned:{request_id}");
            if !session.messages.iter().any(|message| message.id == message_id) {
                let mut message = match record {
                    AbandonedTurnRecord::PartialModelOutput {
                        content,
                        reasoning,
                        native_tool_transcript,
                        note,
                    } => {
                        let mut message = PersistedMessage::agent_turn_partial(
                            message_id,
                            content,
                            reasoning,
                            native_tool_transcript,
                            note,
                        );
                        message.tool_timeline = tool_timeline;
                        message
                    }
                    AbandonedTurnRecord::HostRecoveredEvidence { summary, note } => {
                        let mut message = PersistedMessage::host_recovered_record(
                            message_id,
                            summary,
                            note,
                        );
                        message.tool_timeline = tool_timeline;
                        message
                    }
                };
                message.request_id = Some(request_id.to_string());
                message.status = Some("stopped".to_string());
                message.stopped = Some(true);
                retire_stopped_tool_rows(std::slice::from_mut(&mut message), &HashSet::new());
                quarantine_invalid_message_timelines(std::slice::from_mut(&mut message));
                session.messages.push(message);
            }
        }
    }
    let now = Local::now().to_rfc3339();
    let run = session.run.as_mut().expect("delegated run validated above");
    run.status = RunStatus::Stopped;
    run.active_request_id = None;
    run.active_assistant_message_id = None;
    run.last_activity_at = now.clone();
    run.finished_at = None;
    session.updated_at = now;
    write_session_atomic(paths, &mut session)?;
    Ok(true)
}

/// Runs whose turn lifecycle may have been interrupted by a process death, in
/// one directory pass. Boot reconciliation consumes these before any turn can
/// be started in the fresh process, so every listed run is genuinely orphaned.
///
/// Runs carrying a capability-transition journal are excluded on purpose: the
/// transition reconciler owns those records end to end, and a parallel
/// mutation of the same run would race its authority decisions.
pub(crate) fn interrupted_turn_recovery_candidates(paths: &CodeDwellerPaths) -> Vec<(String, AgentRun)> {
    scan_recent_sessions(paths)
        .into_iter()
        .filter_map(|scanned| {
            let run = scanned.run?;
            Some((scanned.session_id, run))
        })
        .filter(|(_session_id, run)| {
            run.capability_transition.is_none()
                && matches!(
                    run.status,
                    RunStatus::Working | RunStatus::Correcting | RunStatus::WaitingCapacity
                )
        })
        .collect()
}

/// Durable run records considered by cross-file takeover reconciliation before
/// interrupted-turn recovery. A private workspace already frozen as
/// `TakenOver` is the transaction marker; boot must inspect its run/parent
/// session records before deciding that an apparently Working request died.
pub(crate) fn takeover_recovery_candidates(paths: &CodeDwellerPaths) -> Vec<(String, AgentRun)> {
    scan_recent_sessions(paths)
        .into_iter()
        .filter_map(|scanned| scanned.run.map(|run| (scanned.session_id, run)))
        .collect()
}

impl SessionData {
    pub(crate) fn session_id(&self) -> &str {
        &self.session_id
    }

}


/// Append one turn to a session, in any role.
///
/// `append_owned_assistant_message` only writes assistant turns; a run's
/// transcript also carries the objective and every correction, which are user
/// turns in the Subagent's own conversation. Idempotent on message id so a retried
/// delivery cannot double-post.
pub(crate) fn append_run_message(
    paths: &CodeDwellerPaths,
    session_id: &str,
    message: PersistedMessage,
) -> CommandResult<()> {
    append_owned_assistant_message(paths, session_id, message).map(|_| ())
}

/// Test-only: persist a provisional recovery digest in the exact shape the
/// renderer checkpoint lane writes, so handoff/report consumers can be
/// exercised against the real persisted record instead of a stand-in.
#[cfg(test)]
pub(crate) fn append_provisional_recovery_digest_for_test(
    paths: &CodeDwellerPaths,
    session_id: &str,
    message_id: &str,
    digest: &str,
) -> CommandResult<()> {
    let mut message = PersistedMessage::agent_turn(message_id, "assistant", digest);
    message.provisional_content = Some(PersistedProvisionalContent {
        kind: "toolTimelineDigest".to_string(),
        version: 1,
        text: digest.to_string(),
        request_id: None,
    });
    append_run_message(paths, session_id, message)
}

pub(crate) struct RunSessionAccounting {
    pub token_count: u32,
    pub context_size: u32,
    pub model_id: Option<String>,
    pub model_route: Option<String>,
    pub model_context_max: Option<u32>,
    /// The rows that explain `context_size`.
    ///
    /// A run session is written by this path, never by the renderer's
    /// `save_session`, so the breakdown the chat save persists never reached a
    /// delegated run: reopening one after a restart showed its occupancy with
    /// nothing under it. Both are measured in memory per prepared request, so
    /// without storing them here they simply cease to exist when the process
    /// ends.
    pub context_composition: Option<serde_json::Value>,
    pub session_usage: Option<serde_json::Value>,
}

/// Commit one completed Subagent turn only if the request that produced it still
/// owns the run.  Stop/takeover clears that request under the same session
/// lock, so a late inference result cannot resurrect a retired request or append
/// a hidden continuation after the worker was paused or custody changed.
pub(crate) fn complete_run_turn(
    paths: &CodeDwellerPaths,
    session_id: &str,
    request_id: &str,
    review_result_revision: Option<u32>,
    mut message: PersistedMessage,
    accounting: Option<RunSessionAccounting>,
) -> CommandResult<bool> {
    let session_lock = session_write_lock(session_id)?;
    let _session_guard = session_lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock run completion: {error}")))?;
    let path = session_path(paths, session_id)?;
    let mut session = read_session_file(&path)?;
    let Some(run) = session.run.as_mut() else {
        return Err(CommandError::SessionFailed(format!(
            "not a delegated run: {session_id}"
        )));
    };
    if run.active_request_id.as_deref() != Some(request_id) || run.status.is_terminal() {
        return Ok(false);
    }
    if let Some(lease) = run.capability_lease.as_ref() {
        let revision = review_result_revision.ok_or_else(|| {
            CommandError::SessionFailed(format!(
                "run {session_id} cannot enter ready_for_review without an immutable Worker Result"
            ))
        })?;
        let result = crate::worker_results::WorkerResultStore::load(paths, session_id, revision)
            .map_err(|error| {
                CommandError::SessionFailed(format!(
                    "load Worker Result {revision} for run {session_id}: {error}"
                ))
            })?;
        if result.capability_lease_revision != lease.revision {
            return Err(CommandError::SessionFailed(format!(
                "Worker Result {revision} lease revision {} does not match run {session_id} lease revision {}",
                result.capability_lease_revision, lease.revision
            )));
        }
        let target = run.target_binding.as_ref().ok_or_else(|| {
            CommandError::SessionFailed(format!(
                "run {session_id} has a capability lease but no bound target"
            ))
        })?;
        let result_target = &result.target;
        if result_target.effective_workspace_root != target.effective_workspace_root
            || result_target.repository_root != target.repository_root
            || result_target.selected_relative_scope != target.selected_relative_scope
            || result_target.project_id != target.project_id
        {
            return Err(CommandError::SessionFailed(format!(
                "Worker Result {revision} target identity does not match run {session_id}"
            )));
        }
    }
    quarantine_invalid_message_timelines(std::slice::from_mut(&mut message));
    message.request_id = Some(request_id.to_string());
    message.provisional_content = None;
    // E2: the committed run turn carries its rebuilt tool timeline (rows with
    // the executor's file-edit semantics), so a reloaded run pane replays
    // tools and diffs instead of only the final prose.
    message.tool_timeline = crate::run_evidence::timeline_for_request(
        paths,
        session_id,
        request_id,
        &message.id,
    );
    if let Some(index) = session
        .messages
        .iter()
        .position(|existing| existing.id == message.id)
    {
        let existing = &session.messages[index];
        // A registered live run is already checkpointing each render segment
        // independently. Preserve that segment's timeline even when it is
        // intentionally empty; rebuilding every request-wide tool row onto A2
        // would duplicate A1's pre-roll tools after visible injected input.
        if existing.tool_timeline.is_some() {
            message.tool_timeline = existing.tool_timeline.clone();
        }
        // A provisional checkpoint is recovery text, not streamed prose. Only
        // real assistant content outranks the final answer being committed now.
        if !existing.content.is_empty() && !existing.carries_provisional_content() {
            message.content = existing.content.clone();
        }
        if existing.reasoning_content.as_ref().is_some_and(|text| !text.is_empty()) {
            message.reasoning_content = existing.reasoning_content.clone();
        }
        message.created_at = existing.created_at;
        session.messages[index] = message;
    } else {
        session.messages.push(message);
    }
    if let Some(accounting) = accounting {
        session.token_count = accounting.token_count;
        session.context_size = accounting.context_size;
        session.model_id = accounting.model_id;
        session.model_route = accounting.model_route;
        session.model_context_max = accounting.model_context_max;
        // Absent means "not recomputed": a turn that measured neither keeps
        // whatever the run's previous turn stored.
        if accounting.context_composition.is_some() {
            session.context_composition = accounting.context_composition;
        }
        if accounting.session_usage.is_some() {
            session.session_usage = accounting.session_usage;
        }
    }
    run.status = RunStatus::ReadyForReview;
    run.review_result_revision = review_result_revision;
    run.active_request_id = None;
    run.active_assistant_message_id = None;
    run.last_activity_at = Local::now().to_rfc3339();
    run.finished_at = None;
    session.updated_at = run.last_activity_at.clone();
    write_session_atomic(paths, &mut session)?;
    Ok(true)
}

/// Restart-only repair for the narrow crash window where the immutable Worker
/// Result was durably published, but the session-file completion transaction
/// did not yet bind that result to `ReadyForReview`.
///
/// This is deliberately stricter than ordinary result discovery: the result
/// must name the exact interrupted request AND assistant shell, plus the same
/// capability lease and bound target. A newer/different request can therefore
/// never inherit an earlier request's result merely because it shares the same
/// correction round or workspace.
pub(crate) fn commit_restart_published_run_result(
    paths: &CodeDwellerPaths,
    session_id: &str,
    expected_request_id: &str,
    review_result_revision: u32,
) -> CommandResult<bool> {
    let session_lock = session_write_lock(session_id)?;
    let _session_guard = session_lock.lock().map_err(|error| {
        CommandError::SessionFailed(format!(
            "lock restart-published Worker Result commit: {error}"
        ))
    })?;
    let path = session_path(paths, session_id)?;
    let mut session = read_session_file(&path)?;

    let (assistant_message_id, lease_revision, target) = {
        let run = session.run.as_ref().ok_or_else(|| {
            CommandError::SessionFailed(format!("not a delegated run: {session_id}"))
        })?;
        if !matches!(run.status, RunStatus::Working | RunStatus::Correcting)
            || run.active_request_id.as_deref() != Some(expected_request_id)
        {
            return Ok(false);
        }
        let Some(lease) = run.capability_lease.as_ref() else {
            // Legacy runs predate immutable Worker Results and therefore cannot
            // truthfully enter this recovery path.
            return Ok(false);
        };
        let Some(target) = run.target_binding.clone() else {
            return Ok(false);
        };
        (
            run.active_assistant_message_id.clone(),
            lease.revision,
            target,
        )
    };
    let Some(assistant_message_id) = assistant_message_id else {
        return Ok(false);
    };
    let result = crate::worker_results::WorkerResultStore::load(
        paths,
        session_id,
        review_result_revision,
    )
    .map_err(|error| {
        CommandError::SessionFailed(format!(
            "load published Worker Result {review_result_revision} during restart repair for run {session_id}: {error}"
        ))
    })?;
    if result.capability_lease_revision != lease_revision {
        return Ok(false);
    }
    if result.target.effective_workspace_root != target.effective_workspace_root
        || result.target.repository_root != target.repository_root
        || result.target.selected_relative_scope != target.selected_relative_scope
        || result.target.project_id != target.project_id
    {
        return Ok(false);
    }
    let request_evidence = format!("request:{expected_request_id}");
    let assistant_evidence = format!("assistant:{assistant_message_id}");
    if !result
        .evidence_references
        .iter()
        .any(|value| value == &request_evidence)
        || !result
            .evidence_references
            .iter()
            .any(|value| value == &assistant_evidence)
    {
        return Ok(false);
    }

    let tool_timeline = crate::run_evidence::timeline_for_request(
        paths,
        session_id,
        expected_request_id,
        &assistant_message_id,
    );
    if let Some(index) = session
        .messages
        .iter()
        .position(|message| message.id == assistant_message_id)
    {
        let has_checkpointed_model_output = {
            let message = &session.messages[index];
            !message.content.trim().is_empty()
                || message
                    .reasoning_content
                    .as_ref()
                    .is_some_and(|reasoning| !reasoning.trim().is_empty())
                || message.native_tool_transcript.is_some()
        };
        if has_checkpointed_model_output {
            let message = &mut session.messages[index];
            message.request_id = Some(expected_request_id.to_string());
            message.provisional_content = None;
            message.status = None;
            message.stopped = None;
            if message.tool_timeline.is_none() {
                message.tool_timeline = tool_timeline;
            }
            quarantine_invalid_message_timelines(std::slice::from_mut(message));
        } else {
            let mut recovered = PersistedMessage::host_recovered_record(
                assistant_message_id.clone(),
                format!(
                    "Worker Result {review_result_revision} was durably published before the application restarted. The final model summary was not durably available; review the immutable Worker Result and its evidence."
                ),
                "HOST-RECOVERED COMPLETION — synthesized by the host from the durably published Worker Result after restart; not worker-authored prose.",
            );
            recovered.request_id = Some(expected_request_id.to_string());
            recovered.tool_timeline = tool_timeline;
            quarantine_invalid_message_timelines(std::slice::from_mut(&mut recovered));
            session.messages[index] = recovered;
        }
    } else {
        let mut recovered = PersistedMessage::host_recovered_record(
            assistant_message_id.clone(),
            format!(
                "Worker Result {review_result_revision} was durably published before the application restarted. The final model summary was not durably available; review the immutable Worker Result and its evidence."
            ),
            "HOST-RECOVERED COMPLETION — synthesized by the host from the durably published Worker Result after restart; not worker-authored prose.",
        );
        recovered.request_id = Some(expected_request_id.to_string());
        recovered.tool_timeline = tool_timeline;
        quarantine_invalid_message_timelines(std::slice::from_mut(&mut recovered));
        session.messages.push(recovered);
    }

    let now = Local::now().to_rfc3339();
    let run = session.run.as_mut().expect("run verified above");
    // Re-check after result I/O while the same session lock remains held. This
    // is redundant against in-process writers but documents the CAS identity
    // this transaction protects.
    if !matches!(run.status, RunStatus::Working | RunStatus::Correcting)
        || run.active_request_id.as_deref() != Some(expected_request_id)
    {
        return Ok(false);
    }
    run.status = RunStatus::ReadyForReview;
    run.review_result_revision = Some(review_result_revision);
    run.active_request_id = None;
    run.active_assistant_message_id = None;
    run.last_activity_at = now.clone();
    run.finished_at = None;
    session.updated_at = now;
    write_session_atomic(paths, &mut session)?;
    Ok(true)
}

/// Why a run's in-flight turn was abandoned. Stop retires only the current
/// inference turn; takeover permanently retires the run identity. The restart
/// variant is constructed only by boot reconciliation, never derived from a
/// live status: `from_status` deliberately stays silent about `Working` so a
/// still-running request can never be labelled interrupted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AbandonReason {
    TakenOver,
    Stopped,
    InterruptedByRestart,
}

impl AbandonReason {
    pub(crate) fn from_status(status: RunStatus) -> Option<Self> {
        match status {
            RunStatus::TakenOver => Some(Self::TakenOver),
            RunStatus::Stopped => Some(Self::Stopped),
            _ => None,
        }
    }

    pub(crate) fn status(self) -> RunStatus {
        match self {
            Self::TakenOver => RunStatus::TakenOver,
            Self::Stopped => RunStatus::Stopped,
            Self::InterruptedByRestart => RunStatus::Stopped,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::TakenOver => "taken over mid-turn",
            Self::Stopped => "stopped mid-turn",
            Self::InterruptedByRestart => "interrupted by an application restart",
        }
    }
}

#[cfg(test)]
mod session_binding_persistence_tests {
    use super::*;

    fn test_paths(label: &str) -> (tempfile::TempDir, CodeDwellerPaths) {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            root.path().join("data"),
            label.to_string(),
            root.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        (root, paths)
    }

    fn subscription(provider_id: &str, model_id: &str, context_max: u32) -> PersistedModelBinding {
        PersistedModelBinding {
            kind: "subscription".to_string(),
            provider_id: provider_id.to_string(),
            model_id: model_id.to_string(),
            context_max,
        }
    }

    #[test]
    fn a_fresh_session_binding_write_materializes_once_and_survives_reload() {
        let (_root, paths) = test_paths("fresh-bindings");
        let session_id = "sess-fresh-bindings";
        let path = paths.sessions.join(format!("{session_id}.json"));
        assert!(!path.exists());

        let main = subscription("claude-subscription", "claude-opus-5", 1_000_000);
        mutate_session_bindings(&paths, session_id, |session| {
            session.set_model_binding(false, Some(main.clone()));
        })
        .unwrap();
        assert!(path.exists(), "the first visible selection must create durable session state");

        let subagent = subscription("chatgpt", "gpt-5.6-luna", 272_000);
        mutate_session_bindings(&paths, session_id, |session| {
            session.set_model_binding(true, Some(subagent.clone()));
        })
        .unwrap();

        let reloaded = read_session_file(&path).unwrap();
        assert_eq!(reloaded.main_model_binding.as_ref(), Some(&main));
        assert_eq!(reloaded.subagent_model_binding.as_ref(), Some(&subagent));

        let stored = stored_session_bindings(&paths, session_id);
        assert_eq!(stored.main_model.as_ref(), Some(&main));
        assert_eq!(stored.subagent_model.as_ref(), Some(&subagent));

        let run = create_legacy_run_session_fixture(&paths, session_id, "CODING", "verify model inheritance")
            .unwrap();
        assert_eq!(run.main_model_binding.as_ref(), Some(&subagent));
        let parent = read_session_file(&path).unwrap();
        assert_eq!(parent.main_model_binding.as_ref(), Some(&main));
        assert_eq!(parent.subagent_model_binding.as_ref(), Some(&subagent));
    }

    #[test]
    fn a_fresh_subagent_only_selection_and_reasoning_keep_their_roles() {
        let (_root, paths) = test_paths("fresh-subagent-only");
        let session_id = "sess-fresh-subagent-only";
        let subagent = subscription("chatgpt", "gpt-5.6-luna", 272_000);

        mutate_session_bindings(&paths, session_id, |session| {
            session.set_model_binding(true, Some(subagent.clone()));
        })
        .unwrap();
        mutate_session_bindings(&paths, session_id, |session| {
            session.set_reasoning_effort(true, Some("low".to_string()));
        })
        .unwrap();

        let stored = stored_session_bindings(&paths, session_id);
        assert!(stored.main_model.is_none());
        assert_eq!(stored.subagent_model.as_ref(), Some(&subagent));
        assert!(stored.caveman_reasoning_effort.is_none());
        assert_eq!(stored.subagent_reasoning_effort.as_deref(), Some("low"));
    }

    #[test]
    fn an_existing_session_is_mutated_in_place_without_recreation() {
        let (_root, paths) = test_paths("existing-bindings");
        let session_id = "sess-existing-bindings";
        let mut session = blank_session_with_permission_mode("autonomous");
        session.session_id = session_id.to_string();
        session.title = "Keep this title".to_string();
        write_session_atomic(&paths, &mut session).unwrap();
        let before = read_session_file(&session_path(&paths, session_id).unwrap()).unwrap();

        let subagent = subscription("chatgpt", "gpt-5.6-luna", 272_000);
        mutate_session_bindings(&paths, session_id, |session| {
            session.set_model_binding(true, Some(subagent.clone()));
        })
        .unwrap();

        let after = read_session_file(&session_path(&paths, session_id).unwrap()).unwrap();
        assert_eq!(after.session_id, before.session_id);
        assert_eq!(after.created_at, before.created_at);
        assert_eq!(after.title, before.title);
        assert_eq!(after.permission_mode, before.permission_mode);
        assert_eq!(after.revision, before.revision, "binding mutation is a side-channel write");
        assert_eq!(after.subagent_model_binding.as_ref(), Some(&subagent));
    }

    #[test]
    fn an_incognito_binding_never_materializes_a_session_file() {
        let (_root, paths) = test_paths("incognito-binding");
        let session_id = "incognito-1";
        let path = paths.sessions.join(format!("{session_id}.json"));
        let binding = subscription("chatgpt", "gpt-5.6-luna", 272_000);

        mutate_session_bindings(&paths, session_id, |session| {
            session.set_model_binding(false, Some(binding));
            session.set_reasoning_effort(false, Some("medium".to_string()));
        })
        .unwrap();

        assert!(!path.exists(), "incognito model state must remain runtime-only");
    }
}

/// What survived an abandoned run turn. The two variants are deliberately
/// distinct record types (C0 provenance invariant): genuine truncated model
/// output must stay distinguishable from host-synthesized evidence everywhere
/// it can be observed.
pub(crate) enum AbandonedTurnRecord {
    /// Case A: the cancelled inference returned a real partial outcome. The
    /// fields are the run's actual output, persisted verbatim.
    PartialModelOutput {
        content: String,
        reasoning: Option<String>,
        native_tool_transcript: Option<Vec<Value>>,
        note: String,
    },
    /// Case B: the inference died before returning usable model output; only
    /// durable tool evidence survives. Host-synthesized, never attributed to
    /// the worker as authored output.
    HostRecoveredEvidence { summary: String, note: String },
}

/// Persist what survived an abandoned run turn under the run's session lock.
///
/// Appends only when the run is already in the matching abandoned-turn status.
/// This is historical evidence for the retired request: it changes no status,
/// re-registers no capacity, and never re-enables that request.
/// Idempotent on the derived message id, so a late racing commit is a no-op.
pub(crate) fn commit_run_abandoned_turn(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
    request_id: &str,
    reason: AbandonReason,
    record: AbandonedTurnRecord,
) -> CommandResult<bool> {
    // E2: the partial turn's tool timeline (exact recorded rows), stamped by
    // the caller so the abandoned message replays like any committed turn.
    let tool_timeline = crate::run_evidence::timeline_for_request(
        paths,
        run_session_id,
        request_id,
        &format!("run-abandoned:{request_id}"),
    );
    let session_lock = session_write_lock(run_session_id)?;
    let _session_guard = session_lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock run abandoned-turn commit: {error}")))?;
    let path = session_path(paths, run_session_id)?;
    let mut session = read_session_file(&path)?;
    let Some(run) = session.run.as_mut() else {
        return Err(CommandError::SessionFailed(format!(
            "not a delegated run: {run_session_id}"
        )));
    };
    if run.status != reason.status() {
        // The run is not in the matching abandoned-turn status: either it is still live
        // (the ordinary completion path owns the commit) or it ended another
        // way. Nothing to recover here.
        return Ok(false);
    }
    // Ordinary Stop already has its exact live message. Fallback must never
    // replace it or append a synthetic bubble just because inference ended.
    if let Some(existing) = session.messages.iter_mut().find(|message|
        message.id == format!("run-turn:{request_id}") &&
        (!message.content.is_empty() || message.reasoning_content.as_ref().is_some_and(|text| !text.is_empty())
            || message.tool_timeline.as_ref().is_some_and(|timeline| !timeline.items.is_empty()))) {
        existing.status = Some("stopped".to_string());
        existing.stopped = Some(true);
        existing.request_id = Some(request_id.to_string());
        reconcile_logged_tool_calls(paths, run_session_id, std::slice::from_mut(existing));
        retire_stopped_tool_rows(std::slice::from_mut(existing), &HashSet::new());
        write_session_atomic(paths, &mut session)?;
        return Ok(true);
    }
    let message_id = format!("run-abandoned:{request_id}");
    if session.messages.iter().any(|existing| existing.id == message_id) {
        return Ok(false);
    }
    let mut message = match record {
        AbandonedTurnRecord::PartialModelOutput { content, reasoning, native_tool_transcript, note } => {
            let mut message = PersistedMessage::agent_turn_partial(message_id.clone(), content, reasoning, native_tool_transcript, note);
            message.tool_timeline = tool_timeline;
            message
        }
        AbandonedTurnRecord::HostRecoveredEvidence { summary, note } => {
            let mut message = PersistedMessage::host_recovered_record(message_id.clone(), summary, note);
            message.tool_timeline = tool_timeline;
            message
        }
    };
    message.request_id = Some(request_id.to_string());
    message.status = Some("stopped".to_string());
    message.stopped = Some(true);
    retire_stopped_tool_rows(std::slice::from_mut(&mut message), &HashSet::new());
    quarantine_invalid_message_timelines(std::slice::from_mut(&mut message));
    session.messages.push(message);
    session.updated_at = Local::now().to_rfc3339();
    write_session_atomic(paths, &mut session)?;
    Ok(true)
}

/// Host-recovered evidence records for one run, in transcript order. Used by
/// `read_agent` and handoffs so recovered evidence surfaces WITH its
/// provenance instead of masquerading as worker output.
pub(crate) fn run_host_recovered_records(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
) -> CommandResult<Vec<Value>> {
    let session = read_session_file(&session_path(paths, run_session_id)?)?;
    Ok(session
        .messages
        .iter()
        .filter(|message| message.record_kind.as_deref() == Some(HOST_RECOVERED_RECORD_KIND))
        .map(|message| {
            json!({
                "messageId": message.id,
                "summary": message.content,
                "note": message.record_note,
                "createdAt": message.created_at,
                "provenance": "host_recovered_evidence",
            })
        })
        .collect())
}

/// The most recent host-recovered evidence summary, composed with its provenance
/// note. Used as the takeover/stop handoff fallback when no model-authored
/// summary exists.
///
/// A recovery digest (see `carries_provisional_content`) is display text for a
/// checkpointed turn, never an answer: it is excluded here exactly as it is
/// excluded from `run_last_assistant_message` and model-facing history, so a
/// handoff can never present host display prose as the worker's answer.
pub(crate) fn run_last_recovered_summary(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
) -> CommandResult<Option<String>> {
    let session = read_session_file(&session_path(paths, run_session_id)?)?;
    Ok(session
        .messages
        .iter()
        .rev()
        .find(|message| {
            message.record_kind.as_deref() == Some(HOST_RECOVERED_RECORD_KIND)
                && !message.carries_provisional_content()
        })
        .map(|message| {
            let note = message.record_note.as_deref().unwrap_or("Host-recovered evidence");
            format!("[{note}]\n{summary}", summary = message.content)
        }))
}

/// Persist one Subagent completion into its Main Agent's durable outbox. The report
/// and the pending marker share one session lock, so a crash cannot leave a
/// visible report with no retry signal (or a retry signal with no report).
/// Stores a report's exact-diff evidence beside the report itself.
///
/// Kept separate from the visible timeline on purpose: the evidence is durable
/// and retrievable, but it is not a conversational turn.
pub(crate) fn store_run_report_evidence(
    paths: &CodeDwellerPaths,
    parent_session_id: &str,
    report_id: &str,
    artifact: serde_json::Value,
) -> CommandResult<()> {
    let session_lock = session_write_lock(parent_session_id)?;
    let _session_guard = session_lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock run evidence: {error}")))?;
    let path = session_path(paths, parent_session_id)?;
    let mut session = read_session_file(&path)?;
    let delivery = session.agent_run_delivery.get_or_insert_with(Default::default);
    delivery.report_evidence.insert(report_id.to_string(), artifact);
    write_session_side_channel(paths, &mut session)?;
    Ok(())
}

/// Reads back a report's stored evidence artifact.
pub(crate) fn run_report_evidence(
    paths: &CodeDwellerPaths,
    parent_session_id: &str,
    report_id: &str,
) -> CommandResult<Option<serde_json::Value>> {
    let session = read_session_file(&session_path(paths, parent_session_id)?)?;
    Ok(session
        .agent_run_delivery
        .as_ref()
        .and_then(|delivery| delivery.report_evidence.get(report_id).cloned()))
}

/// Read the outbox ledger once per parent during boot recovery. The presence
/// of a pending or delivered id means that run's report has already been
/// materialized; recomputing its historical file diffs would be wasted work.
pub(crate) fn known_run_report_ids(
    paths: &CodeDwellerPaths,
    parent_session_id: &str,
) -> CommandResult<HashSet<String>> {
    let session = read_session_file(&session_path(paths, parent_session_id)?)?;
    let Some(delivery) = session.agent_run_delivery else {
        return Ok(HashSet::new());
    };
    Ok(delivery
        .pending_report_ids
        .into_iter()
        .chain(delivery.delivered_report_ids)
        .collect())
}

pub(crate) fn append_run_report(
    paths: &CodeDwellerPaths,
    parent_session_id: &str,
    report_id: &str,
    report_text: &str,
) -> CommandResult<bool> {
    let session_lock = session_write_lock(parent_session_id)?;
    let _session_guard = session_lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock run report: {error}")))?;
    let path = session_path(paths, parent_session_id)?;
    let mut session = read_session_file(&path)?;
    let delivery = session.agent_run_delivery.get_or_insert_with(Default::default);
    if delivery
        .delivered_report_ids
        .iter()
        .any(|existing| existing == report_id)
    {
        return Ok(false);
    }
    if delivery
        .pending_report_ids
        .iter()
        .any(|existing| existing == report_id)
    {
        return Ok(false);
    }
    delivery.pending_report_ids.push(report_id.to_string());
    delivery.pending_payloads.insert(report_id.to_string(), report_text.to_string());
    write_session_side_channel(paths, &mut session)?;
    Ok(true)
}

/// Return the parent reports that still need one delivery attempt, in the
/// order in which they were recorded. The report payload comes from the durable
/// delivery ledger rather than polluting ordinary visible chat messages.
pub(crate) fn pending_run_reports(
    paths: &CodeDwellerPaths,
    parent_session_id: &str,
) -> CommandResult<Vec<(String, String)>> {
    let session = read_session_file(&session_path(paths, parent_session_id)?)?;
    let Some(delivery) = session.agent_run_delivery.as_ref() else {
        return Ok(Vec::new());
    };
    Ok(delivery
        .pending_report_ids
        .iter()
        .filter_map(|report_id| {
            delivery
                .pending_payloads
                .get(report_id)
                .cloned()
                .or_else(|| {
                    session
                        .messages
                        .iter()
                        .find(|message| message.id == *report_id)
                        .map(|message| message.content.clone())
                })
                .map(|content| (report_id.clone(), content))
        })
        .collect())
}

/// Return the report IDs marked as review-blocked for this parent session.
pub(crate) fn review_blocked_run_report_ids(
    paths: &CodeDwellerPaths,
    parent_session_id: &str,
) -> CommandResult<Vec<String>> {
    let session = read_session_file(&session_path(paths, parent_session_id)?)?;
    Ok(session
        .agent_run_delivery
        .map(|delivery| delivery.review_blocked_report_ids)
        .unwrap_or_default())
}

/// Atomically acknowledge reports after the parent accepted a live workflow
/// injection or after a background wake message was committed.
pub(crate) fn acknowledge_run_reports(
    paths: &CodeDwellerPaths,
    parent_session_id: &str,
    report_ids: &[String],
) -> CommandResult<()> {
    if report_ids.is_empty() {
        return Ok(());
    }
    let session_lock = session_write_lock(parent_session_id)?;
    let _session_guard = session_lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock run delivery: {error}")))?;
    let path = session_path(paths, parent_session_id)?;
    let mut session = read_session_file(&path)?;
    let Some(delivery) = session.agent_run_delivery.as_mut() else {
        return Ok(());
    };
    retire_reports_in_ledger(delivery, report_ids);
    write_session_side_channel(paths, &mut session)
}

/// Move reports from pending to delivered inside an already-held ledger.
///
/// Factored out so the inbox's consume transaction can retire reports in the
/// SAME session write that retires the inbox item carrying them, rather than
/// in a second write a crash could land between.
pub(crate) fn retire_reports_in_ledger(
    delivery: &mut AgentRunDelivery,
    report_ids: &[String],
) {
    delivery
        .pending_report_ids
        .retain(|pending| !report_ids.iter().any(|report_id| report_id == pending));
    delivery
        .review_blocked_report_ids
        .retain(|blocked| !report_ids.iter().any(|report_id| report_id == blocked));
    for report_id in report_ids {
        delivery.pending_payloads.remove(report_id);
        if !delivery
            .delivered_report_ids
            .iter()
            .any(|delivered| delivered == report_id)
        {
            delivery.delivered_report_ids.push(report_id.clone());
        }
    }
    // Keep the session record bounded while retaining enough history to make
    // repeated completion/retry calls idempotent across normal app lifetimes.
    const MAX_DELIVERED_REPORTS: usize = 512;
    if delivery.delivered_report_ids.len() > MAX_DELIVERED_REPORTS {
        let drop_count = delivery.delivered_report_ids.len() - MAX_DELIVERED_REPORTS;
        delivery.delivered_report_ids.drain(..drop_count);
    }
}

pub(crate) fn clear_reports_review_blocked(
    paths: &CodeDwellerPaths,
    parent_session_id: &str,
) -> CommandResult<()> {
    let session_lock = session_write_lock(parent_session_id)?;
    let _session_guard = session_lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock run delivery: {error}")))?;
    let path = session_path(paths, parent_session_id)?;
    let mut session = read_session_file(&path)?;
    let Some(delivery) = session.agent_run_delivery.as_mut() else {
        return Ok(());
    };
    delivery.review_blocked_report_ids.clear();
    write_session_side_channel(paths, &mut session)
}

/// Read a session's unread-input ledger. A session with no inbox yet reads as
/// empty rather than as an error — most sessions never park anything.
pub(crate) fn read_session_inbox(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<crate::session_inbox::SessionInbox> {
    let path = session_path(paths, session_id)?;
    if !path.is_file() {
        return Ok(crate::session_inbox::SessionInbox::default());
    }
    let session = read_session_file(&path)?;
    Ok(session.inbox.unwrap_or_default())
}

/// Read-modify-write a session's inbox under the session write lock.
///
/// Every inbox transition goes through here, so leasing, consuming and
/// releasing are each atomic against `save_session`, against each other, and
/// against every backend append. `mutator` runs while the lock is held and its
/// return value is handed back to the caller once the write has committed —
/// so a caller can never act on a decision that failed to reach disk.
pub(crate) fn mutate_session_inbox<T>(
    paths: &CodeDwellerPaths,
    session_id: &str,
    mutator: impl FnOnce(&mut crate::session_inbox::SessionInbox) -> CommandResult<T>,
) -> CommandResult<T> {
    let session_lock = session_write_lock(session_id)?;
    let _session_guard = session_lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock session inbox: {error}")))?;
    let path = session_path(paths, session_id)?;
    let mut session = read_session_file(&path)?;
    let mut inbox = session.inbox.take().unwrap_or_default();
    let before = inbox.clone();
    let outcome = mutator(&mut inbox)?;
    if inbox == before {
        // Nothing changed — a duplicate enqueue, a lease that claimed nothing,
        // a release with nothing to release. Skip the write so a read-shaped
        // call does not advance the revision and invalidate a renderer's copy
        // for no reason.
        session.inbox = Some(before);
        return Ok(outcome);
    }
    session.inbox = Some(inbox);
    // Side-channel: the inbox is not the transcript. Bumping here would make
    // the renderer stale from a lease it cannot see, turning every turn that
    // consumes queued input into a save conflict.
    write_session_side_channel(paths, &mut session)?;
    Ok(outcome)
}

/// Read-modify-write a session's inbox AND its report ledger under one lock,
/// committing both in a single session write.
///
/// Consuming an inbox item and retiring the reports it delivered are one
/// decision, so they have to be one write. Doing them as two — which is how
/// this started out, under a comment claiming otherwise — leaves a crash
/// window where the item is retired but its reports are still pending, and
/// the item's dedupe key is already banked, so the retry is rejected as a
/// duplicate with nothing left to consume: a silent non-delivery.
pub(crate) fn mutate_session_inbox_and_delivery<T>(
    paths: &CodeDwellerPaths,
    session_id: &str,
    mutator: impl FnOnce(
        &mut crate::session_inbox::SessionInbox,
        &mut AgentRunDelivery,
    ) -> CommandResult<T>,
) -> CommandResult<T> {
    let session_lock = session_write_lock(session_id)?;
    let _session_guard = session_lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock session inbox: {error}")))?;
    let path = session_path(paths, session_id)?;
    let mut session = read_session_file(&path)?;
    let mut inbox = session.inbox.take().unwrap_or_default();
    let mut delivery = session.agent_run_delivery.take().unwrap_or_default();
    let inbox_before = inbox.clone();
    let delivery_before = delivery.clone();
    let outcome = mutator(&mut inbox, &mut delivery)?;
    let unchanged = inbox == inbox_before && delivery == delivery_before;
    session.inbox = Some(inbox);
    session.agent_run_delivery = Some(delivery);
    if unchanged {
        return Ok(outcome);
    }
    // Side-channel state: no message changed, so the message revision must not
    // move. See `write_session_side_channel`.
    write_session_side_channel(paths, &mut session)?;
    Ok(outcome)
}

/// Park a human message: append its transcript bubble AND its unread inbox
/// item in one session write, returning the enqueue outcome and the new
/// revision.
///
/// Both halves or neither. A crash between two separate writes would leave
/// either a bubble no turn will read or durable text with no bubble — and the
/// renderer needs the resulting revision back, because this write is its own
/// action making its in-memory copy stale.
pub(crate) fn commit_queued_human_input(
    paths: &CodeDwellerPaths,
    session_id: &str,
    item: crate::session_inbox::InboxItem,
    message_id: &str,
    content: &str,
    model_content: Option<&str>,
    attachments: Option<serde_json::Value>,
    expected_revision: Option<u64>,
) -> CommandResult<(
    crate::session_inbox::EnqueueOutcome,
    u64,
    bool,
    Vec<PersistedMessage>,
)> {
    let session_lock = session_write_lock(session_id)?;
    let _session_guard = session_lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock queued input: {error}")))?;
    let path = session_path(paths, session_id)?;
    let mut session = read_session_file(&path)?;
    // Was the caller current BEFORE this write? If not, it must not be allowed
    // to adopt the revision this write produces without also adopting the
    // messages that revision represents.
    let was_current = expected_revision == Some(session.revision);

    let mut inbox = session.inbox.take().unwrap_or_default();
    let outcome = crate::session_inbox::enqueue_into(&mut inbox, item);
    session.inbox = Some(inbox);

    // Idempotent on message id, exactly like every other append path, so a
    // retried queue cannot double-post the user's words.
    if !session
        .messages
        .iter()
        .any(|existing| existing.id == message_id)
    {
        let mut message = PersistedMessage::user_turn(message_id.to_string(), content.to_string());
        message.model_content = model_content.map(str::to_string);
        message.attachments = attachments;
        session.messages.push(message);
    }
    session.updated_at = Local::now().to_rfc3339();
    // Message-affecting: the transcript grew, so the revision must move.
    write_session_atomic(paths, &mut session)?;
    Ok((
        outcome,
        session.revision,
        was_current,
        session.messages.clone(),
    ))
}

/// Edit or remove a Human message which is still Pending in the durable inbox.
/// The inbox and transcript change under the SAME session write lock. Once a
/// request has leased the item, its payload may already contain a snapshot;
/// mutations must fail instead of pretending to retract delivered input.
pub(crate) fn mutate_pending_human_input(
    paths: &CodeDwellerPaths,
    session_id: &str,
    item_id: &str,
    message_id: &str,
    expected_content: &str,
    content: Option<&str>,
    model_content: Option<&str>,
) -> CommandResult<(u64, Vec<PersistedMessage>)> {
    let session_lock = session_write_lock(session_id)?;
    let _guard = session_lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock queued input edit: {error}")))?;
    let path = session_path(paths, session_id)?;
    let mut session = read_session_file(&path)?;
    let delegated = session.run.as_ref().is_some_and(|run| !run.status.is_terminal());
    let inbox = session.inbox.as_mut().ok_or_else(|| {
        CommandError::InvalidInput("The queued message is no longer pending.".to_string())
    })?;
    let item = inbox.items.iter().find(|item| item.item_id == item_id).ok_or_else(|| {
        CommandError::InvalidInput("The queued message is no longer available.".to_string())
    })?;
    // Explicit operator retraction of a visible worker guidance message is
    // allowed. Its author cannot be rewritten: edits return the text to the
    // Human composer and a subsequent send creates a new Human message.
    let retractable_guidance = delegated
        && item.kind == crate::session_inbox::InputKind::Agent
        && item.report_ids.is_empty()
        && content.is_none();
    if (item.kind != crate::session_inbox::InputKind::Human && !retractable_guidance)
        || item.message_id.as_deref() != Some(message_id)
        || item.recipient.session_id != session_id
    {
        return Err(CommandError::InvalidInput("Queued message identity mismatch.".to_string()));
    }
    if !matches!(item.state, crate::session_inbox::InputState::Pending) {
        return Err(CommandError::InvalidInput(
            "This message is already being delivered; it can no longer be edited or removed."
                .to_string(),
        ));
    }
    if item.priority == crate::session_inbox::InputPriority::AgentInterrupt
        || item.paused_resume.is_some()
    {
        return Err(CommandError::InvalidInput(
            "This message already authorizes a worker interrupt or resume; wait for delivery before changing it.".to_string(),
        ));
    }
    if item.content != expected_content {
        return Err(CommandError::InvalidInput(
            "The queued message changed. Refresh it before editing again.".to_string(),
        ));
    }
    let message_index = session.messages.iter().position(|message| {
        message.id == message_id && message.role == "user"
    }).ok_or_else(|| CommandError::SessionFailed(
        "Queued Human input has no matching transcript message.".to_string(),
    ))?;
    if let Some(content) = content {
        let trimmed = content.trim();
        if trimmed.is_empty() {
            return Err(CommandError::InvalidInput("Queued message cannot be empty.".to_string()));
        }
        let item = inbox.items.iter_mut().find(|item| item.item_id == item_id).unwrap();
        item.content = trimmed.to_string();
        item.model_content = model_content.map(str::to_string);
        let message = &mut session.messages[message_index];
        message.content = trimmed.to_string();
        message.model_content = model_content.map(str::to_string);
    } else {
        inbox.retire(item_id);
        if !inbox.deleted_queued_message_ids.iter().any(|id| id == message_id) {
            inbox.deleted_queued_message_ids.push(message_id.to_string());
            if inbox.deleted_queued_message_ids.len() > 512 {
                inbox.deleted_queued_message_ids.remove(0);
            }
        }
        session.messages.remove(message_index);
    }
    session.updated_at = Local::now().to_rfc3339();
    write_session_atomic(paths, &mut session)?;
    Ok((session.revision, session.messages))
}

/// Stage an existing operator-selected worker message, without creating a
/// duplicate transcript entry or changing its sender. The worker's current
/// request cannot lease a staged interrupt. The ordinary paused-resume
/// transaction releases it only after the retiring request has drained.
pub(crate) fn stage_queued_worker_interrupt(
    paths: &CodeDwellerPaths,
    session_id: &str,
    item_id: &str,
) -> CommandResult<Option<(String, RunStatus, bool)>> {
    use crate::session_inbox::{InputKind, InputPriority, InputState, PausedResumeAuthorization};
    let session_lock = session_write_lock(session_id)?;
    let _guard = session_lock.lock().map_err(|error|
        CommandError::SessionFailed(format!("lock queued worker interrupt: {error}")))?;
    let mut session = read_session_file(&session_path(paths, session_id)?)?;
    let run = session.run.as_ref().ok_or_else(||
        CommandError::InvalidInput("Queued worker interrupt requires a delegated run.".into()))?;
    if run.status.is_terminal() || run.capability_transition.as_ref().is_some_and(|t| t.state.is_pending()) {
        return Err(CommandError::SubAgentFailed("This worker cannot be interrupted or resumed in its current state.".into()));
    }
    if session.execution_hold.as_ref().is_some_and(|hold| hold.kind != SessionExecutionHoldKind::UserStopped) {
        return Err(CommandError::SubAgentFailed("Worker has a terminal provider hold. Resolve the provider failure before resuming.".into()));
    }
    let status = run.status;
    let Some(item) = session.inbox.as_mut().and_then(|inbox|
        inbox.items.iter_mut().find(|item| item.item_id == item_id && item.state.is_unread())) else {
        return Ok(None);
    };
    let message_id = item.message_id.clone().ok_or_else(||
        CommandError::InvalidInput("Only visible queued messages can interrupt a worker.".into()))?;
    if !matches!(item.kind, InputKind::Human | InputKind::Agent)
        || !item.report_ids.is_empty()
        || item.recipient.session_id != session_id
        || !session.messages.iter().any(|message| message.id == message_id && message.role == "user")
    {
        return Err(CommandError::InvalidInput("This queued input is not an interruptible worker message.".into()));
    }
    if !matches!(item.state, InputState::Pending) {
        return Err(CommandError::InvalidInput("This message is already being delivered; wait for that request to retire.".into()));
    }
    let already_staged = item.priority == InputPriority::AgentInterrupt && item.paused_resume.is_some();
    item.priority = InputPriority::AgentInterrupt;
    if item.paused_resume.is_none() {
        item.paused_resume = Some(PausedResumeAuthorization { correction: false });
    }
    // The explicit operator click may clear an explicit Stop, but never a
    // provider hold or a pending capability transition.
    session.execution_hold = None;
    write_session_side_channel(paths, &mut session)?;
    Ok(Some((message_id, status, already_staged)))
}

/// Commit one delegated-run input as one durable unit: the transcript turn and
/// its inbox obligation either land together or neither does. Both halves are
/// idempotent on the caller-owned message identity.
pub(crate) fn commit_run_input(
    paths: &CodeDwellerPaths,
    session_id: &str,
    item: crate::session_inbox::InboxItem,
    message: PersistedMessage,
) -> CommandResult<crate::session_inbox::EnqueueOutcome> {
    let session_lock = session_write_lock(session_id)?;
    let _session_guard = session_lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock run input: {error}")))?;
    let path = session_path(paths, session_id)?;
    let mut session = read_session_file(&path)?;
    // Second admission fence beneath the same lock used by terminal failures
    // and /stop. A sender that checked before the hold was written must not
    // enqueue a fresh Pending item after the undeliverable sweep completed.
    if let Some(hold) = session.execution_hold.as_ref() {
        return Err(CommandError::SubAgentFailed(format!(
            "undeliverable: this worker cannot accept input: {}", hold.reason,
        )));
    }
    if session.run.as_ref().is_some_and(|run| run.status.is_terminal()) {
        return Err(CommandError::SubAgentFailed(
            "undeliverable: this worker has already finished".to_string(),
        ));
    }
    let already_has_message = session
        .messages
        .iter()
        .any(|existing| existing.id == message.id);
    let mut inbox = session.inbox.take().unwrap_or_default();
    let outcome = crate::session_inbox::enqueue_into(&mut inbox, item);
    session.inbox = Some(inbox);
    if !already_has_message {
        session.messages.push(message);
    }
    if already_has_message
        && matches!(outcome, crate::session_inbox::EnqueueOutcome::Duplicate(_))
    {
        return Ok(outcome);
    }
    session.updated_at = Local::now().to_rfc3339();
    write_session_atomic(paths, &mut session)?;
    Ok(outcome)
}

/// Commit a parent wake response and its acknowledgements under one lock.
pub(crate) fn commit_run_delivery(
    paths: &CodeDwellerPaths,
    parent_session_id: &str,
    report_ids: &[String],
) -> CommandResult<()> {
    acknowledge_run_reports(paths, parent_session_id, report_ids)
}

/// Validate whether a parent session's delegated obligations are resolved.
/// Returns Ok(()) only when every delegated obligation is resolved by acceptance
/// or takeover. Paused, failed, waiting, working, correcting, and review-ready
/// runs all keep the parent task unresolved.
pub(crate) fn ensure_parent_delegated_runs_terminal(
    paths: &CodeDwellerPaths,
    parent_session_id: &str,
) -> CommandResult<()> {
    let runs = agent_runs_for_parent(paths, parent_session_id)?;
    for (run_id, run) in runs {
        match run.status {
            RunStatus::WaitingCapacity
            | RunStatus::WaitingForParent
            | RunStatus::Working
            | RunStatus::Correcting
            | RunStatus::ReadyForReview
            | RunStatus::Stopped => {
                return Err(CommandError::SubAgentFailed(format!(
                    "Parent task obligation unresolved: delegated run '{}' ({}) is {:?}. Resume and accept, or take over delegated work before completing the parent task.",
                    run.display_name, run_id, run.status
                )));
            }
            RunStatus::Failed => {
                return Err(CommandError::SubAgentFailed(format!(
                    "Parent task obligation failed: delegated run '{}' ({}) failed. Take over the retained work, or explicitly delete it, before completing the parent task.",
                    run.display_name, run_id
                )));
            }
            RunStatus::Completed | RunStatus::TakenOver => {}
        }
    }
    Ok(())
}

/// A run's own messages as model-facing history.
///
/// The run's conversation *is* its context: corrections are user turns already
/// sitting in it, so a corrected run resumes from everything it knows without
/// any replay machinery rebuilding a parallel history.
pub(crate) fn run_model_messages(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<Vec<serde_json::Value>> {
    let session = read_session_file(&session_path(paths, session_id)?)?;
    Ok(model_messages_for_session(&session, Some(paths)))
}

/// Recover display metadata for legacy background jobs from the exact owning
/// session's saved tool timeline. Cache by file version so the jobs panel's
/// two-second polling loop does not repeatedly deserialize unchanged history.
pub(crate) fn background_task_presentations(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> Option<std::sync::Arc<std::collections::HashMap<(String, String), crate::background_commands::BackgroundTaskPresentation>>> {
    use crate::background_commands::BackgroundTaskPresentation;
    use crate::tool_timeline::ToolTimelineItem;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock};
    type Presentations = HashMap<(String, String), BackgroundTaskPresentation>;
    type CacheEntry = (PathBuf, std::time::SystemTime, u64, Arc<Presentations>);
    static CACHE: OnceLock<Mutex<Vec<CacheEntry>>> = OnceLock::new();
    let path = session_path(paths, session_id).ok()?;
    let metadata = std::fs::metadata(&path).ok()?;
    let modified = metadata.modified().ok()?;
    let len = metadata.len();
    let cache = CACHE.get_or_init(|| Mutex::new(Vec::new()));
    if let Ok(cache) = cache.lock() {
        if let Some((_, _, _, entries)) = cache.iter().find(|(p, m, l, _)| p == &path && *m == modified && *l == len) {
            return Some(Arc::clone(entries));
        }
    }
    let session = read_session_file(&path).ok()?;
    let mut headings = HashMap::<String, String>::new();
    let mut entries = Presentations::new();
    for message in &session.messages {
        let Some(timeline) = &message.tool_timeline else { continue; };
        for item in &timeline.items {
            let ToolTimelineItem::ToolGroup { tools, .. } = item else { continue; };
            for tool in tools {
                let Some(request) = tool.correlation.request_id.as_ref()
                    .or(timeline.host.request_id.as_ref()).or(message.request_id.as_ref()) else { continue; };
                let mut presentation = BackgroundTaskPresentation::from_target(
                    tool.target.activity_title.as_deref(), tool.target.agent_intent.as_deref(),
                );
                if let Some(title) = &presentation.activity_title {
                    headings.insert(request.clone(), title.clone());
                } else {
                    presentation.activity_title = headings.get(request).cloned();
                }
                if tool.tool_name == "run_command" {
                    entries.insert((request.clone(), tool.tool_call_id.clone()), presentation);
                }
            }
        }
    }
    let entries = Arc::new(entries);
    if let Ok(mut cache) = cache.lock() {
        cache.retain(|(p, _, _, _)| p != &path);
        if cache.len() >= 8 { cache.remove(0); }
        cache.push((path, modified, len, Arc::clone(&entries)));
    }
    Some(entries)
}

/// Snapshot the durable transcript boundary that exists before a Subagent
/// successor decides which unread Human turn (if any) it will claim. A Human
/// message appended after this snapshot must belong to a later conversation
/// turn, never leak into the request currently being prepared.
pub(crate) fn session_last_message_id(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<Option<String>> {
    let session = read_session_file(&session_path(paths, session_id)?)?;
    Ok(session.messages.last().map(|message| message.id.clone()))
}

/// Build a run's model history through one exact persisted message and return
/// the ids represented by that snapshot. The id set lets inbox leasing mark
/// Agent/Workflow items that are already present in the initial payload, so
/// active delivery and idle/history delivery never double-inject the same
/// semantic message.
#[cfg(test)]
pub(crate) fn run_model_messages_through(
    paths: &CodeDwellerPaths,
    session_id: &str,
    through_message_id: Option<&str>,
) -> CommandResult<(Vec<serde_json::Value>, std::collections::HashSet<String>)> {
    run_model_messages_through_with_policy(paths, session_id, through_message_id, true)
}

/// Replay stored tool payloads only when the same continuity checkbox that
/// governs capture is on. Existing persisted records stay intact, but turning
/// the preference off removes their verbatim payload from the next model turn.
pub(crate) fn run_model_messages_through_with_policy(
    paths: &CodeDwellerPaths,
    session_id: &str,
    through_message_id: Option<&str>,
    keep_full_tool_transcript: bool,
) -> CommandResult<(Vec<serde_json::Value>, std::collections::HashSet<String>)> {
    let mut session = read_session_file(&session_path(paths, session_id)?)?;
    if let Some(message_id) = through_message_id {
        let Some(index) = session
            .messages
            .iter()
            .position(|message| message.id == message_id)
        else {
            return Err(CommandError::SessionFailed(format!(
                "run transcript boundary message is missing: {message_id}"
            )));
        };
        session.messages.truncate(index + 1);
    } else {
        session.messages.clear();
    }
    // Parent-owned interrupts are persisted before cancelling a live worker,
    // but belong to its successor turn. A request still assembling its first
    // prompt must not accidentally read that new instruction from history.
    let staged_interrupt_ids: std::collections::HashSet<String> =
        read_session_inbox(paths, session_id)?
            .items
            .into_iter()
            .filter(|item| {
                item.priority == crate::session_inbox::InputPriority::AgentInterrupt
                    && item.state.is_unread()
            })
            .filter_map(|item| item.message_id)
            .collect();
    if !staged_interrupt_ids.is_empty() {
        session.messages.retain(|message| !staged_interrupt_ids.contains(&message.id));
    }
    let message_ids = session
        .messages
        .iter()
        .map(|message| message.id.clone())
        .collect();
    Ok((model_messages_for_session_with_policy(
        &session, Some(paths), keep_full_tool_transcript,
    ), message_ids))
}

/// The same model-facing projection is used by the Subagent and by an idle
/// parent's wake turn.  It preserves the exact provider-native tool pairs when
/// the Subagent recorded them, instead of reducing a turn to activity prose.
pub(crate) fn session_model_messages(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<Vec<serde_json::Value>> {
    let session = read_session_file(&session_path(paths, session_id)?)?;
    Ok(model_messages_for_session(&session, Some(paths)))
}

/// A ranked Pulse's provider attempts are one logical tick. The first
/// provider send already made the scheduled user prompt durable; later model
/// routes must not silently append that identical prompt again. Read history
/// and prompt identity from ONE session snapshot so the retry sees precisely
/// the same model-facing boundary the durable message occupies.
pub(crate) fn pulse_attempt_model_messages(
    paths: &CodeDwellerPaths,
    session_id: &str,
    pulse_execution_id: &str,
    payload: &str,
) -> CommandResult<Vec<Value>> {
    let session = read_session_file(&session_path(paths, session_id)?)?;
    let staged_id = format!("automation-user:{pulse_execution_id}");
    let existing = session.messages.iter().find(|message| message.id == staged_id);
    if existing.is_some_and(|message| message.role != "user" || message.content != payload) {
        return Err(CommandError::SessionFailed(
            "Pulse scheduled prompt identity already exists with different content or role".to_string(),
        ));
    }
    let mut model_messages = model_messages_for_session(&session, Some(paths));
    if existing.is_none() {
        model_messages.push(json!({"role": "user", "content": payload}));
    }
    Ok(model_messages)
}

/// Bounded plain-text main-agent context for explicit Git preparation.
/// Avoid building the full model transcript (attachments/tool payloads can
/// be huge) for a short auxiliary request; never include hidden reasoning.
pub(crate) fn git_commit_conversation_context(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<String> {
    let session = read_session_file(&session_path(paths, session_id)?)?;
    let snippets = session.messages.iter().rev().filter_map(|message| {
        if message.role != "user" && message.role != "assistant" { return None; }
        let text = message.model_content.as_deref().unwrap_or(&message.content);
        if text.trim().is_empty() { return None; }
        Some(format!("{}: {}", message.role,
            text.chars().take(1_500).collect::<String>()))
    }).take(12).collect::<Vec<_>>();
    Ok(snippets.into_iter().rev().collect::<Vec<_>>().join("\n\n"))
}

fn multimodal_parts_for_message(
    message: &PersistedMessage,
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> Option<Value> {
    let attachments = message.attachments.as_ref()?.as_array()?;
    let body = message.model_content.as_deref().unwrap_or(&message.content);
    let mut parts: Vec<Value> = Vec::new();
    if !body.trim().is_empty() {
        parts.push(json!({ "type": "text", "text": body }));
    }
    for attachment in attachments {
        let Some(asset) = attachment.get("imageAsset") else {
            continue;
        };
        let (Some(asset_id), Some(asset_session_id)) = (
            asset.get("assetId").and_then(Value::as_str),
            asset
                .get("sessionId")
                .and_then(Value::as_str)
                .or(Some(session_id)),
        ) else {
            continue;
        };
        match crate::session_image_assets::read_asset(paths, asset_session_id, asset_id) {
            Ok(data) => parts.push(json!({
                "type": "image_url",
                "image_url": {
                    "url": format!("data:{};base64,{}", data.mime_type, data.image_base64),
                },
            })),
            Err(error) => {
                eprintln!("[sessions] image asset {asset_id} unavailable: {error:?}");
                parts.push(json!({
                    "type": "text",
                    "text": "[An image attached to this message could not be loaded from storage.]",
                }));
            }
        }
    }
    let has_image = parts
        .iter()
        .any(|part| part.get("type").and_then(Value::as_str) == Some("image_url"));
    has_image.then_some(Value::Array(parts))
}

fn model_messages_for_session(
    session: &SessionData,
    paths: Option<&CodeDwellerPaths>,
) -> Vec<serde_json::Value> {
    model_messages_for_session_with_policy(session, paths, true)
}

fn model_messages_for_session_with_policy(
    session: &SessionData,
    paths: Option<&CodeDwellerPaths>,
    keep_full_tool_transcript: bool,
) -> Vec<serde_json::Value> {
    let mut messages = Vec::new();
    for message in session
        .messages
        .iter()
        .skip(session.compact_boundary_message_count as usize)
        // Host-recovered evidence records are provenance-tagged synthetic
        // records: they describe what the host observed, not what the worker
        // said. They must never enter model-facing history.
        .filter(|message| !matches!(
            message.record_kind.as_deref(),
            Some(HOST_RECOVERED_RECORD_KIND | SCHEDULED_FAILURE_RECORD_KIND | PROGRAM_APPROVAL_RECORD_KIND)
        ))
        // A recovery digest is display text, never something the next model
        // turn should read back as the previous answer. Keep the native tool
        // replay when one exists, but never the placeholder prose itself.
        .filter(|message| {
            !message.carries_provisional_content() || message.native_tool_transcript.is_some()
        })
        // A message with no visible text can still carry model-facing content:
        // an attachment-only turn has an empty bubble and a full manifest in
        // `model_content`. Judging emptiness by `content` alone silently
        // dropped those from history — the model was handed a conversation
        // with the attachment turn missing entirely.
        .filter(|message| {
            !message.content.trim().is_empty()
                || message
                    .model_content
                    .as_deref()
                    .is_some_and(|model_content| !model_content.trim().is_empty())
                || message.native_tool_transcript.is_some()
        })
    {
        if keep_full_tool_transcript && message.role == "assistant" {
            if let Some(Value::Array(entries)) = message.native_tool_transcript.as_ref() {
                for entry in entries {
                    let mut replay = entry.clone();
                    if let Some(object) = replay.as_object_mut() {
                        object.remove("responses_reasoning_items");
                    }
                    messages.push(replay);
                }
                messages.push(json!({
                    "role": "assistant",
                    "content": if message.content.trim().is_empty()
                        || message.carries_provisional_content()
                    {
                        "The turn completed after tool execution."
                    } else {
                        message.content.as_str()
                    },
                }));
                continue;
            }
        }
        if message.role == "user" {
            if let Some(paths) = paths {
                if let Some(parts) = multimodal_parts_for_message(message, paths, &session.session_id) {
                    messages.push(json!({
                        "role": "user",
                        "content": parts,
                    }));
                    continue;
                }
            }
        }
        messages.push(json!({
            "role": message.role,
            "content": message.model_content.as_deref().unwrap_or(&message.content),
        }));
    }
    messages
}

#[cfg(test)]
mod delegated_transcript_continuity_tests {
    use super::*;

    #[test]
    fn bridge_source_survives_storage_and_history_replay() {
        let saved = json!({
            "id": "bridge-turn",
            "role": "user",
            "content": "Hello",
            "bridgeSource": "Telegram · Jay",
            "bridgeSenderId": "123456789",
            "modelContent": "Message source: Telegram · Jay\n\nHello",
        });
        let mut session = blank_session();
        session.messages.push(serde_json::from_value(saved.clone()).unwrap());
        assert_eq!(serde_json::to_value(&session.messages[0]).unwrap(), saved);
        assert_eq!(model_messages_for_session_with_policy(&session, None, false), vec![json!({
            "role": "user", "content": "Message source: Telegram · Jay\n\nHello",
        })]);
    }

    #[test]
    fn a_subagent_replays_saved_tool_payloads_only_when_checkbox_is_on() {
        let mut session = blank_session();
        session.messages.push(PersistedMessage::agent_turn_with_execution(
            "past-turn",
            "assistant",
            "The file was inspected and the issue identified.",
            None,
            Some(vec![
                json!({ "role": "assistant", "tool_calls": [{ "id": "call-1", "type": "function", "function": { "name": "read_file", "arguments": "{}" } }] }),
                json!({ "role": "tool", "tool_call_id": "call-1", "content": "very large prior file output" }),
            ]),
        ));
        let compact = model_messages_for_session_with_policy(&session, None, false);
        assert_eq!(compact.len(), 1);
        assert_eq!(compact[0]["role"], "assistant");
        assert_eq!(compact[0]["content"], "The file was inspected and the issue identified.");
        assert!(!serde_json::to_string(&compact).unwrap().contains("very large prior file output"));

        let full = model_messages_for_session_with_policy(&session, None, true);
        assert_eq!(full.len(), 3);
        assert_eq!(full[1]["content"], "very large prior file output");
        // Changing the setting changes only what is replayed, not the saved
        // record; switching back on can still use a previously captured turn.
        assert!(session.messages[0].native_tool_transcript.is_some());
    }
}

/// The run's most recent answer, used as the handoff when work is taken back.
pub(crate) fn run_last_assistant_message(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<Option<String>> {
    let session = read_session_file(&session_path(paths, session_id)?)?;
    Ok(session
        .messages
        .iter()
        .rev()
        .find(|message| {
            message.role == "assistant"
                && !message.content.trim().is_empty()
                && !message.carries_provisional_content()
        })
        .map(|message| message.content.clone()))
}

/// Inputs for the Workspace Inputs section. Inputs are user-attached files or
/// images only; ordinary prompt text belongs in the transcript, not this rail.
pub(crate) fn run_input_messages(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<Vec<Value>> {
    let session = read_session_file(&session_path(paths, session_id)?)?;
    let mut inputs = Vec::new();
    for message in session.messages.iter().filter(|message| message.role == "user") {
        let Some(attachments) = message.attachments.as_ref().and_then(Value::as_array) else {
            continue;
        };
        for (index, attachment) in attachments.iter().enumerate() {
            let Some(object) = attachment.as_object() else {
                continue;
            };
            let filename = object
                .get("displayLabel")
                .or_else(|| object.get("filename"))
                .and_then(Value::as_str)
                .unwrap_or("attached input");
            // Skill bodies are internal model context, not user-provided files.
            if filename.starts_with("skill:") {
                continue;
            }
            let kind = object
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or(if object.get("imageMeta").is_some() || object.get("imageBase64").is_some() {
                    "image"
                } else {
                    "document"
                });
            let mime_type = object
                .get("imageMeta")
                .and_then(|meta| meta.get("mimeType"))
                .and_then(Value::as_str);
            inputs.push(json!({
                "inputId": format!("{}:attachment:{index}", message.id),
                "kind": kind,
                "content": filename,
                "filename": object.get("filename"),
                "mimeType": mime_type,
                "createdAt": message.created_at,
            }));
        }
    }
    Ok(inputs)
}

/// Assistant text is the authority for user-visible citations. Tool activity
/// and durable evidence records are intentionally not returned here: a model
/// may inspect dozens of files while citing only one or two in its answer.
pub(crate) fn assistant_messages_for_citations(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<Vec<(String, String)>> {
    let session = read_session_file(&session_path(paths, session_id)?)?;
    Ok(session
        .messages
        .iter()
        .filter(|message| message.role == "assistant" && !message.content.trim().is_empty())
        .map(|message| (message.id.clone(), message.content.clone()))
        .collect())
}

/// Every run one parent delegated, paired with its session id. Live runs
/// first: the ones that can still be acted on are the ones worth reading.
pub(crate) fn agent_runs_for_parent(
    paths: &CodeDwellerPaths,
    parent_session_id: &str,
) -> CommandResult<Vec<(String, AgentRun)>> {
    let mut runs = Vec::new();
    for run_session_id in run_ids_for_parent(paths, parent_session_id)? {
        if !session_path(paths, &run_session_id)?.is_file() {
            // The index is an optimization over durable session files, never a
            // second source of truth. If something removed a run outside the
            // normal trash path, discard the cached projection and continue.
            invalidate_run_parent_index(paths);
            continue;
        }
        let Some(run) = read_agent_run(paths, &run_session_id)? else {
            continue;
        };
        if run.parent_session_id == parent_session_id {
            runs.push((run_session_id, run));
        }
    }
    runs.sort_by_key(|(_, run)| run.status.is_terminal());
    Ok(runs)
}

/// One unresolved review obligation: a run that still needs a decision from
/// its parent, with the pending report about it when one is still undelivered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReviewObligation {
    pub run_session_id: String,
    pub status: RunStatus,
    /// The undelivered report, when there is one. `None` means the parent has
    /// already been TOLD — and is precisely the case that used to make the
    /// obligation invisible.
    pub report: Option<(String, String)>,
}

/// Every unresolved review obligation a parent holds.
///
/// Driven by RUN STATUS, not by the report ledger. Those are different facts:
/// a report says "the parent has been told", a run status says "the work is
/// still unresolved". Acknowledging the first does not settle the second.
///
/// Keying the wake loop on pending reports alone meant that once a parent's
/// model had merely SEEN a completion notice, the report was acknowledged and
/// the loop found nothing to do — even though the run was still
/// `ReadyForReview` because the model answered in prose, or its resolution
/// tool call failed. The worker was then stranded with no scheduled retry,
/// which is the exact failure the redesign exists to eliminate.
pub(crate) fn pending_review_obligations(
    paths: &CodeDwellerPaths,
    parent_session_id: &str,
) -> CommandResult<Vec<ReviewObligation>> {
    let reports: std::collections::HashMap<String, (String, String)> =
        pending_run_reports(paths, parent_session_id)?
            .into_iter()
            .filter_map(|(report_id, payload)| {
                let run_id = report_id.split(':').nth(1)?.to_string();
                Some((run_id, (report_id, payload)))
            })
            .collect();
    Ok(agent_runs_for_parent(paths, parent_session_id)?
        .into_iter()
        .filter(|(_, run)| run.status.is_actionable())
        .map(|(run_session_id, run)| ReviewObligation {
            report: reports.get(&run_session_id).cloned(),
            run_session_id,
            status: run.status,
        })
        .collect())
}

/// Every parent session that still holds at least one unresolved run.
///
/// Derived from run status rather than the report ledger for the same reason
/// `pending_review_obligations` is: a parent that was already told about a run,
/// and then died before resolving it, still owes that run a decision.
///
/// Boot recovery no longer calls this — `boot_wake_set` derives the same
/// parents from the single pass. It is kept as the reference implementation the
/// boot-recovery tests compare the rewrite against, so the pre-rewrite wake set
/// stays executable rather than being re-described by hand.
#[cfg(test)]
pub(crate) fn parents_with_actionable_runs(
    paths: &CodeDwellerPaths,
) -> CommandResult<Vec<String>> {
    let mut parents: Vec<String> = list_all_session_metadata(paths)?
        .into_iter()
        .filter_map(|session| session.run.map(|view| view.run))
        .filter(|run| run.status.is_actionable())
        .map(|run| run.parent_session_id)
        .collect();
    parents.sort();
    parents.dedup();
    Ok(parents)
}

#[cfg(test)]
pub(crate) fn session_path_for_test(paths: &CodeDwellerPaths, session_id: &str) -> PathBuf {
    session_path(paths, session_id).expect("valid session id")
}

#[cfg(test)]
pub(crate) fn session_revision_for_test(paths: &CodeDwellerPaths, session_id: &str) -> u64 {
    session_path(paths, session_id)
        .ok()
        .and_then(|path| read_session_file(&path).ok())
        .map(|session| session.revision)
        .unwrap_or_default()
}

#[cfg(test)]
pub(crate) fn session_messages_for_test(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> Vec<PersistedMessage> {
    session_path(paths, session_id)
        .ok()
        .and_then(|path| read_session_file(&path).ok())
        .map(|session| session.messages)
        .unwrap_or_default()
}

/// P9.3 projection-test helper: mutate one durable `AgentRun` field directly,
/// so tests can prove the run-detail projection reads the durable record
/// instead of inferring state.
#[cfg(test)]
pub(crate) fn test_mutate_agent_run(
    paths: &CodeDwellerPaths,
    session_id: &str,
    mutate: impl FnOnce(&mut AgentRun),
) -> CommandResult<()> {
    let path = session_path(paths, session_id)?;
    let mut session = read_session_file(&path)?;
    let run = session
        .run
        .as_mut()
        .ok_or_else(|| CommandError::SessionFailed(format!("not a delegated run: {session_id}")))?;
    mutate(run);
    write_session_atomic(paths, &mut session)
}

/// A session's agent-facing display name.
///
/// A delegated run has its roster name; an ordinary chat is the primary agent.
/// Presentation only — routing and authorization use session ids, never this.
pub(crate) fn session_display_name(paths: &CodeDwellerPaths, session_id: &str) -> String {
    session_path(paths, session_id)
        .ok()
        .and_then(|path| read_session_file(&path).ok())
        .map(|session| {
            session
                .run
                .map(|run| run.display_name)
                .or(session.main_agent_display_name)
                .unwrap_or_else(|| crate::boot::agent_name(paths))
        })
        .unwrap_or_else(|| crate::boot::agent_name(paths))
}

/// Sessions holding a durable, still-unread human interrupt.
///
/// An interrupt is committed intent: the person asked for the running turn to
/// stop AND for this message to be answered. If the process dies between those
/// two halves, the intent survives on disk and must be picked up at boot —
/// nothing else will, because the turn it was waiting behind no longer exists.
#[allow(dead_code)]
pub(crate) fn sessions_with_interrupted_input(paths: &CodeDwellerPaths) -> Vec<String> {
    let Ok(entries) = fs::read_dir(&paths.sessions) else {
        return Vec::new();
    };
    let mut sessions = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Some(session_id) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let has_interrupt = match read_session_inbox(paths, session_id) {
            Ok(inbox) => inbox.unread().into_iter().any(|item| {
                item.priority == crate::session_inbox::InputPriority::Now
                    && item.kind == crate::session_inbox::InputKind::Human
            }),
            Err(error) => {
                eprintln!(
                    "[sessions] interrupted-input scan cannot decode {}: {error:?}",
                    session_id
                );
                true
            }
        };
        if has_interrupt {
            sessions.push(session_id.to_string());
        }
    }
    sessions
}

/// One session file, decoded once, reduced to the two facts boot recovery needs.
pub(crate) struct ScannedSession {
    /// Taken from the file name, so a file that fails to decode still counts as
    /// a session that exists — exactly as the per-session scan treated it.
    pub session_id: String,
    pub run: Option<AgentRun>,
    pub has_unread: bool,
    /// Unknown run/inbox state must not be cached or treated as ordinary absence.
    pub read_error: Option<CommandError>,
}

#[derive(Default)]
struct RunParentIndex {
    by_parent: HashMap<String, Vec<String>>,
    complete: bool,
}

fn build_run_parent_index(scanned: &[ScannedSession], complete: bool) -> RunParentIndex {
    let mut index = RunParentIndex {
        complete,
        ..RunParentIndex::default()
    };
    for session in scanned {
        let Some(run) = session.run.as_ref() else {
            continue;
        };
        index
            .by_parent
            .entry(run.parent_session_id.clone())
            .or_default()
            .push(session.session_id.clone());
    }
    for run_ids in index.by_parent.values_mut() {
        run_ids.sort();
        run_ids.dedup();
    }
    index
}

fn seed_run_parent_index(paths: &CodeDwellerPaths, scanned: &[ScannedSession], complete: bool) {
    let Ok(mut indexes) = RUN_PARENT_INDEXES.get_or_init(Default::default).lock() else {
        return;
    };
    indexes.insert(paths.sessions.clone(), build_run_parent_index(scanned, complete));
}

fn run_ids_for_parent(
    paths: &CodeDwellerPaths,
    parent_session_id: &str,
) -> CommandResult<Vec<String>> {
    if let Ok(indexes) = RUN_PARENT_INDEXES.get_or_init(Default::default).lock() {
        if let Some(index) = indexes.get(&paths.sessions) {
            if index.complete {
                return Ok(index.by_parent.get(parent_session_id).cloned().unwrap_or_default());
            }
            // Boot recovery seeds only recent sessions. Even if it happened to
            // include *some* children of this parent, older children can exist
            // outside the boot horizon. A partial index cannot answer a full
            // parent roster; complete it once before returning any run list.
        }
    }

    let mut scanned = scan_sessions(paths);
    if let Some(error) = scanned.iter_mut().find_map(|session| session.read_error.take()) {
        return Err(error);
    }
    let run_ids = scanned
        .iter()
        .filter_map(|session| {
            let run = session.run.as_ref()?;
            (run.parent_session_id == parent_session_id).then(|| session.session_id.clone())
        })
        .collect();
    seed_run_parent_index(paths, &scanned, true);
    Ok(run_ids)
}

fn update_run_parent_index_after_write(paths: &CodeDwellerPaths, session: &SessionData) {
    let Some(run) = session.run.as_ref() else {
        return;
    };
    let Ok(mut indexes) = RUN_PARENT_INDEXES.get_or_init(Default::default).lock() else {
        return;
    };
    let Some(index) = indexes.get_mut(&paths.sessions) else {
        return;
    };
    let run_ids = index
        .by_parent
        .entry(run.parent_session_id.clone())
        .or_default();
    if !run_ids.iter().any(|run_id| run_id == &session.session_id) {
        run_ids.push(session.session_id.clone());
        run_ids.sort();
    }
}

fn invalidate_run_parent_index(paths: &CodeDwellerPaths) {
    if let Ok(mut indexes) = RUN_PARENT_INDEXES.get_or_init(Default::default).lock() {
        indexes.remove(&paths.sessions);
    }
}

/// One pass over the session directory, decoding each file exactly once.
///
/// The inbox lives INSIDE the session file, so the run and the unread flag come
/// out of the same decode. Asking those two questions separately is what made
/// the old boot path read every file twice on top of re-reading the whole
/// directory per session.
fn scan_sessions_impl(paths: &CodeDwellerPaths, recent_only: bool) -> Vec<ScannedSession> {
    let Ok(entries) = fs::read_dir(&paths.sessions) else {
        return Vec::new();
    };
    let mut scanned = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        if recent_only && !session_path_within_recency_horizon(paths, &path) {
            continue;
        }
        let Some(session_id) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let (run, has_unread, read_error) = match read_session_file(&path) {
            Ok(session) => (
                session.run,
                session
                    .inbox
                    .map(|inbox| inbox.has_unread())
                    .unwrap_or(false),
                None,
            ),
            Err(error) => (None, false, Some(error)),
        };
        scanned.push(ScannedSession {
            session_id: session_id.to_string(),
            run,
            has_unread,
            read_error,
        });
    }
    scanned
}

pub(crate) fn scan_sessions(paths: &CodeDwellerPaths) -> Vec<ScannedSession> {
    scan_sessions_impl(paths, false)
}

/// Boot recovery is intentionally bounded by the user's 7/30/90 day session
/// horizon. Older sessions stay on disk and remain available from project
/// history, but startup does not decode them or recursively wake their work.
pub(crate) fn scan_recent_sessions(paths: &CodeDwellerPaths) -> Vec<ScannedSession> {
    scan_sessions_impl(paths, true)
}

/// Every RECENT session boot recovery must wake, from one horizon-bounded pass.
///
/// Older sessions are intentionally dormant until explicitly opened. Within
/// the selected 7/30/90 day horizon, the old path asked each session in turn
/// whether it owed a turn, and answering that for ONE session re-read and
/// re-decoded the whole eligible corpus.
///
/// A parent owes a turn when one of its children is actionable, and that
/// parent's id is carried on the child's own run. So collecting runs in one
/// pass answers the question for every parent at once, and the unread flag
/// falls out of the same decode.
pub(crate) fn boot_wake_set(paths: &CodeDwellerPaths) -> Vec<String> {
    let scanned = scan_recent_sessions(paths);
    // The boot scan is deliberately horizon-bounded, so this is a partial
    // acceleration index. Missing parents must fall back to a full scan if the
    // user later opens an older project session.
    if scanned.iter().any(|session| session.read_error.is_some()) {
        invalidate_run_parent_index(paths);
    } else {
        seed_run_parent_index(paths, &scanned, false);
    }
    let existing: HashSet<&str> = scanned
        .iter()
        .map(|session| session.session_id.as_str())
        .collect();
    let mut wake: Vec<String> = scanned
        .iter()
        .filter_map(|session| session.run.as_ref())
        .filter(|run| run.status.is_actionable())
        .filter(|run| existing.contains(run.parent_session_id.as_str()))
        .map(|run| run.parent_session_id.clone())
        .collect();
    wake.extend(
        scanned
            .iter()
            .filter(|session| session.has_unread || session.read_error.is_some())
            .map(|session| session.session_id.clone()),
    );
    wake.sort();
    wake.dedup();
    wake
}

/// All sessions that still owe a turn (unread inbox items or pending review obligations).
///
/// The same single pass as `boot_wake_set`, narrowed to sessions that actually
/// exist on disk: a parent id carried on a run whose own session file is gone
/// is a wake target but not a session owing a turn.
///
/// Boot recovery reads `boot_wake_set` directly; this remains the predicate the
/// inbox tests assert against.
#[cfg(test)]
pub(crate) fn sessions_owing_turns(paths: &CodeDwellerPaths) -> Vec<String> {
    let scanned = scan_recent_sessions(paths);
    let actionable_parents: std::collections::HashSet<&str> = scanned
        .iter()
        .filter_map(|session| session.run.as_ref())
        .filter(|run| run.status.is_actionable())
        .map(|run| run.parent_session_id.as_str())
        .collect();
    scanned
        .iter()
        .filter(|session| {
            session.has_unread
                || session.read_error.is_some()
                || actionable_parents.contains(session.session_id.as_str())
        })
        .map(|session| session.session_id.clone())
        .collect()
}

/// How many delegated runs are still live anywhere.
pub(crate) fn live_agent_run_count(paths: &CodeDwellerPaths) -> CommandResult<usize> {
    Ok(list_all_session_metadata(paths)?
        .into_iter()
        .filter_map(|session| session.run.map(|view| view.run))
        .filter(|run| run.status.can_schedule())
        .count())
}



/// Get or create a session under a caller-chosen id.
///
/// Deterministic ids give features that own a session (a Pulse, say) a stable
/// home without a second registry mapping their id onto a random session id.
pub(crate) fn ensure_session(
    paths: &CodeDwellerPaths,
    session_id: &str,
    title: &str,
) -> CommandResult<()> {
    let path = session_path(paths, session_id)?;
    if path.exists() {
        return Ok(());
    }
    let mut session = blank_session();
    session.session_id = session_id.to_string();
    session.title = non_empty_title(title);
    write_session_atomic(paths, &mut session)
}

/// Create the durable home for a scheduled CAVEMAN automation in one write.
/// The caller owns the surrounding transaction and may remove this brand-new
/// file if committing its schedule fails.
pub(crate) fn create_automation_session(
    paths: &CodeDwellerPaths,
    session_id: &str,
    title: &str,
    permission_mode: &str,
    main_model_binding: PersistedModelBinding,
) -> CommandResult<()> {
    let path = session_path(paths, session_id)?;
    if path.exists() {
        return Err(CommandError::SessionFailed(format!(
            "automation session already exists: {session_id}"
        )));
    }
    let mut session = blank_session_with_permission_mode(permission_mode);
    session.session_id = session_id.to_string();
    session.title = non_empty_title(title);
    session.interaction_mode = "caveman".to_string();
    session.main_model_binding = Some(main_model_binding);
    write_session_atomic(paths, &mut session)
}

/// Keep a Pulse's selected interaction mode in its owned session. Scheduled
/// turns and delegated workers read this durable value, so a UI-only mode
/// setting would silently run the wrong agent experience.
pub(crate) fn set_automation_interaction_mode(
    paths: &CodeDwellerPaths,
    session_id: &str,
    interaction_mode: &str,
) -> CommandResult<()> {
    if !matches!(interaction_mode, "caveman" | "agentic" | "code") {
        return Err(CommandError::InvalidInput("invalid Pulse interaction mode".to_string()));
    }
    let lock = session_write_lock(session_id)?;
    let _guard = lock.lock().map_err(|error|
        CommandError::SessionFailed(format!("lock Pulse mode: {error}")))?;
    let path = session_path(paths, session_id)?;
    let mut session = read_session_file(&path)?;
    if session.interaction_mode == interaction_mode { return Ok(()); }
    session.interaction_mode = interaction_mode.to_string();
    write_session_atomic(paths, &mut session)
}

pub(crate) fn rollback_new_automation_session(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<()> {
    let path = session_path(paths, session_id)?;
    if path.is_file() {
        fs::remove_file(&path).map_err(|error| {
            CommandError::SessionFailed(format!("rollback automation session: {error}"))
        })?;
    }
    Ok(())
}

/// Whether a session file exists at all (any kind). Used by workspace
/// recovery: a worker workspace whose session file is gone can never be
/// referenced again.
pub(crate) fn session_exists(paths: &CodeDwellerPaths, session_id: &str) -> bool {
    session_path(paths, session_id)
        .map(|path| path.is_file())
        .unwrap_or(false)
}

/// Set a session's workspace root directly, bypassing project registration.
///
/// Worker workspaces are internal Code Dweller machinery, not user projects:
/// routing a run's tools into its isolated checkout must never add the
/// checkout to the project picker or change the user's own project records.
pub(crate) fn set_session_workspace_root_raw(
    paths: &CodeDwellerPaths,
    session_id: &str,
    workspace_root: Option<String>,
) -> CommandResult<()> {
    let session_lock = session_write_lock(session_id)?;
    let guard = session_lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock session write: {error}")))?;
    set_session_workspace_root_raw_unchecked(paths, session_id, workspace_root, &guard)
}

/// Lock-free variant for multi-step host transactions that already hold the
/// session write lock (takeover custody transfer). The guard parameter proves
/// the lock is held; std Mutexes are not re-entrant.
pub(crate) fn set_session_workspace_root_raw_unchecked(
    paths: &CodeDwellerPaths,
    session_id: &str,
    workspace_root: Option<String>,
    _guard: &std::sync::MutexGuard<'_, ()>,
) -> CommandResult<()> {
    let path = session_path(paths, session_id)?;
    let mut session = read_session_file(&path)?;
    session.workspace_root = workspace_root;
    write_session_atomic(paths, &mut session)
}

/// The run whose taken-over isolated workspace this session currently
/// operates in, if any.
pub(crate) fn session_active_takeover_run_id(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<Option<String>> {
    Ok(read_session_file(&session_path(paths, session_id)?)?.active_takeover_run_id)
}

/// Transfer or return taken-over workspace custody on a parent session.
pub(crate) fn set_session_active_takeover_run_id(
    paths: &CodeDwellerPaths,
    session_id: &str,
    run_id: Option<String>,
) -> CommandResult<()> {
    let session_lock = session_write_lock(session_id)?;
    let guard = session_lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock session write: {error}")))?;
    set_session_active_takeover_run_id_unchecked(paths, session_id, run_id, &guard)
}

/// Lock-free variant for host transactions that already hold the session
/// write lock (takeover custody transfer).
pub(crate) fn set_session_active_takeover_run_id_unchecked(
    paths: &CodeDwellerPaths,
    session_id: &str,
    run_id: Option<String>,
    _guard: &std::sync::MutexGuard<'_, ()>,
) -> CommandResult<()> {
    let path = session_path(paths, session_id)?;
    let mut session = read_session_file(&path)?;
    session.active_takeover_run_id = run_id;
    // F1 (plan §7.2): the durable custody overlay moves in the same write as
    // the custody marker; the base assignment underneath is never rewritten.
    // The marker stays the custody authority: when the overlay cannot be
    // derived, routing keeps following the marker (overlay pending) rather
    // than the base workspace.
    let mut workspace_state = SessionWorkspaceState::from_session(&session);
    crate::workspace_assignment::sync_custody_overlay(paths, &mut workspace_state)
        .map_err(CommandError::from)?;
    workspace_state.apply_to(&mut session);
    write_session_side_channel(paths, &mut session)
}

/// Backend-owned four-mode workspace state of one session file (plan §11, F1),
/// the only surface through which `workspace_assignment` reads or writes a
/// session. `run`, `project_id`, and the custody marker are read-only
/// evidence here; only the policy, the assignment, and the projected
/// `workspace_root` are written back.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SessionWorkspaceState {
    pub session_id: String,
    pub run: Option<AgentRun>,
    pub workspace_root: Option<String>,
    pub workspace_selection: Option<WorkspaceSelection>,
    pub project_id: Option<String>,
    pub active_takeover_run_id: Option<String>,
    pub workspace_policy: Option<Value>,
    pub workspace_assignment: Option<Value>,
}

impl SessionWorkspaceState {
    pub(crate) fn from_session(session: &SessionData) -> Self {
        Self {
            session_id: session.session_id.clone(),
            run: session.run.clone(),
            workspace_root: session.workspace_root.clone(),
            workspace_selection: session.workspace_selection,
            project_id: session.project_id.clone(),
            active_takeover_run_id: session.active_takeover_run_id.clone(),
            workspace_policy: session.workspace_policy.clone(),
            workspace_assignment: session.workspace_assignment.clone(),
        }
    }

    /// Write back the fields workspace assignment owns. Returns whether the
    /// session changed.
    pub(crate) fn apply_to(&self, session: &mut SessionData) -> bool {
        let mut changed = false;
        if session.workspace_policy != self.workspace_policy {
            session.workspace_policy = self.workspace_policy.clone();
            changed = true;
        }
        if session.workspace_assignment != self.workspace_assignment {
            session.workspace_assignment = self.workspace_assignment.clone();
            changed = true;
        }
        if session.workspace_root != self.workspace_root {
            session.workspace_root = self.workspace_root.clone();
            changed = true;
        }
        changed
    }
}

/// Per-session write generation, advanced by every session file write this
/// process performs. It keeps the workspace-state cache exact for in-process
/// writers; file length and modification time cover writers it does not own.
static SESSION_WRITE_GENERATIONS: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();
static SESSION_WORKSPACE_STATE_CACHE: OnceLock<Mutex<HashMap<String, CachedSessionWorkspaceState>>> =
    OnceLock::new();

struct CachedSessionWorkspaceState {
    generation: u64,
    len: u64,
    modified: Option<SystemTime>,
    state: SessionWorkspaceState,
}

fn session_write_generation(session_id: &str) -> u64 {
    SESSION_WRITE_GENERATIONS
        .get_or_init(Default::default)
        .lock()
        .map(|generations| generations.get(session_id).copied().unwrap_or(0))
        .unwrap_or(u64::MAX)
}

fn advance_session_write_generation(session_id: &str) {
    if let Ok(mut generations) = SESSION_WRITE_GENERATIONS.get_or_init(Default::default).lock() {
        let generation = generations.entry(session_id.to_string()).or_insert(0);
        *generation = generation.wrapping_add(1);
    }
}

/// The session fields workspace resolution needs, decoded without building
/// the transcript. Root routing asks this on every Code Mode operation, and a
/// session file can hold tens of megabytes of messages.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionWorkspaceEnvelope {
    session_id: String,
    #[serde(default)]
    schema_version: Option<u64>,
    #[serde(default)]
    run: Option<AgentRun>,
    #[serde(default)]
    workspace_root: Option<String>,
    #[serde(default)]
    workspace_selection: Option<WorkspaceSelection>,
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    active_takeover_run_id: Option<String>,
    #[serde(default)]
    workspace_policy: Option<Value>,
    #[serde(default)]
    workspace_assignment: Option<Value>,
}

/// Decode the workspace projection of a session file exactly as the full
/// migrating decoder would see it. Only a current-schema record takes the
/// light path, where no migration applies; every older, future, or malformed
/// record goes through the full decoder, so migrations and errors stay
/// identical.
fn decode_session_workspace_state(path: &Path, body: &[u8]) -> CommandResult<SessionWorkspaceState> {
    if let Ok(envelope) = serde_json::from_slice::<SessionWorkspaceEnvelope>(body) {
        if envelope.schema_version == Some(u64::from(crate::session_migrations::SESSION_SCHEMA_VERSION)) {
            return Ok(SessionWorkspaceState {
                session_id: envelope.session_id,
                run: envelope.run,
                workspace_root: normalize_workspace_root(envelope.workspace_root),
                workspace_selection: envelope.workspace_selection,
                project_id: envelope.project_id,
                active_takeover_run_id: envelope.active_takeover_run_id,
                workspace_policy: envelope.workspace_policy,
                workspace_assignment: envelope.workspace_assignment,
            });
        }
    }
    Ok(SessionWorkspaceState::from_session(&read_session_file(path)?))
}

/// Snapshot one session's workspace state. `Ok(None)` when no durable session
/// exists for the id (including ids that can never name a session file).
/// Cached per session and invalidated by every write this process makes.
pub(crate) fn read_session_workspace_state(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<Option<SessionWorkspaceState>> {
    let Ok(path) = session_path(paths, session_id) else {
        return Ok(None);
    };
    let cache = SESSION_WORKSPACE_STATE_CACHE.get_or_init(Default::default);
    let cache_key = path.to_string_lossy().to_string();
    // The generation is read BEFORE the file, so a write that lands during
    // this read has already advanced past what the cache entry records.
    let generation = session_write_generation(session_id);
    let Ok(metadata) = fs::metadata(&path) else {
        if let Ok(mut cached) = cache.lock() {
            cached.remove(&cache_key);
        }
        return Ok(None);
    };
    if !metadata.is_file() {
        return Ok(None);
    }
    let modified = metadata.modified().ok();
    if let Ok(cached) = cache.lock() {
        if let Some(entry) = cached.get(&cache_key) {
            if entry.generation == generation && entry.len == metadata.len() && entry.modified == modified {
                return Ok(Some(entry.state.clone()));
            }
        }
    }
    let body = read_session_file_bytes(&path)
        .map_err(|error| CommandError::SessionFailed(format!("read {}: {error}", path.display())))?;
    let state = decode_session_workspace_state(&path, &body)?;
    if generation != u64::MAX {
        if let Ok(mut cached) = cache.lock() {
            cached.insert(
                cache_key,
                CachedSessionWorkspaceState {
                    generation,
                    len: body.len() as u64,
                    modified,
                    state: state.clone(),
                },
            );
        }
    }
    Ok(Some(state))
}

/// A persisted session root in the canonical form the legacy routing chain
/// uses, or `None` when it is absent or no longer a directory.
pub(crate) fn canonical_session_root(workspace_root: &str) -> Option<PathBuf> {
    normalize_workspace_root(Some(workspace_root.to_string()))
        .and_then(|root| canonical_project_root(&root).ok())
        .map(PathBuf::from)
}

/// Read-modify-write one session's workspace state under its session write
/// lock, persisting through the side channel (workspace bookkeeping never
/// advances the message revision). `Ok(None)` when the session does not
/// exist; nothing is written when the closure fails or changes nothing.
pub(crate) fn update_session_workspace_state<T, E: From<CommandError>>(
    paths: &CodeDwellerPaths,
    session_id: &str,
    update: impl FnOnce(&mut SessionWorkspaceState) -> Result<T, E>,
) -> Result<Option<T>, E> {
    let session_lock = session_write_lock(session_id)?;
    let _guard = session_lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock session workspace state: {error}")))?;
    let path = session_path(paths, session_id)?;
    if !path.is_file() {
        return Ok(None);
    }
    let mut session = read_session_file(&path)?;
    let mut state = SessionWorkspaceState::from_session(&session);
    let result = update(&mut state)?;
    if state.apply_to(&mut session) {
        write_session_side_channel(paths, &mut session)?;
    }
    Ok(Some(result))
}

/// The registered, canonical form of a project root, as renderer saves and
/// organization moves persist it.
pub(crate) fn registered_project_root(paths: &CodeDwellerPaths, workspace_root: &str) -> CommandResult<String> {
    Ok(ensure_project_registered(paths, workspace_root)?.workspace_root)
}

/// Apply an explicit organization root move to one session (plan §2.2, F1).
/// The workspace state is captured BEFORE the new root is written, so the
/// bound policy/assignment — not the root being written — decides admission:
/// while the session is unbound the move proceeds; once bound, a different
/// root or a clear is refused with `workspace_already_bound` and the caller
/// must fail the whole update. Caller holds the session write lock and
/// persists `session` afterwards.
pub(crate) fn apply_organization_root_move(
    paths: &CodeDwellerPaths,
    session: &mut SessionData,
    workspace_root: Option<String>,
) -> CommandResult<()> {
    let mut workspace_state = SessionWorkspaceState::from_session(session);
    let requested = normalize_workspace_root(workspace_root);
    let change = match requested.as_deref() {
        Some(root) => crate::workspace_assignment::RootChange::Select(root),
        None => crate::workspace_assignment::RootChange::Clear,
    };
    let outcome = crate::workspace_assignment::apply_root_change(paths, &mut workspace_state, change)?;
    if outcome == crate::workspace_assignment::RootChangeOutcome::NotAssigned {
        workspace_state.workspace_root = requested.as_deref().map(|root| registered_project_root(paths, root)).transpose()?;
        session.workspace_selection = Some(if workspace_state.workspace_root.is_some() {
            WorkspaceSelection::Project
        } else {
            WorkspaceSelection::Unselected
        });
        if workspace_state.workspace_root.is_none() {
            session.project_id = None;
        }
    }
    workspace_state.apply_to(session);
    Ok(())
}

/// Apply an explicit backend root command (Code Mode picker selection or
/// clear) to a session (plan §2.2, F1). An unbound session is untouched: its
/// selection stays ordinary pre-bind routing. A bound session either
/// re-projects the already-authoritative root or is refused with
/// `workspace_already_bound`; a refusal (custody, untrustworthy assignment)
/// writes nothing, so the caller must not apply the selection either.
pub(crate) fn apply_session_root_command(
    paths: &CodeDwellerPaths,
    session_id: &str,
    root: Option<&str>,
) -> CommandResult<()> {
    if crate::code_mode::is_incognito_session_id(session_id) || validate_session_id(session_id).is_err() {
        return Ok(());
    }
    let session_lock = session_write_lock(session_id)?;
    let _guard = session_lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock session root command: {error}")))?;
    let path = session_path(paths, session_id)?;
    if !path.is_file() {
        return Ok(());
    }
    let mut session = read_session_file(&path)?;
    let mut state = SessionWorkspaceState::from_session(&session);
    let change = match root {
        Some(root) => crate::workspace_assignment::RootChange::Select(root),
        None => crate::workspace_assignment::RootChange::Clear,
    };
    let outcome = crate::workspace_assignment::apply_root_change(paths, &mut state, change)?;
    // A bound re-projection is not a selection. In particular the execution
    // path of Just Chatting must never be persisted as a chosen project.
    if outcome == crate::workspace_assignment::RootChangeOutcome::Unchanged {
        if state.apply_to(&mut session) {
            write_session_side_channel(paths, &mut session)?;
        }
        return Ok(());
    }
    if outcome == crate::workspace_assignment::RootChangeOutcome::NotApplicable {
        return Ok(());
    }
    state.workspace_root = root.map(|root| registered_project_root(paths, root)).transpose()?;
    let state_changed = state.apply_to(&mut session);
    let next_selection = if root.is_some() {
        WorkspaceSelection::Project
    } else {
        WorkspaceSelection::Unselected
    };
    let selection_changed = session.workspace_selection != Some(next_selection);
    let project_changed = root.is_none() && session.project_id.take().is_some();
    session.workspace_selection = Some(next_selection);
    if state_changed || selection_changed || project_changed {
        write_session_side_channel(paths, &mut session)?;
    }
    Ok(())
}

/// The project root a session works in, if it has one.
pub(crate) fn session_workspace_root(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<Option<String>> {
    Ok(read_session_file(&session_path(paths, session_id)?)?.workspace_root)
}

fn effective_workspace_selection(session: &SessionData) -> WorkspaceSelection {
    session.workspace_selection.unwrap_or_else(|| {
        // Compatibility for sessions written before the explicit picker state:
        // a stored root meant a project; no stored root meant the historical
        // source-root/Just Chatting behavior.
        if session.workspace_root.is_some() {
            WorkspaceSelection::Project
        } else {
            WorkspaceSelection::JustChatting
        }
    })
}

pub(crate) fn session_workspace_selection(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<WorkspaceSelection> {
    Ok(effective_workspace_selection(&read_session_file(&session_path(paths, session_id)?)?))
}

/// Persist the explicit Just Chatting choice without turning Code Dweller's
/// own source root into a user project. The authoritative workspace assignment
/// is created at the first Main turn and points at the app-owned `the_cave`
/// directory, keeping scratch/artifact writes out of the source/install root.
pub(crate) fn select_session_just_chatting(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<()> {
    if crate::code_mode::is_incognito_session_id(session_id) || validate_session_id(session_id).is_err() {
        return Ok(());
    }
    let session_lock = session_write_lock(session_id)?;
    let _guard = session_lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock Just Chatting selection: {error}")))?;
    let path = session_path(paths, session_id)?;
    if !path.is_file() {
        return Ok(());
    }
    let mut session = read_session_file(&path)?;
    let mut state = SessionWorkspaceState::from_session(&session);
    if !crate::workspace_assignment::can_restore_just_chatting(paths, &state)? {
        crate::workspace_assignment::apply_root_change(
            paths,
            &mut state,
            crate::workspace_assignment::RootChange::Clear,
        )?;
    }
    state.workspace_root = None;
    let state_changed = state.apply_to(&mut session);
    let selection_changed = session.workspace_selection != Some(WorkspaceSelection::JustChatting);
    let root_changed = session.workspace_root.take().is_some();
    let project_changed = session.project_id.take().is_some();
    session.workspace_selection = Some(WorkspaceSelection::JustChatting);
    if state_changed || selection_changed || root_changed || project_changed {
        write_session_side_channel(paths, &mut session)?;
    }
    Ok(())
}

pub(crate) fn session_interaction_mode(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<String> {
    Ok(normalize_interaction_mode(
        &read_session_file(&session_path(paths, session_id)?)?.interaction_mode,
    ))
}

pub(crate) fn session_permission_mode(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<String> {
    Ok(crate::boot::normalize_permission_mode(
        &read_session_file(&session_path(paths, session_id)?)?.permission_mode,
    ))
}

/// Read one run's record. `None` for an ordinary chat session.
pub(crate) fn read_agent_run(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<Option<AgentRun>> {
    Ok(read_session_file(&session_path(paths, session_id)?)?.run)
}

pub(crate) fn run_capability_transition_pending(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<bool> {
    Ok(read_agent_run(paths, session_id)?
        .and_then(|run| run.capability_transition)
        .is_some_and(|transition| transition.state.is_pending()))
}

/// Durable transition journals that need boot-time reconciliation. Terminal
/// journals are included too: a crash can land after the durable rollback or
/// resume write but before the worker is re-scheduled, so boot must still prove
/// the authority/route pair and finish that scheduling edge idempotently.
pub(crate) fn capability_transition_recovery_run_ids(paths: &CodeDwellerPaths) -> Vec<String> {
    let mut run_ids: Vec<String> = scan_recent_sessions(paths)
        .into_iter()
        .filter_map(|session| {
            session
                .run
                .as_ref()?
                .capability_transition
                .as_ref()
                .and_then(|transition| {
                    // A terminal Stopped/Completed/Failed run cannot be
                    // rescheduled after restart. Its already-Resumed journal
                    // describes a finished transition, not work to retry.
                    // Explicit future resume still has to validate isolation.
                    if transition.state == RunCapabilityTransitionState::Resumed
                        && matches!(session.run.as_ref()?.status,
                            RunStatus::Stopped | RunStatus::Completed | RunStatus::Failed)
                    {
                        None
                    } else {
                        Some(session.session_id)
                    }
                })
        })
        .collect();
    run_ids.sort();
    run_ids.dedup();
    run_ids
}

fn expected_committed_workspace_root(
    transition: &RunCapabilityTransition,
) -> Option<String> {
    transition
        .prepared_workspace_root
        .clone()
        .or_else(|| transition.prior_workspace_root.clone())
}

fn ensure_precommit_transition_consistency(
    session_id: &str,
    workspace_root: &Option<String>,
    run: &AgentRun,
    transition_id: &str,
    expected_state: RunCapabilityTransitionState,
) -> CommandResult<()> {
    let transition = run.capability_transition.as_ref().ok_or_else(|| {
        CommandError::SessionFailed(format!(
            "run {session_id} has no capability transition"
        ))
    })?;
    if transition.transition_id != transition_id || transition.state != expected_state {
        return Err(CommandError::SessionFailed(format!(
            "capability transition {transition_id} recovery state mismatch for {session_id}"
        )));
    }
    if !matches!(
        expected_state,
        RunCapabilityTransitionState::Requested
            | RunCapabilityTransitionState::Paused
            | RunCapabilityTransitionState::WorkspacePrepared
    ) {
        return Err(CommandError::SessionFailed(format!(
            "capability transition {transition_id} is not a pre-commit recovery state"
        )));
    }
    if run.capability_lease.as_ref().map(|lease| lease.revision)
        != Some(transition.from_revision)
        || workspace_root != &transition.prior_workspace_root
    {
        return Err(CommandError::SessionFailed(format!(
            "capability transition {transition_id} cannot roll back: active lease/workspace no longer matches revision {} and its prior route",
            transition.from_revision
        )));
    }
    if expected_state == RunCapabilityTransitionState::WorkspacePrepared
        && transition.prepared_workspace_root.is_none()
    {
        return Err(CommandError::SessionFailed(format!(
            "capability transition {transition_id} says workspace prepared but has no durable prepared route"
        )));
    }
    Ok(())
}

fn ensure_committed_transition_consistency(
    session_id: &str,
    workspace_root: &Option<String>,
    run: &AgentRun,
    transition_id: &str,
    expected_states: &[RunCapabilityTransitionState],
) -> CommandResult<()> {
    let transition = run.capability_transition.as_ref().ok_or_else(|| {
        CommandError::SessionFailed(format!(
            "run {session_id} has no capability transition"
        ))
    })?;
    if transition.transition_id != transition_id || !expected_states.contains(&transition.state) {
        return Err(CommandError::SessionFailed(format!(
            "capability transition {transition_id} recovery state mismatch for {session_id}"
        )));
    }
    let successor = transition.successor_lease.as_ref().ok_or_else(|| {
        CommandError::SessionFailed(format!(
            "capability transition {transition_id} has no durable successor lease"
        ))
    })?;
    if successor.revision != transition.to_revision
        || transition.to_revision != transition.from_revision.saturating_add(1)
        || run.capability_lease.as_ref() != Some(successor)
        || workspace_root != &expected_committed_workspace_root(transition)
    {
        return Err(CommandError::SessionFailed(format!(
            "capability transition {transition_id} committed authority does not match its durable successor lease/workspace"
        )));
    }
    Ok(())
}

pub(crate) fn validate_run_capability_transition_precommit_recovery(
    paths: &CodeDwellerPaths,
    session_id: &str,
    transition_id: &str,
    expected_state: RunCapabilityTransitionState,
) -> CommandResult<AgentRun> {
    let lock = session_write_lock(session_id)?;
    let _guard = lock.lock().map_err(|error| {
        CommandError::SessionFailed(format!("lock capability transition recovery validation: {error}"))
    })?;
    let session = read_session_file(&session_path(paths, session_id)?)?;
    let run = session.run.as_ref().ok_or_else(|| {
        CommandError::SessionFailed(format!("not a delegated run: {session_id}"))
    })?;
    ensure_precommit_transition_consistency(
        session_id,
        &session.workspace_root,
        run,
        transition_id,
        expected_state,
    )?;
    Ok(run.clone())
}

pub(crate) fn rollback_run_capability_transition_after_restart(
    paths: &CodeDwellerPaths,
    session_id: &str,
    transition_id: &str,
    expected_state: RunCapabilityTransitionState,
    reason: &str,
) -> CommandResult<AgentRun> {
    let lock = session_write_lock(session_id)?;
    let _guard = lock.lock().map_err(|error| {
        CommandError::SessionFailed(format!("lock capability transition recovery rollback: {error}"))
    })?;
    let path = session_path(paths, session_id)?;
    let mut session = read_session_file(&path)?;
    {
        let run = session.run.as_ref().ok_or_else(|| {
            CommandError::SessionFailed(format!("not a delegated run: {session_id}"))
        })?;
        ensure_precommit_transition_consistency(
            session_id,
            &session.workspace_root,
            run,
            transition_id,
            expected_state,
        )?;
    }
    let run = session.run.as_mut().expect("run validated above");
    let transition = run
        .capability_transition
        .as_mut()
        .expect("transition validated above");
    transition.state = RunCapabilityTransitionState::Failed;
    transition.failure = Some(reason.to_string());
    transition.updated_at = Local::now().to_rfc3339();
    run.status = match transition.prior_status {
        RunStatus::Working | RunStatus::Correcting => RunStatus::WaitingCapacity,
        prior => prior,
    };
    run.active_request_id = None;
    run.active_assistant_message_id = None;
    run.finished_at = None;
    run.last_activity_at = transition.updated_at.clone();
    let updated = run.clone();
    write_session_side_channel(paths, &mut session)?;
    Ok(updated)
}

pub(crate) fn validate_run_capability_transition_committed_recovery(
    paths: &CodeDwellerPaths,
    session_id: &str,
    transition_id: &str,
) -> CommandResult<AgentRun> {
    let lock = session_write_lock(session_id)?;
    let _guard = lock.lock().map_err(|error| {
        CommandError::SessionFailed(format!("lock capability transition committed recovery: {error}"))
    })?;
    let session = read_session_file(&session_path(paths, session_id)?)?;
    let run = session.run.as_ref().ok_or_else(|| {
        CommandError::SessionFailed(format!("not a delegated run: {session_id}"))
    })?;
    ensure_committed_transition_consistency(
        session_id,
        &session.workspace_root,
        run,
        transition_id,
        &[
            RunCapabilityTransitionState::LeaseCommitted,
            RunCapabilityTransitionState::Resumed,
        ],
    )?;
    Ok(run.clone())
}

pub(crate) fn validate_run_capability_transition_failed_recovery(
    paths: &CodeDwellerPaths,
    session_id: &str,
    transition_id: &str,
) -> CommandResult<AgentRun> {
    let lock = session_write_lock(session_id)?;
    let _guard = lock.lock().map_err(|error| {
        CommandError::SessionFailed(format!("lock capability transition failed recovery: {error}"))
    })?;
    let session = read_session_file(&session_path(paths, session_id)?)?;
    let run = session.run.as_ref().ok_or_else(|| {
        CommandError::SessionFailed(format!("not a delegated run: {session_id}"))
    })?;
    let transition = run.capability_transition.as_ref().ok_or_else(|| {
        CommandError::SessionFailed(format!(
            "run {session_id} has no capability transition"
        ))
    })?;
    if transition.transition_id != transition_id
        || transition.state != RunCapabilityTransitionState::Failed
        || run.capability_lease.as_ref().map(|lease| lease.revision)
            != Some(transition.from_revision)
        || session.workspace_root != transition.prior_workspace_root
    {
        return Err(CommandError::SessionFailed(format!(
            "failed capability transition {transition_id} no longer matches its old lease/workspace"
        )));
    }
    Ok(run.clone())
}

pub(crate) fn begin_run_capability_transition(
    paths: &CodeDwellerPaths,
    session_id: &str,
    transition: RunCapabilityTransition,
) -> CommandResult<AgentRun> {
    let lock = session_write_lock(session_id)?;
    let _guard = lock.lock().map_err(|error| {
        CommandError::SessionFailed(format!("lock capability transition start: {error}"))
    })?;
    let path = session_path(paths, session_id)?;
    let mut session = read_session_file(&path)?;
    let active_workspace_root = session.workspace_root.clone();
    let run = session.run.as_mut().ok_or_else(|| {
        CommandError::SessionFailed(format!("not a delegated run: {session_id}"))
    })?;
    if run.status.is_terminal() {
        return Err(CommandError::SessionFailed(format!(
            "run {session_id} cannot change capability while it is {}",
            run.status.as_str()
        )));
    }
    let lease = run.capability_lease.as_ref().ok_or_else(|| {
        CommandError::SessionFailed(format!(
            "delegated run {session_id} has no capability lease"
        ))
    })?;
    let successor = transition.successor_lease.as_ref().ok_or_else(|| {
        CommandError::SessionFailed(format!(
            "capability transition {} has no durable successor lease",
            transition.transition_id
        ))
    })?;
    if transition.schema_version != RUN_CAPABILITY_TRANSITION_SCHEMA_VERSION
        || transition.from_revision != lease.revision
        || transition.to_revision != lease.revision.saturating_add(1)
        || successor.revision != transition.to_revision
        || successor.requested_profile != transition.requested_profile
        || successor.requested_requirements != transition.requested_requirements
        || transition.prior_workspace_root != active_workspace_root
    {
        return Err(CommandError::SessionFailed(format!(
            "capability transition revision/route mismatch for {session_id}: active {}, requested {} -> {}",
            lease.revision, transition.from_revision, transition.to_revision
        )));
    }
    if run
        .capability_transition
        .as_ref()
        .is_some_and(|current| current.state.is_pending())
    {
        return Err(CommandError::SessionFailed(format!(
            "run {session_id} already has a capability transition in progress"
        )));
    }
    run.capability_transition = Some(transition);
    run.last_activity_at = Local::now().to_rfc3339();
    let updated = run.clone();
    write_session_side_channel(paths, &mut session)?;
    Ok(updated)
}

pub(crate) fn advance_run_capability_transition(
    paths: &CodeDwellerPaths,
    session_id: &str,
    transition_id: &str,
    expected: &[RunCapabilityTransitionState],
    state: RunCapabilityTransitionState,
    prepared_workspace_root: Option<&str>,
    failure: Option<&str>,
) -> CommandResult<AgentRun> {
    let lock = session_write_lock(session_id)?;
    let _guard = lock.lock().map_err(|error| {
        CommandError::SessionFailed(format!("lock capability transition update: {error}"))
    })?;
    let path = session_path(paths, session_id)?;
    let mut session = read_session_file(&path)?;
    let run = session.run.as_mut().ok_or_else(|| {
        CommandError::SessionFailed(format!("not a delegated run: {session_id}"))
    })?;
    let transition = run.capability_transition.as_mut().ok_or_else(|| {
        CommandError::SessionFailed(format!(
            "run {session_id} has no capability transition"
        ))
    })?;
    if transition.transition_id != transition_id || !expected.contains(&transition.state) {
        return Err(CommandError::SessionFailed(format!(
            "capability transition state mismatch for {session_id}"
        )));
    }
    transition.state = state;
    if let Some(root) = prepared_workspace_root {
        transition.prepared_workspace_root = Some(root.to_string());
    }
    transition.failure = failure.map(str::to_string);
    transition.updated_at = Local::now().to_rfc3339();
    run.last_activity_at = transition.updated_at.clone();
    let updated = run.clone();
    write_session_side_channel(paths, &mut session)?;
    Ok(updated)
}

/// Atomically install a validated successor lease and, when isolation was
/// newly provisioned, route the same run session into that private workspace.
pub(crate) fn commit_run_capability_transition(
    paths: &CodeDwellerPaths,
    session_id: &str,
    transition_id: &str,
    successor: RunCapabilityLease,
    prepared_workspace_root: Option<&str>,
) -> CommandResult<AgentRun> {
    let lock = session_write_lock(session_id)?;
    let _guard = lock.lock().map_err(|error| {
        CommandError::SessionFailed(format!("lock capability transition commit: {error}"))
    })?;
    let path = session_path(paths, session_id)?;
    let mut session = read_session_file(&path)?;
    let active_workspace_root = session.workspace_root.clone();
    let run = session.run.as_mut().ok_or_else(|| {
        CommandError::SessionFailed(format!("not a delegated run: {session_id}"))
    })?;
    let transition = run.capability_transition.as_mut().ok_or_else(|| {
        CommandError::SessionFailed(format!(
            "run {session_id} has no capability transition"
        ))
    })?;
    if transition.transition_id != transition_id
        || !matches!(
            transition.state,
            RunCapabilityTransitionState::Paused
                | RunCapabilityTransitionState::WorkspacePrepared
        )
    {
        return Err(CommandError::SessionFailed(format!(
            "capability transition {transition_id} is not ready to commit"
        )));
    }
    let active_revision = run.capability_lease.as_ref().map(|lease| lease.revision);
    let journaled_successor = transition.successor_lease.as_ref().ok_or_else(|| {
        CommandError::SessionFailed(format!(
            "capability transition {transition_id} has no durable successor lease"
        ))
    })?;
    if active_revision != Some(transition.from_revision)
        || successor.revision != transition.to_revision
        || successor.revision != transition.from_revision.saturating_add(1)
        || journaled_successor != &successor
        || active_workspace_root != transition.prior_workspace_root
    {
        return Err(CommandError::SessionFailed(format!(
            "capability transition {transition_id} lost its revision precondition"
        )));
    }
    match transition.state {
        RunCapabilityTransitionState::WorkspacePrepared => {
            if transition.prepared_workspace_root.as_deref() != prepared_workspace_root {
                return Err(CommandError::SessionFailed(format!(
                    "capability transition {transition_id} prepared route does not match its durable journal"
                )));
            }
        }
        RunCapabilityTransitionState::Paused => {
            if prepared_workspace_root.is_some() || transition.prepared_workspace_root.is_some() {
                return Err(CommandError::SessionFailed(format!(
                    "capability transition {transition_id} cannot activate an unjournaled prepared route"
                )));
            }
        }
        _ => unreachable!("state checked above"),
    }
    session.workspace_root = expected_committed_workspace_root(transition);
    run.capability_lease = Some(successor);
    // The previous immutable Worker Result remains historical evidence, but a
    // successor capability lease is a new authority epoch. A result published
    // under the prior lease must not stay selected for review/discard under the
    // new lease; the next reviewable turn publishes and binds fresh evidence.
    run.review_result_revision = None;
    transition.state = RunCapabilityTransitionState::LeaseCommitted;
    transition.failure = None;
    transition.updated_at = Local::now().to_rfc3339();
    run.last_activity_at = transition.updated_at.clone();
    let updated = run.clone();
    // F1: keep the run's recorded assignment in step with the committed lease
    // and route in the same write. Best-effort: a drifted assignment is
    // re-derived by capability revision on the next reconciliation.
    let mut workspace_state = SessionWorkspaceState::from_session(&session);
    match crate::workspace_assignment::reconcile_session_state(paths, &mut workspace_state) {
        Ok(_) => {
            workspace_state.apply_to(&mut session);
        }
        Err(error) => eprintln!(
            "[workspace-assignment] assignment refresh for {session_id} deferred: {error}"
        ),
    }
    write_session_side_channel(paths, &mut session)?;
    Ok(updated)
}

pub(crate) fn finish_run_capability_transition(
    paths: &CodeDwellerPaths,
    session_id: &str,
    transition_id: &str,
) -> CommandResult<AgentRun> {
    let lock = session_write_lock(session_id)?;
    let _guard = lock.lock().map_err(|error| {
        CommandError::SessionFailed(format!("lock capability transition finish: {error}"))
    })?;
    let path = session_path(paths, session_id)?;
    let mut session = read_session_file(&path)?;
    {
        let run = session.run.as_ref().ok_or_else(|| {
            CommandError::SessionFailed(format!("not a delegated run: {session_id}"))
        })?;
        ensure_committed_transition_consistency(
            session_id,
            &session.workspace_root,
            run,
            transition_id,
            &[RunCapabilityTransitionState::LeaseCommitted],
        )?;
    }
    let run = session.run.as_mut().ok_or_else(|| {
        CommandError::SessionFailed(format!("not a delegated run: {session_id}"))
    })?;
    let transition = run.capability_transition.as_mut().ok_or_else(|| {
        CommandError::SessionFailed(format!(
            "run {session_id} has no capability transition"
        ))
    })?;
    transition.state = RunCapabilityTransitionState::Resumed;
    transition.failure = None;
    transition.updated_at = Local::now().to_rfc3339();
    run.status = RunStatus::WaitingCapacity;
    run.active_request_id = None;
    run.active_assistant_message_id = None;
    run.finished_at = None;
    run.last_activity_at = transition.updated_at.clone();
    let updated = run.clone();
    write_session_side_channel(paths, &mut session)?;
    Ok(updated)
}

pub(crate) fn fail_run_capability_transition(
    paths: &CodeDwellerPaths,
    session_id: &str,
    transition_id: &str,
    reason: &str,
) -> CommandResult<AgentRun> {
    let lock = session_write_lock(session_id)?;
    let _guard = lock.lock().map_err(|error| {
        CommandError::SessionFailed(format!("lock capability transition failure: {error}"))
    })?;
    let path = session_path(paths, session_id)?;
    let mut session = read_session_file(&path)?;
    let run = session.run.as_mut().ok_or_else(|| {
        CommandError::SessionFailed(format!("not a delegated run: {session_id}"))
    })?;
    let transition = run.capability_transition.as_mut().ok_or_else(|| {
        CommandError::SessionFailed(format!(
            "run {session_id} has no capability transition"
        ))
    })?;
    if transition.transition_id != transition_id {
        return Err(CommandError::SessionFailed(format!(
            "capability transition id mismatch for {session_id}"
        )));
    }
    if transition.state == RunCapabilityTransitionState::LeaseCommitted {
        return Err(CommandError::SessionFailed(format!(
            "capability transition {transition_id} already committed its successor lease"
        )));
    }
    transition.state = RunCapabilityTransitionState::Failed;
    transition.failure = Some(reason.to_string());
    transition.updated_at = Local::now().to_rfc3339();
    run.status = match transition.prior_status {
        RunStatus::Working | RunStatus::Correcting => RunStatus::WaitingCapacity,
        prior => prior,
    };
    run.active_request_id = None;
    run.active_assistant_message_id = None;
    run.finished_at = None;
    run.last_activity_at = transition.updated_at.clone();
    let updated = run.clone();
    write_session_side_channel(paths, &mut session)?;
    Ok(updated)
}

/// Bind the immutable result that owns taken-over workspace finalization.
///
/// Publication and this session write are separate durable operations. A retry
/// may therefore bind the same revision again after a crash, but it may never
/// redirect an already-bound takeover to a different immutable result.
pub(crate) fn bind_takeover_result_revision(
    paths: &CodeDwellerPaths,
    session_id: &str,
    revision: u32,
) -> CommandResult<AgentRun> {
    let session_lock = session_write_lock(session_id)?;
    let _guard = session_lock.lock().map_err(|error| {
        CommandError::SessionFailed(format!("lock takeover result binding: {error}"))
    })?;
    let path = session_path(paths, session_id)?;
    let mut session = read_session_file(&path)?;
    let run = session.run.as_mut().ok_or_else(|| {
        CommandError::SessionFailed(format!("not a delegated run: {session_id}"))
    })?;
    if run.status != RunStatus::TakenOver {
        return Err(CommandError::SessionFailed(format!(
            "run {session_id} is {:?}, not taken over",
            run.status
        )));
    }
    if let Some(bound) = run.takeover_result_revision {
        if bound != revision {
            return Err(CommandError::SessionFailed(format!(
                "run {session_id} takeover is already bound to Worker Result {bound}, not {revision}"
            )));
        }
        return Ok(run.clone());
    }
    run.takeover_result_revision = Some(revision);
    run.last_activity_at = Local::now().to_rfc3339();
    let updated = run.clone();
    write_session_side_channel(paths, &mut session)?;
    Ok(updated)
}


/// Bind the immutable result that authorizes explicit discard of a stopped or
/// failed run whose transcript remains durable. Retries may re-bind the same
/// revision, but may never redirect the run to different discard evidence.
pub(crate) fn bind_discard_result_revision(
    paths: &CodeDwellerPaths,
    session_id: &str,
    revision: u32,
) -> CommandResult<AgentRun> {
    let session_lock = session_write_lock(session_id)?;
    let _guard = session_lock.lock().map_err(|error| {
        CommandError::SessionFailed(format!("lock discard result binding: {error}"))
    })?;
    let path = session_path(paths, session_id)?;
    let mut session = read_session_file(&path)?;
    let run = session.run.as_mut().ok_or_else(|| {
        CommandError::SessionFailed(format!("not a delegated run: {session_id}"))
    })?;
    if !matches!(run.status, RunStatus::Stopped | RunStatus::Failed) {
        return Err(CommandError::SessionFailed(format!(
            "run {session_id} is {:?}, not stopped or failed",
            run.status
        )));
    }
    if let Some(bound) = run.review_result_revision {
        if bound != revision {
            return Err(CommandError::SessionFailed(format!(
                "run {session_id} discard is already bound to Worker Result {bound}, not {revision}"
            )));
        }
        return Ok(run.clone());
    }
    run.review_result_revision = Some(revision);
    run.last_activity_at = Local::now().to_rfc3339();
    let updated = run.clone();
    write_session_side_channel(paths, &mut session)?;
    Ok(updated)
}

/// Recognize the backend's pre-inference failure record, including existing
/// failed delegations. Missing workspace authority alone proves nothing.
const INITIALIZATION_DISCARD_RECEIPT: &str = "Initialization failure discarded: no workspace, execution, or retained result was created. Nothing was accepted or integrated.";

fn is_unassigned_initialization_failure(session: &SessionData, discarded: bool) -> bool {
    let Some(run) = session.run.as_ref() else { return false; };
    let Some(target) = run.target_binding.as_ref() else { return false; };
    let Some(lease) = run.capability_lease.as_ref() else { return false; };
    let expected_status = if discarded { RunStatus::Completed } else { RunStatus::Failed };
    if run.status != expected_status || lease.revision != 1 || run.correction_round != 0
        || run.active_request_id.is_some() || run.active_assistant_message_id.is_some()
        || run.capability_transition.is_some() || run.review_result_revision.is_some()
        || run.takeover_result_revision.is_some() || session.workspace_assignment.is_some()
        || session.active_takeover_run_id.is_some() || session.execution_hold.is_some()
        || session.workspace_root.as_deref() != Some(target.effective_workspace_root.as_str())
        || session.token_count != 0 || session.context_size != 0
        || session.messages.len() != if discarded { 2 } else { 1 }
    {
        return false;
    }
    if discarded {
        let receipt = &session.messages[1];
        if receipt.id != format!("run-init-discard:{}", session.session_id)
            || receipt.content != INITIALIZATION_DISCARD_RECEIPT
            || receipt.role != "assistant" || receipt.request_id.is_some()
            || receipt.tool_timeline.is_some() || receipt.native_tool_transcript.is_some()
            || !receipt.produced_artifact_paths.is_empty()
        {
            return false;
        }
    }
    let message = &session.messages[0];
    let isolation = message.id == format!("run-isolation:{}", session.session_id)
        && (message.content.starts_with("Run failed: required_isolation_unavailable: ")
            || message.content.starts_with("Run failed: worker workspace isolation failed"));
    let assignment = message.id == format!("run-assignment:{}", session.session_id)
        && message.content.starts_with("Run failed: its workspace assignment could not be recorded");
    (isolation || assignment) && message.role == "assistant" && message.request_id.is_none()
        && message.tool_timeline.is_none() && message.native_tool_transcript.is_none()
        && message.produced_artifact_paths.is_empty()
}

pub(crate) fn is_unstarted_delegation_failure(paths: &CodeDwellerPaths, run_id: &str) -> CommandResult<bool> {
    let session = read_session_file(&session_path(paths, run_id)?)?;
    Ok(is_unassigned_initialization_failure(&session, false))
}

/// Read the durable host discard receipt, including existing records written
/// before the workspace projection recognized this disposition. This is
/// display evidence only; it does not authorize source or execution access.
pub(crate) fn is_discarded_initialization_failure(paths: &CodeDwellerPaths, run_id: &str) -> CommandResult<bool> {
    let session = read_session_file(&session_path(paths, run_id)?)?;
    Ok(is_unassigned_initialization_failure(&session, true))
}

/// Caller holds the parent transaction lock and proves absence of retained
/// workspace/result/execution state. Recheck ownership and the child state
/// under its lock before committing the logical discard and audit message.
pub(crate) fn discard_unstarted_delegation(paths: &CodeDwellerPaths, parent_session_id: &str, run_id: &str) -> CommandResult<AgentRun> {
    let lock = session_write_lock(run_id)?;
    let _guard = lock.lock().map_err(|error| CommandError::SessionFailed(format!("lock unstarted discard: {error}")))?;
    set_run_status_locked(paths, run_id, RunStatus::Completed, Some(&[RunStatus::Failed]), None, Some(parent_session_id))?
        .ok_or_else(|| CommandError::SubAgentFailed(format!("run {run_id} is no longer an unassigned initialization failure")))
}

pub(crate) fn set_run_status(
    paths: &CodeDwellerPaths,
    session_id: &str,
    status: RunStatus,
) -> CommandResult<AgentRun> {
    let session_lock = session_write_lock(session_id)?;
    let _guard = session_lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock run status: {error}")))?;
    set_run_status_locked(paths, session_id, status, None, None, None)?.ok_or_else(|| {
        CommandError::SessionFailed(format!(
            "run {session_id} is already final and cannot transition to {}",
            status.as_str()
        ))
    })
}

/// Compare-and-set one run lifecycle status under the run-session lock.
/// `None` means another transition won before this caller reached the durable
/// write. Completed and TakenOver are permanent regardless of `expected`.
pub(crate) fn transition_run_status(
    paths: &CodeDwellerPaths,
    session_id: &str,
    expected: &[RunStatus],
    status: RunStatus,
) -> CommandResult<Option<AgentRun>> {
    let session_lock = session_write_lock(session_id)?;
    let _guard = session_lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock run transition: {error}")))?;
    set_run_status_locked(paths, session_id, status, Some(expected), None, None)
}

/// Resume a Paused run only when this exact unread inbox item carries explicit
/// durable resume authorization. The status transition and authorization
/// resolution are committed in the same session write.
pub(crate) fn transition_paused_resume(
    paths: &CodeDwellerPaths,
    session_id: &str,
    message_id: &str,
) -> CommandResult<Option<AgentRun>> {
    let session_lock = session_write_lock(session_id)?;
    let _guard = session_lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock paused resume transition: {error}")))?;
    let path = session_path(paths, session_id)?;
    let session = read_session_file(&path)?;
    let Some(run) = session.run.as_ref() else {
        return Err(CommandError::SessionFailed(format!(
            "not a delegated run: {session_id}"
        )));
    };
    if run.status != RunStatus::Stopped {
        return Ok(None);
    }
    let Some(correction) = session
        .inbox
        .as_ref()
        .and_then(|inbox| {
            inbox.items.iter().find_map(|item| {
                (item.message_id.as_deref() == Some(message_id)
                    && !matches!(item.state, crate::session_inbox::InputState::Consumed { .. }))
                .then(|| item.paused_resume.as_ref().map(|authorization| authorization.correction))
                .flatten()
            })
        })
    else {
        return Ok(None);
    };
    set_run_status_locked(
        paths,
        session_id,
        if correction {
            RunStatus::Correcting
        } else {
            RunStatus::WaitingCapacity
        },
        Some(&[RunStatus::Stopped]),
        Some(message_id),
        None,
    )
}

fn set_run_status_locked(
    paths: &CodeDwellerPaths,
    session_id: &str,
    status: RunStatus,
    expected: Option<&[RunStatus]>,
    paused_resume_message_id: Option<&str>,
    unstarted_discard_parent: Option<&str>,
) -> CommandResult<Option<AgentRun>> {
    let path = session_path(paths, session_id)?;
    let mut session = read_session_file(&path)?;
    if let Some(parent) = unstarted_discard_parent {
        if !is_unassigned_initialization_failure(&session, false)
            || !session.run.as_ref().is_some_and(|run| run.parent_session_id == parent)
        {
            return Ok(None);
        }
    }
    let Some(run) = session.run.as_mut() else {
        return Err(CommandError::SessionFailed(format!(
            "not a delegated run: {session_id}"
        )));
    };
    if matches!(run.status, RunStatus::Completed | RunStatus::TakenOver)
        && run.status != status
    {
        return Ok(None);
    }
    if expected.is_some_and(|allowed| !allowed.contains(&run.status)) {
        return Ok(None);
    }
    if let Some(message_id) = paused_resume_message_id {
        if session.execution_hold.is_some() {
            return Ok(None);
        }
        let authorized = session.inbox.as_ref().is_some_and(|inbox| {
            inbox.items.iter().any(|item| {
                item.message_id.as_deref() == Some(message_id)
                    && item.paused_resume.is_some()
                    && !matches!(item.state, crate::session_inbox::InputState::Consumed { .. })
            })
        });
        if !authorized {
            return Ok(None);
        }
    }
    #[cfg(test)]
    if let Ok(mut fail_for) = FAIL_RUN_STATUS_WRITE_FOR.get_or_init(Default::default).lock() {
        if fail_for.as_deref() == Some(session_id) {
            *fail_for = None;
            return Err(CommandError::SessionFailed(
                "injected run-status persistence failure".to_string(),
            ));
        }
    }
    if status == RunStatus::Correcting {
        run.correction_round = run.correction_round.saturating_add(1);
        // The previous immutable result remains stored, but it is no longer
        // the result under review once correction work begins. The successor
        // turn must publish and bind a fresh revision before review resumes.
        run.review_result_revision = None;
    }
    run.status = status;
    run.last_activity_at = Local::now().to_rfc3339();
    if !matches!(status, RunStatus::Working | RunStatus::Correcting) {
        // Nothing is in flight in any other state, and a stale request id would
        // make the roster claim a finished run is still working.
        if let Some(id) = run.active_assistant_message_id.as_deref() {
            if let Some(message) = session.messages.iter_mut().find(|message| message.id == id) {
                if matches!(status, RunStatus::Stopped | RunStatus::TakenOver) {
                    message.status = Some("stopped".to_string());
                    message.stopped = Some(true);
                }
            }
        }
        run.active_request_id = None;
        run.active_assistant_message_id = None;
    }
    if status.is_terminal() {
        run.finished_at = Some(run.last_activity_at.clone());
    } else {
        run.finished_at = None;
    }
    if paused_resume_message_id.is_some()
        || matches!(status, RunStatus::Completed | RunStatus::TakenOver)
    {
        if let Some(inbox) = session.inbox.as_mut() {
            for item in &mut inbox.items {
                if paused_resume_message_id.is_some()
                    && item.priority == crate::session_inbox::InputPriority::AgentInterrupt
                    && item.state.is_unread()
                    && item.paused_resume.is_some()
                {
                    item.priority = if item.kind == crate::session_inbox::InputKind::Human {
                        crate::session_inbox::InputPriority::Now
                    } else {
                        crate::session_inbox::InputPriority::Normal
                    };
                }
                item.paused_resume = None;
            }
        }
    }
    let updated = run.clone();
    if unstarted_discard_parent.is_some() {
        session.messages.push(PersistedMessage::agent_turn(
            format!("run-init-discard:{session_id}"), "assistant",
            INITIALIZATION_DISCARD_RECEIPT,
        ));
    }
    write_session_side_channel(paths, &mut session)?;
    Ok(Some(updated))
}

#[tauri::command]
pub fn create_session(
    paths: State<'_, CodeDwellerPaths>,
    session_state: State<'_, crate::secret_session::SecretSessionState>,
    autonomous: State<'_, crate::autonomous::AutonomousState>,
    interaction_mode: Option<String>,
) -> CommandResult<SessionData> {
    let session = create_ordinary_session(paths.inner(), interaction_mode.as_deref())?;
    autonomous.seed_permission_mode(&session.session_id, &session.permission_mode);
    // A freshly created session starts untainted and becomes the active session
    // (F3 `/new` lifecycle): clears taint for the new id and resets egress mode.
    session_state.note_new_session(&session.session_id);
    Ok(session)
}

fn create_ordinary_session(paths: &CodeDwellerPaths, interaction_mode: Option<&str>) -> CommandResult<SessionData> {
    let default_mode = crate::boot::default_permission_mode(paths);
    let mut session = blank_session_with_permission_mode(&default_mode);
    session.interaction_mode = normalize_interaction_mode(interaction_mode.unwrap_or("caveman"));
    let preferences = crate::soul_registry::soul_model_preferences(
        paths,
        crate::soul_registry::main_id_for_mode(Some(&session.interaction_mode)),
    )?;
    if let Some(preference) = preferences.first().cloned() {
        // A Soul is only the starting preference. The session owns this copy
        // from creation onward; subsequent Soul edits cannot rewrite it.
        session.set_model_binding(false, Some(preference.model_binding));
        session.caveman_reasoning_effort = Some(preference.reasoning_effort.unwrap_or_default());
        session.soul_reasoning_preference_seeded = true;
        session.soul_model_fallback = preferences;
    }
    ensure_main_agent_identity(paths, &mut session)?;
    write_session_atomic(paths, &mut session)?;
    Ok(session)
}

fn title_for_transcript_save(existing: Option<&SessionData>, proposed: &str) -> (String, bool) {
    match existing {
        Some(locked) if locked.title_locked => (locked.title.clone(), true),
        _ => (non_empty_title(proposed), false),
    }
}

fn apply_final_title(
    session: &mut SessionData,
    proposed: &str,
    generated_title: bool,
    expected_title: Option<&str>,
) -> bool {
    if generated_title && (session.title_locked || expected_title != Some(session.title.as_str())) {
        return false;
    }
    session.title = non_empty_title(proposed);
    session.title_locked = true;
    true
}

#[cfg(test)]
mod permanent_session_title_tests {
    use super::*;

    #[test]
    fn first_model_title_locks_and_late_model_titles_cannot_replace_it() {
        let mut session = blank_session();
        session.title = "first words from prompt".into();
        assert!(apply_final_title(&mut session, "Verified Flint LSP integration", true, Some("first words from prompt")));
        assert!(session.title_locked);
        let restored: SessionData = serde_json::from_value(
            serde_json::to_value(&session).expect("serialize locked title"),
        ).expect("reload locked title");
        assert!(restored.title_locked, "title lock must survive a restart");
        assert!(!apply_final_title(&mut session, "Model output limit reached", true, Some("first words from prompt")));
        assert_eq!(session.title, "Verified Flint LSP integration");
        assert_eq!(
            title_for_transcript_save(Some(&session), "stale message derived title"),
            ("Verified Flint LSP integration".to_string(), true),
        );
    }

    #[test]
    fn manual_rename_wins_over_pending_model_generation_and_stale_saves() {
        let mut session = blank_session();
        session.title = "first words from prompt".into();
        assert!(apply_final_title(&mut session, "My chosen title", false, None));
        assert!(!apply_final_title(&mut session, "Late model result", true, Some("first words from prompt")));
        assert_eq!(title_for_transcript_save(Some(&session), "stale title").0, "My chosen title");
    }

    #[test]
    fn competing_title_update_must_still_match_the_current_placeholder() {
        let mut session = blank_session();
        session.title = "new placeholder".into();
        assert!(!apply_final_title(&mut session, "Late result", true, Some("old placeholder")));
        assert!(!session.title_locked);
    }
}

#[tauri::command]
pub fn save_session(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    vault: State<'_, std::sync::Arc<crate::secret_vault::SecretVault>>,
    session_state: State<'_, crate::secret_session::SecretSessionState>,
    session: SessionSaveInput,
) -> CommandResult<SessionData> {
    let vault: &crate::secret_vault::SecretVault = &vault;
    let session_id = session.session_id.clone();
    let data = match commit_session_save(paths.inner(), vault, session) {
        Ok(data) => data,
        Err(error) if error.is_session_write_failure() => {
            // Session save carries the user's conversation: a write failure must not
            // be silently swallowed. Surface it through the existing error-notification
            // plumbing (activates the SESSION_WRITE_FAILED meta) before propagating.
            let _ = crate::execution_stream::emit_execution_event(
                &app,
                paths.inner(),
                &crate::execution_stream::ExecutionEvent {
                    event_type: crate::execution_stream::ExecutionEventType::ErrorOccurred,
                    payload: json!({
                        "module": "sessions",
                        "code": "SESSION_WRITE_FAILED",
                        "message": format!("{error:?}"),
                    }),
                },
            );
            return Err(error);
        }
        Err(error) => return Err(error),
    };
    session_state.note_active_session(&session_id);
    Ok(data)
}

/// The whole of a renderer save except the Tauri-shaped edges (the failure
/// event and the active-session note).
///
/// Split out because the concurrency contract this function enforces — the
/// revision guard, the backend-owned fields a payload may not author — had no
/// test coverage at all while it was reachable only as a `#[tauri::command]`
/// needing an `AppHandle`. A rule nothing can exercise is a rule that decays.
fn preserve_scheduled_failure_records(
    incoming: &mut Vec<PersistedMessage>,
    stored: &SessionData,
) {
    for (stored_index, record) in stored.messages.iter().enumerate() {
        if record.role != "host"
            || record.record_kind.as_deref() != Some(SCHEDULED_FAILURE_RECORD_KIND)
            || record.status.as_deref() != Some("error")
            || !record.request_id.as_deref().is_some_and(|request_id| {
                request_id.starts_with(&format!("automation-{}-", stored.session_id))
                    && record.id == format!("automation-assistant:{request_id}")
            })
        {
            continue;
        }
        if let Some(index) = incoming.iter().position(|item| item.id == record.id) {
            // The frontend serializes host evidence as a user message and
            // strips its recordKind. An ordinary save cannot demote or alter
            // this backend-authored diagnostic.
            incoming[index] = record.clone();
        } else {
            // The UI may omit host cards from a save snapshot entirely.
            // Reinsert at the original transcript boundary, not at the end,
            // preserving the chronology of failed and successful Pulse ranks.
            let after_prior = stored.messages[..stored_index].iter().rev()
                .find_map(|prior| incoming.iter().position(|item| item.id == prior.id))
                .map(|index| index + 1);
            let before_next = stored.messages[stored_index + 1..].iter()
                .find_map(|next| incoming.iter().position(|item| item.id == next.id));
            let insert_at = after_prior.or(before_next).unwrap_or(incoming.len());
            incoming.insert(insert_at, record.clone());
        }
    }
}

pub(crate) fn commit_session_save(
    paths: &CodeDwellerPaths,
    vault: &crate::secret_vault::SecretVault,
    session: SessionSaveInput,
) -> CommandResult<SessionData> {
    // A degraded load returns an in-memory redacted copy. Do not let an
    // ordinary renderer save replace the original transcript with that view.
    if vault.index_is_untrusted() {
        return Err(CommandError::SecretVaultFailed(
            "secret vault index is untrusted; conversation is available read-only until vault recovery".to_string(),
        ));
    }
    let session_lock = session_write_lock(&session.session_id)?;
    let _session_guard = session_lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock session write: {error}")))?;
    let path = session_path(&paths, &session.session_id)?;
    // Only genuine absence permits a first save. An unreadable or corrupt
    // existing session must not be replaced with a fresh renderer snapshot.
    let existing = match fs::metadata(&path) {
        Ok(metadata) if metadata.is_file() => Some(read_session_file(&path)?),
        Ok(_) => {
            return Err(CommandError::SessionFailed(format!(
                "session save target is not a file: {}",
                path.display()
            )));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(CommandError::SessionFailed(format!(
                "inspect session save target {}: {error}",
                path.display()
            )));
        }
    };
    // Chat Run Ownership and Save Integrity §6 step 1 (I2): a run that finishes
    // after the user navigated away used to resolve its target session at save
    // time and overwrite whatever was current. The caller now states the
    // revision it read; a moved revision means someone else wrote in between,
    // so reject rather than clobber. `None` preserves last-writer-wins for
    // callers not yet converted.
    let on_disk_revision = existing.as_ref().map(|session| session.revision).unwrap_or(0);
    check_revision_guard(session.expected_revision, on_disk_revision, &session.session_id)?;
    let is_rewind = session.rewind_from_message_id.is_some();
    let stamped_model = resolve_model_stamp(
        session.token_count,
        session.context_size,
        (session.model_id, session.model_route, session.model_context_max),
        existing.as_ref(),
    );
    let created_at = existing
        .as_ref()
        .map(|session| session.created_at.clone())
        .unwrap_or_else(|| Local::now().to_rfc3339());
    let mut messages = session.messages;
    // Save-boundary validation: timelines arriving from the frontend deserialize
    // through the same validating path, but in-process callers (and future
    // runtime assembly) may not, so re-validate and quarantine before writing.
    quarantine_invalid_message_timelines(&mut messages);
    let mut inbox = existing.as_ref().and_then(|stored| stored.inbox.clone());
    if let Some(rewind_id) = session.rewind_from_message_id.as_deref() {
        // A rewind is destructive: don't run the normal conflict-recovery
        // merge, which would reattach the very branch being discarded.
        if session.expected_revision.is_none() {
            return Err(CommandError::InvalidInput(
                "Editing a previous message requires a session revision.".to_string(),
            ));
        }
        let stored = existing.as_ref().ok_or_else(|| CommandError::InvalidInput(
            "Cannot rewind a session that has no saved transcript.".to_string(),
        ))?;
        let boundary = stored.messages.iter().position(|message| {
            message.id == rewind_id && message.role == "user"
        }).ok_or_else(|| CommandError::InvalidInput(
            "The edited Human message no longer exists in this session.".to_string(),
        ))?;
        if messages.iter().filter(|message| message.id == rewind_id && message.role == "user").count() != 1 {
            return Err(CommandError::InvalidInput(
                "The rewritten transcript must contain exactly one edited Human message.".to_string(),
            ));
        }
        let discarded_ids: std::collections::HashSet<&str> = stored.messages[boundary + 1..]
            .iter().map(|message| message.id.as_str()).collect();
        if messages.iter().any(|message| discarded_ids.contains(message.id.as_str())) {
            return Err(CommandError::InvalidInput(
                "The rewritten transcript still contains a discarded-branch message.".to_string(),
            ));
        }
        if let Some(inbox) = inbox.as_mut() {
            let discarded_items: Vec<(String, String)> = inbox.items.iter()
                .filter(|item| item.kind == crate::session_inbox::InputKind::Human)
                .filter_map(|item| {
                    let message_id = item.message_id.as_ref()?;
                    discarded_ids.contains(message_id.as_str())
                        .then(|| (item.item_id.clone(), message_id.clone()))
                })
                .collect();
            for (item_id, message_id) in &discarded_items {
                let item = inbox.items.iter().find(|item| item.item_id == *item_id).unwrap();
                if !matches!(item.state, crate::session_inbox::InputState::Pending) {
                    return Err(CommandError::InvalidInput(format!(
                        "Cannot discard queued message {message_id} while another request owns it."
                    )));
                }
            }
            for (item_id, message_id) in discarded_items {
                inbox.retire(&item_id);
                if !inbox.deleted_queued_message_ids.contains(&message_id) {
                    inbox.deleted_queued_message_ids.push(message_id);
                    if inbox.deleted_queued_message_ids.len() > 512 {
                        inbox.deleted_queued_message_ids.remove(0);
                    }
                }
            }
        }
    }
    // Queue edits/deletions are backend-authoritative. A renderer save can be
    // prepared before the user changes a pending message and complete later;
    // even conflict recovery must not restore old words or a deleted bubble.
    if let Some(stored) = existing.as_ref() {
        if let Some(inbox) = inbox.as_ref() {
            messages.retain(|message| {
                !inbox.deleted_queued_message_ids.contains(&message.id)
            });
            for item in &inbox.items {
                if !item.state.is_unread() || !(item.kind == crate::session_inbox::InputKind::Human
                    || (stored.run.is_some() && item.kind == crate::session_inbox::InputKind::Agent && item.report_ids.is_empty())) {
                    continue;
                }
                let Some(id) = item.message_id.as_deref() else { continue };
                let Some(on_disk) = stored.messages.iter().find(|message| message.id == id) else { continue };
                if let Some(incoming) = messages.iter_mut().find(|message| message.id == id) {
                    incoming.content.clone_from(&on_disk.content);
                    incoming.model_content.clone_from(&on_disk.model_content);
                    incoming.attachments.clone_from(&on_disk.attachments);
                } else {
                    messages.push(on_disk.clone());
                }
            }
        }
    }
    if session.rewind_from_message_id.is_none() {
        if let Some(stored) = existing.as_ref() {
            preserve_scheduled_failure_records(&mut messages, stored);
        }
    }
    // Apply sanitization AFTER restoring authoritative queued content. Doing
    // it before this merge would reintroduce raw text after the vault gate.
    sanitize_persisted_messages(&mut messages, vault)?;
    let session_id = session.session_id;
    // F1 (plan §11): an assigned session's root is backend-projected from its
    // authoritative assignment. Explicit backend root commands move it; a
    // generic renderer save — possibly stale — cannot, or a later picker
    // activation would re-send the stale root and retarget the assignment.
    let assigned = existing
        .as_ref()
        .is_some_and(|stored| stored.workspace_assignment.is_some());
    let explicit_chat = existing.as_ref().is_some_and(|stored|
        stored.workspace_selection == Some(WorkspaceSelection::JustChatting));
    let workspace_root = if explicit_chat {
        None
    } else if assigned {
        existing.as_ref().and_then(|stored| stored.workspace_root.clone())
    } else {
        match normalize_workspace_root(session.workspace_root) {
            Some(workspace_root) if Path::new(&workspace_root).is_dir() => {
                Some(ensure_project_registered(paths, &workspace_root)?.workspace_root)
            }
            other => other,
        }
    };
    let workspace_selection = if explicit_chat {
        WorkspaceSelection::JustChatting
    } else if assigned {
        existing
            .as_ref()
            .map(effective_workspace_selection)
            .unwrap_or(WorkspaceSelection::Unselected)
    } else if workspace_root.is_some() {
        // An explicit root is always a project selection. This also makes an
        // older renderer that knows only `workspaceRoot` converge correctly.
        WorkspaceSelection::Project
    } else if let Some(selection) = session.workspace_selection {
        selection
    } else if let Some(stored) = existing.as_ref() {
        effective_workspace_selection(stored)
    } else {
        WorkspaceSelection::Unselected
    };
    if !assigned {
        if let Some(root) = workspace_root.as_deref() {
            crate::tracked_folders::ensure_primary_root_disjoint(paths, &session_id, root)
                .map_err(|detail| {
                    CommandError::SessionFailed(format!(
                        "refuse primary project root overlapping tracked composition: {detail}"
                    ))
                })?;
        }
    }
    let project_id = if workspace_selection == WorkspaceSelection::JustChatting {
        None
    } else {
        existing
            .as_ref()
            .and_then(|stored| stored.project_id.clone())
            .or_else(|| {
                workspace_root.as_ref().map(|_| {
                    session.project_id.clone()
                        .filter(|project_id| !project_id.trim().is_empty())
                        .unwrap_or_else(generate_project_id)
                })
            })
    };
    let (title, title_locked) = title_for_transcript_save(existing.as_ref(), &session.title);
    let mut data = SessionData {
        session_id: session_id.clone(),
        created_at,
        updated_at: Local::now().to_rfc3339(),
        main_agent_ordinal: existing.as_ref().and_then(|stored| stored.main_agent_ordinal),
        main_agent_display_name: existing
            .as_ref()
            .and_then(|stored| stored.main_agent_display_name.clone()),
        messages,
        attention: existing
            .as_ref()
            .map(|stored| stored.attention.clone())
            .unwrap_or_default(),
        token_count: session.token_count,
        context_size: session.context_size,
        // Absent means "not recomputed", so a save that carries no
        // breakdown keeps whatever the last one stored rather than
        // blanking the rows a reopened session will read.
        context_composition: session
            .context_composition
            .clone()
            .or_else(|| existing.as_ref().and_then(|s| s.context_composition.clone())),
        session_usage: session
            .session_usage
            .clone()
            .or_else(|| existing.as_ref().and_then(|s| s.session_usage.clone())),
        // The inference backend may have compacted this session while the
        // renderer still held a pre-compaction snapshot. A later ordinary
        // chat save cannot undo that history boundary.
        compact_boundary_message_count: if is_rewind { 0 } else {
            session.compact_boundary_message_count.max(
                existing.as_ref().map_or(0, |stored| stored.compact_boundary_message_count)
            )
        },
        title,
        title_locked,
        interaction_mode: normalize_interaction_mode(&session.interaction_mode),
        permission_mode: existing
            .as_ref()
            .map(|stored| stored.permission_mode.clone())
            .unwrap_or_else(default_session_permission_mode),
        workspace_root,
        workspace_selection: Some(workspace_selection),
        project_id,
        edit_policy: normalize_edit_policy(&session.edit_policy),
        session_goal: session
            .session_goal
            .map(|goal| goal.trim().to_string())
            .filter(|goal| !goal.is_empty()),
        session_goal_timer: session.session_goal_timer,
        pinned: session
            .pinned
            .or_else(|| existing.as_ref().map(|session| session.pinned))
            .unwrap_or(false),
        archived: session
            .archived
            .or_else(|| existing.as_ref().map(|session| session.archived))
            .unwrap_or(false),
        plan_first_armed: session.plan_first_armed,
        // Backend-owned (ledger-derived), never accepted from the frontend
        // payload; a plain save must not clobber it (spec §16.2).
        frontier_token_usage: existing.as_ref().and_then(|s| s.frontier_token_usage.clone()),
        frontier_cost: existing.as_ref().and_then(|s| s.frontier_cost.clone()),
        // Backend-owned like the frontier fields above: never accepted from the
        // payload, always derived from what is actually on disk. The write
        // itself advances this — see `write_session_atomic`.
        revision: on_disk_revision,
        // §6.1 — the stamp follows the accounting it describes. Enforced here
        // rather than trusted from the caller so the invariant "no accounting
        // implies no recorded model" cannot be broken by a future save path
        // that has a model loaded but nothing to attribute to it. A save that
        // carries no accounting inherits whatever was already on disk, so an
        // ordinary metadata write (rename, pin, mode switch) never erases a
        // real stamp.
        model_id: stamped_model.0,
        model_route: stamped_model.1,
        model_context_max: stamped_model.2,
        // §12 — bindings are durable and survive an ordinary save. A metadata
        // write (rename, pin, mode switch) carries the stored binding forward
        // rather than clearing a choice the user made.
        main_model_binding: existing
            .as_ref()
            .and_then(|stored| stored.main_model_binding.clone()),
        subagent_model_binding: existing
            .as_ref()
            .and_then(|stored| stored.subagent_model_binding.clone()),
        composer_shared_subagent_override: existing.as_ref().is_some_and(|stored| stored.composer_shared_subagent_override),
        soul_reasoning_preference_seeded: existing.as_ref().is_some_and(|stored| stored.soul_reasoning_preference_seeded),
        soul_model_fallback: existing.as_ref().map(|stored| stored.soul_model_fallback.clone()).unwrap_or_default(),
        model_explicitly_unbound: existing.as_ref().is_some_and(|stored| stored.model_explicitly_unbound),
        caveman_reasoning_effort: existing
            .as_ref()
            .and_then(|stored| stored.caveman_reasoning_effort.clone()),
        subagent_reasoning_effort: existing
            .as_ref()
            .and_then(|stored| stored.subagent_reasoning_effort.clone()),
        // Backend-owned: a run's lifecycle is written by the runtime, never
        // accepted from a save payload the run itself could author.
        run: existing.as_ref().and_then(|stored| stored.run.clone()),
        execution_hold: existing.as_ref().and_then(|stored| stored.execution_hold.clone()),
        subagent_ordinals: existing
            .as_ref()
            .map(|stored| stored.subagent_ordinals.clone())
            .unwrap_or_default(),
        agent_run_delivery: existing
            .as_ref()
            .and_then(|stored| stored.agent_run_delivery.clone()),
        // Backend-owned: unread input is durable communication state, never
        // something a renderer payload gets to rewrite. A save that predates a
        // just-parked message must not un-park it.
        inbox,
        active_takeover_run_id: existing
            .as_ref()
            .and_then(|stored| stored.active_takeover_run_id.clone()),
        // Backend-owned (F1): policy and assignment are never accepted from a
        // save payload. A first save that creates the file gets the explicit
        // new-session compatibility policy, exactly like `create_session`.
        workspace_policy: match existing.as_ref() {
            Some(stored) => stored.workspace_policy.clone(),
            None => Some(crate::workspace_assignment::new_session_policy_value()),
        },
        workspace_assignment: existing
            .as_ref()
            .and_then(|stored| stored.workspace_assignment.clone()),
    };
    write_session_atomic(paths, &mut data)?;
    if is_rewind {
        // An edit replaces a branch of model history. Do not resurrect
        // checkpoint tool output from the abandoned branch on the next turn.
        crate::compact::clear_backend_replay_tail(paths, &data.session_id)?;
    }
    Ok(data)
}

#[tauri::command]
pub async fn load_session(
    app: AppHandle,
    session_id: String,
) -> CommandResult<SessionData> {
    // Load includes blocking filesystem reads, a session write mutex,
    // workspace migration and vault work. A synchronous Tauri command runs
    // on the Windows UI message thread and makes *unrelated* IPC calls wait.
    // Resolve managed State inside the worker to avoid capturing borrowed
    // State guards across the async boundary.
    tauri::async_runtime::spawn_blocking(move || {
        let paths = app.state::<CodeDwellerPaths>();
        let vault = app.state::<std::sync::Arc<crate::secret_vault::SecretVault>>();
        let session_state = app.state::<crate::secret_session::SecretSessionState>();
        let autonomous = app.state::<crate::autonomous::AutonomousState>();
        load_session_blocking(
            &app, paths.inner(), vault.inner().as_ref(), session_state.inner(),
            autonomous.inner(), session_id,
        )
    })
    .await
    .map_err(|error| CommandError::SessionFailed(format!("join session load worker: {error}")))?
}

/// Restore the terminal truth of a stopped turn after its owning request has
/// disappeared. In particular, a vanished Run prompt never implies a human
/// decision. Existing terminal rows and still-live requests keep their state.
fn retire_stopped_tool_rows(
    messages: &mut [PersistedMessage],
    active_requests: &HashSet<String>,
) -> bool {
    let mut changed = false;
    for message in messages {
        // Older recovered worker records have their request identity in the
        // validated timeline host rather than the message envelope. They
        // represent abandoned turns even when their historical status is ready.
        let abandoned = message.id.strip_prefix("run-abandoned:").is_some_and(|id|
            message.tool_timeline.as_ref().is_some_and(|timeline|
                timeline.host.request_id.as_deref() == Some(id)));
        let request_id = message.request_id.as_ref().or_else(|| message.tool_timeline.as_ref()
            .and_then(|timeline| timeline.host.request_id.as_ref()));
        if !(message.status.as_deref() == Some("stopped") || abandoned)
            || !(message.role == "assistant" || (message.role == "host" && abandoned))
            || request_id.is_none_or(|id| active_requests.contains(id))
        {
            continue;
        }
        let Some(timeline) = message.tool_timeline.as_mut() else { continue };
        for item in &mut timeline.items {
            if let crate::tool_timeline::ToolTimelineItem::ToolGroup { tools, .. } = item {
                for row in tools {
                    // `repaired` is a completed frontend row even though the
                    // backend's generic lifecycle enum treats it as transitional.
                    if row.status.is_terminal()
                        || row.status == crate::tool_timeline::ToolCallStatus::Repaired
                    { continue; }
                    let pending_permission = row.status == crate::tool_timeline::ToolCallStatus::PermissionRequired;
                    row.status = crate::tool_timeline::ToolCallStatus::Lost;
                    row.error = Some(if pending_permission {
                        "Turn ended while permission was pending; no decision was recorded and the tool was not authorized to continue."
                    } else {
                        "Turn ended before the tool reported a terminal result; execution outcome unknown."
                    }.to_string());
                    changed = true;
                }
            }
        }
    }
    changed
}

/// A frontend hot reload can restore a chat checkpoint written BEFORE later
/// toolExecuted events. Reconcile the transcript against the append-only
/// backend log on every explicit session load. The log contributes only rows
/// for this session, request, and assistant host; existing narration, cards,
/// statuses already terminal, and row details stay intact. This is idempotent.
fn accepts_logged_tool_recovery(message: &PersistedMessage, session_id: &str) -> bool {
    if message.role == "assistant" { return true; }
    // A failed scheduled attempt is recorded as a HOST event, not fabricated
    // assistant prose. Recover only the exact automation host/request pair;
    // unrelated host evidence must never acquire another turn's tool calls.
    message.role == "host"
        && message.record_kind.as_deref() == Some(SCHEDULED_FAILURE_RECORD_KIND)
        && message.request_id.as_deref().is_some_and(|request_id| {
            request_id.starts_with(&format!("automation-{session_id}-"))
                && message.id == format!("automation-assistant:{request_id}")
        })
}

fn reconcile_logged_tool_calls(
    paths: &CodeDwellerPaths,
    session_id: &str,
    messages: &mut [PersistedMessage],
) -> bool {
    use crate::tool_timeline::{ToolTimelineHost, ToolTimelineItem, ToolTimelineSource};
    // Older scheduled turns persisted the user request ID but omitted it from
    // the assistant turn. The tool execution log has the correct request and
    // host message IDs, yet the loader never queried those rows. Reconstruct
    // only from the canonical automation-assistant ID tied to this session;
    // never guess ownership from matching prose or an unrelated log entry.
    let prefix = format!("automation-assistant:automation-{session_id}-");
    let mut changed = false;
    for message in messages.iter_mut().filter(|message| message.role == "assistant" && message.request_id.is_none()) {
        if let Some(execution_uuid) = message.id.strip_prefix(&prefix) {
            if uuid::Uuid::parse_str(execution_uuid).is_ok() {
                message.request_id = message.id.strip_prefix("automation-assistant:").map(str::to_string);
                changed = true;
            }
        }
    }
    let request_ids: HashSet<String> = messages.iter()
        .filter(|message| accepts_logged_tool_recovery(message, session_id))
        .filter_map(|message| message.request_id.clone())
        .collect();
    let (rows_by_request, captures_by_request) = match crate::run_evidence::tool_and_capture_rows_for_session_requests(
        paths, session_id, &request_ids,
    ) {
        Ok(rows) => rows,
        Err(error) => {
            eprintln!("[sessions] could not reconcile durable tool timeline for {session_id}: {error}");
            return changed;
        }
    };
    for message in messages.iter_mut().filter(|message| accepts_logged_tool_recovery(message, session_id)) {
        let Some(request_id) = message.request_id.as_deref() else { continue };
        let recovered = rows_by_request.get(request_id);
        let captures = captures_by_request.get(request_id);
        // A request can own several render segments. Never attach a call from
        // another segment merely because they share the request ID.
        let owned = recovered.into_iter().flatten().filter(|row| {
            row.correlation.host_message_id.as_deref() == Some(message.id.as_str())
        });
        let mut owned = owned.peekable();
        let own_captures = captures.into_iter().flatten().filter(|(host, _)| host == &message.id);
        let own_captures = own_captures.collect::<Vec<_>>();
        if owned.peek().is_none() && own_captures.is_empty() { continue; }
        let timeline = message.tool_timeline.get_or_insert_with(|| crate::tool_timeline::ToolTimeline {
            schema_version: crate::tool_timeline::TOOL_TIMELINE_SCHEMA_VERSION,
            host: ToolTimelineHost {
                message_id: message.id.clone(),
                source: ToolTimelineSource::Chat,
                request_id: Some(request_id.to_string()),
            },
            items: Vec::new(),
        });
        let mut seen = HashSet::new();
        for item in &mut timeline.items {
            if let ToolTimelineItem::ToolGroup { tools, .. } = item {
                for existing in tools {
                    seen.insert(existing.tool_call_id.clone());
                    if let Some(from_log) = recovered.into_iter().flatten().find(|row| {
                        row.tool_call_id == existing.tool_call_id
                            && row.correlation.host_message_id.as_deref() == Some(message.id.as_str())
                    }) {
                        // A stopped/pending checkpoint may predate a terminal
                        // event. Terminal rows already saved are authoritative
                        // and must not be downgraded or lose their detail.
                        if !existing.status.is_terminal()
                            && existing.status != crate::tool_timeline::ToolCallStatus::Repaired
                            && from_log.status.is_terminal()
                        {
                            existing.status = from_log.status;
                            existing.updated_at = from_log.updated_at.clone();
                            if existing.output.is_none() { existing.output = from_log.output.clone(); }
                            changed = true;
                        }
                    }
                }
            }
        }
        // Preserve existing interleaved progress/reasoning. Place recovered
        // calls before the first newer tool group by recorded timestamp;
        // unknown-time calls go in a distinct final recovered group.
        let mut insertions: std::collections::BTreeMap<usize, Vec<crate::tool_timeline::ToolCall>> = Default::default();
        for row in owned {
            if !seen.insert(row.tool_call_id.clone()) { continue; }
            let position = timeline.items.iter().enumerate().find_map(|(index, item)| {
                let ToolTimelineItem::ToolGroup { tools, .. } = item else { return None };
                let first_time = tools.first().and_then(|tool| tool.started_at.as_ref().or(tool.updated_at.as_ref()))?;
                row.updated_at.as_ref().filter(|time| *time < first_time).map(|_| index)
            }).unwrap_or_else(|| timeline.items.iter().rposition(|item| {
                matches!(item, ToolTimelineItem::ToolGroup { .. })
            }).map_or(timeline.items.len(), |index| index + 1));
            insertions.entry(position).or_default().push(row.clone());
        }
        if !insertions.is_empty() {
            let original_len = timeline.items.len();
            let mut result = Vec::with_capacity(timeline.items.len() + insertions.len());
            for (index, item) in std::mem::take(&mut timeline.items).into_iter().enumerate() {
                if let Some(to_insert) = insertions.remove(&index) {
                    let recovered_id = to_insert[0].tool_call_id.clone();
                    result.push(ToolTimelineItem::ToolGroup {
                        id: format!("recovered-tools:{request_id}:{recovered_id}"),
                        title: "Recovered tool calls".to_string(),
                        tools: to_insert,
                    });
                }
                result.push(item);
            }
            if let Some(to_insert) = insertions.remove(&original_len) {
                let recovered_id = to_insert[0].tool_call_id.clone();
                result.push(ToolTimelineItem::ToolGroup {
                    id: format!("recovered-tools:{request_id}:{recovered_id}"),
                    title: "Recovered tool calls".to_string(),
                    tools: to_insert,
                });
            }
            debug_assert!(insertions.is_empty());
            timeline.items = result;
            changed = true;
        }
        // A screenshot is a separate durable event, not part of the generic
        // toolExecuted row. Append its asset card even when all tool rows were
        // already restored. Never duplicate cards on subsequent session loads.
        for (_, capture) in own_captures {
            let crate::tool_timeline::ToolTimelineItem::BrowserCapture { id, .. } = capture else { continue };
            if timeline.items.iter().any(|item| matches!(item,
                crate::tool_timeline::ToolTimelineItem::BrowserCapture { id: existing, .. } if existing == id
            )) { continue; }
            timeline.items.push(capture.clone());
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod execution_timeline_recovery_tests {
    use super::*;
    use crate::tool_timeline::{
        ToolCall, ToolCallStatus, ToolCorrelation, ToolTargetView, ToolTimeline,
        ToolTimelineHost, ToolTimelineItem, ToolTimelineSource,
        TOOL_TIMELINE_SCHEMA_VERSION,
    };

    fn saved_call(id: &str, status: ToolCallStatus, timestamp: &str) -> ToolCall {
        ToolCall {
            tool_call_id: id.into(), tool_name: "run_command".into(), status,
            target: ToolTargetView { summary: id.into(), ..Default::default() },
            correlation: ToolCorrelation {
                tool_call_id: id.into(), request_id: Some("req-1".into()),
                host_message_id: Some("answer-1".into()),
            },
            runtime: None, output: None, semantics: None, error: None,
            permission: None, started_at: Some(timestamp.into()),
            updated_at: Some(timestamp.into()), detail_pruned: None,
        }
    }

    fn logged_call(session: &str, host: &str, id: &str, status: &str, timestamp: &str) -> String {
        serde_json::json!({
            "type": "toolExecuted", "sessionId": session, "requestId": "req-1",
            "hostMessageId": host, "toolCallId": id, "toolName": "run_command",
            "status": status, "timestamp": timestamp,
            "targetView": { "summary": id, "commandPreview": "bun test" },
            "outputView": { "stderr": "focused test failed", "exitCode": 1 },
        }).to_string()
    }

    #[test]
    fn refresh_recovers_missing_failed_calls_between_saved_groups_without_duplicates() {
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"), "timeline-recovery".into(), temp.path().join("source"),
        );
        std::fs::create_dir_all(&paths.logs).unwrap();
        let before = "2026-11-01T19:27:00-05:00";
        let failure_one = "2026-11-01T19:28:00-05:00";
        let failure_two = "2026-11-01T19:29:00-05:00";
        let after = "2026-11-01T19:30:00-05:00";
        let lines = [
            logged_call("sess-owner", "answer-1", "first", "success", before),
            logged_call("sess-owner", "answer-1", "failed-bun", "failed", failure_one),
            logged_call("sess-owner", "answer-1", "failed-node", "failed", failure_two),
            logged_call("sess-owner", "answer-1", "last", "success", after),
            logged_call("sess-other", "answer-1", "foreign-session", "failed", after),
            logged_call("sess-owner", "answer-other", "foreign-host", "failed", after),
        ];
        std::fs::write(paths.logs.join("execution-2026-11-01.log"), lines.join("\n")).unwrap();
        let mut message = PersistedMessage::agent_turn("answer-1", "assistant", "Partial response");
        message.request_id = Some("req-1".into());
        message.tool_timeline = Some(ToolTimeline {
            schema_version: TOOL_TIMELINE_SCHEMA_VERSION,
            host: ToolTimelineHost {
                message_id: "answer-1".into(), source: ToolTimelineSource::Code,
                request_id: Some("req-1".into()),
            },
            items: vec![
                ToolTimelineItem::Progress { id: "narration-before".into(), content: "Start".into() },
                ToolTimelineItem::ToolGroup { id: "initial".into(), title: "Initial work".into(),
                    tools: vec![saved_call("first", ToolCallStatus::Success, before)] },
                ToolTimelineItem::Progress { id: "narration-between".into(), content: "Retesting".into() },
                ToolTimelineItem::ToolGroup { id: "final".into(), title: "Final work".into(),
                    tools: vec![saved_call("last", ToolCallStatus::Success, after)] },
            ],
        });
        let mut messages = vec![message];
        assert!(reconcile_logged_tool_calls(&paths, "sess-owner", &mut messages));
        let timeline = messages[0].tool_timeline.as_ref().unwrap();
        let flattened = timeline.items.iter().filter_map(|item| match item {
            ToolTimelineItem::ToolGroup { tools, .. } => Some(tools.as_slice()),
            _ => None,
        }).flatten().collect::<Vec<_>>();
        assert_eq!(flattened.iter().map(|row| row.tool_call_id.as_str()).collect::<Vec<_>>(),
            vec!["first", "failed-bun", "failed-node", "last"]);
        assert_eq!(flattened[1].status, ToolCallStatus::Failed);
        assert_eq!(flattened[2].status, ToolCallStatus::Failed);
        assert_eq!(flattened[1].output.as_ref().unwrap().exit_code, Some(1));
        assert_eq!(timeline.items.iter().filter(|item| matches!(item, ToolTimelineItem::Progress { .. })).count(), 2);
        assert_eq!(timeline.host.source, ToolTimelineSource::Code);
        let after_first = serde_json::to_value(&messages[0].tool_timeline).unwrap();
        assert!(!reconcile_logged_tool_calls(&paths, "sess-owner", &mut messages));
        assert_eq!(serde_json::to_value(&messages[0].tool_timeline).unwrap(), after_first);
    }

    #[test]
    fn refresh_upgrades_only_pending_tool_rows_and_can_restore_empty_timeline() {
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"), "timeline-recovery-pending".into(), temp.path().join("source"),
        );
        std::fs::create_dir_all(&paths.logs).unwrap();
        std::fs::write(paths.logs.join("execution-2026-11-01.log"),
            logged_call("sess-owner", "answer-1", "pending", "failed", "2026-11-01T19:29:00-05:00")
        ).unwrap();
        let mut message = PersistedMessage::agent_turn("answer-1", "assistant", "");
        message.request_id = Some("req-1".into());
        message.tool_timeline = Some(ToolTimeline {
            schema_version: TOOL_TIMELINE_SCHEMA_VERSION,
            host: ToolTimelineHost { message_id: "answer-1".into(), source: ToolTimelineSource::Code,
                request_id: Some("req-1".into()) },
            items: vec![ToolTimelineItem::ToolGroup { id: "existing".into(), title: "Work".into(),
                tools: vec![saved_call("pending", ToolCallStatus::Running, "2026-11-01T19:28:00-05:00")] }],
        });
        let mut messages = vec![message];
        assert!(reconcile_logged_tool_calls(&paths, "sess-owner", &mut messages));
        let ToolTimelineItem::ToolGroup { tools, .. } = &messages[0].tool_timeline.as_ref().unwrap().items[0] else { panic!("expected group") };
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].status, ToolCallStatus::Failed);
        assert!(!reconcile_logged_tool_calls(&paths, "sess-owner", &mut messages));
        messages[0].tool_timeline = None;
        assert!(reconcile_logged_tool_calls(&paths, "sess-owner", &mut messages));
        assert_eq!(messages[0].tool_timeline.as_ref().unwrap().items.len(), 1);
    }

    #[test]
    fn legacy_pulse_turn_recovers_tool_calls_by_durable_assistant_identity() {
        use base64::Engine as _;
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"), "pulse-timeline-recovery".into(), temp.path().join("source"),
        );
        std::fs::create_dir_all(&paths.logs).unwrap();
        let session_id = "sess-pulse-legacy";
        let request_id = "automation-sess-pulse-legacy-946d7051-cfb7-4c53-8c55-c12f57e012bc";
        let host_id = format!("automation-assistant:{request_id}");
        let event = serde_json::json!({
            "type": "toolExecuted", "sessionId": session_id, "requestId": request_id,
            "hostMessageId": host_id, "toolCallId": "pulse-browser-capture",
            "toolName": "browser_screenshot", "status": "success",
            "timestamp": "2026-11-03T21:25:00-05:00",
            "targetView": { "summary": "Captured browser screenshot" },
            "outputView": { "stdout": "screenshot saved" },
        });
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&1281u32.to_be_bytes());
        png.extend_from_slice(&801u32.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0]);
        png.extend_from_slice(&[0u8; 64]);
        let asset = crate::session_image_assets::save_asset(
            &paths, session_id, &base64::engine::general_purpose::STANDARD.encode(png), "image/png",
        ).unwrap();
        let capture = serde_json::json!({
            "type": "browserScreenshotCaptured", "sessionId": session_id, "requestId": request_id,
            "hostMessageId": host_id, "assetId": asset.asset_id, "sha256": asset.sha256,
            "width": 1281, "height": 801, "url": "https://agenticcaveman.com/",
            "toolName": "browser_screenshot", "timestamp": "2026-11-03T21:25:01-05:00",
        });
        let foreign_capture = serde_json::json!({
            "type": "browserScreenshotCaptured", "sessionId": session_id, "requestId": request_id,
            "hostMessageId": "other-assistant", "assetId": "foreign", "sha256": "foreign",
        });
        std::fs::write(paths.logs.join("execution-2026-11-03.log"),
            format!("{event}\n{capture}\n{foreign_capture}\n")).unwrap();
        // Reproduce both actual missing fields on already persisted Pulse
        // assistant turns. The user turn alone has the requestId.
        let mut messages = vec![
            PersistedMessage::agent_turn(&host_id, "assistant", "Screenshot complete"),
            PersistedMessage::agent_turn("normal-assistant", "assistant", "Unrelated"),
        ];
        assert!(reconcile_logged_tool_calls(&paths, session_id, &mut messages));
        assert_eq!(messages[0].request_id.as_deref(), Some(request_id));
        let timeline = messages[0].tool_timeline.as_ref().expect("Pulse tool timeline restored");
        assert_eq!(timeline.host.message_id, host_id);
        assert_eq!(timeline.host.request_id.as_deref(), Some(request_id));
        let ToolTimelineItem::ToolGroup { tools, .. } = &timeline.items[0] else { panic!("expected recovered tools") };
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].tool_name, "browser_screenshot");
        assert_eq!(tools[0].status, ToolCallStatus::Success);
        let ToolTimelineItem::BrowserCapture { session_id: owner, asset_id, sha256, url, .. } = &timeline.items[1]
            else { panic!("saved Pulse capture must render as browser evidence") };
        assert_eq!(owner, session_id);
        assert_eq!(asset_id, &asset.asset_id);
        assert_eq!(sha256, &asset.sha256);
        assert_eq!(url.as_deref(), Some("https://agenticcaveman.com/"));
        let image = crate::session_image_assets::read_asset(&paths, owner, asset_id).unwrap();
        assert_eq!(image.sha256, *sha256);
        assert!(messages[1].tool_timeline.is_none());
        assert!(!reconcile_logged_tool_calls(&paths, session_id, &mut messages));
    }

    #[test]
    fn scheduled_pulse_completion_persists_tool_timeline_without_a_frontend_checkpoint() {
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"), "pulse-completion-timeline".into(), temp.path().join("source"),
        );
        let session_id = "sess-pulse-persisted";
        ensure_session(&paths, session_id, "Pulse 2").unwrap();
        std::fs::create_dir_all(&paths.logs).unwrap();
        let request_id = "automation-sess-pulse-persisted-029cba09-15bf-4630-aa9d-4c8f25bde2c3";
        let host_id = format!("automation-assistant:{request_id}");
        let tool_event = serde_json::json!({
            "type": "toolExecuted", "sessionId": session_id, "requestId": request_id,
            "hostMessageId": host_id, "toolCallId": "browser-capture-1",
            "toolName": "browser_screenshot", "status": "success",
            "timestamp": "2026-11-03T21:25:00-05:00",
            "targetView": {"summary":"Captured image"},
            "outputView": {"stdout":"image captured"},
        });
        let foreign_event = serde_json::json!({
            "type": "toolExecuted", "sessionId": session_id, "requestId": request_id,
            "hostMessageId": "automation-assistant:another-message", "toolCallId": "foreign-call",
            "toolName": "run_command", "status": "success",
            "timestamp": "2026-11-03T21:26:00-05:00",
        });
        let capture_event = serde_json::json!({
            "type": "browserScreenshotCaptured", "sessionId": session_id,
            "requestId": request_id, "hostMessageId": host_id,
            "assetId": "evidence-photo", "sha256": "abc", "width": 1281,
            "height": 801, "timestamp": "2026-11-03T21:25:01-05:00",
            "url": "https://agenticcaveman.com/", "toolName": "browser_screenshot",
        });
        std::fs::write(
            paths.logs.join("execution-2026-11-03.log"),
            format!("{tool_event}\n{capture_event}\n{foreign_event}\n"),
        ).unwrap();
        let message = PersistedMessage::agent_turn_with_execution(
            &host_id, "assistant", "Here's the screenshot", None, None,
        ).with_request_id(Some(request_id.to_string()));
        complete_automation_turn(&paths, session_id, message, RunSessionAccounting {
            token_count: 2, context_size: 2, model_id: None, model_route: None,
            model_context_max: None, context_composition: None, session_usage: None,
        }).unwrap();
        let session = read_session_file(&session_path(&paths, session_id).unwrap()).unwrap();
        let saved = session.messages.iter().find(|message| message.id == host_id).unwrap();
        assert_eq!(saved.request_id.as_deref(), Some(request_id));
        let timeline = saved.tool_timeline.as_ref().expect("terminal Pulse tools persisted immediately");
        let ToolTimelineItem::ToolGroup { tools, .. } = &timeline.items[0] else { panic!("expected saved tools") };
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].tool_name, "browser_screenshot");
        assert_eq!(tools[0].status, ToolCallStatus::Success);
        assert!(matches!(&timeline.items[1], ToolTimelineItem::BrowserCapture { asset_id, .. }
            if asset_id == "evidence-photo"));
    }
}

fn load_session_blocking(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    vault: &crate::secret_vault::SecretVault,
    session_state: &crate::secret_session::SecretSessionState,
    autonomous: &crate::autonomous::AutonomousState,
    session_id: String,
) -> CommandResult<SessionData> {
    let mut timing = SessionIpcStages::new(paths, "load_session", &session_id);
    let path = session_path(paths, &session_id)?;
    if !session_path_within_recency_horizon(paths, &path) {
        // Old sessions are intentionally skipped by boot recovery. If the user
        // explicitly opens one later, recover only that session's crash-stale
        // inbox leases on demand before entering the normal load lock.
        let _ = crate::session_inbox::release_all_leases(paths, &session_id);
    }
    timing.next("recency_preflight");
    // Load is a read-modify-write: migration, secret sanitization, project
    // identity and the frontier projection can all rewrite the file at the
    // bottom of this function. Without the lock that rewrite is built from a
    // snapshot taken before any concurrent append, so merely OPENING a session
    // could erase a message the backend had just written into it. Held across
    // the whole body so the read the write is derived from stays valid.
    let session_lock = session_write_lock(&session_id)?;
    let _session_guard = session_lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock session load: {error}")))?;
    timing.next("session_write_lock_wait");
    let (mut data, migration_changed) = read_session_file_migrated(&path)?;
    timing.next("read_and_migrate_json");
    if vault.index_is_untrusted() {
        // Loading is not authorization to edit a corrupt vault or to overwrite
        // the saved conversation. Redact only the returned copy, without
        // writing migrations, metadata or secret substitutions to disk.
        redact_untrusted_session_view(&mut data)?;
        timing.next("untrusted_vault_redaction");
        autonomous.seed_permission_mode(&session_id, &data.permission_mode);
        session_state.note_active_session(&session_id);
        return Ok(data);
    }
    let main_agent_identity_changed = ensure_main_agent_identity_on_load(paths, &mut data)?;
    let project_changed = migrate_session_project_identity(paths, &mut data)?;
    // F1 explicit workspace migration (plan §8.1): a resumed session's
    // assignment is materialized from durable evidence. Best-effort: a session
    // that cannot be reconciled stays openable and inspectable, while every
    // operation that would act on its workspace fails closed on the typed state.
    let mut workspace_state = SessionWorkspaceState::from_session(&data);
    let workspace_changed =
        match crate::workspace_assignment::reconcile_session_state(paths, &mut workspace_state) {
            Ok(_) => workspace_state.apply_to(&mut data),
            Err(error) => {
                eprintln!("[workspace-assignment] session {session_id} left unreconciled: {error}");
                false
            }
        };
    timing.next("identity_and_workspace_reconciliation");
    // F3 legacy rescan: pre-F3 sessions are not trusted just because they predate
    // the fix. Sanitize discovered raw secrets and rewrite atomically on first
    // touch so legacy content can never enter model context raw.
    let changed = sanitize_persisted_messages(&mut data.messages, vault)?;
    timing.next("secret_sanitization");
    let logged_tools_recovered = reconcile_logged_tool_calls(paths, &session_id, &mut data.messages);
    timing.next("tool_log_reconciliation");
    // A prior process can die while a Run permission is waiting. The renderer
    // persists the interrupted turn as stopped, but its tool row can still say
    // permission_required. A new process has no decision to restore. Retire
    // only rows whose request is not alive in this process, preserving the
    // unanswered permission rather than fabricating a denial.
    let recovered_tools = app.try_state::<crate::inference::InferenceState>()
        .map(|inference| {
            let active: std::collections::HashSet<String> =
                crate::inference::active_inference_runs(inference.inner())
                    .into_iter().map(|run| run.request_id).collect();
            retire_stopped_tool_rows(&mut data.messages, &active)
        })
        .unwrap_or(false);
    // Frontier Cache and Token Accounting Spec v0.2, §15.4 — the ledger is
    // the source of truth, not the cached session-JSON projection. Rebuild
    // on every load; a session with no ledger file stays `None` rather than
    // fabricating zero history (§16.1). Reconciliation warnings are logged,
    // never silently dropped, but a ledger read failure must not block the
    // user from opening their conversation.
    let mut frontier_changed = false;
    match crate::frontier_usage::load_ledger(paths, &session_id) {
        Ok(loaded) => {
            if loaded.recovered_truncated_line {
                eprintln!(
                    "[FrontierUsage] recovered a crash-truncated ledger line for session {session_id}"
                );
                // §19.3 — structured recovery event.
                let _ = tauri::Emitter::emit(
                    app,
                    crate::inference::FRONTIER_USAGE_LEDGER_RECOVERED_EVENT,
                    json!({
                        "sessionId": session_id,
                        "detail": "quarantined a crash-truncated trailing ledger line",
                    }),
                );
            }
            if !loaded.records.is_empty() {
                let rebuilt = crate::frontier_usage::rebuild_projection(&loaded.records);
                if data
                    .frontier_token_usage
                    .as_ref()
                    .map(|persisted| persisted.total_processed_tokens)
                    .unwrap_or(0)
                    > rebuilt.total_processed_tokens
                {
                    // §15.4 step 7 — persisted exceeds ledger: corruption or manual
                    // edit. Preserve both for diagnosis rather than silently
                    // decrementing anything the user already saw.
                    let persisted_total = data
                        .frontier_token_usage
                        .as_ref()
                        .map(|p| p.total_processed_tokens)
                        .unwrap_or(0);
                    eprintln!(
                        "[FrontierUsage] accounting-integrity warning for session {session_id}: persisted projection ({persisted_total}) exceeds ledger-rebuilt total ({})",
                        rebuilt.total_processed_tokens
                    );
                    // §19.3/§15.4 — preserve both values for diagnosis.
                    let _ = tauri::Emitter::emit(
                        app,
                        crate::inference::FRONTIER_USAGE_PROJECTION_MISMATCH_EVENT,
                        json!({
                            "sessionId": session_id,
                            "persistedProcessedTokens": persisted_total,
                            "ledgerProcessedTokens": rebuilt.total_processed_tokens,
                            "detail": "persisted projection exceeds ledger; treating as corruption or manual modification",
                        }),
                    );
                } else {
                    data.frontier_token_usage = Some(rebuilt);
                    data.frontier_cost =
                        Some(crate::frontier_usage::rebuild_cost_projection(&loaded.records));
                    frontier_changed = true;
                }
            }
        }
        Err(error) => {
            eprintln!("[FrontierUsage] ledger load failed for session {session_id}: {error}");
        }
    }
    timing.next("frontier_ledger_projection");
    // Only a change to the MESSAGES may advance the revision. Migration and
    // secret sanitization rewrite message content, so they do; rebuilding the
    // frontier projection and assigning a project id do not touch a single
    // message and must not invalidate a renderer's copy.
    //
    // This mattered more than it looks: `frontier_changed` is set on every
    // load of any session with a non-empty ledger, so merely OPENING a
    // conversation used to bump the counter. A renderer that reconciled
    // without adopting the new number was then stale purely from having read.
    if migration_changed || changed || recovered_tools || logged_tools_recovered {
        write_session_atomic(paths, &mut data)?;
    } else if frontier_changed || project_changed || main_agent_identity_changed || workspace_changed {
        write_session_side_channel(paths, &mut data)?;
    }
    timing.next("conditional_persistence");
    autonomous.seed_permission_mode(&session_id, &data.permission_mode);
    // Restore the per-session taint/egress state for the selected session.
    session_state.note_active_session(&session_id);
    timing.next("runtime_session_state");
    Ok(data)
}

// ---- Bounded session transcript delta (worker reconciliation) ----
//
// `load_session` returns the WHOLE transcript. A delegated worker's session
// can carry hundreds of thousands of reasoning characters, so a renderer that
// reconciles on every `agentRunsChanged` by re-reading the file pays an
// unbounded IPC payload and an unbounded merge for what is usually one new
// message. This command is the bounded contract: the caller sends the
// revision it last reconciled plus a per-message fingerprint manifest, and
// receives only the messages that are new or changed since then, page-bounded
// by serialized bytes. Fingerprints are computed HERE and returned to the
// caller, so there is exactly one fingerprint implementation and the renderer
// never re-derives one.

/// Default page budget for one delta response. A single message larger than
/// the budget still ships alone — the bound caps a page, it never drops data.
const SESSION_TRANSCRIPT_DELTA_MAX_BYTES: usize = 256 * 1024;
/// Upper clamp: a caller cannot request an unbounded page by passing a huge
/// `maxBytes`; the budget caps a page, it never drops data.
const SESSION_TRANSCRIPT_DELTA_MAX_BYTES_CEILING: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionMessageFingerprint {
    pub id: String,
    /// Hex-encoded FNV-1a 64 of the serialized message. A string, not a
    /// number: 64-bit values do not survive a JSON round-trip through JS.
    pub fingerprint: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionTranscriptDeltaMeta {
    pub updated_at: String,
    pub workspace_root: Option<String>,
    pub workspace_selection: Option<WorkspaceSelection>,
    pub active_takeover_run_id: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionTranscriptDelta {
    pub session_id: String,
    pub revision: u64,
    /// New or changed messages in durable order.
    pub messages: Vec<PersistedMessage>,
    /// Parallel to `messages`: each record's position in the FULL durable
    /// transcript, so the renderer can weave a delta subset by stable
    /// position instead of appending it at the tail.
    pub indexes: Vec<usize>,
    /// Fingerprints for exactly the returned messages; the caller merges them
    /// into its manifest only after the whole walk succeeds.
    pub fingerprints: Vec<SessionMessageFingerprint>,
    /// Present when more changed messages remain; pass back to continue.
    pub next_cursor: Option<String>,
    /// The cursor named a revision that no longer matches the file: the walk
    /// restarted from index 0 against the fresh revision. The caller's merge
    /// is idempotent by stable id, so replaying is safe.
    pub full: bool,
    pub meta: SessionTranscriptDeltaMeta,
}

#[derive(Debug, Serialize, Deserialize)]
struct TranscriptDeltaCursor {
    v: u32,
    revision: u64,
    index: usize,
}

fn transcript_message_fingerprint(message: &PersistedMessage) -> String {
    let bytes = serde_json::to_vec(message).unwrap_or_default();
    // FNV-1a 64: dependency-free and stable within a binary version — which is
    // the only lifetime a fingerprint needs, because it is never persisted.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in &bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Pure delta core: diff by fingerprint, then paginate by serialized bytes.
/// Split from the command so the contract is unit-testable without a file.
fn compute_session_transcript_delta(
    session_id: &str,
    revision: u64,
    messages: &[PersistedMessage],
    meta: SessionTranscriptDeltaMeta,
    known_revision: Option<u64>,
    known: &[SessionMessageFingerprint],
    cursor: Option<&str>,
    max_bytes: usize,
) -> SessionTranscriptDelta {
    // Short-circuit: the caller already holds this exact revision.
    if cursor.is_none() && known_revision == Some(revision) {
        return SessionTranscriptDelta {
            session_id: session_id.to_string(),
            revision,
            messages: Vec::new(),
            indexes: Vec::new(),
            fingerprints: Vec::new(),
            next_cursor: None,
            full: false,
            meta,
        };
    }
    let parsed_cursor = cursor.and_then(|raw| serde_json::from_str::<TranscriptDeltaCursor>(raw).ok());
    // A malformed cursor — unparsable JSON, an unknown version, or an index
    // past the end of the transcript — is a RESTART, not a silent slice from
    // zero with full=false: the caller must learn that the walk restarted so
    // it can reset its own accumulation.
    let restart = match parsed_cursor.as_ref() {
        Some(parsed) => {
            parsed.v != 1
                || parsed.revision != revision
                || parsed.index > messages.len()
        }
        None => cursor.is_some(),
    };
    let start = if restart {
        0
    } else {
        parsed_cursor.as_ref().map_or(0, |parsed| parsed.index)
    };
    let known: HashMap<&str, &str> = known
        .iter()
        .map(|entry| (entry.id.as_str(), entry.fingerprint.as_str()))
        .collect();
    let changed: Vec<(usize, &PersistedMessage, String)> = messages
        .iter()
        .enumerate()
        .map(|(index, message)| (index, message, transcript_message_fingerprint(message)))
        .filter(|(_, message, fingerprint)| {
            // `HashMap::get` yields `Option<&&str>`; `copied` flattens it so the
            // comparison is `Option<&str>` against `Option<&str>`.
            known.get(message.id.as_str()).copied() != Some(fingerprint.as_str())
        })
        .collect();
    let mut page: Vec<PersistedMessage> = Vec::new();
    let mut indexes: Vec<usize> = Vec::new();
    let mut fingerprints: Vec<SessionMessageFingerprint> = Vec::new();
    let mut page_bytes = 0usize;
    let mut taken = 0usize;
    for (durable_index, message, fingerprint) in changed.iter().skip(start) {
        let encoded = serde_json::to_vec(*message).unwrap_or_default().len();
        // A page stops at the budget, but a single oversized message is never
        // dropped: it ships alone and the cursor continues after it.
        if !page.is_empty() && page_bytes + encoded > max_bytes {
            break;
        }
        page_bytes += encoded;
        page.push((*message).clone());
        indexes.push(*durable_index);
        fingerprints.push(SessionMessageFingerprint {
            id: message.id.clone(),
            fingerprint: fingerprint.clone(),
        });
        taken += 1;
    }
    let next_index = start + taken;
    let next_cursor = if next_index < changed.len() {
        serde_json::to_string(&TranscriptDeltaCursor {
            v: 1,
            revision,
            index: next_index,
        })
        .ok()
    } else {
        None
    };
    SessionTranscriptDelta {
        session_id: session_id.to_string(),
        revision,
        messages: page,
        indexes,
        fingerprints,
        next_cursor,
        full: restart,
        meta,
    }
}

/// Bounded transcript delta for a renderer that already holds most of a
/// session: only new or changed messages cross IPC, page-bounded by bytes.
/// Read-only — no migration, no sanitization write, no side-channel projection.
#[tauri::command]
pub async fn load_session_transcript_delta(
    app: AppHandle,
    session_id: String,
    known_revision: Option<u64>,
    known: Option<Vec<SessionMessageFingerprint>>,
    cursor: Option<String>,
    max_bytes: Option<usize>,
) -> CommandResult<SessionTranscriptDelta> {
    // Same worker-thread rule as load_session: blocking filesystem reads must
    // not run on the Windows UI message thread.
    tauri::async_runtime::spawn_blocking(move || {
        let paths = app.state::<CodeDwellerPaths>();
        let vault = app.state::<std::sync::Arc<crate::secret_vault::SecretVault>>();
        session_transcript_delta_blocking(
            paths.inner(),
            vault.inner().as_ref(),
            session_id,
            known_revision,
            known.unwrap_or_default(),
            cursor,
            max_bytes,
        )
    })
    .await
    .map_err(|error| CommandError::SessionFailed(format!("join session delta worker: {error}")))?
}

fn session_transcript_delta_blocking(
    paths: &CodeDwellerPaths,
    vault: &crate::secret_vault::SecretVault,
    session_id: String,
    known_revision: Option<u64>,
    known: Vec<SessionMessageFingerprint>,
    cursor: Option<String>,
    max_bytes: Option<usize>,
) -> CommandResult<SessionTranscriptDelta> {
    let session_id = session_id.trim().to_string();
    if session_id.is_empty() {
        return Err(CommandError::SessionFailed(
            "session id required for transcript delta".to_string(),
        ));
    }
    let path = session_path(paths, &session_id)?;
    // Read-only, but under the writer's mutex so a delta never interleaves
    // with a turn's checkpoint write, exactly like every other session read.
    let lock = session_write_lock(&session_id)?;
    let _guard = lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock session delta: {error}")))?;
    let mut data = read_session_file(&path)?;
    // Same redaction contract as load_session: an untrusted vault redacts the
    // RETURNED copy only. A delta read never writes anything back.
    if vault.index_is_untrusted() {
        redact_untrusted_session_view(&mut data)?;
    }
    let meta = SessionTranscriptDeltaMeta {
        updated_at: data.updated_at.clone(),
        workspace_root: data.workspace_root.clone(),
        workspace_selection: data.workspace_selection.clone(),
        active_takeover_run_id: data.active_takeover_run_id.clone(),
    };
    let max_bytes = max_bytes
        .unwrap_or(SESSION_TRANSCRIPT_DELTA_MAX_BYTES)
        .clamp(1, SESSION_TRANSCRIPT_DELTA_MAX_BYTES_CEILING);
    Ok(compute_session_transcript_delta(
        &session_id,
        data.revision,
        &data.messages,
        meta,
        known_revision,
        &known,
        cursor.as_deref(),
        max_bytes,
    ))
}

#[cfg(test)]
mod session_transcript_delta_tests {
    use super::*;

    fn message(id: &str, content: &str) -> PersistedMessage {
        PersistedMessage::agent_turn(id, "assistant", content)
    }

    fn meta() -> SessionTranscriptDeltaMeta {
        SessionTranscriptDeltaMeta {
            updated_at: "2026-01-01T00:00:00Z".to_string(),
            workspace_root: None,
            workspace_selection: None,
            active_takeover_run_id: None,
        }
    }

    #[test]
    fn same_revision_short_circuits_to_an_empty_delta() {
        let messages = vec![message("m1", "one")];
        let delta = compute_session_transcript_delta(
            "s", 7, &messages, meta(), Some(7), &[], None, 1 << 20,
        );
        assert!(delta.messages.is_empty());
        assert!(delta.fingerprints.is_empty());
        assert!(delta.next_cursor.is_none());
        assert!(!delta.full);
        assert_eq!(delta.revision, 7);
    }

    #[test]
    fn unknown_revision_returns_every_message_with_fingerprints() {
        let messages = vec![message("m1", "one"), message("m2", "two")];
        let delta = compute_session_transcript_delta("s", 3, &messages, meta(), None, &[], None, 1 << 20);
        assert_eq!(delta.messages.len(), 2);
        assert_eq!(delta.fingerprints.len(), 2);
        assert_eq!(delta.fingerprints[0].id, "m1");
        assert_eq!(delta.fingerprints[0].fingerprint.len(), 16);
        // Durable positions ride along so the renderer can weave the subset.
        assert_eq!(delta.indexes, vec![0, 1]);
    }

    #[test]
    fn matching_fingerprints_are_not_resent_but_changed_ones_are() {
        let messages = vec![message("m1", "one"), message("m2", "grown")];
        let known = vec![SessionMessageFingerprint {
            id: "m1".to_string(),
            fingerprint: transcript_message_fingerprint(&messages[0]),
        }];
        let delta = compute_session_transcript_delta("s", 4, &messages, meta(), Some(3), &known, None, 1 << 20);
        assert_eq!(delta.messages.len(), 1);
        assert_eq!(delta.messages[0].id, "m2");
    }

    #[test]
    fn a_changed_message_is_detected_by_content_not_by_position() {
        let first = vec![message("m1", "one")];
        let known = vec![SessionMessageFingerprint {
            id: "m1".to_string(),
            fingerprint: transcript_message_fingerprint(&first[0]),
        }];
        let mut grown = message("m1", "one and more");
        grown.reasoning_content = Some("thinking".to_string());
        let messages = vec![grown];
        let delta = compute_session_transcript_delta("s", 5, &messages, meta(), Some(4), &known, None, 1 << 20);
        assert_eq!(delta.messages.len(), 1);
        assert_eq!(delta.messages[0].content, "one and more");
    }

    #[test]
    fn fingerprints_distinguish_reasoning_and_tool_timeline_changes() {
        let plain = message("m1", "same");
        let mut with_reasoning = message("m1", "same");
        with_reasoning.reasoning_content = Some("thought".to_string());
        assert_ne!(
            transcript_message_fingerprint(&plain),
            transcript_message_fingerprint(&with_reasoning)
        );
        let mut with_status = message("m1", "same");
        with_status.status = Some("error".to_string());
        assert_ne!(
            transcript_message_fingerprint(&plain),
            transcript_message_fingerprint(&with_status)
        );
    }

    #[test]
    fn pages_respect_the_byte_budget_and_the_cursor_walks_to_the_end() {
        let messages: Vec<PersistedMessage> = (0..6)
            .map(|index| message(&format!("m{index}"), &"x".repeat(1000)))
            .collect();
        let manifest: Vec<SessionMessageFingerprint> = Vec::new();
        let first = compute_session_transcript_delta("s", 9, &messages, meta(), None, &manifest, None, 2500);
        assert_eq!(first.messages.len(), 2, "two ~1.1kB messages fit; three do not");
        let cursor = first.next_cursor.clone().expect("more pages remain");

        // Cursor indexes refer to the changed set computed from the original
        // manifest. Keep that manifest frozen until the entire walk commits,
        // just as the renderer client does; otherwise already-returned rows
        // shrink the changed set and the next cursor skips unseen records.
        let second = compute_session_transcript_delta("s", 9, &messages, meta(), None, &manifest, Some(&cursor), 2500);
        assert_eq!(second.messages.len(), 2);
        assert!(!second.full);
        let cursor = second.next_cursor.clone().expect("one more page remains");

        let third = compute_session_transcript_delta("s", 9, &messages, meta(), None, &manifest, Some(&cursor), 2500);
        assert_eq!(third.messages.len(), 2);
        assert!(third.next_cursor.is_none(), "the walk ends exactly here");
        let mut all_ids: Vec<String> = [
            first.messages.as_slice(),
            second.messages.as_slice(),
            third.messages.as_slice(),
        ]
        .concat()
        .iter()
        .map(|entry| entry.id.clone())
        .collect();
        all_ids.sort();
        assert_eq!(all_ids, (0..6).map(|index| format!("m{index}")).collect::<Vec<_>>());
    }

    #[test]
    fn a_stale_cursor_restarts_the_walk_and_reports_full() {
        let messages: Vec<PersistedMessage> = (0..4)
            .map(|index| message(&format!("m{index}"), &"x".repeat(1000)))
            .collect();
        let first = compute_session_transcript_delta("s", 9, &messages, meta(), None, &[], None, 2500);
        let stale_cursor = first.next_cursor.expect("more pages remain");
        // The file moved on between pages: every message grew.
        let grown: Vec<PersistedMessage> = messages
            .iter()
            .map(|entry| {
                let mut clone = entry.clone();
                clone.content.push('!');
                clone
            })
            .collect();
        let second = compute_session_transcript_delta("s", 10, &grown, meta(), None, &[], Some(&stale_cursor), 1 << 20);
        assert!(second.full, "a revision mismatch must restart, not slice");
        assert_eq!(second.messages.len(), 4, "the restart walks from index 0");
        assert_eq!(second.revision, 10);
    }

    #[test]
    fn a_single_oversized_message_still_ships_alone() {
        let big = message("big", &"y".repeat(10_000));
        let delta = compute_session_transcript_delta("s", 2, &[big], meta(), None, &[], None, 100);
        assert_eq!(delta.messages.len(), 1, "the budget caps a page, never drops data");
    }
}

/// Inspect only the named session's damaged Main workspace identity. No
/// fallback to a path-based authority claim and no mutation during preview.
#[tauri::command]
pub fn workspace_authority_recovery_preview(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
) -> CommandResult<Option<crate::workspace_assignment::WorkspaceAuthorityRecoveryPreview>> {
    let path = session_path(&paths, &session_id)?;
    let _guard_source = session_write_lock(&session_id)?;
    let _guard = _guard_source.lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock workspace recovery preview: {error}")))?;
    let session = read_session_file(&path)?;
    let state = SessionWorkspaceState::from_session(&session);
    let main = crate::workspace_assignment::preview_corrupt_main_workspace_recovery(paths.inner(), &state)
        .map_err(|error| CommandError::SessionFailed(error.to_string()))?;
    if main.is_some() { return Ok(main); }
    crate::workspace_assignment::preview_corrupt_worker_workspace_recovery(paths.inner(), &state)
        .map_err(|error| CommandError::SessionFailed(error.to_string()))
}

/// Explicit user-directed recovery of ONE Main session, under the same session
/// write lock as saves and background completion. The workspace store ensures
/// new identities cannot race; the original NUL file remains unmodified.
#[tauri::command]
pub fn workspace_authority_recover_session(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
    expected_workspace_id: String,
    expected_evidence_sha256: String,
) -> CommandResult<crate::workspace_assignment::WorkspaceAuthorityRecoveryReceipt> {
    let path = session_path(&paths, &session_id)?;
    let session_lock = session_write_lock(&session_id)?;
    let _guard = session_lock.lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock workspace authority recovery: {error}")))?;
    let mut session = read_session_file(&path)?;
    let mut workspace = SessionWorkspaceState::from_session(&session);
    let receipt = if workspace.run.is_some() {
        crate::workspace_assignment::recover_corrupt_terminal_worker_binding(
            paths.inner(), &mut workspace, &expected_workspace_id, &expected_evidence_sha256,
        )
    } else {
        crate::workspace_assignment::recover_corrupt_main_workspace_binding(
            paths.inner(), &mut workspace, &expected_workspace_id, &expected_evidence_sha256,
        )
    }.map_err(|error| CommandError::SessionFailed(error.to_string()))?;
    if !workspace.apply_to(&mut session) {
        return Err(CommandError::SessionFailed("recovery produced no new session binding".to_string()));
    }
    write_session_side_channel(paths.inner(), &mut session)?;
    Ok(receipt)
}

#[cfg(test)]
fn inspect_session_with_untrusted_vault(path: &Path) -> CommandResult<SessionData> {
    let (mut data, _) = read_session_file_migrated(path)?;
    redact_untrusted_session_view(&mut data)?;
    Ok(data)
}

/// The ordinary Sessions list. Agent runs are deliberately excluded: they are
/// reached through the roster on their parent, not by scrolling the chat list,
/// and a delegation that spawns six Subagents must not bury the user's own chats.
#[tauri::command]
pub async fn list_sessions(
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<Vec<SessionMetadata>> {
    let paths = paths.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut timing = SessionIpcStages::new(&paths, "list_sessions", "");
        let result = list_session_metadata(&paths);
        timing.next("catalog_metadata_scan_or_cache");
        result
    })
        .await
        .map_err(|error| {
            CommandError::SessionFailed(format!("join ordinary session catalog task: {error}"))
        })?
}

/// Upgrade pre-ordinal AgentRun files in place. The Main Agent's high-water map
/// and every persisted label are repaired together, so legacy custom names can
/// never collide with a newly delegated soul ordinal after restart.
fn migrate_subagent_identities(
    paths: &CodeDwellerPaths,
    parent_session_id: &str,
) -> CommandResult<()> {
    // The parent index is maintained on session writes and seeded from the
    // durable files after boot. There is no reason to re-read *every session*
    // just to check the handful of children owned by this one Main session.
    // Resolve while holding the parent mutex: delegation also serializes on
    // this lock, so a worker created concurrently cannot be omitted from the
    // migration and the immediately following roster.
    let parent_lock = session_write_lock(parent_session_id)?;
    let _parent_guard = parent_lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock Subagent migration: {error}")))?;
    let run_ids = run_ids_for_parent(paths, parent_session_id)?;
    let parent_path = session_path(paths, parent_session_id)?;
    let mut parent = read_session_file(&parent_path)?;
    let mut candidates: Vec<(String, PathBuf, String, u32)> = Vec::new();
    for run_id in run_ids {
        let path = session_path(paths, &run_id)?;
        if !path.is_file() {
            invalidate_run_parent_index(paths);
            continue;
        }
        // The index is an acceleration hint. A stale/corrupt parent binding
        // is never silently used as authority for another parent's run.
        let session = read_session_file(&path)?;
        let Some(run) = session.run else { continue };
        if run.parent_session_id != parent_session_id { continue }
        candidates.push((session.created_at, path, run.soul_id, run.ordinal));
    }
    candidates.sort_by(|left, right| left.0.cmp(&right.0));

    let mut high_water = parent.subagent_ordinals.clone();
    for (_, _, soul_id, ordinal) in &candidates {
        if *ordinal == 0 {
            continue;
        }
        let soul_id = soul_id.trim().to_ascii_uppercase();
        high_water
            .entry(soul_id)
            .and_modify(|current| *current = (*current).max(*ordinal))
            .or_insert(*ordinal);
    }

    for (_, path, _, _) in candidates {
        let session_id = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .ok_or_else(|| CommandError::SessionFailed("invalid Subagent session path".to_string()))?;
        let session_lock = session_write_lock(session_id)?;
        let _session_guard = session_lock.lock().map_err(|error| {
            CommandError::SessionFailed(format!("lock Subagent identity repair: {error}"))
        })?;
        let mut session = read_session_file(&path)?;
        let Some(run) = session.run.as_mut() else {
            continue;
        };
        let soul_id = run.soul_id.trim().to_ascii_uppercase();
        let ordinal = if run.ordinal == 0 {
            let current = high_water.entry(soul_id.clone()).or_default();
            *current = current.saturating_add(1);
            *current
        } else {
            run.ordinal
        };
        let display_name = format!("{soul_id} {ordinal}");
        if run.soul_id != soul_id || run.ordinal != ordinal || run.display_name != display_name {
            run.soul_id = soul_id;
            run.ordinal = ordinal;
            run.display_name = display_name.clone();
            session.title = display_name;
            write_session_atomic(paths, &mut session)?;
        }
    }
    if parent.subagent_ordinals != high_water {
        parent.subagent_ordinals = high_water;
        write_session_atomic(paths, &mut parent)?;
    }
    Ok(())
}

/// The roster: every run delegated by one Main Agent session, newest first, live
/// runs before finished ones so the ones that can still be acted on stay up top.
#[tauri::command]
pub async fn list_agent_runs(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    parent_session_id: String,
) -> CommandResult<Vec<SessionMetadata>> {
    let paths = paths.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        list_agent_runs_blocking(&app, &paths, &parent_session_id)
    })
    .await
    .map_err(|error| CommandError::SessionFailed(format!("join agent roster worker: {error}")))?
}

fn list_agent_runs_blocking(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    parent_session_id: &str,
) -> CommandResult<Vec<SessionMetadata>> {
    let mut timing = SessionIpcStages::new(paths, "list_agent_runs", parent_session_id);
    migrate_subagent_identities(paths, parent_session_id)?;
    timing.next("identity_migration_scan_and_locks");
    crate::agent_runs::retry_parent_delivery(app, paths, parent_session_id);
    timing.next("pending_report_delivery");
    let mut runs = parent_run_metadata(paths, parent_session_id)?;
    timing.next("session_catalog_and_workspace_projection");
    runs.sort_by_key(|session| {
        session
            .run
            .as_ref()
            .is_some_and(|run| run.run.status.is_terminal())
    });
    timing.next("filter_and_sort");
    Ok(runs)
}

fn parent_run_metadata(
    paths: &CodeDwellerPaths,
    parent_session_id: &str,
) -> CommandResult<Vec<SessionMetadata>> {
    let run_ids = run_ids_for_parent(paths, parent_session_id)?;
    let mut runs = Vec::with_capacity(run_ids.len());
    for run_id in run_ids {
        let path = session_path(paths, &run_id)?;
        if !path.is_file() {
            invalidate_run_parent_index(paths);
            continue;
        }
        let session = read_session_file(&path)?;
        if !session.run.as_ref().is_some_and(|run| run.parent_session_id == parent_session_id) {
            invalidate_run_parent_index(paths);
            continue;
        }
        runs.push(project_session_metadata(paths, session));
    }
    // Preserve the original all-session catalog's descending updatedAt order
    // and its stable live-before-terminal sort. Sorting by run ID would alter
    // the visible roster despite unchanged run ownership.
    runs.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    Ok(runs)
}

#[tauri::command]
pub fn list_projects(paths: State<'_, CodeDwellerPaths>) -> CommandResult<Vec<ProjectRecord>> {
    list_project_records(paths.inner())
}

#[tauri::command]
pub fn add_project(
    paths: State<'_, CodeDwellerPaths>,
    workspace_root: String,
) -> CommandResult<ProjectRecord> {
    ensure_project_registered(paths.inner(), &workspace_root)
}

/// What removing a project actually did. Reported rather than assumed, because
/// the two variants differ in exactly one respect that the user cannot undo by
/// re-adding the folder.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoveProjectOutcome {
    pub workspace_root: String,
    pub unregistered: bool,
    pub sessions_detached: u32,
    pub sessions_trashed: u32,
}

/// Remove a project from the registry.
///
/// Two variants, and the difference is what happens to its sessions:
///
/// * `delete_sessions = false` — the sessions are **detached**, not deleted. They
///   keep every message and stay in the Recent list; they simply stop belonging to
///   a project. Detaching is required, not optional: `list_project_records`
///   synthesises a project entry for any session still carrying a `workspaceRoot`,
///   so unregistering alone would put the project straight back on the next read.
/// * `delete_sessions = true` — the sessions go to the trash, recoverable through
///   the existing trash surface, and the project goes with them.
///
/// The root is matched by key rather than canonicalised. A project whose folder has
/// been moved or deleted must still be removable, and canonicalising would fail on
/// exactly the entries most in need of removal.
#[tauri::command]
pub fn remove_project(
    paths: State<'_, CodeDwellerPaths>,
    background: State<'_, crate::background_commands::BackgroundCommandState>,
    sidecar: State<'_, crate::sidecar::LlamaSidecarState>,
    workspace_root: String,
    delete_sessions: bool,
) -> CommandResult<RemoveProjectOutcome> {
    remove_project_records(paths.inner(), background.inner(), sidecar.inner(), &workspace_root, delete_sessions)
}

fn remove_project_records(
    paths: &CodeDwellerPaths,
    background: &crate::background_commands::BackgroundCommandState,
    sidecar: &crate::sidecar::LlamaSidecarState,
    workspace_root: &str,
    delete_sessions: bool,
) -> CommandResult<RemoveProjectOutcome> {
    let key = project_key(workspace_root);
    if key.is_empty() {
        return Err(CommandError::SessionFailed(
            "project workspace root is empty".to_string(),
        ));
    }

    let unregistered = {
        let lock = PROJECT_REGISTRY_LOCK.get_or_init(|| Mutex::new(()));
        let _guard = lock.lock().map_err(|error| {
            CommandError::SessionFailed(format!("lock project registry: {error}"))
        })?;
        let mut registry = read_project_registry(paths)?;
        let before = registry.projects.len();
        registry
            .projects
            .retain(|project| project_key(&project.workspace_root) != key);
        let removed = registry.projects.len() != before;
        if removed {
            write_project_registry_atomic(paths, &registry)?;
        }
        removed
    };

    let mut sessions_detached = 0u32;
    let mut sessions_trashed = 0u32;
    for metadata in list_session_metadata(paths)? {
        let Some(root) = metadata.workspace_root.as_deref() else {
            continue;
        };
        if project_key(root) != key {
            continue;
        }
        let path = session_path(paths, &metadata.session_id)?;
        if delete_sessions {
            background.cancel_session(&metadata.session_id);
            cleanup_main_execution_identity_before_session_delete(paths, &metadata.session_id)?;
            sidecar.pool.release_session_slot(&metadata.session_id);
            if path.is_file() {
                move_session_to_trash(paths, &path, &metadata.session_id)?;
                sessions_trashed += 1;
            }
            continue;
        }
        let mut session = read_session_file(&path)?;
        session.workspace_root = None;
        // Deliberately not touching `updated_at`: detaching is an organisational
        // change, and bumping the timestamp would reshuffle the Recent list to the
        // top for every session in a project the user just tidied away.
        write_session_atomic(paths, &mut session)?;
        sessions_detached += 1;
    }

    Ok(RemoveProjectOutcome {
        workspace_root: workspace_root.to_string(),
        unregistered,
        sessions_detached,
        sessions_trashed,
    })
}

/// Persist the user's preferred project order.
///
/// Roots absent from `workspace_roots` keep their existing relative order at the
/// end, so a stale list from a client that has not seen a newly added project can
/// never drop it.
#[tauri::command]
pub fn reorder_projects(
    paths: State<'_, CodeDwellerPaths>,
    workspace_roots: Vec<String>,
) -> CommandResult<Vec<ProjectRecord>> {
    reorder_project_records(paths.inner(), &workspace_roots)
}

fn reorder_project_records(
    paths: &CodeDwellerPaths,
    workspace_roots: &[String],
) -> CommandResult<Vec<ProjectRecord>> {
    let desired: Vec<String> = workspace_roots.iter().map(|root| project_key(root)).collect();
    {
        let lock = PROJECT_REGISTRY_LOCK.get_or_init(|| Mutex::new(()));
        let _guard = lock.lock().map_err(|error| {
            CommandError::SessionFailed(format!("lock project registry: {error}"))
        })?;
        let mut registry = read_project_registry(paths)?;
        registry.projects.sort_by_key(|project| {
            desired
                .iter()
                .position(|key| key == &project_key(&project.workspace_root))
                .unwrap_or(usize::MAX)
        });
        write_project_registry_atomic(paths, &registry)?;
    }
    list_project_records(paths)
}

#[tauri::command]
pub fn update_session_organization(
    paths: State<'_, CodeDwellerPaths>,
    update: SessionOrganizationUpdate,
) -> CommandResult<SessionMetadata> {
    // Read-modify-write under the session write lock, so the root move and
    // its §2.2 admission commit together and cannot interleave with a save.
    let session_lock = session_write_lock(&update.session_id)?;
    let _session_guard = session_lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock session organization: {error}")))?;
    let path = session_path(paths.inner(), &update.session_id)?;
    let mut session = read_session_file(&path)?;
    if session.run.is_some() {
        return Err(CommandError::SessionFailed(
            "delegated runs are organized from their parent roster".to_string(),
        ));
    }
    if let Some(title) = update.title.as_deref() {
        // Compare under the write lock. A model title is a once-only update,
        // while explicit user renames remain authoritative.
        if !apply_final_title(
            &mut session, title, update.generated_title, update.expected_title.as_deref(),
        ) {
            return Ok(metadata_for(&session));
        }
    }
    if update.set_workspace_root {
        // F1 (plan §2.2): an explicit organization move is a backend root
        // command. It is admitted against the pre-move workspace state and a
        // refusal fails the whole update before anything is persisted.
        apply_organization_root_move(paths.inner(), &mut session, update.workspace_root.clone())?;
    }
    if let Some(pinned) = update.pinned {
        session.pinned = pinned;
    }
    if let Some(archived) = update.archived {
        session.archived = archived;
    }
    let _ = migrate_session_project_identity(paths.inner(), &mut session)?;
    session.updated_at = Local::now().to_rfc3339();
    write_session_atomic(paths.inner(), &mut session)?;
    Ok(metadata_for(&session))
}

#[tauri::command]
pub fn discard_empty_session(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
) -> CommandResult<bool> {
    discard_empty_session_core(paths.inner(), &session_id)
}

fn discard_empty_session_core(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<bool> {
    let session_lock = session_write_lock(session_id)?;
    let _session_guard = session_lock.lock().map_err(|error| {
        CommandError::SessionFailed(format!("lock empty-session discard: {error}"))
    })?;
    let path = session_path(paths, session_id)?;
    crate::tracked_folders::recover_pending_delete_for_session(paths, session_id)?;
    if !path.is_file() {
        return Ok(false);
    }
    let session = read_session_file(&path)?;
    if session.run.is_some() {
        return Err(CommandError::SessionFailed(
            "delegated runs are discarded from their parent roster".to_string(),
        ));
    }
    if !session.messages.is_empty() {
        return Ok(false);
    }
    crate::session_loops::retire_session_loops(paths, session_id)?;
    crate::tracked_folders::unlink_session_file_with_composition(
        paths,
        session_id,
        &session.created_at,
        &path,
        "discard empty session",
    )?;
    Ok(true)
}

/// Remove a scratch Main session that was created only for execution-capacity
/// calibration. It has no user messages, but unlike an ordinary empty draft it
/// may have acquired strict-execution identities, so those are settled and
/// revoked through the normal destructive-cleanup boundary first.
pub(crate) fn discard_execution_capacity_calibration_session(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<bool> {
    if !crate::worker_execution::is_execution_capacity_calibration_session_id(session_id) {
        return Err(CommandError::SessionFailed(format!(
            "refusing to discard non-calibration session {session_id} through calibration cleanup"
        )));
    }
    cleanup_main_execution_identity_before_session_delete(paths, session_id)?;
    discard_empty_session_core(paths, session_id)
}

#[tauri::command]
pub fn list_trashed_sessions(
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<Vec<TrashSessionMetadata>> {
    list_trashed_session_metadata(&paths)
}

/// A catalog lookup needs a title, count and 120-character preview, not the
/// transcript's reasoning, tool timelines, attachments, or model payloads.
/// Stream past those fields instead of materializing/migrating full sessions.
#[derive(Default)]
struct CatalogMessageSummary {
    count: usize,
    preview: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct CatalogPreviewMessage {
    content: String,
}

impl<'de> Deserialize<'de> for CatalogMessageSummary {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct MessageVisitor;
        impl<'de> Visitor<'de> for MessageVisitor {
            type Value = CatalogMessageSummary;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an array of session messages")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut result = CatalogMessageSummary::default();
                while let Some(message) = seq.next_element::<CatalogPreviewMessage>()? {
                    result.count += 1;
                    let content = message.content.trim();
                    if !content.is_empty() {
                        result.preview = content.chars().take(120).collect();
                    }
                }
                if result.preview.is_empty() {
                    result.preview = "No messages yet".to_string();
                }
                Ok(result)
            }
        }
        deserializer.deserialize_seq(MessageVisitor)
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct SessionCatalogScan {
    #[serde(alias = "schema_version")]
    schema_version: u32,
    #[serde(alias = "session_id")]
    session_id: String,
    created_at: String,
    updated_at: String,
    main_agent_ordinal: Option<u64>,
    main_agent_display_name: Option<String>,
    messages: CatalogMessageSummary,
    token_count: u32,
    context_size: u32,
    title: String,
    interaction_mode: String,
    #[serde(alias = "workspace_root")]
    workspace_root: Option<String>,
    #[serde(alias = "project_id")]
    project_id: Option<String>,
    edit_policy: String,
    main_model_binding: Option<PersistedModelBinding>,
    subagent_model_binding: Option<PersistedModelBinding>,
    caveman_reasoning_effort: Option<String>,
    subagent_reasoning_effort: Option<String>,
    pinned: bool,
    archived: bool,
    // The run is an arbitrary large durable record; listing only needs to
    // know whether this is a delegated run so it can exclude it.
    run: Option<IgnoredAny>,
}

impl SessionCatalogScan {
    fn ordinary_metadata(self) -> Option<SessionMetadata> {
        if self.run.is_some() {
            return None;
        }
        // Pre-v3 sessions gain this stable association on normal load. Listing
        // must give the same projection without rewriting the transcript.
        let project_id = self.project_id.or_else(|| {
            (self.schema_version < crate::session_migrations::SESSION_SCHEMA_VERSION)
                .then(|| self.workspace_root.as_deref())
                .flatten()
                .map(|root| {
                    let mut hash: u32 = 0x811c9dc5;
                    for byte in root.trim().replace('\\', "/").as_bytes() {
                        hash ^= u32::from(*byte);
                        hash = hash.wrapping_mul(0x01000193);
                    }
                    format!("project-{hash:08x}")
                })
        });
        Some(SessionMetadata {
            session_id: self.session_id,
            created_at: self.created_at,
            updated_at: self.updated_at,
            main_agent_ordinal: self.main_agent_ordinal,
            main_agent_display_name: self.main_agent_display_name,
            message_count: self.messages.count,
            preview: if self.messages.preview.is_empty() {
                "No messages yet".to_string()
            } else {
                self.messages.preview
            },
            title: non_empty_title(&self.title),
            interaction_mode: normalize_interaction_mode(&self.interaction_mode),
            workspace_root: normalize_workspace_root(self.workspace_root),
            project_id,
            edit_policy: normalize_edit_policy(&self.edit_policy),
            token_count: self.token_count,
            context_size: self.context_size,
            pinned: self.pinned,
            archived: self.archived,
            main_model_binding: self.main_model_binding,
            subagent_model_binding: self.subagent_model_binding,
            caveman_reasoning_effort: self.caveman_reasoning_effort,
            subagent_reasoning_effort: self.subagent_reasoning_effort,
            run: None,
        })
    }
}

#[derive(Serialize, Deserialize)]
struct CachedCatalogMetadata {
    file_size: u64,
    modified_ns: u64,
    /// None means the file is a delegated run, not an ordinary chat.
    ordinary: Option<SessionMetadata>,
}

fn catalog_file_stamp(path: &Path) -> Option<(u64, u64)> {
    let info = fs::metadata(path).ok()?;
    let nanos = info.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_nanos();
    Some((info.len(), u64::try_from(nanos).ok()?))
}

fn cached_catalog_path(path: &Path) -> Option<PathBuf> {
    Some(path.parent()?.join(".catalog-cache-v1").join(path.file_name()?))
}

fn read_catalog_metadata(path: &Path) -> CommandResult<Option<SessionMetadata>> {
    let stamp = catalog_file_stamp(path);
    let cache_path = cached_catalog_path(path);
    if let (Some((file_size, modified_ns)), Some(cache)) = (stamp, cache_path.as_ref()) {
        if let Ok(bytes) = fs::read(cache) {
            if let Ok(cached) = serde_json::from_slice::<CachedCatalogMetadata>(&bytes) {
                if cached.file_size == file_size
                    && cached.modified_ns == modified_ns
                    && cached.ordinary.as_ref().is_none_or(|metadata| {
                        path.file_stem().and_then(|name| name.to_str()) == Some(metadata.session_id.as_str())
                    })
                {
                    return Ok(cached.ordinary);
                }
            }
        }
    }

    // Modern and most legacy records share these projection keys. The fast
    // decoder ignores large unknown fields. If a legacy/corrupt shape cannot
    // be projected, preserve existing full-read/migration error semantics.
    let scan = read_session_file_bytes(path).ok()
        .and_then(|bytes| serde_json::from_slice::<SessionCatalogScan>(&bytes).ok())
        .filter(|scan| {
            !scan.session_id.trim().is_empty()
                && !scan.created_at.is_empty()
                && !scan.updated_at.is_empty()
                && scan.schema_version <= crate::session_migrations::SESSION_SCHEMA_VERSION
        });
    let ordinary = match scan {
        Some(scan) => scan.ordinary_metadata(),
        None => {
            let session = read_session_file(path)?;
            (session.run.is_none()).then(|| metadata_for(&session))
        }
    };
    if let (Some((file_size, modified_ns)), Some(cache)) = (stamp, cache_path) {
        // This is a disposable acceleration hint. It must never make a valid
        // session unreadable, slow down a save, or hide a catalog error.
        if let Some(parent) = cache.parent() {
            if fs::create_dir_all(parent).is_ok() {
                if let Ok(bytes) = serde_json::to_vec(&CachedCatalogMetadata {
                    file_size, modified_ns, ordinary: ordinary.clone(),
                }) {
                    let _ = fs::write(cache, bytes);
                }
            }
        }
    }
    Ok(ordinary)
}

fn list_session_metadata(paths: &CodeDwellerPaths) -> CommandResult<Vec<SessionMetadata>> {
    let pulse_sessions = crate::pulse::owned_session_ids(paths)?;
    let mut sessions = Vec::new();
    let entries = match fs::read_dir(&paths.sessions) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(sessions),
        Err(error) => return Err(CommandError::SessionFailed(format!("list sessions: {error}"))),
    };
    for entry in entries {
        let entry = entry
            .map_err(|error| CommandError::SessionFailed(format!("read session entry: {error}")))?;
        let file_type = entry.file_type().map_err(|error| {
            CommandError::SessionFailed(format!("read session file type: {error}"))
        })?;
        if !file_type.is_file()
            || entry.path().extension().and_then(|ext| ext.to_str()) != Some("json")
        {
            continue;
        }
        let path = entry.path();
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else { continue };
        if pulse_sessions.contains(stem)
            || crate::worker_execution::is_execution_capacity_calibration_session_id(stem)
        {
            continue;
        }
        let Some(metadata) = read_catalog_metadata(&path)? else { continue };
        if pulse_sessions.contains(&metadata.session_id)
            || crate::worker_execution::is_execution_capacity_calibration_session_id(&metadata.session_id)
        {
            continue;
        }
        sessions.push(metadata);
    }
    sessions.sort_by(|left, right| right.updated_at.cmp(&left.updated_at));
    Ok(sessions)
}

#[cfg(test)]
mod session_catalog_projection_tests {
    use super::*;

    fn test_paths() -> (tempfile::TempDir, CodeDwellerPaths) {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            root.path().join("data"),
            "catalog-lookup-test".to_string(),
            root.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        (root, paths)
    }

    fn value(metadata: &SessionMetadata) -> Value {
        serde_json::to_value(metadata).unwrap()
    }

    #[test]
    fn fast_catalog_matches_full_projection_and_does_not_decode_transcripts() {
        let (_root, paths) = test_paths();
        let mut session = blank_session();
        session.session_id = "sess-catalog-speed".into();
        session.title = "Fast catalog".into();
        session.workspace_root = Some("E:\\work\\project".into());
        session.pinned = true;
        session.messages.push(PersistedMessage::agent_turn("u1", "user", "Hello"));
        session.messages.push(PersistedMessage::agent_turn(
            "a1", "assistant", &format!("Latest preview! {}", "x".repeat(40_000)),
        ));
        write_session_atomic(&paths, &mut session).unwrap();
        let path = session_path(&paths, &session.session_id).unwrap();
        let expected = metadata_for(&read_session_file(&path).unwrap());

        reset_session_decode_count();
        let first = list_session_metadata(&paths).unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(value(&first[0]), value(&expected));
        assert_eq!(session_decode_count(), 0, "the fast path must not decode full sessions");
        assert!(cached_catalog_path(&path).unwrap().is_file());

        let again = list_session_metadata(&paths).unwrap();
        assert_eq!(value(&again[0]), value(&expected));
        assert_eq!(session_decode_count(), 0, "cached reads must not decode full sessions");

        // Changing the transcript and title must invalidate the snapshot;
        // cached metadata is never an authority over current disk state.
        session.title = "Changed title".into();
        session.messages.push(PersistedMessage::agent_turn("u2", "user", "Newest message"));
        write_session_atomic(&paths, &mut session).unwrap();
        let updated = list_session_metadata(&paths).unwrap();
        assert_eq!(updated.len(), 1);
        assert_eq!(updated[0].title, "Changed title");
        assert_eq!(updated[0].message_count, 3);
        assert_eq!(updated[0].preview, "Newest message");
        assert_eq!(session_decode_count(), 0);

        fs::remove_file(path).unwrap();
        assert!(list_session_metadata(&paths).unwrap().is_empty());
    }

    #[test]
    fn old_project_sessions_get_the_same_id_and_preview_as_normal_migration() {
        let (_root, paths) = test_paths();
        let path = paths.sessions.join("sess-legacy-catalog.json");
        fs::write(&path, serde_json::to_vec(&json!({
            "schemaVersion": 1,
            "sessionId": "sess-legacy-catalog",
            "title": "Legacy",
            "createdAt": "2026-10-01T00:00:00Z",
            "updatedAt": "2026-10-02T00:00:00Z",
            "workspaceRoot": "E:\\legacy\\project",
            "messages": [
                {"id": "u1", "role": "user", "content": "The first question"},
                {"id": "a1", "role": "assistant", "content": "Response\\nwith newline"},
                {"id": "u2", "role": "user", "content": "Final preview"}
            ],
        })).unwrap()).unwrap();
        let expected = metadata_for(&read_session_file(&path).unwrap());
        reset_session_decode_count();
        let actual = list_session_metadata(&paths).unwrap();
        assert_eq!(actual.len(), 1);
        assert_eq!(value(&actual[0]), value(&expected));
        assert_eq!(session_decode_count(), 0);
    }

    #[test]
    fn delegated_runs_are_excluded_and_newer_unsupported_schemas_still_fail() {
        let (_root, paths) = test_paths();
        fs::write(paths.sessions.join("sess-catalog-delegated.json"),
            serde_json::to_vec(&json!({
                "sessionId": "sess-catalog-delegated",
                "createdAt": "2026-10-01T00:00:00Z",
                "updatedAt": "2026-10-01T00:00:00Z",
                "run": {"parentSessionId": "parent"}
            })).unwrap()).unwrap();
        assert!(list_session_metadata(&paths).unwrap().is_empty());
        let future = paths.sessions.join("sess-catalog-future.json");
        fs::write(&future, serde_json::to_vec(&json!({
            "schemaVersion": 999,
            "sessionId": "sess-catalog-future",
        })).unwrap()).unwrap();
        assert!(list_session_metadata(&paths).is_err());
        assert!(!cached_catalog_path(&future).unwrap().is_file());
    }

    /// Optional, read-only diagnostic for profiling a real-sized catalog.
    /// Never calls read_catalog_metadata(), so it cannot create cache files
    /// or alter the user's sessions. No session content is logged.
    #[test]
    #[ignore = "set CODE_DWELLER_CATALOG_BENCH_DIR to a session directory"]
    fn benchmark_existing_catalog_projection_without_writing_user_data() {
        let directory = std::env::var("CODE_DWELLER_CATALOG_BENCH_DIR").unwrap();
        let started = Instant::now();
        let mut scanned = 0usize;
        let mut projected = 0usize;
        let mut bytes_read = 0usize;
        for entry in fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            if entry.path().extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let bytes = read_session_file_bytes(&entry.path()).unwrap();
            bytes_read += bytes.len();
            scanned += 1;
            if serde_json::from_slice::<SessionCatalogScan>(&bytes).is_ok() {
                projected += 1;
            }
        }
        println!(
            "session catalog read-only scan: files={scanned}, projected={projected}, mebibytes={:.1}, elapsed_ms={}",
            bytes_read as f64 / 1_048_576.0,
            started.elapsed().as_millis(),
        );
    }

    #[test]
    #[ignore = "set CODE_DWELLER_CATALOG_BENCH_DIR to a session directory"]
    fn verify_real_legacy_catalog_parity_without_writing_user_data() {
        let directory = std::env::var("CODE_DWELLER_CATALOG_BENCH_DIR").unwrap();
        let mut compared = 0usize;
        let mut failed_to_decode = 0usize;
        let mut mismatches = Vec::new();
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let bytes = read_session_file_bytes(&path).unwrap();
            let fast = serde_json::from_slice::<SessionCatalogScan>(&bytes).unwrap()
                .ordinary_metadata();
            let migrated = crate::session_migrations::migrate_session_value(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
            ).unwrap();
            let full = serde_json::from_value::<SessionData>(migrated.value);
            let Ok(full) = full else {
                failed_to_decode += 1;
                continue;
            };
            let normal = metadata_for(&normalize_session_data(full));
            if let (Some(fast), true) = (fast, normal.run.is_none()) {
                compared += 1;
                let a = value(&fast);
                let b = value(&normal);
                if a != b {
                    let keys = b.as_object().unwrap().iter()
                        .filter(|(key, expected)| a.get(*key) != Some(*expected))
                        .map(|(key, _)| key.clone())
                        .collect::<Vec<_>>();
                    mismatches.push(keys);
                }
            }
        }
        println!(
            "legacy catalog parity: compared={compared}, full_decode_failures={failed_to_decode}, mismatches={}",
            mismatches.len(),
        );
        if !mismatches.is_empty() {
            println!("mismatched field names (no values): {:?}", &mismatches[..mismatches.len().min(5)]);
        }
        assert!(mismatches.is_empty());
    }
}

/// F3 deletion boundary for ordinary/Main sessions. A session-owned strict
/// execution identity is not disposable metadata: prove that no durable
/// process ownership remains, then revoke only this owner's SID/ACEs before
/// the session record itself disappears. Shared children use distinct owner
/// identities, so this never revokes sibling grants on the same workspace.
fn cleanup_main_execution_identity_before_session_delete(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<()> {
    crate::worker_execution::settle_run_execution_owners_for_destructive_cleanup(
        paths,
        session_id,
    )
    .map_err(|error| {
        CommandError::SessionFailed(format!(
            "session execution ownership must settle before deletion: {error}"
        ))
    })?;
    crate::sandbox_account::release_all_sandbox_ordinary_access_for_owner(
        &paths.data_root,
        session_id,
    )
    .map_err(|error| {
        CommandError::SessionFailed(format!(
            "release session sandbox ordinary access before deletion: {error}"
        ))
    })?;
    crate::worker_execution::revoke_worker_containment_identity(paths, session_id).map_err(
        |error| {
            CommandError::SessionFailed(format!(
                "revoke session execution containment before deletion: {error}"
            ))
        },
    )?;
    Ok(())
}

/// Delete an idle subsystem-owned ordinary session through the same trash path
/// used by the Sessions surface. The subsystem must prove idleness first.
pub(crate) fn delete_owned_session(
    paths: &CodeDwellerPaths,
    sidecar: &crate::sidecar::LlamaSidecarState,
    session_id: &str,
) -> CommandResult<bool> {
    let path = session_path(paths, session_id)?;
    if !path.is_file() {
        return Ok(false);
    }
    if read_session_file(&path)?.run.is_some() {
        return Err(CommandError::SessionFailed(
            "owned automation session unexpectedly contains a delegated run".to_string(),
        ));
    }
    cleanup_main_execution_identity_before_session_delete(paths, session_id)?;
    sidecar.pool.release_session_slot(session_id);
    move_session_to_trash(paths, &path, session_id)?;
    Ok(true)
}

/// Files owned by the ordinary Sessions surface. Other subsystems that need
/// to bulk-copy or bulk-remove user chats must use this boundary too, rather
/// than walking the session directory and accidentally treating Subagent runs as
/// generic chats.
pub(crate) fn ordinary_session_files(paths: &CodeDwellerPaths) -> CommandResult<Vec<PathBuf>> {
    list_session_metadata(paths)?
        .into_iter()
        .map(|session| session_path(paths, &session.session_id))
        .collect()
}

pub(crate) fn list_all_session_metadata(paths: &CodeDwellerPaths) -> CommandResult<Vec<SessionMetadata>> {
    let mut sessions = Vec::new();
    let entries = match fs::read_dir(&paths.sessions) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(sessions),
        Err(error) => return Err(CommandError::SessionFailed(format!("list sessions: {error}"))),
    };
    for entry in entries {
        let entry = entry
            .map_err(|error| CommandError::SessionFailed(format!("read session entry: {error}")))?;
        let file_type = entry.file_type().map_err(|error| {
            CommandError::SessionFailed(format!("read session file type: {error}"))
        })?;
        if !file_type.is_file()
            || entry.path().extension().and_then(|ext| ext.to_str()) != Some("json")
        {
            continue;
        }
        match read_session_file(&entry.path()) {
            Ok(session) => sessions.push(project_session_metadata(paths, session)),
            Err(error) => return Err(error),
        }
    }
    sessions.sort_by(|left, right| right.updated_at.cmp(&left.updated_at));
    Ok(sessions)
}

/// Single source of roster projection truth: both the complete session
/// catalog and the parent-scoped hot path use identical worker-owned metadata.
fn project_session_metadata(paths: &CodeDwellerPaths, session: SessionData) -> SessionMetadata {
    let mut metadata = metadata_for(&session);
    // P9.1: worker-owned state, not an inference from the public run status.
    if let Some(view) = metadata.run.as_mut() {
        match crate::worker_workspace::project_run_worker_truth(
            paths, &metadata.session_id, &view.run,
        ) {
            Ok(worker_truth) => view.worker_truth = worker_truth,
            Err(unavailable) => {
                view.worker_truth = None;
                view.worker_truth_unavailable = Some(unavailable);
            }
        }
        // P9.3: bounded detail without heavyweight validation evidence.
        view.detail = Some(crate::worker_workspace::build_run_detail_projection(
            paths,
            &view.run,
            &metadata.session_id,
            session.workspace_root.as_deref(),
            false,
        ));
    }
    metadata
}

#[tauri::command]
pub async fn delete_session(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    background: State<'_, crate::background_commands::BackgroundCommandState>,
    sidecar: State<'_, crate::sidecar::LlamaSidecarState>,
    session_id: String,
) -> CommandResult<DeleteSessionResult> {
    let path = session_path(&paths, &session_id)?;
    if !path.is_file() {
        return Ok(DeleteSessionResult {
            session_id,
            deleted: false,
            trash_path: None,
        });
    }
    if read_session_file(&path)?.run.is_some() {
        return Err(CommandError::SessionFailed(
            "delegated runs are managed from their parent roster".to_string(),
        ));
    }
    let delegated = agent_runs_for_parent(paths.inner(), &session_id)?;
    for (run_session_id, run) in &delegated {
        if !run.status.is_terminal() {
            crate::agent_runs::stop_run(&app, run_session_id).await?;
        }
    }
    if let Some(service) = app.try_state::<crate::project_lsp_service::ProjectLspService>() {
        service.close_session(&session_id).await
            .map_err(|error| CommandError::SessionFailed(error.message))?;
        for (run_session_id, _) in &delegated {
            service.close_session(run_session_id).await
                .map_err(|error| CommandError::SessionFailed(error.message))?;
        }
    }
    background.cancel_session(&session_id);
    cleanup_main_execution_identity_before_session_delete(paths.inner(), &session_id)?;
    sidecar.pool.release_session_slot(&session_id);
    let trash_path = move_session_to_trash(&paths, &path, &session_id)?;
    if let Some(inference) = app.try_state::<crate::inference::InferenceState>() {
        crate::inference::forget_deleted_session_runtime(inference.inner(), &session_id);
        for (run_session_id, _) in &delegated {
            crate::inference::forget_deleted_session_runtime(inference.inner(), run_session_id);
        }
    }
    Ok(DeleteSessionResult {
        session_id,
        deleted: true,
        trash_path: Some(trash_path.to_string_lossy().to_string()),
    })
}

#[tauri::command]
pub async fn delete_all_sessions(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    background: State<'_, crate::background_commands::BackgroundCommandState>,
    sidecar: State<'_, crate::sidecar::LlamaSidecarState>,
) -> CommandResult<DeleteAllSessionsResult> {
    let parents = list_session_metadata(paths.inner())?;
    let mut deleted_runtime_ids = Vec::new();
    for parent in &parents {
        deleted_runtime_ids.push(parent.session_id.clone());
        for (run_session_id, run) in agent_runs_for_parent(paths.inner(), &parent.session_id)? {
            if !run.status.is_terminal() {
                crate::agent_runs::stop_run(&app, &run_session_id).await?;
            }
            deleted_runtime_ids.push(run_session_id);
        }
    }
    if let Some(service) = app.try_state::<crate::project_lsp_service::ProjectLspService>() {
        for session_id in &deleted_runtime_ids {
            service.close_session(session_id).await
                .map_err(|error| CommandError::SessionFailed(error.message))?;
        }
    }
    let result = delete_all_session_records(paths.inner(), background.inner(), sidecar.inner())?;
    if let Some(inference) = app.try_state::<crate::inference::InferenceState>() {
        for session_id in deleted_runtime_ids {
            crate::inference::forget_deleted_session_runtime(inference.inner(), &session_id);
        }
    }
    Ok(result)
}

fn delete_all_session_records(
    paths: &CodeDwellerPaths,
    background: &crate::background_commands::BackgroundCommandState,
    sidecar: &crate::sidecar::LlamaSidecarState,
) -> CommandResult<DeleteAllSessionsResult> {
    let mut trash_paths = Vec::new();
    for metadata in list_session_metadata(paths)? {
        background.cancel_session(&metadata.session_id);
        cleanup_main_execution_identity_before_session_delete(paths, &metadata.session_id)?;
        sidecar.pool.release_session_slot(&metadata.session_id);
        let path = session_path(paths, &metadata.session_id)?;
        if path.is_file() {
            let trash_path = move_session_to_trash(paths, &path, &metadata.session_id)?;
            trash_paths.push(trash_path.to_string_lossy().to_string());
        }
    }
    Ok(DeleteAllSessionsResult {
        deleted_count: trash_paths.len(),
        trash_paths,
    })
}

#[tauri::command]
pub fn restore_trashed_session(
    paths: State<'_, CodeDwellerPaths>,
    trash_id: String,
) -> CommandResult<RestoreTrashSessionResult> {
    restore_trashed_session_sync(&paths, &trash_id)
}

#[tauri::command]
pub fn permanently_delete_trashed_session(
    paths: State<'_, CodeDwellerPaths>,
    trash_id: String,
) -> CommandResult<PermanentDeleteSessionResult> {
    permanently_delete_trashed_session_sync(&paths, &trash_id)
}

#[tauri::command]
pub async fn empty_session_trash(
    paths: State<'_, CodeDwellerPaths>,
    confirm: bool,
) -> CommandResult<EmptySessionTrashResult> {
    if !confirm {
        return Err(CommandError::SessionFailed(
            "empty trash requires confirmation".to_string(),
        ));
    }
    let paths = paths.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let items = list_trashed_session_metadata(&paths)?;
        delete_trash_items_sync(&paths, items)
    })
    .await
    .map_err(|error| {
        CommandError::SessionFailed(format!("join Empty Trash cleanup task: {error}"))
    })?
}

#[tauri::command]
pub fn get_session_trash_settings(
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<SessionTrashSettings> {
    read_trash_settings(&paths)
}

#[tauri::command]
pub fn set_session_trash_settings(
    paths: State<'_, CodeDwellerPaths>,
    auto_purge_enabled: bool,
    auto_purge_days: u32,
) -> CommandResult<SessionTrashSettings> {
    let settings = SessionTrashSettings {
        auto_purge_enabled,
        auto_purge_days: normalize_auto_purge_days(auto_purge_days)?,
    };
    write_trash_settings(&paths, &settings)?;
    Ok(settings)
}

#[tauri::command]
pub fn run_session_trash_auto_purge(
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<AutoPurgeSessionTrashResult> {
    run_session_trash_auto_purge_sync(&paths)
}

fn generate_session_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    format!("sess-{nanos}")
}

fn generate_project_id() -> String {
    format!("project-{}", unique_stamp())
}

fn default_session_title() -> String {
    "New session".to_string()
}

fn default_interaction_mode() -> String {
    "caveman".to_string()
}

fn default_session_permission_mode() -> String {
    "ask".to_string()
}

fn default_edit_policy() -> String {
    "ledger".to_string()
}

fn normalize_interaction_mode(mode: &str) -> String {
    match mode {
        "agentic" | "code" => mode.to_string(),
        _ => default_interaction_mode(),
    }
}

fn normalize_edit_policy(policy: &str) -> String {
    match policy {
        "staging" => "staging".to_string(),
        _ => default_edit_policy(),
    }
}

fn normalize_workspace_root(root: Option<String>) -> Option<String> {
    root.map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn project_registry_path(paths: &CodeDwellerPaths) -> PathBuf {
    paths.config.join("projects.json")
}

fn project_key(root: &str) -> String {
    root.replace('\\', "/")
        .trim_end_matches('/')
        .trim_start_matches("//?/")
        .to_ascii_lowercase()
}

fn canonical_project_root(root: &str) -> CommandResult<String> {
    let root = root.trim();
    if root.is_empty() {
        return Err(CommandError::SessionFailed(
            "project workspace root is empty".to_string(),
        ));
    }
    let path = PathBuf::from(root);
    if !path.is_absolute() {
        return Err(CommandError::SessionFailed(format!(
            "project workspace root must be absolute: {root}"
        )));
    }
    if !path.is_dir() {
        return Err(CommandError::SessionFailed(format!(
            "project workspace folder does not exist: {root}"
        )));
    }
    fs::canonicalize(&path)
        .map(|canonical| canonical.to_string_lossy().to_string())
        .map_err(|error| {
            CommandError::SessionFailed(format!("resolve project workspace root {root}: {error}"))
        })
}

fn read_project_registry(paths: &CodeDwellerPaths) -> CommandResult<ProjectRegistry> {
    let path = project_registry_path(paths);
    if !path.is_file() {
        return Ok(ProjectRegistry::default());
    }
    let registry: ProjectRegistry =
        serde_json::from_str(&fs::read_to_string(&path).map_err(|error| {
            CommandError::SessionFailed(format!("read project registry: {error}"))
        })?)
        .map_err(|error| CommandError::SessionFailed(format!("parse project registry: {error}")))?;
    if registry.version != PROJECT_REGISTRY_VERSION {
        return Err(CommandError::SessionFailed(format!(
            "unsupported project registry version: {}",
            registry.version
        )));
    }
    Ok(registry)
}

fn write_project_registry_atomic(
    paths: &CodeDwellerPaths,
    registry: &ProjectRegistry,
) -> CommandResult<()> {
    fs::create_dir_all(&paths.config)
        .map_err(|error| CommandError::SessionFailed(format!("create config dir: {error}")))?;
    let target = project_registry_path(paths);
    let temp = paths
        .config
        .join(format!("projects.json.tmp-{}", unique_stamp()));
    let body = serde_json::to_vec_pretty(registry)
        .map_err(|error| CommandError::SessionFailed(format!("serialize projects: {error}")))?;
    let mut file = File::create_new(&temp)
        .map_err(|error| CommandError::SessionFailed(format!("create project temp file: {error}")))?;
    file.write_all(&body)
        .map_err(|error| CommandError::SessionFailed(format!("write project temp file: {error}")))?;
    file.sync_all()
        .map_err(|error| CommandError::SessionFailed(format!("sync project temp file: {error}")))?;
    drop(file);
    replace_file(&temp, &target)
        .map_err(|error| CommandError::SessionFailed(format!("commit project registry: {error}")))
}

fn ensure_project_registered(
    paths: &CodeDwellerPaths,
    workspace_root: &str,
) -> CommandResult<ProjectRecord> {
    let workspace_root = canonical_project_root(workspace_root)?;
    let key = project_key(&workspace_root);
    let lock = PROJECT_REGISTRY_LOCK.get_or_init(|| Mutex::new(()));
    let _guard = lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock project registry: {error}")))?;
    let mut registry = read_project_registry(paths)?;
    if let Some(index) = registry
        .projects
        .iter()
        .position(|project| project_key(&project.workspace_root) == key)
    {
        if registry.projects[index].project_id.is_none() {
            registry.projects[index].project_id = Some(generate_project_id());
            write_project_registry_atomic(paths, &registry)?;
        }
        return Ok(registry.projects[index].clone());
    }
    let project = ProjectRecord {
        project_id: Some(generate_project_id()),
        workspace_root,
        created_at: Local::now().to_rfc3339(),
    };
    // Appended, not sorted. Registry order is the user's chosen order once they
    // have reordered anything, and re-sorting on every add would silently discard
    // it. A new project lands at the end, where it is easy to find and easy to move.
    registry.projects.push(project.clone());
    write_project_registry_atomic(paths, &registry)?;
    Ok(project)
}

/// Registered projects in registry order — which is the user's order — followed by
/// any project implied by a session whose root was never registered. The implied
/// tail is sorted by name because it has no user-chosen position to preserve.
fn list_project_records(paths: &CodeDwellerPaths) -> CommandResult<Vec<ProjectRecord>> {
    let mut projects = {
        let lock = PROJECT_REGISTRY_LOCK.get_or_init(|| Mutex::new(()));
        let _guard = lock.lock().map_err(|error| {
            CommandError::SessionFailed(format!("lock project registry: {error}"))
        })?;
        read_project_registry(paths)?.projects
    };
    let registered = projects.len();
    for session in list_session_metadata(paths)? {
        let Some(workspace_root) = session.workspace_root else {
            continue;
        };
        let key = project_key(&workspace_root);
        if projects
            .iter()
            .any(|project| project_key(&project.workspace_root) == key)
        {
            continue;
        }
        projects.push(ProjectRecord {
            project_id: session.project_id,
            workspace_root,
            created_at: session.created_at,
        });
    }
    projects[registered..].sort_by(|left, right| {
        project_key(&left.workspace_root).cmp(&project_key(&right.workspace_root))
    });
    Ok(projects)
}

#[cfg(test)]
pub(crate) fn is_registered_project(paths: &CodeDwellerPaths, root: &str) -> CommandResult<bool> {
    let key = project_key(root);
    Ok(list_project_records(paths)?.iter().any(|project| project_key(&project.workspace_root) == key))
}

/// Full-decode read of a session's canonical root. Test-only since F1:
/// production routing reads the cached, transcript-free workspace projection
/// (`read_session_workspace_state` + `canonical_session_root`).
#[cfg(test)]
pub(crate) fn session_project_root(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<Option<PathBuf>> {
    let session = read_session_file(&session_path(paths, session_id)?)?;
    let Some(workspace_root) = normalize_workspace_root(session.workspace_root) else {
        return Ok(None);
    };
    canonical_project_root(&workspace_root).map(PathBuf::from).map(Some)
}

fn non_empty_title(title: &str) -> String {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        default_session_title()
    } else {
        trimmed.chars().take(60).collect()
    }
}

/// Chat Run Ownership and Save Integrity §6.1 — decide the model stamp.
///
/// The rule: **the stamp follows the accounting it describes.**
///
/// - A save carrying accounting (non-zero spend or context) stamps the model
///   that produced it.
/// - A save carrying no accounting keeps whatever was already on disk. This is
///   what makes an ordinary metadata write — rename, pin, mode switch,
///   append-on-send before inference runs — non-destructive.
/// - A session that has never had accounting therefore has no stamp, so the
///   model-change gate cannot fire on a session with nothing to invalidate.
///
/// Enforced backend-side rather than trusted from the payload: the invariant
/// has to hold for every save path, including ones written later that have a
/// model loaded but nothing to attribute to it.
type ModelStamp = (Option<String>, Option<String>, Option<u32>);

fn resolve_model_stamp(
    token_count: u32,
    context_size: u32,
    incoming: ModelStamp,
    existing: Option<&SessionData>,
) -> ModelStamp {
    let carries_accounting = token_count > 0 || context_size > 0;
    let inherited = || {
        (
            existing.and_then(|s| s.model_id.clone()),
            existing.and_then(|s| s.model_route.clone()),
            existing.and_then(|s| s.model_context_max),
        )
    };
    if !carries_accounting {
        return inherited();
    }
    // Accounting present but the caller named no model: keep the existing stamp
    // rather than clearing it. Dropping it would silently make a stale session
    // look unstamped, and an unstamped session is treated as safe to resume.
    match incoming {
        (None, None, None) => inherited(),
        stamp => stamp,
    }
}

/// Chat Run Ownership and Save Integrity §6 step 1 (I2).
///
/// `expected` is the revision the caller read before building its payload.
/// A mismatch means another writer committed in between — for the motivating
/// case, a chat run that finished after the user navigated to a different
/// session and would otherwise have written its transcript over that session's.
///
/// `None` is not "force"; it is "this caller has not been converted yet" and
/// keeps the historical last-writer-wins behaviour so unconverted callers do
/// not start failing. Converted callers always pass `Some`.
fn check_revision_guard(
    expected: Option<u64>,
    on_disk: u64,
    session_id: &str,
) -> CommandResult<()> {
    match expected {
        Some(expected) if expected != on_disk => Err(CommandError::SessionRevisionConflict(
            format!("session {session_id} moved from revision {expected} to {on_disk} before this save"),
        )),
        _ => Ok(()),
    }
}

fn normalize_session_data(mut data: SessionData) -> SessionData {
    data.title = non_empty_title(&data.title);
    data.interaction_mode = normalize_interaction_mode(&data.interaction_mode);
    data.permission_mode = crate::boot::normalize_permission_mode(&data.permission_mode);
    data.workspace_root = normalize_workspace_root(data.workspace_root);
    data
}

/// Assign a project identity exactly once for a session that already carries a
/// workspace root. The identity is independent of that root, so moving,
/// clearing, or reselecting the root does not silently change the association.
/// Rootless sessions remain private and unassigned.
fn migrate_session_project_identity(
    _paths: &CodeDwellerPaths,
    data: &mut SessionData,
) -> CommandResult<bool> {
    if data.workspace_selection == Some(WorkspaceSelection::JustChatting) {
        let root_changed = data.workspace_root.take().is_some();
        let project_changed = data.project_id.take().is_some();
        return Ok(root_changed || project_changed);
    }
    if data
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .is_some()
    {
        return Ok(false);
    }
    data.project_id = None;
    if data.workspace_root.is_some() {
        data.project_id = Some(generate_project_id());
        return Ok(true);
    }
    Ok(false)
}

/// Drop any structurally-invalid tool timeline before persisting, emitting a
/// diagnostic. Timelines loaded from disk are already validated by the load
/// deserializer; this guards in-process/runtime-built ones at the save boundary.
fn quarantine_invalid_message_timelines(messages: &mut [PersistedMessage]) {
    for message in messages.iter_mut() {
        if let Some(timeline) = &message.tool_timeline {
            if let Err(error) = validate_timeline(timeline) {
                eprintln!("[sessions] dropping invalid tool timeline on save: {error}");
                message.tool_timeline = None;
            }
        }
    }
}

fn validate_session_id(session_id: &str) -> CommandResult<()> {
    let valid = session_id.len() >= 6
        && session_id.len() <= 120
        && session_id.starts_with("sess-")
        && session_id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_');
    if valid {
        Ok(())
    } else {
        Err(CommandError::SessionFailed(format!(
            "invalid session id: {session_id}"
        )))
    }
}

fn validate_trash_id(trash_id: &str) -> CommandResult<()> {
    let valid = trash_id.len() >= 11
        && trash_id.len() <= 180
        && trash_id.starts_with("sess-")
        && trash_id.ends_with(".json")
        && !trash_id.contains("..")
        && !trash_id.contains('/')
        && !trash_id.contains('\\')
        && !trash_id.contains(':')
        && trash_id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.');
    if valid {
        Ok(())
    } else {
        Err(CommandError::SessionFailed(format!(
            "invalid trash id: {trash_id}"
        )))
    }
}

pub(crate) fn session_path(paths: &CodeDwellerPaths, session_id: &str) -> CommandResult<PathBuf> {
    validate_session_id(session_id)?;
    Ok(paths.sessions.join(format!("{session_id}.json")))
}

/// The project identity a session (typically a delegated run's) is bound to,
/// read-only. Used by workspace placement so metadata can record which
/// project a physical workspace belongs to (spec §14 layout).
///
/// Test-only: its sole remaining caller is the legacy `prepare_for_run_at`
/// fixture.
#[cfg(test)]
pub(crate) fn session_project_id(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<Option<String>> {
    let path = session_path(paths, session_id)?;
    if !path.is_file() {
        return Ok(None);
    }
    let session = read_session_file(&path)?;
    Ok(session.project_id.clone())
}

/// Return the session-owned project identity only when `workspace_root` is the
/// same project root the session is durably bound to. A session project id is
/// intentionally stable across root changes, so copying it onto a different
/// current picker/fallback root would incorrectly transfer project-scoped
/// trust and settings to that root.
pub(crate) fn session_project_id_for_workspace(
    paths: &CodeDwellerPaths,
    session_id: &str,
    workspace_root: &str,
) -> CommandResult<Option<String>> {
    let path = session_path(paths, session_id)?;
    if !path.is_file() {
        return Ok(None);
    }
    let session = read_session_file(&path)?;
    let Some(stored_root) = normalize_workspace_root(session.workspace_root.clone()) else {
        return Ok(None);
    };
    let stored_root = canonical_project_root(&stored_root)?;
    let effective_root = canonical_project_root(workspace_root)?;
    if project_key(&stored_root) != project_key(&effective_root) {
        return Ok(None);
    }
    Ok(session.project_id.clone())
}

/// Resolve the durable project identity for an effective Git target. A session
/// keeps its existing project identity when the effective target is the same
/// project it is already bound to. If the effective target changed, use that
/// registered project's own identity instead of transferring the session's
/// unrelated project-scoped authority to the new root.
pub(crate) fn project_id_for_workspace_target(
    paths: &CodeDwellerPaths,
    session_id: &str,
    workspace_root: &str,
) -> CommandResult<String> {
    if let Some(project_id) = session_project_id_for_workspace(paths, session_id, workspace_root)?
        .filter(|project_id| !project_id.trim().is_empty())
    {
        return Ok(project_id);
    }
    ensure_project_registered(paths, workspace_root)?
        .project_id
        .filter(|project_id| !project_id.trim().is_empty())
        .ok_or_else(|| {
            CommandError::SessionFailed(format!(
                "registered project has no durable identity: {workspace_root}"
            ))
        })
}

fn trash_dir(paths: &CodeDwellerPaths) -> PathBuf {
    paths.sessions.join(".trash")
}

fn trash_path(paths: &CodeDwellerPaths, trash_id: &str) -> CommandResult<PathBuf> {
    validate_trash_id(trash_id)?;
    Ok(trash_dir(paths).join(trash_id))
}

pub(crate) fn read_session_file(path: &Path) -> CommandResult<SessionData> {
    read_session_file_migrated(path).map(|(data, _)| data)
}

// Full session decodes performed on THIS thread.
//
// Decoding a session file is the expensive unit of work in the whole module —
// read, parse to `Value`, migrate the tree, re-deserialize into `SessionData`
// — so scan cost is honestly measured by counting it. Thread-local because the
// test binary runs tests in parallel and a shared counter would see every
// other test's reads.
#[cfg(test)]
thread_local! {
    pub(crate) static SESSION_DECODES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Decodes counted on this thread since the last reset.
#[cfg(test)]
pub(crate) fn session_decode_count() -> usize {
    SESSION_DECODES.with(|count| count.get())
}

#[cfg(test)]
pub(crate) fn reset_session_decode_count() {
    SESSION_DECODES.with(|count| count.set(0));
}

fn read_session_file_migrated(path: &Path) -> CommandResult<(SessionData, bool)> {
    #[cfg(test)]
    SESSION_DECODES.with(|count| count.set(count.get() + 1));
    let raw = read_session_file_text(path).map_err(|error| {
        CommandError::SessionFailed(format!("read {}: {error}", path.display()))
    })?;
    let value: Value = serde_json::from_str(&raw).map_err(|error| {
        CommandError::SessionFailed(format!("parse {}: {error}", path.display()))
    })?;
    if let Err(error) = preserve_invalid_timeline_evidence(path, &raw, &value) {
        // Loading remains tolerant. The original bytes still contain the
        // evidence, and every writer retries preservation before replacing it.
        eprintln!(
            "[sessions] timeline evidence remains in {}: {error:?}",
            path.display()
        );
    }
    let migrated = crate::session_migrations::migrate_session_value(value)
        .map_err(|error| CommandError::SessionFailed(format!("migrate {}: {error}", path.display())))?;
    let data: SessionData = serde_json::from_value(migrated.value).map_err(|error| {
        CommandError::SessionFailed(format!("decode {}: {error}", path.display()))
    })?;
    Ok((normalize_session_data(data), migrated.changed))
}

#[cfg(windows)]
fn session_file_io_lock(path: &Path) -> std::io::Result<Arc<std::sync::RwLock<()>>> {
    let mut locks = SESSION_FILE_IO_LOCKS
        .get_or_init(Default::default)
        .lock()
        .map_err(|error| std::io::Error::other(format!("session I/O registry poisoned: {error}")))?;
    Ok(locks
        .entry(path.to_path_buf())
        .or_insert_with(|| Arc::new(std::sync::RwLock::new(())))
        .clone())
}

/// Readers must release their Windows file handles before a same-process
/// MoveFileExW replacement can begin. Keep the gate only over file I/O, not
/// JSON parsing, model work or session mutations (which have other locks).
/// Streaming readers use this closure to keep the gate until their File closes.
pub(crate) fn with_session_file_read<T>(path: &Path, read: impl FnOnce() -> T) -> std::io::Result<T> {
    #[cfg(windows)]
    {
        let lock = session_file_io_lock(path)?;
        let _guard = lock
            .read()
            .map_err(|error| std::io::Error::other(format!("session read gate poisoned: {error}")))?;
        Ok(read())
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        Ok(read())
    }
}

fn read_session_file_text(path: &Path) -> std::io::Result<String> {
    with_session_file_read(path, || fs::read_to_string(path))?
}

fn read_session_file_bytes(path: &Path) -> std::io::Result<Vec<u8>> {
    with_session_file_read(path, || fs::read(path))?
}

/// Preserve the original session bytes when a typed timeline is rejected.
/// Content-addressed copies survive renderer filtering and message removal.
fn preserve_invalid_timeline_evidence(path: &Path, raw: &str, value: &Value) -> CommandResult<()> {
    let invalid = value
        .get("messages")
        .and_then(Value::as_array)
        .is_some_and(|messages| {
            messages.iter().any(|message| {
                timeline_from_optional_json(message.get("toolTimeline")).is_err()
            })
        });
    if !invalid {
        return Ok(());
    }

    use sha2::{Digest, Sha256};

    let digest = format!("{:x}", Sha256::digest(raw.as_bytes()));
    let quarantine = path.with_file_name(".quarantine");
    fs::create_dir_all(&quarantine).map_err(|error| {
        CommandError::SessionFailed(format!(
            "create timeline quarantine {}: {error}",
            quarantine.display()
        ))
    })?;
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("session");
    let target = quarantine.join(format!("{stem}-tool-timeline-{digest}.json"));
    match fs::read(&target) {
        Ok(bytes) if bytes == raw.as_bytes() => return Ok(()),
        Ok(_) => {
            return Err(CommandError::SessionFailed(format!(
                "timeline quarantine evidence differs: {}",
                target.display()
            )))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(CommandError::SessionFailed(format!(
                "read timeline quarantine {}: {error}",
                target.display()
            )))
        }
    }

    let temp = quarantine.join(format!(".{digest}.tmp-{}", unique_stamp()));
    let mut file = File::create_new(&temp).map_err(|error| {
        CommandError::SessionFailed(format!("create timeline quarantine temp: {error}"))
    })?;
    file.write_all(raw.as_bytes())
        .and_then(|_| file.sync_all())
        .map_err(|error| {
            CommandError::SessionFailed(format!("write timeline quarantine: {error}"))
        })?;
    drop(file);
    replace_file(&temp, &target).map_err(|error| {
        CommandError::SessionFailed(format!("commit timeline quarantine: {error}"))
    })?;
    Ok(())
}

/// F3 commit-vault: replace every secret-bearing span in a message list
/// (content, reasoning, previous response, attachments, and native transcripts)
/// with an opaque handle. Returns whether anything was rewritten. Fail-closed —
/// a vault error aborts the write rather than persisting raw.
fn sanitize_persisted_messages(
    messages: &mut [PersistedMessage],
    vault: &crate::secret_vault::SecretVault,
) -> CommandResult<bool> {
    let mut changed = false;
    for message in messages.iter_mut() {
        changed |= sanitize_string_field(&mut message.content, vault)?;
        if let Some(reasoning) = message.reasoning_content.as_mut() {
            changed |= sanitize_string_field(reasoning, vault)?;
        }
        if let Some(previous) = message.previous_response.as_mut() {
            changed |= sanitize_string_field(previous, vault)?;
        }
        if let Some(model_content) = message.model_content.as_mut() {
            changed |= sanitize_string_field(model_content, vault)?;
        }
        if let Some(bridge_source) = message.bridge_source.as_mut() {
            changed |= sanitize_string_field(bridge_source, vault)?;
        }
        if let Some(bridge_sender_id) = message.bridge_sender_id.as_mut() {
            changed |= sanitize_string_field(bridge_sender_id, vault)?;
        }
        if let Some(attachments) = message.attachments.as_mut() {
            let vaulted = crate::secret_sanitizer::commit_json_value(attachments, vault)
                .map_err(CommandError::SecretVaultFailed)?;
            if !vaulted.is_empty() {
                changed = true;
            }
        }
        if let Some(transcript) = message.native_tool_transcript.as_mut() {
            let vaulted = crate::secret_sanitizer::commit_json_value(transcript, vault)
                .map_err(CommandError::SecretVaultFailed)?;
            if !vaulted.is_empty() {
                changed = true;
            }
        }
    }
    Ok(changed)
}

/// In-memory, non-persisting display fallback for an untrusted secret index.
/// Redact the entire renderer payload, not only top-level message content:
/// tool timelines, plans, attachments and recovery records can carry secrets.
/// Existing opaque handles remain opaque. No mutations are written back.
fn redact_untrusted_session_view(data: &mut SessionData) -> CommandResult<()> {
    let mut value = serde_json::to_value(&*data)
        .map_err(|e| CommandError::SecretVaultFailed(format!("serialize degraded session view: {e}")))?;
    crate::secret_sanitizer::redact_detected_json_value(&mut value);
    *data = serde_json::from_value(value)
        .map_err(|e| CommandError::SecretVaultFailed(format!("deserialize degraded session view: {e}")))?;
    Ok(())
}

/// Redact transcripts in a serialized session at boundaries that do not own a
/// vault, preserving the surrounding native JSON structure.
pub(crate) fn redact_native_tool_transcripts(session: &mut Value) {
    let Some(messages) = session.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    for message in messages {
        for key in ["nativeToolTranscript", "native_tool_transcript"] {
            if let Some(transcript) = message.get_mut(key) {
                crate::secret_sanitizer::redact_detected_json_value(transcript);
            }
        }
    }
}

fn sanitize_string_field(
    value: &mut String,
    vault: &crate::secret_vault::SecretVault,
) -> CommandResult<bool> {
    let outcome =
        crate::secret_sanitizer::commit(value, vault).map_err(CommandError::SecretVaultFailed)?;
    if outcome.had_secrets {
        *value = outcome.text;
        Ok(true)
    } else {
        Ok(false)
    }
}

pub(crate) fn set_session_permission_mode(
    paths: &CodeDwellerPaths,
    session_id: &str,
    permission_mode: &str,
) -> CommandResult<()> {
    let session_lock = session_write_lock(session_id)?;
    let _session_guard = session_lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock session permission mode: {error}")))?;
    let path = session_path(paths, session_id)?;
    if !path.is_file() {
        return Ok(());
    }
    let mut session = read_session_file(&path)?;
    let permission_mode = crate::boot::normalize_permission_mode(permission_mode);
    if session.permission_mode == permission_mode {
        return Ok(());
    }
    session.permission_mode = permission_mode;
    session.updated_at = Local::now().to_rfc3339();
    write_session_atomic(paths, &mut session)
}

pub(crate) fn session_write_lock(session_id: &str) -> CommandResult<Arc<Mutex<()>>> {
    validate_session_id(session_id)?;
    let locks = SESSION_WRITE_LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut locks = locks
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock session write registry: {error}")))?;
    Ok(locks
        .entry(session_id.to_string())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone())
}

/// Persist the provider-history boundary after the shared backend compactor
/// has anchored the older history. The current Human directive and this run's
/// eventual assistant result remain on the next model-facing turn.
///
/// Match the assistant shell by request identity. A newer queued Human turn
/// may already exist after that shell and must not be silently consumed.
pub(crate) fn persist_backend_compact_boundary(
    paths: &CodeDwellerPaths,
    session_id: &str,
    request_id: &str,
) -> CommandResult<Option<u32>> {
    let lock = session_write_lock(session_id)?;
    let _guard = lock.lock().map_err(|error|
        CommandError::SessionFailed(format!("lock compact boundary: {error}")))?;
    let path = session_path(paths, session_id)?;
    let mut session = read_session_file(&path)?;
    let Some(assistant_index) = session.messages.iter().position(|message| {
        message.role == "assistant"
            && (message.request_id.as_deref() == Some(request_id)
                || message.id == format!("run-turn:{request_id}"))
    }) else {
        return Ok(None);
    };
    let Some(user_index) = session.messages[..assistant_index].iter()
        .rposition(|message| message.role == "user")
    else {
        return Ok(None);
    };
    let boundary = u32::try_from(user_index).unwrap_or(u32::MAX);
    // Replay is installed only after the active request's durable assistant
    // shell has been verified. Stage it before advancing the boundary so a
    // failed copy cannot make the next turn lose preserved context. Repeat
    // even when the boundary is unchanged: a later in-turn compaction may
    // produce a newer, more useful tail.
    crate::compact::stage_backend_replay_tail(paths, session_id)?;
    if boundary > session.compact_boundary_message_count {
        session.compact_boundary_message_count = boundary;
        // Coordination metadata must not invalidate the running renderer's
        // transcript revision. Future renderer saves merge the larger bound.
        write_session_side_channel(paths, &mut session)?;
    }
    Ok(Some(session.compact_boundary_message_count))
}

#[cfg(test)]
mod backend_compaction_boundary_regressions {
    use super::*;

    #[test]
    fn worker_backend_compaction_preserves_current_objective_and_queued_human_but_drops_old_history() {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            root.path().join("data"), "compact-worker-boundary".into(),
            root.path().join("source"),
        );
        ensure_session(&paths, "sess-worker-boundary", "CODING 1").unwrap();
        let path = session_path(&paths, "sess-worker-boundary").unwrap();
        let mut session = read_session_file(&path).unwrap();
        session.messages = vec![
            PersistedMessage::agent_turn("old-user", "user", "A very old task"),
            PersistedMessage::agent_turn("old-answer", "assistant", "A very old answer"),
            PersistedMessage::agent_turn("active-user", "user", "Check the current document against Git HEAD"),
            PersistedMessage::agent_turn("run-turn:active-worker", "assistant", "Current work completed"),
            PersistedMessage::agent_turn("queued-human", "user", "Additional instructions for the next turn"),
        ];
        session.messages[3].request_id = Some("active-worker".into());
        write_session_file(&paths, &session).unwrap();
        let encoded_session = "sess-worker-boundary".as_bytes().iter()
            .map(|byte| format!("{byte:02x}")).collect::<String>();
        let checkpoint_dir = paths.config.join("compactions").join(encoded_session);
        fs::create_dir_all(&checkpoint_dir).unwrap();
        fs::write(checkpoint_dir.join("compact-tail.json"), json!({
            "version":"1.0", "sessionId":"sess-worker-boundary",
            "messages":[{"role":"tool","content":"Evidence retained by the compactor"}]
        }).to_string()).unwrap();
        assert_eq!(
            persist_backend_compact_boundary(&paths, "sess-worker-boundary", "unknown-worker").unwrap(),
            None, "an unrelated request cannot change the session boundary",
        );
        assert!(!checkpoint_dir.join("compact-replay-tail.json").exists(),
            "an unknown request cannot stage an unrelated checkpoint");
        assert_eq!(
            persist_backend_compact_boundary(&paths, "sess-worker-boundary", "active-worker").unwrap(),
            Some(2), "boundary starts at the active Human, not the later queued one",
        );
        assert_eq!(
            persist_backend_compact_boundary(&paths, "sess-worker-boundary", "active-worker").unwrap(),
            Some(2), "repeating the same checkpoint cannot advance the boundary twice",
        );
        let reloaded = read_session_file(&path).unwrap();
        assert_eq!(reloaded.compact_boundary_message_count, 2);
        let resumed = model_messages_for_session_with_policy(&reloaded, Some(&paths), true);
        let history = serde_json::to_string(&resumed).unwrap();
        assert!(!history.contains("A very old task"), "old provider history must stay compacted");
        assert!(!history.contains("A very old answer"), "old provider history must stay compacted");
        assert!(history.contains("Check the current document against Git HEAD"));
        assert!(history.contains("Current work completed"));
        assert!(history.contains("Additional instructions for the next turn"));
        assert!(crate::compact::load_backend_replay_tail(&paths, "sess-worker-boundary")
            .unwrap().unwrap().contains("Evidence retained by the compactor"));
    }
}

/// Append one runtime-authored assistant message to its owning session even
/// when that session is not the one currently shown in the renderer.  The
/// per-session lock is shared with `save_session`, so a background completion
/// cannot race a foreground save and lose either write.  Replaying the same
/// completion is idempotent by the stable message ID.
pub(crate) fn append_owned_assistant_message(
    paths: &CodeDwellerPaths,
    session_id: &str,
    mut message: PersistedMessage,
) -> CommandResult<SessionData> {
    let session_lock = session_write_lock(session_id)?;
    let _session_guard = session_lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock session append: {error}")))?;
    let path = session_path(paths, session_id)?;
    let mut session = read_session_file(&path)?;
    if session.messages.iter().any(|existing| existing.id == message.id) {
        return Ok(session);
    }
    quarantine_invalid_message_timelines(std::slice::from_mut(&mut message));
    session.messages.push(message);
    session.updated_at = Local::now().to_rfc3339();
    write_session_atomic(paths, &mut session)?;
    Ok(session)
}

pub(crate) fn complete_automation_turn(
    paths: &CodeDwellerPaths,
    session_id: &str,
    mut message: PersistedMessage,
    accounting: RunSessionAccounting,
) -> CommandResult<()> {
    // Scheduled turns have no foreground renderer to checkpoint their tool
    // timeline. The executor has already written terminal toolExecuted events
    // to the append-only log; capture exactly this assistant host's rows now,
    // before writing the completed assistant message. Do the log read outside
    // the session lock so unrelated session operations are not blocked by it.
    reconcile_logged_tool_calls(paths, session_id, std::slice::from_mut(&mut message));
    let session_lock = session_write_lock(session_id)?;
    let _session_guard = session_lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock automation completion: {error}")))?;
    let path = session_path(paths, session_id)?;
    let mut session = read_session_file(&path)?;
    quarantine_invalid_message_timelines(std::slice::from_mut(&mut message));
    if !session.messages.iter().any(|existing| existing.id == message.id) {
        session.messages.push(message);
    }
    session.token_count = accounting.token_count;
    session.context_size = accounting.context_size;
    session.model_id = accounting.model_id;
    session.model_route = accounting.model_route;
    session.model_context_max = accounting.model_context_max;
    session.updated_at = Local::now().to_rfc3339();
    write_session_atomic(paths, &mut session)
}

/// A scheduled provider attempt can fail after its user prompt was admitted
/// but before there is any assistant answer to commit. Keep an explicitly
/// host-authored, request-scoped diagnostic in the same durable session. The
/// existing host-recovered provenance excludes it from model-facing history;
/// it must never be mistaken for a model response on the next Pulse rank.
///
/// Only the caller's bounded, code-derived summary/note belong here. Never
/// accept the provider's raw response body or speculative assistant content.
pub(crate) fn record_automation_turn_failure(
    paths: &CodeDwellerPaths,
    session_id: &str,
    assistant_message_id: &str,
    request_id: &str,
    summary: &str,
    note: &str,
) -> CommandResult<()> {
    let mut message = PersistedMessage::host_recovered_record(
        assistant_message_id, summary, note,
    ).with_request_id(Some(request_id.to_string()));
    message.record_kind = Some(SCHEDULED_FAILURE_RECORD_KIND.to_string());
    message.status = Some("error".to_string());
    // The request-scoped execution log is the source of truth for tools that
    // really ran. This does not create a synthetic failed tool row when the
    // provider rejected the model before any tool was offered/executed.
    reconcile_logged_tool_calls(paths, session_id, std::slice::from_mut(&mut message));
    quarantine_invalid_message_timelines(std::slice::from_mut(&mut message));

    let lock = session_write_lock(session_id)?;
    let _guard = lock.lock().map_err(|error|
        CommandError::SessionFailed(format!("lock scheduled failure: {error}")))?;
    let mut session = read_session_file(&session_path(paths, session_id)?)?;
    if session.messages.iter().any(|existing| existing.id == assistant_message_id) {
        // Duplicate terminal notification or a concurrent completion cannot
        // append another diagnostic or overwrite existing model-authored text.
        return Ok(());
    }
    session.messages.push(message);
    session.updated_at = Local::now().to_rfc3339();
    // Do not rewrite model/context accounting, active holds, inbox, routing,
    // or schedule state when merely reporting a failed attempt.
    write_session_atomic(paths, &mut session)
}

#[cfg(test)]
mod scheduled_failure_persistence_tests {
    use super::*;
    use crate::tool_timeline::{ToolCallStatus, ToolTimelineItem};

    #[test]
    fn failed_pulse_attempt_is_host_visible_without_becoming_an_assistant_answer_or_model_context() {
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"), "scheduled-failure".to_string(), temp.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        let session_id = "sess-scheduled-failure";
        ensure_session(&paths, session_id, "Pulse failed attempt").unwrap();
        mutate_session_bindings(&paths, session_id, |session| {
            session.token_count = 73;
            session.context_size = 41;
        }).unwrap();
        let request_id = "automation-sess-scheduled-failure-9764af13-4b29-419b-b1db-de5d831191a0";
        let host_id = format!("automation-assistant:{request_id}");
        let prompt = PersistedMessage::agent_turn(
            format!("automation-user:{request_id}"), "user", "Inspect the status",
        ).with_request_id(Some(request_id.to_string()));
        append_run_message(&paths, session_id, prompt).unwrap();

        let event = json!({
            "type": "toolExecuted", "sessionId": session_id, "requestId": request_id,
            "hostMessageId": host_id, "toolCallId": "real-browser-tool",
            "toolName": "browser_screenshot", "status": "failed",
            "timestamp": "2026-11-08T20:00:00-05:00",
            "targetView": {"summary": "Browser screenshot failed"},
        });
        let other_host = json!({
            "type": "toolExecuted", "sessionId": session_id, "requestId": request_id,
            "hostMessageId": "unrelated-assistant", "toolCallId": "unrelated-tool",
            "toolName": "run_command", "status": "success",
            "timestamp": "2026-11-08T20:00:01-05:00",
            "targetView": {"summary": "Not owned by Pulse"},
        });
        std::fs::write(paths.logs.join("execution-2026-11-08.log"),
            format!("{event}\n{other_host}\n")).unwrap();
        let summary = "Pulse model attempt failed: provider quota or payment limit exhausted (HTTP 402). No assistant answer was committed.";
        record_automation_turn_failure(&paths, session_id, &host_id, request_id,
            summary, "Host runtime diagnosis; not an assistant response").unwrap();
        // A duplicate terminal signal must not insert a second failure or
        // overwrite a completed assistant segment with the same host id.
        record_automation_turn_failure(&paths, session_id, &host_id, request_id,
            "Unexpected duplicate", "duplicate").unwrap();
        let saved = read_session_file(&session_path(&paths, session_id).unwrap()).unwrap();
        assert_eq!(saved.messages.len(), 2);
        assert_eq!(saved.messages[0].role, "user");
        let record = &saved.messages[1];
        assert_eq!(record.role, "host");
        assert_eq!(record.status.as_deref(), Some("error"));
        assert_eq!(record.record_kind.as_deref(), Some(SCHEDULED_FAILURE_RECORD_KIND));
        assert_eq!(record.content, summary);
        assert_eq!(record.request_id.as_deref(), Some(request_id));
        assert_eq!(record.id, host_id);
        assert_eq!(saved.token_count, 73);
        assert_eq!(saved.context_size, 41);
        let serialized = serde_json::to_value(record).unwrap();
        assert_eq!(serialized["recordKind"], "hostRecoveredEvidence");
        let timeline = record.tool_timeline.as_ref().expect("real tool evidence must survive the failed attempt");
        assert_eq!(timeline.host.message_id, host_id);
        let ToolTimelineItem::ToolGroup { tools, .. } = &timeline.items[0] else { panic!("expected original tool row") };
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].tool_call_id, "real-browser-tool");
        assert_eq!(tools[0].status, ToolCallStatus::Failed);
        assert!(model_messages_for_session(&saved, Some(&paths)).iter().all(|message|
            !message.to_string().contains(summary)));
        let history = model_messages_for_session(&saved, Some(&paths));
        assert_eq!(history.len(), 1);
        assert_eq!(history[0]["role"], "user");
        // On reload the host record remains eligible for request+host scoped
        // reconciliation, but cannot accumulate duplicate tool rows.
        let mut reload = saved.messages.clone();
        assert!(!reconcile_logged_tool_calls(&paths, session_id, &mut reload));
        assert_eq!(reload[1].tool_timeline.as_ref().unwrap().items.len(), 1);
    }

    #[test]
    fn failed_attempt_does_not_prevent_later_successful_pulse_answer() {
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"), "scheduled-then-success".to_string(), temp.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        let session_id = "sess-scheduled-then-success";
        ensure_session(&paths, session_id, "Pulse 1").unwrap();
        let failed_request = "automation-sess-scheduled-then-success-failed";
        record_automation_turn_failure(&paths, session_id,
            &format!("automation-assistant:{failed_request}"), failed_request,
            "Pulse model attempt failed: provider unavailable. No assistant answer was committed.",
            "Host runtime diagnosis; not an assistant response").unwrap();
        let success = PersistedMessage::agent_turn(
            "automation-assistant:automation-sess-scheduled-then-success-completed",
            "assistant", "Genuine model-generated response",
        ).with_request_id(Some("automation-sess-scheduled-then-success-completed".to_string()));
        complete_automation_turn(&paths, session_id, success, RunSessionAccounting {
            token_count: 4, context_size: 3, model_id: None,
            model_route: None, model_context_max: None,
            context_composition: None, session_usage: None,
        }).unwrap();
        let saved = read_session_file(&session_path(&paths, session_id).unwrap()).unwrap();
        assert_eq!(saved.messages.len(), 2);
        let model_messages = model_messages_for_session(&saved, Some(&paths));
        assert_eq!(model_messages.len(), 1);
        assert_eq!(model_messages[0]["role"], "assistant");
        assert_eq!(model_messages[0]["content"], "Genuine model-generated response");
    }

    #[test]
    fn normal_renderer_save_cannot_drop_or_demote_backend_owned_pulse_failure() {
        let mut stored = blank_session();
        stored.session_id = "sess-save-protect".into();
        let request_id = "automation-sess-save-protect-4b2e06d6-cc5a-488d-9b1e-8d47a087fb61";
        let host_id = format!("automation-assistant:{request_id}");
        let prompt = PersistedMessage::agent_turn("prompt", "user", "Check service");
        let mut diagnostic = PersistedMessage::host_recovered_record(
            &host_id, "Pulse model attempt failed: provider quota exhausted (HTTP 402)",
            "Host diagnostic; not an assistant response",
        ).with_request_id(Some(request_id.to_string()));
        diagnostic.record_kind = Some(SCHEDULED_FAILURE_RECORD_KIND.to_string());
        diagnostic.status = Some("error".into());
        let answer = PersistedMessage::agent_turn("answer", "assistant", "Real answer from fallback model");
        stored.messages = vec![prompt.clone(), diagnostic.clone(), answer.clone()];

        // The UI serializer omitted a host-owned record; backend must keep its
        // exact message position and provenance during a normal metadata save.
        let mut omitted = vec![prompt.clone(), answer.clone()];
        preserve_scheduled_failure_records(&mut omitted, &stored);
        assert_eq!(omitted.iter().map(|item| item.id.as_str()).collect::<Vec<_>>(),
            vec!["prompt", host_id.as_str(), "answer"]);
        assert_eq!(omitted[1].record_kind, diagnostic.record_kind);
        assert_eq!(omitted[1].role, "host");

        // The older renderer can also round-trip the record as a user turn
        // without recordKind. Never let that replace the backend-owned truth.
        let mut corrupted = diagnostic.clone();
        corrupted.role = "user".to_string();
        corrupted.record_kind = None;
        corrupted.content = "forged text".to_string();
        let mut incoming = vec![prompt, corrupted, answer];
        preserve_scheduled_failure_records(&mut incoming, &stored);
        assert_eq!(incoming[1].role, "host");
        assert_eq!(incoming[1].content, diagnostic.content);
        assert_eq!(incoming[1].status.as_deref(), Some("error"));
    }

    #[test]
    fn ranked_pulse_retry_reads_one_persisted_user_prompt_and_refuses_identity_collision() {
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"), "pulse-retry-prompt".to_string(), temp.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        let session_id = "sess-retry-prompt";
        ensure_session(&paths, session_id, "Pulse 1").unwrap();
        let tick = "pulse-execution-tick-a";
        let prompt_id = format!("automation-user:{tick}");
        let payload = "Inspect my latest deployments";
        let unsent = pulse_attempt_model_messages(&paths, session_id, tick, payload).unwrap();
        assert_eq!(unsent.len(), 1);
        assert_eq!(unsent[0]["content"], payload);
        // First rank's actual provider send admits the prompt durably.
        append_run_message(&paths, session_id,
            PersistedMessage::agent_turn(&prompt_id, "user", payload)
                .with_request_id(Some("automation-first".to_string()))).unwrap();
        let retry = pulse_attempt_model_messages(&paths, session_id, tick, payload).unwrap();
        assert_eq!(retry.len(), 1, "ranked retry must not send the same task twice");
        assert_eq!(retry[0]["content"], payload);
        append_run_message(&paths, session_id,
            PersistedMessage::agent_turn(&prompt_id, "user", payload)
                .with_request_id(Some("automation-second".to_string()))).unwrap();
        let persisted = read_session_file(&session_path(&paths, session_id).unwrap()).unwrap();
        assert_eq!(persisted.messages.len(), 1, "admission is idempotent on tick prompt ID");
        assert_eq!(persisted.messages[0].request_id.as_deref(), Some("automation-first"));
        assert!(pulse_attempt_model_messages(&paths, session_id, tick, "different task").is_err(),
            "a reused tick ID cannot silently replace the user's recorded input");

        let another_tick = pulse_attempt_model_messages(
            &paths, session_id, "pulse-execution-tick-b", payload,
        ).unwrap();
        assert_eq!(another_tick.len(), 2,
            "the next scheduled Pulse tick must still add its own new user turn");
    }
}

/// E1: append the run's evidence artifact to the parent thread. Idempotent on
/// the message id (one artifact per run/round); the caller reports whether
/// this call created it.
pub(crate) fn read_session_attention(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<Vec<crate::session_attention::AttentionRecord>> {
    let session_lock = session_write_lock(session_id)?;
    let _session_guard = session_lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock session read: {error}")))?;
    let session = read_session_file(&session_path(paths, session_id)?)?;
    Ok(session.attention)
}

pub(crate) fn mutate_session_attention<T, F>(
    paths: &CodeDwellerPaths,
    session_id: &str,
    mutate: F,
) -> CommandResult<T>
where
    F: FnOnce(&mut Vec<crate::session_attention::AttentionRecord>) -> CommandResult<T>,
{
    let session_lock = session_write_lock(session_id)?;
    let _session_guard = session_lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock session attention: {error}")))?;
    let path = session_path(paths, session_id)?;
    let mut session = read_session_file(&path)?;
    let result = mutate(&mut session.attention)?;
    write_session_side_channel(paths, &mut session)?;
    Ok(result)
}

/// The four §12 binding fields, as stored.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoredSessionBindings {
    pub main_model: Option<PersistedModelBinding>,
    pub subagent_model: Option<PersistedModelBinding>,
    pub model_explicitly_unbound: bool,
    pub soul_reasoning_preference_seeded: bool,
    pub soul_model_fallback: Vec<crate::soul_registry::SoulModelPreference>,
    pub caveman_reasoning_effort: Option<String>,
    pub subagent_reasoning_effort: Option<String>,
    /// The model stamp (§6.1): what actually produced this session's context.
    /// Durable bindings are recent, so nearly every existing session has a
    /// stamp and no `main_model` — it is the older and far broader record of
    /// what a session was running, and the only one a local session ever gets.
    pub stamp_model_id: Option<String>,
    pub stamp_model_route: Option<String>,
    pub stamp_context_max: Option<u32>,
}

/// Read a session's durable bindings. A session with no file yet, or one
/// written before bindings existed, reads as unbound — which is the same answer
/// as "never chose", and is what §5.2 seeds from the defaults.
pub(crate) fn stored_session_bindings(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> StoredSessionBindings {
    let Ok(path) = session_path(paths, session_id) else {
        return StoredSessionBindings::default();
    };
    let Ok(session) = read_session_file(&path) else {
        return StoredSessionBindings::default();
    };
    StoredSessionBindings {
        main_model: session.main_model_binding,
        subagent_model: session.subagent_model_binding,
        model_explicitly_unbound: session.model_explicitly_unbound,
        soul_reasoning_preference_seeded: session.soul_reasoning_preference_seeded,
        soul_model_fallback: session.soul_model_fallback,
        caveman_reasoning_effort: session.caveman_reasoning_effort,
        subagent_reasoning_effort: session.subagent_reasoning_effort,
        stamp_model_id: session.model_id,
        stamp_model_route: session.model_route,
        stamp_context_max: session.model_context_max,
    }
}

/// Persist a change to one session's bindings under the session write lock.
///
/// A visible binding choice is durable immediately, including on a brand-new
/// session whose file has not been written yet. In that case materialize the
/// ordinary empty-session shell under the caller's existing session id, apply
/// only the requested binding mutation, and commit it exactly once.
pub(crate) fn mutate_session_bindings<F>(
    paths: &CodeDwellerPaths,
    session_id: &str,
    mutate: F,
) -> CommandResult<()>
where
    F: FnOnce(&mut SessionData),
{
    // Incognito owns a real runtime id but deliberately has no persistence
    // owner. A model/reasoning change may use that id for in-memory routing;
    // it must never enter the durable session-lock/path machinery.
    if crate::code_mode::is_incognito_session_id(session_id) {
        return Ok(());
    }
    let session_lock = session_write_lock(session_id)?;
    let _session_guard = session_lock
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock session bindings: {error}")))?;
    let path = session_path(paths, session_id)?;
    let creating = !path.exists();
    let mut session = if creating {
        let default_mode = crate::boot::default_permission_mode(paths);
        let mut session = blank_session_with_permission_mode(&default_mode);
        session.session_id = session_id.to_string();
        ensure_main_agent_identity(paths, &mut session)?;
        session
    } else {
        read_session_file(&path)?
    };
    mutate(&mut session);
    if creating {
        write_session_atomic(paths, &mut session)
    } else {
        write_session_side_channel(paths, &mut session)
    }
}

/// One candidate in the session's immutable-at-creation Soul fallback order.
/// The active binding, not a global index, is the cursor: a restart or manual
/// composer override cannot accidentally revive an earlier failed rank.
#[derive(Debug, Clone)]
pub(crate) struct SoulModelFallback {
    pub next: crate::soul_registry::SoulModelPreference,
    pub failed_rank: usize,
    pub next_rank: usize,
}

fn next_soul_route_for_bindings(
    stored: &StoredSessionBindings,
    failed: &PersistedModelBinding,
) -> Option<SoulModelFallback> {
    if stored.model_explicitly_unbound { return None; }
    // A session with an explicit manual Main choice has no Soul ranking.
    let index = stored.soul_model_fallback.iter().position(|entry| {
        let selected = &entry.model_binding;
        selected.kind == failed.kind
            && selected.provider_id == failed.provider_id
            && selected.model_id == failed.model_id
    })?;
    let next_rank = index + 1;
    Some(SoulModelFallback {
        next: stored.soul_model_fallback.get(next_rank)?.clone(),
        failed_rank: index,
        next_rank,
    })
}

pub(crate) fn next_soul_model_route(
    paths: &CodeDwellerPaths,
    session_id: &str,
    failed: &PersistedModelBinding,
) -> Option<SoulModelFallback> {
    let stored = stored_session_bindings(paths, session_id);
    // A stale request must never advance the current session's newer model.
    if stored.main_model.as_ref() != Some(failed) { return None; }
    next_soul_route_for_bindings(&stored, failed)
}

/// A Main-chat automatic rank switch is CAS-protected against a simultaneous
/// composer change, Unbind, or explicit Stop. The caller must separately prove
/// a terminal provider failure and zero emitted model/tool progress.
pub(crate) fn switch_soul_main_route_if_current(
    paths: &CodeDwellerPaths,
    session_id: &str,
    failed: &PersistedModelBinding,
    next: &crate::soul_registry::SoulModelPreference,
) -> CommandResult<bool> {
    let lock = session_write_lock(session_id)?;
    let _guard = lock.lock().map_err(|error|
        CommandError::SessionFailed(format!("lock Soul model route: {error}")))?;
    let path = session_path(paths, session_id)?;
    if !path.is_file() { return Ok(false); }
    let mut session = read_session_file(&path)?;
    if session.run.is_some() || session.execution_hold.is_some()
        || session.model_explicitly_unbound
        || session.main_model_binding.as_ref() != Some(failed)
    { return Ok(false); }
    session.set_model_binding(false, Some(next.model_binding.clone()));
    session.set_reasoning_effort(false, Some(next.reasoning_effort.clone().unwrap_or_default()));
    write_session_side_channel(paths, &mut session)?;
    Ok(true)
}

/// Atomically change one Pulse-owned delegated worker's main model without
/// retiring or restarting its request. Failure leaves the session untouched.
/// This CAS is deliberately narrower than a normal model picker mutation:
/// only the exact active request, current failed model and unheld session may
/// move. Retired/taken-over workers cannot inherit a late fallback decision.
pub(crate) fn switch_pulse_child_route_if_active(
    paths: &CodeDwellerPaths,
    child_session_id: &str,
    request_id: &str,
    expected_failed: &PersistedModelBinding,
    next: &PersistedModelBinding,
    reasoning_effort: Option<String>,
) -> CommandResult<bool> {
    let session_lock = session_write_lock(child_session_id)?;
    let _guard = session_lock.lock().map_err(|error|
        CommandError::SessionFailed(format!("lock Pulse subagent route: {error}")))?;
    let path = session_path(paths, child_session_id)?;
    if !path.is_file() { return Ok(false); }
    let mut session = read_session_file(&path)?;
    if session.execution_hold.is_some()
        || !session.run.as_ref().is_some_and(|run|
            run.active_request_id.as_deref() == Some(request_id))
        || session.main_model_binding.as_ref() != Some(expected_failed)
    {
        return Ok(false);
    }
    session.set_model_binding(false, Some(next.clone()));
    // A delegated child owns the selected route as its Main display binding,
    // but runs inference with is_subagent=true. Keep the two reasoning fields
    // aligned, or the next provider pass silently uses the failed model's
    // original subagent effort.
    session.set_reasoning_effort(false, reasoning_effort.clone());
    session.set_reasoning_effort(true, reasoning_effort);
    write_session_side_channel(paths, &mut session)?;
    Ok(true)
}

impl SessionData {
    pub(crate) fn set_model_binding(
        &mut self,
        is_subagent: bool,
        binding: Option<PersistedModelBinding>,
    ) {
        if binding.is_some() {
            self.model_explicitly_unbound = false;
        }
        if is_subagent {
            self.subagent_model_binding = binding;
        } else {
            self.main_model_binding = binding;
        }
        // Compare the model the held role would ACTUALLY use, not only the
        // field this write updated. A shared ("both") selection replaces the
        // main binding and clears the explicit subagent override to None;
        // that None means "inherit main", not "no model change".
        let replaced_failed_binding = self.execution_hold.as_ref().is_some_and(|hold| {
            if hold.kind != SessionExecutionHoldKind::TerminalProvider {
                return false;
            }
            let selected = if hold.is_subagent {
                self.subagent_model_binding.as_ref().or(self.main_model_binding.as_ref())
            } else {
                self.main_model_binding.as_ref()
            };
            hold.model.as_ref().zip(selected).is_some_and(|(old, next)| {
                old.kind != next.kind
                    || old.provider_id != next.provider_id
                    || old.model_id != next.model_id
            })
        });
        if replaced_failed_binding {
            // Never revive failed/taken-over worker history or replay messages.
            self.execution_hold = None;
        }
    }

    /// Clears both model selections and suppresses the legacy primary-model
    /// fallback across restarts; history and usage stamps remain untouched.
    pub(crate) fn unbind_models(&mut self) {
        self.set_model_binding(false, None);
        self.set_model_binding(true, None);
        self.model_explicitly_unbound = true;
        self.soul_model_fallback.clear();
    }

    pub(crate) fn set_reasoning_effort(&mut self, is_subagent: bool, effort: Option<String>) {
        if is_subagent {
            self.subagent_reasoning_effort = effort;
        } else {
            self.caveman_reasoning_effort = effort;
        }
    }
}

#[cfg(test)]
mod explicit_model_unbind_persistence_tests {
    use super::*;

    #[test]
    fn an_unbound_session_stays_unbound_across_disk_reads_and_rebinding_clears_the_marker() {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            root.path().join("data"), "unbind-test".to_string(), root.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        let id = "sess-unbound";
        mutate_session_bindings(&paths, id, |session| {
            session.model_id = Some("historical-model.gguf".to_string());
            session.model_route = Some("local".to_string());
            session.set_model_binding(false, Some(PersistedModelBinding {
                kind: "local".to_string(), provider_id: String::new(),
                model_id: "historical-model.gguf".to_string(), context_max: 131_072,
            }));
        }).unwrap();
        mutate_session_bindings(&paths, id, SessionData::unbind_models).unwrap();
        let stored = stored_session_bindings(&paths, id);
        assert!(stored.model_explicitly_unbound);
        assert!(stored.main_model.is_none());
        assert!(stored.subagent_model.is_none());
        assert_eq!(stored.stamp_model_id.as_deref(), Some("historical-model.gguf"),
            "history stamps survive, but must not cause model fallback");

        // An ordinary metadata save must not erase the explicit unbound state.
        mutate_session_bindings(&paths, id, |session| {
            session.title = "Renamed while unbound".to_string();
        }).unwrap();
        assert!(stored_session_bindings(&paths, id).model_explicitly_unbound);

        mutate_session_bindings(&paths, id, |session| {
            session.set_model_binding(false, Some(PersistedModelBinding {
                kind: "local".to_string(), provider_id: String::new(),
                model_id: "next-model.gguf".to_string(), context_max: 262_144,
            }));
        }).unwrap();
        let selected = stored_session_bindings(&paths, id);
        assert!(!selected.model_explicitly_unbound);
        assert_eq!(selected.main_model.unwrap().model_id, "next-model.gguf");
    }
}

pub(crate) fn session_execution_hold(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<Option<SessionExecutionHold>> {
    // A local incognito runtime has no durable session file. This is a
    // legitimate generation owner, not an error or a request to persist it.
    if crate::code_mode::is_incognito_session_id(session_id) {
        return Ok(None);
    }
    let path = session_path(paths, session_id)?;
    if !path.is_file() { return Ok(None); }
    Ok(read_session_file(&path)?.execution_hold)
}

/// The goal is user-editable while a model is already working. Re-check the
/// durable session at each goalkeeper boundary rather than honoring a stale
/// goal captured at the beginning of a potentially hours-long turn.
pub(crate) fn session_goal_still_active(
    paths: &CodeDwellerPaths,
    session_id: Option<&str>,
    initial_goal: &str,
) -> bool {
    let Some(session_id) = session_id.filter(|id| !id.trim().is_empty()) else { return true };
    if crate::code_mode::is_incognito_session_id(session_id) { return true; }
    let Ok(path) = session_path(paths, session_id) else { return true };
    if !path.is_file() { return true; }
    let Ok(stored) = read_session_file(&path) else { return true };
    stored.session_goal.as_deref() == Some(initial_goal)
        && stored.session_goal_timer.as_ref()
            .and_then(|timer| timer.get("paused"))
            .and_then(Value::as_bool) != Some(true)
}

pub(crate) fn set_session_execution_hold(
    paths: &CodeDwellerPaths,
    session_id: &str,
    hold: Option<SessionExecutionHold>,
) -> CommandResult<usize> {
    if !session_exists(paths, session_id) {
        // Internal/ephemeral lanes must never materialize a phantom session
        // merely because a provider reported a terminal status.
        return Ok(0);
    }
    let mut undeliverable = 0;
    // Same session write lock protects the hold and inbox: a crash must not
    // persist a stopped session with its old inbox still eligible to execute.
    mutate_session_bindings(paths, session_id, |session| {
        // Explicit Stop wins a race with a provider error retiring in flight.
        // Replacing its cause would make /resume unexpectedly ineffective.
        if session.execution_hold.as_ref().is_some_and(|existing|
            existing.kind == SessionExecutionHoldKind::UserStopped)
            && hold.as_ref().is_some_and(|next|
                next.kind == SessionExecutionHoldKind::TerminalProvider)
        {
            return;
        }
        // A Stop racing with an already-recorded terminal provider failure
        // must not replace that failure with a resumable user hold. In
        // particular, /resume must never bypass the exhausted provider.
        if session.execution_hold.as_ref().is_some_and(|existing|
            existing.kind == SessionExecutionHoldKind::TerminalProvider)
            && hold.as_ref().is_some_and(|next|
                next.kind == SessionExecutionHoldKind::UserStopped)
        {
            return;
        }
        // The user may have already selected a different route while the old
        // request was finishing. Do not hold the NEW route for the OLD failure.
        if let Some(next) = hold.as_ref().filter(|next|
            next.kind == SessionExecutionHoldKind::TerminalProvider)
        {
            let selected = if next.is_subagent {
                session.subagent_model_binding.as_ref()
            } else {
                session.main_model_binding.as_ref()
            };
            if let (Some(failed), Some(selected)) = (next.model.as_ref(), selected) {
                if failed.kind != selected.kind
                    || failed.provider_id != selected.provider_id
                    || failed.model_id != selected.model_id
                {
                    return;
                }
            }
        }
        // An explicit Stop suspends execution, not the inbox. Background
        // completions and unread messages must remain pending and durable until
        // a new Human action resumes this session. Terminal provider failures
        // are different: they cannot be retried with the same failed binding.
        if let Some(hold) = hold.as_ref().filter(|hold|
            hold.kind == SessionExecutionHoldKind::TerminalProvider)
        {
            if let Some(inbox) = session.inbox.as_mut() {
                for item in &mut inbox.items {
                    if item.state.is_unread() {
                        item.state = crate::session_inbox::InputState::Undeliverable {
                            reason: hold.reason.clone(),
                            recorded_at: hold.recorded_at.clone(),
                        };
                        undeliverable += 1;
                    }
                }
            }
        }
        session.execution_hold = hold;
    })?;
    Ok(undeliverable)
}

/// A slash action may target the current session or one of its *own* workers.
/// Never resolve arbitrary session IDs outside the caller's parent roster.
fn resolve_execution_control_target(
    paths: &CodeDwellerPaths,
    caller: &str,
    target: Option<&str>,
    command: &str,
) -> CommandResult<String> {
    let Some(target) = target.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(caller.to_string());
    };
    for (run_id, run) in agent_runs_for_parent(paths, caller)? {
        if target.eq_ignore_ascii_case(&run_id)
            || target.eq_ignore_ascii_case(&run.display_name)
        {
            return Ok(run_id);
        }
    }
    Err(CommandError::SessionFailed(format!(
        "No worker named '{}' belongs to this session. Use {command} without a worker name for the current session.",
        target.chars().take(100).collect::<String>(),
    )))
}

/// Authoritative per-session kill switch for every inference provider. Stamp
/// the hold BEFORE cancellation so a retiring request cannot restart itself.
fn persist_explicit_stop_fence(paths: &CodeDwellerPaths, session_id: &str) -> CommandResult<()> {
    // Reapplying a terminal-provider hold would sweep ANY pending messages
    // that arrived since the original failure into Undeliverable. /stop must
    // not change inbox delivery status, even when repeated or raced with a
    // provider failure. The second admission check lives under the session
    // lock in set_session_execution_hold.
    if session_execution_hold(paths, session_id)?.is_none() {
        set_session_execution_hold(paths, session_id, Some(SessionExecutionHold {
            kind: SessionExecutionHoldKind::UserStopped,
            reason: "Stopped by the user. Pending deliveries were not executed.".to_string(),
            recorded_at: chrono::Utc::now().to_rfc3339(),
            model: None,
            is_subagent: false,
        }))?;
    }
    Ok(())
}

#[tauri::command]
pub async fn session_execution_stop(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
    target: Option<String>,
    inference_only: Option<bool>,
) -> CommandResult<Value> {
    let session_id = resolve_execution_control_target(paths.inner(), &session_id, target.as_deref(), "/stop")?;
    if !session_exists(paths.inner(), &session_id) {
        return Err(CommandError::SessionFailed("No saved session to stop.".to_string()));
    }
    persist_explicit_stop_fence(paths.inner(), &session_id)?;
    let cancelled = crate::inference::cancel_session_requests_from_app(&app, &session_id);
    // The composer X stops inference, not independent managed commands.
    // Their terminal evidence still belongs to this session; the durable hold
    // prevents that evidence's workflow wake from restarting inference.
    if inference_only != Some(true) {
        if let Some(background) = app.try_state::<crate::background_commands::BackgroundCommandState>() {
            background.cancel_session(&session_id);
        }
    }
    if read_agent_run(paths.inner(), &session_id)?
        .is_some_and(|run| !run.status.is_terminal() && run.status != RunStatus::Stopped)
    {
        crate::agent_runs::stop_run(&app, &session_id).await?;
    }
    crate::session_inbox::emit_inbox_changed(&app, &session_id);
    Ok(json!({ "sessionId": session_id, "stopped": true, "cancelledRequests": cancelled, "undeliverable": 0 }))
}

/// The renderer's successor scheduler must consult this backend-owned fence,
/// including after a restart, before converting an unread Workflow/Agent item
/// into a new model request. Read failures cannot authorize an auto-resume.
#[tauri::command]
pub fn session_auto_resume_allowed(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
) -> CommandResult<bool> {
    renderer_successor_allowed(paths.inner(), &session_id)
}

/// The ordinary chat renderer never owns delegated-worker scheduling, even
/// when a worker pane is mounted. Worker messages and resume authorizations
/// are driven by agent_runs, not by the Main successor loop.
pub(crate) fn renderer_successor_allowed(paths: &CodeDwellerPaths, session_id: &str) -> CommandResult<bool> {
    if crate::code_mode::is_incognito_session_id(session_id) {
        return Ok(true);
    }
    let session = read_session_file(&session_path(paths, session_id)?)?;
    Ok(session.run.is_none() && session.execution_hold.is_none())
}

#[tauri::command]
pub fn session_execution_resume(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
    target: Option<String>,
    for_user_send: Option<bool>,
) -> CommandResult<Value> {
    let session_id = resolve_execution_control_target(paths.inner(), &session_id, target.as_deref(), "/resume")?;
    resume_execution_for_intent(paths.inner(), &session_id, for_user_send == Some(true))
}

/// A fresh Human chat send must clear an explicit Stop, but a provider quota
/// hold must remain intact until inference checks the *actual request* is
/// user-initiated, foreground and on the Chat lane. /resume (and all automatic
/// successors) must never acquire that authority.
pub(crate) fn resume_execution_for_intent(
    paths: &CodeDwellerPaths,
    session_id: &str,
    for_user_send: bool,
) -> CommandResult<Value> {
    match session_execution_hold(paths, session_id)? {
        Some(hold) if hold.kind == SessionExecutionHoldKind::UserStopped => {
            if read_agent_run(paths, session_id)?
                .is_some_and(|run| run.status.is_terminal())
            {
                return Err(CommandError::SessionFailed(
                    "A taken-over or completed worker cannot be resumed; delegate a new run.".to_string(),
                ));
            }
            set_session_execution_hold(paths, session_id, None)?;
            Ok(json!({ "sessionId": session_id, "resumed": true }))
        }
        Some(hold) if hold.kind == SessionExecutionHoldKind::TerminalProvider && for_user_send => {
            // Do not clear the hold here. The inference entry gate is the only
            // authority that may unlock it for a verified fresh Human turn.
            Ok(json!({ "sessionId": session_id, "resumed": false }))
        }
        Some(_) => Err(CommandError::SessionFailed(
            "A terminal provider failure cannot be resumed with /resume. Send a new message to attempt a fresh request, or select another model.".to_string(),
        )),
        None => Ok(json!({ "sessionId": session_id, "resumed": false })),
    }
}

#[cfg(test)]
mod session_execution_hold_tests {
    use super::*;

    fn binding(model_id: &str) -> PersistedModelBinding {
        PersistedModelBinding {
            kind: "subscription".to_string(),
            provider_id: "cline-pass".to_string(),
            model_id: model_id.to_string(),
            context_max: 262_144,
        }
    }

    #[test]
    fn a_fresh_human_send_can_pass_the_terminal_preflight_without_clearing_the_hold() {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            root.path().join("data"), "user-send-preflight-test".into(), root.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        let id = "sess-usage-limit-reset";
        let mut session = blank_session();
        session.session_id = id.into();
        session.main_model_binding = Some(binding("gpt-6.2-sol"));
        write_session_atomic(&paths, &mut session).unwrap();
        set_session_execution_hold(&paths, id, Some(SessionExecutionHold {
            kind: SessionExecutionHoldKind::TerminalProvider,
            reason: "Usage limit reached; resets at 2:12 PM".into(),
            recorded_at: "2026-11-19T14:10:00Z".into(),
            model: Some(binding("gpt-6.2-sol")),
            is_subagent: false,
        })).unwrap();

        assert!(resume_execution_for_intent(&paths, id, false).is_err(),
            "/resume is not permitted to bypass a terminal provider failure");
        let ready = resume_execution_for_intent(&paths, id, true).unwrap();
        assert_eq!(ready["resumed"], false);
        assert_eq!(session_execution_hold(&paths, id).unwrap().unwrap().kind,
            SessionExecutionHoldKind::TerminalProvider,
            "a new Human send must leave the hold for the inference gate to verify and clear");
    }

    #[test]
    fn user_send_preflight_releases_explicit_stop_but_slash_resume_still_releases_it_too() {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            root.path().join("data"), "manual-stop-preflight-test".into(), root.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        let id = "sess-explicit-stop";
        let mut session = blank_session();
        session.session_id = id.into();
        write_session_atomic(&paths, &mut session).unwrap();
        for for_user_send in [true, false] {
            set_session_execution_hold(&paths, id, Some(SessionExecutionHold {
                kind: SessionExecutionHoldKind::UserStopped,
                reason: "Explicit Stop".into(), recorded_at: "now".into(), model: None,
                is_subagent: false,
            })).unwrap();
            let result = resume_execution_for_intent(&paths, id, for_user_send).unwrap();
            assert_eq!(result["resumed"], true);
            assert!(session_execution_hold(&paths, id).unwrap().is_none());
        }
    }

    #[test]
    fn explicit_stop_preserves_unread_work_across_restart_and_repeat_stop() {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            root.path().join("data"), "stop-queue-test".into(), root.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        let id = "sess-stop-preserves-work";
        let mut session = blank_session();
        session.session_id = id.into();
        write_session_atomic(&paths, &mut session).unwrap();
        crate::session_inbox::enqueue(&paths, id, crate::session_inbox::new_item(
            crate::session_inbox::InputKind::Workflow, id, "background result before Stop",
        )).unwrap();
        assert!(crate::agent_runs::session_owes_a_turn(&paths, id));
        persist_explicit_stop_fence(&paths, id).unwrap();
        // Work that finishes later remains visible, never runnable without
        // a user-triggered release of the durable Stop hold.
        crate::session_inbox::enqueue(&paths, id, crate::session_inbox::new_item(
            crate::session_inbox::InputKind::Workflow, id, "background result after Stop",
        )).unwrap();
        persist_explicit_stop_fence(&paths, id).unwrap();
        let reloaded = read_session_file(&session_path(&paths, id).unwrap()).unwrap();
        assert_eq!(reloaded.execution_hold.unwrap().kind, SessionExecutionHoldKind::UserStopped);
        let inbox = reloaded.inbox.unwrap();
        assert_eq!(inbox.items.len(), 2);
        assert!(inbox.items.iter().all(|item| item.state.is_unread()));
        assert!(!crate::agent_runs::session_owes_a_turn(&paths, id));
        set_session_execution_hold(&paths, id, None).unwrap();
        assert!(crate::agent_runs::session_owes_a_turn(&paths, id));
        assert_eq!(crate::session_inbox::unread_items(&paths, id).unwrap().len(), 2);
    }

    #[test]
    fn stop_on_terminal_provider_hold_does_not_reclassify_later_pending_input() {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            root.path().join("data"), "terminal-stop-test".into(), root.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        let id = "sess-terminal-then-stop";
        let mut session = blank_session();
        session.session_id = id.into();
        write_session_atomic(&paths, &mut session).unwrap();
        set_session_execution_hold(&paths, id, Some(SessionExecutionHold {
            kind: SessionExecutionHoldKind::TerminalProvider,
            reason: "Provider failed".into(),
            recorded_at: "before Stop".into(),
            model: Some(binding("blocked-model")),
            is_subagent: false,
        })).unwrap();
        crate::session_inbox::enqueue(&paths, id, crate::session_inbox::new_item(
            crate::session_inbox::InputKind::Workflow, id, "delivered after provider failure",
        )).unwrap();
        persist_explicit_stop_fence(&paths, id).unwrap();
        let reloaded = read_session_file(&session_path(&paths, id).unwrap()).unwrap();
        assert_eq!(reloaded.execution_hold.unwrap().kind, SessionExecutionHoldKind::TerminalProvider,
            "/resume must not bypass the blocked provider");
        assert!(reloaded.inbox.unwrap().items[0].state.is_unread(),
            "/stop must not reclassify newly queued evidence as undeliverable");
    }

    #[test]
    fn durable_terminal_hold_keeps_messages_undeliverable_until_different_model() {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            root.path().join("data"), "hold-test".to_string(), root.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        let id = "sess-terminal-hold-test";
        let mut session = blank_session();
        session.session_id = id.to_string();
        session.main_model_binding = Some(binding("glm-5.3-flash"));
        let item = crate::session_inbox::new_item(
            crate::session_inbox::InputKind::Agent, id, "please continue after review",
        );
        session.inbox = Some(crate::session_inbox::SessionInbox {
            items: vec![item], retired_keys: Vec::new(), deleted_queued_message_ids: Vec::new(),
        });
        write_session_atomic(&paths, &mut session).unwrap();

        let reason = "Cline Pass weekly allowance exhausted";
        assert_eq!(set_session_execution_hold(&paths, id, Some(SessionExecutionHold {
            kind: SessionExecutionHoldKind::TerminalProvider,
            reason: reason.to_string(),
            recorded_at: chrono::Utc::now().to_rfc3339(),
            model: Some(binding("glm-5.3-flash")),
            is_subagent: false,
        })).unwrap(), 1);
        let persisted = read_session_file(&session_path(&paths, id).unwrap()).unwrap();
        assert_eq!(persisted.execution_hold.as_ref().unwrap().reason, reason);
        let inbox = persisted.inbox.unwrap();
        assert_eq!(inbox.items[0].content, "please continue after review");
        assert!(matches!(inbox.items[0].state,
            crate::session_inbox::InputState::Undeliverable { ref reason, .. }
                if reason == "Cline Pass weekly allowance exhausted"));

        mutate_session_bindings(&paths, id, |s| s.set_model_binding(false, Some(binding("glm-5.3-flash")))).unwrap();
        assert!(session_execution_hold(&paths, id).unwrap().is_some());
        mutate_session_bindings(&paths, id, |s| s.set_model_binding(true, Some(binding("unrelated-subagent")))).unwrap();
        assert!(session_execution_hold(&paths, id).unwrap().is_some(),
            "changing the other role's model cannot unlock a held session");
        mutate_session_bindings(&paths, id, |s| s.set_model_binding(false, Some(binding("new-model")))).unwrap();
        assert!(session_execution_hold(&paths, id).unwrap().is_none());
        let persisted = read_session_file(&session_path(&paths, id).unwrap()).unwrap();
        assert!(!persisted.inbox.unwrap().items[0].state.is_unread(),
            "changing models must not blindly replay formerly undeliverable input");
    }

    #[test]
    fn shared_model_replacement_unblocks_held_subagent_role_only_when_effective_model_changes() {
        let mut session = blank_session();
        let exhausted = binding("exhausted-worker-model");
        session.main_model_binding = Some(binding("main-model"));
        session.subagent_model_binding = Some(exhausted.clone());
        session.execution_hold = Some(SessionExecutionHold {
            kind: SessionExecutionHoldKind::TerminalProvider,
            reason: "weekly allowance exhausted".to_string(),
            recorded_at: "now".to_string(),
            model: Some(exhausted.clone()),
            is_subagent: true,
        });

        // Updating Main alone must not unlock an explicitly pinned subagent.
        session.set_model_binding(false, Some(binding("shared-new-model")));
        assert!(session.execution_hold.is_some());
        // A "both" selection removes the override and inherits the new Main.
        session.set_model_binding(true, None);
        assert!(session.execution_hold.is_none());

        let mut inherited = blank_session();
        inherited.main_model_binding = Some(exhausted.clone());
        inherited.execution_hold = Some(SessionExecutionHold {
            kind: SessionExecutionHoldKind::TerminalProvider,
            reason: "weekly allowance exhausted".to_string(),
            recorded_at: "now".to_string(),
            model: Some(exhausted.clone()),
            is_subagent: true,
        });
        inherited.set_model_binding(false, Some(exhausted));
        assert!(inherited.execution_hold.is_some(), "reloading the same shared model is not recovery");
        inherited.set_model_binding(false, Some(binding("shared-new-model")));
        assert!(inherited.execution_hold.is_none(), "changing an inherited model must unlock its held role");
    }

    #[test]
    fn manual_stop_is_not_cleared_by_switching_models() {
        let mut session = blank_session();
        session.execution_hold = Some(SessionExecutionHold {
            kind: SessionExecutionHoldKind::UserStopped,
            reason: "Stopped by user".to_string(),
            recorded_at: String::new(),
            model: None,
            is_subagent: false,
        });
        session.set_model_binding(false, Some(binding("another-model")));
        assert_eq!(session.execution_hold.unwrap().kind, SessionExecutionHoldKind::UserStopped);
    }

    #[test]
    fn late_terminal_error_does_not_override_explicit_user_stop_or_new_model() {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            root.path().join("data"), "late-failure-test".to_string(), root.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        let id = "sess-late-provider-error";
        let mut session = blank_session();
        session.session_id = id.to_string();
        session.main_model_binding = Some(binding("model-a"));
        write_session_atomic(&paths, &mut session).unwrap();
        let stopped = SessionExecutionHold {
            kind: SessionExecutionHoldKind::UserStopped,
            reason: "explicit stop".to_string(),
            recorded_at: "now".to_string(),
            model: None,
            is_subagent: false,
        };
        let terminal = SessionExecutionHold {
            kind: SessionExecutionHoldKind::TerminalProvider,
            reason: "old model exhausted".to_string(),
            recorded_at: "later".to_string(),
            model: Some(binding("model-a")),
            is_subagent: false,
        };
        set_session_execution_hold(&paths, id, Some(stopped)).unwrap();
        set_session_execution_hold(&paths, id, Some(terminal.clone())).unwrap();
        assert_eq!(session_execution_hold(&paths, id).unwrap().unwrap().reason, "explicit stop");
        set_session_execution_hold(&paths, id, None).unwrap();
        mutate_session_bindings(&paths, id, |s| s.set_model_binding(false, Some(binding("model-b")))).unwrap();
        set_session_execution_hold(&paths, id, Some(terminal)).unwrap();
        assert!(session_execution_hold(&paths, id).unwrap().is_none(),
            "an old model's late response must not freeze the replacement");
    }

    #[test]
    fn named_worker_stop_target_is_limited_to_the_callers_own_roster() {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            root.path().join("data"), "named-stop-test".to_string(), root.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        let mut parent = blank_session();
        parent.session_id = "sess-own-parent".to_string();
        write_session_atomic(&paths, &mut parent).unwrap();
        let worker = create_legacy_run_session_fixture(
            &paths, "sess-own-parent", "CODING", "Test worker",
        ).unwrap();
        let worker_id = worker.session_id().to_string();
        let name = read_agent_run(&paths, &worker_id).unwrap().unwrap().display_name;
        assert_eq!(resolve_execution_control_target(&paths, "sess-own-parent", Some(&name), "/stop").unwrap(), worker_id);
        assert_eq!(resolve_execution_control_target(&paths, "sess-own-parent", Some(&worker_id), "/resume").unwrap(), worker_id);
        assert!(resolve_execution_control_target(&paths, "sess-different-parent", Some(&worker_id), "/resume").is_err());
        assert_eq!(resolve_execution_control_target(&paths, "sess-own-parent", None, "/resume").unwrap(), "sess-own-parent");
        let invalid = resolve_execution_control_target(&paths, "sess-own-parent", Some("Your handoff says review incomplete"), "/resume").unwrap_err();
        let message = format!("{invalid:?}");
        assert!(message.contains("Use /resume without a worker name"), "{message}");
        assert!(!message.contains("Use /stop"), "{message}");
    }
}

/// Commit one session to disk, advancing its `revision`.
///
/// `revision` versions the MESSAGE ARRAY specifically, and this is the write
/// to use whenever `messages` changed.
///
/// The bump lives here rather than in `save_session` because it is the only
/// thing standing between a stale renderer copy and a backend-appended
/// message. It used to move solely on the renderer's own save path, which made
/// the guard structurally blind to exactly the write it exists to catch: an
/// append left the number frozen, so a save holding the pre-append revision
/// compared equal and overwrote the appended message.
///
/// What it must NOT do is move for writes the renderer cannot see and does not
/// conflict with. Inbox leases, report acknowledgements and run-status stamps
/// all rewrite the file without touching `messages`; bumping for those would
/// make a renderer stale purely from backend bookkeeping and turn every
/// ordinary turn into a save conflict. Those callers use
/// [`write_session_side_channel`].
#[track_caller]
pub(crate) fn write_session_atomic(paths: &CodeDwellerPaths, session: &mut SessionData) -> CommandResult<()> {
    session.revision = session.revision.saturating_add(1);
    write_session_file(paths, session)
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct MainAgentIdentityState {
    high_water_mark: u64,
}

fn main_agent_identity_state_path(paths: &CodeDwellerPaths) -> PathBuf {
    paths.config.join("main-agent-identity.json")
}

fn read_main_agent_identity_state(paths: &CodeDwellerPaths) -> CommandResult<MainAgentIdentityState> {
    let path = main_agent_identity_state_path(paths);
    match fs::read_to_string(&path) {
        Ok(body) => serde_json::from_str(&body).map_err(|error| {
            CommandError::SessionFailed(format!("parse Main Agent identity state: {error}"))
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Ok(MainAgentIdentityState::default())
        }
        Err(error) => Err(CommandError::SessionFailed(format!(
            "read Main Agent identity state: {error}"
        ))),
    }
}

fn write_main_agent_identity_state(
    paths: &CodeDwellerPaths,
    state: &MainAgentIdentityState,
) -> CommandResult<()> {
    fs::create_dir_all(&paths.config)
        .map_err(|error| CommandError::SessionFailed(format!("create config dir: {error}")))?;
    let target = main_agent_identity_state_path(paths);
    let temp = paths
        .config
        .join(format!("main-agent-identity.tmp-{}", unique_stamp()));
    let body = serde_json::to_vec_pretty(state).map_err(|error| {
        CommandError::SessionFailed(format!("serialize Main Agent identity state: {error}"))
    })?;
    let mut file = File::create_new(&temp).map_err(|error| {
        CommandError::SessionFailed(format!("create Main Agent identity temp file: {error}"))
    })?;
    file.write_all(&body).map_err(|error| {
        CommandError::SessionFailed(format!("write Main Agent identity temp file: {error}"))
    })?;
    file.sync_all().map_err(|error| {
        CommandError::SessionFailed(format!("sync Main Agent identity temp file: {error}"))
    })?;
    drop(file);
    replace_file(&temp, &target).map_err(|error| {
        CommandError::SessionFailed(format!("commit Main Agent identity state: {error}"))
    })
}

fn reserve_main_agent_ordinal(paths: &CodeDwellerPaths) -> CommandResult<u64> {
    let _guard = MAIN_AGENT_IDENTITY_LOCK
        .get_or_init(Default::default)
        .lock()
        .map_err(|error| CommandError::SessionFailed(format!("lock Main Agent identity: {error}")))?;
    let mut state = read_main_agent_identity_state(paths)?;
    let ordinal = state.high_water_mark.checked_add(1).ok_or_else(|| {
        CommandError::SessionFailed("Main Agent ordinal space exhausted".to_string())
    })?;
    state.high_water_mark = ordinal;
    write_main_agent_identity_state(paths, &state)?;
    Ok(ordinal)
}

fn ensure_main_agent_identity(
    paths: &CodeDwellerPaths,
    session: &mut SessionData,
) -> CommandResult<bool> {
    if session.run.is_some()
        || (session.main_agent_ordinal.is_some() && session.main_agent_display_name.is_some())
    {
        return Ok(false);
    }
    let ordinal = reserve_main_agent_ordinal(paths)?;
    let agent_name = crate::boot::agent_name(paths);
    session.main_agent_ordinal = Some(ordinal);
    session.main_agent_display_name = Some(format!("{agent_name} {ordinal}"));
    Ok(true)
}

fn is_main_agent_identity_eligible_on_load(
    paths: &CodeDwellerPaths,
    session: &SessionData,
) -> CommandResult<bool> {
    if session.run.is_some() {
        return Ok(false);
    }
    if crate::messaging::owns_session_id(&session.session_id) {
        return Ok(false);
    }
    if crate::pulse::owned_session_ids(paths)?.contains(&session.session_id) {
        return Ok(false);
    }
    Ok(true)
}

fn ensure_main_agent_identity_on_load(
    paths: &CodeDwellerPaths,
    session: &mut SessionData,
) -> CommandResult<bool> {
    if session.main_agent_ordinal.is_some() && session.main_agent_display_name.is_some() {
        return Ok(false);
    }
    if !is_main_agent_identity_eligible_on_load(paths, session)? {
        return Ok(false);
    }
    ensure_main_agent_identity(paths, session)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ResolvedAgentTarget {
    Main {
        session_id: String,
        display_name: String,
    },
    Run {
        session_id: String,
        parent_session_id: String,
        display_name: String,
        full_display_name: String,
    },
}

impl ResolvedAgentTarget {
    pub(crate) fn session_id(&self) -> &str {
        match self {
            Self::Main { session_id, .. } | Self::Run { session_id, .. } => session_id,
        }
    }
}

pub(crate) fn persisted_main_agent_identity(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> CommandResult<Option<(u64, String)>> {
    let path = session_path(paths, session_id)?;
    if !path.is_file() {
        return Ok(None);
    }
    let session = read_session_file(&path)?;
    if session.run.is_some() {
        return Ok(None);
    }
    Ok(match (session.main_agent_ordinal, session.main_agent_display_name) {
        (Some(ordinal), Some(display_name)) => Some((ordinal, display_name)),
        _ => None,
    })
}

pub(crate) fn resolve_agent_target(
    paths: &CodeDwellerPaths,
    raw_target: &str,
) -> CommandResult<ResolvedAgentTarget> {
    let raw_target = raw_target.trim();
    let (target, human_handle_prefix) = match raw_target.strip_prefix('@') {
        Some(target) => (target.trim(), true),
        None => (raw_target, false),
    };
    if target.is_empty() {
        return Err(CommandError::SessionFailed(
            "agent target is empty".to_string(),
        ));
    }

    let sessions = list_all_session_metadata(paths)?;

    // Immutable ids are routing authority and are intentionally exact rather
    // than case-folded. A subsystem-owned ordinary session without a persisted
    // Main Agent identity is not addressable through this capability.
    if !human_handle_prefix {
        if let Some(metadata) = sessions.iter().find(|session| session.session_id == target) {
        if let Some(run) = metadata.run.as_ref() {
            let parent_display_name = sessions
                .iter()
                .find(|candidate| candidate.session_id == run.run.parent_session_id)
                .and_then(|parent| {
                    parent
                        .main_agent_ordinal
                        .zip(parent.main_agent_display_name.as_ref())
                        .map(|(_, name)| name.as_str())
                });
            let Some(parent_display_name) = parent_display_name else {
                return Err(CommandError::SessionFailed(format!(
                    "run '{target}' is not owned by an addressable Main Agent"
                )));
            };
            let full_display_name = parent_display_name
                .to_string()
                + " · "
                + &run.run.display_name;
            return Ok(ResolvedAgentTarget::Run {
                session_id: metadata.session_id.clone(),
                parent_session_id: run.run.parent_session_id.clone(),
                display_name: run.run.display_name.clone(),
                full_display_name,
            });
        }
        if metadata.main_agent_ordinal.is_some() {
            if let Some(display_name) = metadata.main_agent_display_name.clone() {
                return Ok(ResolvedAgentTarget::Main {
                    session_id: metadata.session_id.clone(),
                    display_name,
                });
            }
        }
        return Err(CommandError::SessionFailed(format!(
            "session '{target}' is not an addressable Main Agent or delegated run"
        )));
        }
    }

    let folded = target.to_lowercase();
    let mut matches = Vec::new();
    let parent_names: HashMap<&str, &str> = sessions
        .iter()
        .filter_map(|session| {
            session
                .main_agent_ordinal
                .zip(session.main_agent_display_name.as_deref())
                .map(|(_, name)| (session.session_id.as_str(), name))
        })
        .collect();

    for metadata in &sessions {
        if metadata.run.is_none() {
            if metadata.main_agent_ordinal.is_some() {
                if let Some(display_name) = metadata.main_agent_display_name.as_ref() {
                    if display_name.to_lowercase() == folded {
                        matches.push(ResolvedAgentTarget::Main {
                            session_id: metadata.session_id.clone(),
                            display_name: display_name.clone(),
                        });
                    }
                }
            }
            continue;
        }

        let run = metadata.run.as_ref().expect("checked above");
        let Some(parent_display_name) = parent_names.get(run.run.parent_session_id.as_str()) else {
            continue;
        };
        let full_display_name = format!("{parent_display_name} · {}", run.run.display_name);
        if full_display_name.to_lowercase() == folded {
            matches.push(ResolvedAgentTarget::Run {
                session_id: metadata.session_id.clone(),
                parent_session_id: run.run.parent_session_id.clone(),
                display_name: run.run.display_name.clone(),
                full_display_name,
            });
        }
    }

    match matches.len() {
        0 => Err(CommandError::SessionFailed(format!(
            "unknown agent target '{target}'"
        ))),
        1 => Ok(matches.pop().expect("one match")),
        _ => Err(CommandError::SessionFailed(format!(
            "ambiguous agent target '{target}'"
        ))),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentDeliveryRoute {
    pub source_display_name: String,
    pub target: ResolvedAgentTarget,
}

pub(crate) fn resolve_agent_delivery_route(
    paths: &CodeDwellerPaths,
    source_session_id: &str,
    raw_target: &str,
) -> CommandResult<AgentDeliveryRoute> {
    let source_session_id = source_session_id.trim();
    let (_, source_display_name) = persisted_main_agent_identity(paths, source_session_id)?
        .ok_or_else(|| {
            CommandError::SessionFailed(
                "message_session requires a persisted Main Agent identity; internal, automation, and delegated-run sessions cannot impersonate a peer"
                    .to_string(),
            )
        })?;
    let target = resolve_agent_target(paths, raw_target)?;
    if target.session_id() == source_session_id {
        return Err(CommandError::SessionFailed(
            "message_session refuses self-delivery".to_string(),
        ));
    }
    Ok(AgentDeliveryRoute {
        source_display_name,
        target,
    })
}

/// Commit one session to disk WITHOUT advancing `revision`.
///
/// For backend-owned state that lives beside the transcript but is not part of
/// it: the unread-input inbox, the report ledger, run lifecycle, attention,
/// takeover custody. `save_session` carries every one of these forward from
/// disk rather than accepting them from the renderer, so a renderer save can
/// neither clobber them nor be clobbered by them — which is exactly why they
/// must not invalidate the renderer's message revision.
#[track_caller]
fn write_session_side_channel(
    paths: &CodeDwellerPaths,
    session: &mut SessionData,
) -> CommandResult<()> {
    // Side-channel writes are observation/coordination state, not user-visible
    // session activity. Preserve the file's modification time as well as
    // updated_at, because boot recency filtering deliberately uses mtime to
    // avoid decoding large stale session files. Without this, merely observing
    // an old session would resurrect it into Recent and startup recovery.
    let target = session_path(paths, &session.session_id)?;
    let prior_modified = target.metadata().and_then(|metadata| metadata.modified()).ok();
    write_session_file(paths, session)?;
    if let Some(modified) = prior_modified {
        let file = File::options()
            .write(true)
            .open(&target)
            .map_err(|error| CommandError::SessionFailed(format!(
                "reopen side-channel session to preserve activity time: {error}"
            )))?;
        file.set_times(std::fs::FileTimes::new().set_modified(modified))
            .map_err(|error| CommandError::SessionFailed(format!(
                "preserve side-channel session activity time: {error}"
            )))?;
    }
    Ok(())
}

#[track_caller]
fn write_session_file(paths: &CodeDwellerPaths, session: &SessionData) -> CommandResult<()> {
    validate_session_id(&session.session_id)?;
    fs::create_dir_all(&paths.sessions)
        .map_err(|error| CommandError::SessionFailed(format!("create sessions dir: {error}")))?;
    let target = session_path(paths, &session.session_id)?;
    // Every writer must preserve rejected on-disk evidence before replacing a
    // typed snapshot.
    match read_session_file_text(&target) {
        Ok(raw) => {
            let value: Value = serde_json::from_str(&raw).map_err(|error| {
                CommandError::SessionFailed(format!(
                    "parse {} before write: {error}",
                    target.display()
                ))
            })?;
            preserve_invalid_timeline_evidence(&target, &raw, &value)?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(CommandError::SessionFailed(format!(
                "read {} before write: {error}",
                target.display()
            )))
        }
    }
    let temp = paths
        .sessions
        .join(format!("{}.tmp-{}", session.session_id, unique_stamp()));
    // SessionData intentionally keeps its stable typed API while the envelope
    // carries a schema marker for future migrations. Injecting it at the raw
    // JSON boundary avoids changing every existing constructor in this module.
    let mut envelope = serde_json::to_value(session)
        .map_err(|error| CommandError::SessionFailed(format!("serialize session: {error}")))?;
    // Final guard for direct/recovery writers that do not have the vault in
    // scope; normal save/load paths have already committed values to handles.
    redact_native_tool_transcripts(&mut envelope);
    if let Value::Object(object) = &mut envelope {
        object.insert(
            "schemaVersion".to_string(),
            Value::from(crate::session_migrations::SESSION_SCHEMA_VERSION),
        );
    }
    let body = serde_json::to_vec_pretty(&envelope)
        .map_err(|error| CommandError::SessionFailed(format!("serialize session: {error}")))?;
    let mut file = File::create_new(&temp)
        .map_err(|error| CommandError::SessionFailed(format!("create temp session: {error}")))?;
    file.write_all(&body)
        // §14 SESSION_PERSISTENCE_FAILED — the user's conversation failed to
        // reach disk. Typed so the terminal path can route it as a persistence
        // failure rather than as a generic session error.
        .map_err(|error| {
            CommandError::SessionPersistenceFailed(format!("write temp session: {error}"))
        })?;
    file.sync_all()
        .map_err(|error| CommandError::SessionFailed(format!("sync temp session: {error}")))?;
    drop(file);
    let commit_started_at = chrono::Utc::now();
    let commit_started = Instant::now();
    let committed = replace_file(&temp, &target);
    // Advanced after the commit attempt, whatever its outcome: a cached
    // workspace read that began before this write can never outlive it.
    advance_session_write_generation(&session.session_id);
    if let Err(failure) = committed {
        let file_state = |path: &Path| {
            fs::metadata(path).ok().map(|metadata| {
                let mut state = json!({"bytes": metadata.len(), "readonly": metadata.permissions().readonly()});
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    state["attributes"] = json!(metadata.file_attributes());
                }
                state
            })
        };
        #[cfg(windows)]
        let thread_id = Some(unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() });
        #[cfg(not(windows))]
        let thread_id: Option<u32> = None;
        let caller = std::panic::Location::caller();
        let event = json!({
            "schemaVersion": 1, "type": "sessionPersistenceFailed", "attemptId": uuid::Uuid::new_v4(),
            "timestamp": chrono::Utc::now().to_rfc3339(), "startedAt": commit_started_at.to_rfc3339(),
            "operation": failure.operation, "nativeError": failure.error.raw_os_error(),
            "initialMoveFileExError": failure.initial_move_error,
            "operationDurationUs": failure.operation_duration_us, "attemptDurationUs": commit_started.elapsed().as_micros(),
            "gateWaitUs": failure.gate_wait_us, "pid": std::process::id(), "threadId": thread_id,
            "buildCommit": env!("CODE_DWELLER_BUILD_COMMIT"), "buildId": env!("CODE_DWELLER_BUILD_ID"),
            "executable": std::env::current_exe().ok(), "dataRoot": paths.data_root,
            "sessionId": session.session_id, "revision": session.revision,
            "requestId": session.run.as_ref().and_then(|run| run.active_request_id.as_deref()),
            "source": temp, "target": target, "gateKey": target,
            "sourceState": file_state(&temp), "targetState": file_state(&target),
            "caller": {"file": caller.file(), "line": caller.line()},
        });
        // Independent, best-effort output must never hide the original commit failure.
        let diagnostic = (|| -> std::io::Result<()> {
            let mut line = serde_json::to_vec(&event)?; line.push(b'\n');
            let mut log = fs::OpenOptions::new().create(true).append(true)
                .open(paths.logs.join("session-persistence-failures.jsonl"))?;
            log.write_all(&line)
        })();
        if let Err(error) = diagnostic { eprintln!("[sessions] persistence diagnostic failed: {error}"); }
        return Err(CommandError::SessionFailed(format!("commit session: {failure}")));
    }
    update_run_parent_index_after_write(paths, session);
    Ok(())
}

fn replace_file(temp: &Path, target: &Path) -> Result<(), crate::tool_loop::StagedReplaceFailure> {
    #[cfg(windows)]
    {
        let waiting = Instant::now();
        let gate_error = |error| crate::tool_loop::StagedReplaceFailure::new("session_replace_gate", error, waiting.elapsed());
        let lock = session_file_io_lock(target).map_err(gate_error)?;
        let _guard = lock
            .write()
            .map_err(|error| gate_error(std::io::Error::other(format!("session replace gate poisoned: {error}"))))?;
        let gate_wait_us = waiting.elapsed().as_micros();
        crate::tool_loop::replace_session_staged(temp, target).map_err(|mut failure| {
            failure.gate_wait_us = gate_wait_us; failure
        })
    }
    #[cfg(not(windows))]
    {
        crate::tool_loop::replace_session_staged(temp, target)
    }
}

pub(crate) fn unique_stamp() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    format!("{}-{nanos}", Local::now().format("%Y%m%d%H%M%S%3f"))
}

fn metadata_for(session: &SessionData) -> SessionMetadata {
    SessionMetadata {
        session_id: session.session_id.clone(),
        created_at: session.created_at.clone(),
        updated_at: session.updated_at.clone(),
        main_agent_ordinal: session.main_agent_ordinal,
        main_agent_display_name: session.main_agent_display_name.clone(),
        message_count: session.messages.len(),
        preview: preview_for(&session.messages),
        title: non_empty_title(&session.title),
        interaction_mode: normalize_interaction_mode(&session.interaction_mode),
        workspace_root: normalize_workspace_root(session.workspace_root.clone()),
        project_id: session.project_id.clone(),
        edit_policy: normalize_edit_policy(&session.edit_policy),
        token_count: session.token_count,
        context_size: session.context_size,
        pinned: session.pinned,
        archived: session.archived,
        main_model_binding: session.main_model_binding.clone(),
        subagent_model_binding: session.subagent_model_binding.clone(),
        caveman_reasoning_effort: session.caveman_reasoning_effort.clone(),
        subagent_reasoning_effort: session.subagent_reasoning_effort.clone(),
        run: session.run.clone().map(AgentRunProjection::durable),
    }
}

fn list_trashed_session_metadata(
    paths: &CodeDwellerPaths,
) -> CommandResult<Vec<TrashSessionMetadata>> {
    let mut sessions = Vec::new();
    let trash = trash_dir(paths);
    if !trash.exists() {
        return Ok(sessions);
    }
    for entry in fs::read_dir(&trash)
        .map_err(|error| CommandError::SessionFailed(format!("list session trash: {error}")))?
    {
        let entry = entry.map_err(|error| {
            CommandError::SessionFailed(format!("read session trash entry: {error}"))
        })?;
        let file_type = entry.file_type().map_err(|error| {
            CommandError::SessionFailed(format!("read session trash file type: {error}"))
        })?;
        if !file_type.is_file()
            || entry.path().extension().and_then(|ext| ext.to_str()) != Some("json")
        {
            continue;
        }
        let file_name = entry.file_name().to_string_lossy().to_string();
        if validate_trash_id(&file_name).is_err() {
            continue;
        }
        let session = match read_session_file(&entry.path()) {
            Ok(session) => session,
            Err(_) => continue,
        };
        if session.run.is_some() {
            continue;
        }
        let value = read_json_value(&entry.path()).ok();
        let size_bytes = entry
            .metadata()
            .map(|metadata| metadata.len())
            .unwrap_or_default();
        sessions.push(TrashSessionMetadata {
            trash_id: file_name.clone(),
            file_name,
            session_id: session.session_id.clone(),
            created_at: session.created_at.clone(),
            updated_at: session.updated_at.clone(),
            deleted_at: trash_deleted_at(&entry.path(), value.as_ref()),
            message_count: session.messages.len(),
            preview: preview_for(&session.messages),
            title: non_empty_title(&session.title),
            interaction_mode: normalize_interaction_mode(&session.interaction_mode),
            workspace_root: normalize_workspace_root(session.workspace_root.clone()),
            project_id: session.project_id.clone(),
            edit_policy: normalize_edit_policy(&session.edit_policy),
            token_count: session.token_count,
            context_size: session.context_size,
            size_bytes,
            approximate_size: format_approx_size(size_bytes),
            trash_path: entry.path().to_string_lossy().to_string(),
        });
    }
    sessions.sort_by(|left, right| right.deleted_at.cmp(&left.deleted_at));
    Ok(sessions)
}

fn preview_for(messages: &[PersistedMessage]) -> String {
    messages
        .iter()
        .rev()
        .find_map(|message| {
            let content = message.content.trim();
            (!content.is_empty()).then(|| content.chars().take(120).collect::<String>())
        })
        .unwrap_or_else(|| "No messages yet".to_string())
}

fn move_session_to_trash(
    paths: &CodeDwellerPaths,
    path: &Path,
    session_id: &str,
) -> CommandResult<PathBuf> {
    // Exact-request dumps are intentionally shorter-lived than recoverable
    // session trash. A user deleting a session has explicitly asked for that
    // session's captured provider payloads to go away too. Do this before the
    // session move so a cleanup failure cannot report a successful deletion
    // while leaving the request dump behind.
    crate::request_capture::remove_session_captures(paths, session_id).map_err(|error| {
        CommandError::SessionFailed(format!("remove captured requests before session delete: {error}"))
    })?;
    let deleted_at = Local::now().to_rfc3339();
    fs::create_dir_all(trash_dir(paths))
        .map_err(|error| CommandError::SessionFailed(format!("create session trash: {error}")))?;
    let trash_path = paths
        .sessions
        .join(".trash")
        .join(format!("{session_id}-{}.json", unique_stamp()));
    fs::rename(path, &trash_path)
        .map_err(|error| CommandError::SessionFailed(format!("trash session: {error}")))?;
    if let Err(error) = stamp_trash_metadata(&trash_path, session_id, &deleted_at) {
        let _ = fs::rename(&trash_path, path);
        return Err(error);
    }
    if let Err(error) = crate::session_loops::retire_session_loops(paths, session_id) {
        let _ = clear_trash_metadata(&trash_path);
        let _ = fs::rename(&trash_path, path);
        return Err(error);
    }
    invalidate_run_parent_index(paths);
    Ok(trash_path)
}

fn read_json_value(path: &Path) -> CommandResult<serde_json::Value> {
    let raw = read_session_file_text(path).map_err(|error| {
        CommandError::SessionFailed(format!("read {}: {error}", path.display()))
    })?;
    serde_json::from_str(&raw)
        .map_err(|error| CommandError::SessionFailed(format!("parse {}: {error}", path.display())))
}

fn write_json_value(path: &Path, value: &serde_json::Value) -> CommandResult<()> {
    fs::write(
        path,
        serde_json::to_vec_pretty(value)
            .map_err(|error| CommandError::SessionFailed(format!("serialize json: {error}")))?,
    )
    .map_err(|error| CommandError::SessionFailed(format!("write {}: {error}", path.display())))
}

fn stamp_trash_metadata(path: &Path, session_id: &str, deleted_at: &str) -> CommandResult<()> {
    let mut value = read_json_value(path)?;
    // A legacy/pre-fix session can reach trash without first passing through
    // the normal load/save rescan. Trash is durable session storage too: never
    // preserve a raw native-tool credential merely because deletion moved the
    // file instead of saving it.
    redact_native_tool_transcripts(&mut value);
    if let Some(object) = value.as_object_mut() {
        object.insert(
            "_trash".to_string(),
            json!({
                "deletedAt": deleted_at,
                "originalSessionId": session_id,
            }),
        );
    }
    write_json_value(path, &value)
}

fn clear_trash_metadata(path: &Path) -> CommandResult<()> {
    let mut value = read_json_value(path)?;
    redact_native_tool_transcripts(&mut value);
    if let Some(object) = value.as_object_mut() {
        object.remove("_trash");
    }
    write_json_value(path, &value)
}

fn trash_deleted_at(path: &Path, value: Option<&serde_json::Value>) -> String {
    if let Some(deleted_at) = value
        .and_then(|value| value.get("_trash"))
        .and_then(|trash| trash.get("deletedAt"))
        .and_then(|deleted_at| deleted_at.as_str())
    {
        return deleted_at.to_string();
    }
    path.metadata()
        .and_then(|metadata| metadata.modified())
        .map(|modified| {
            let timestamp: chrono::DateTime<Local> = modified.into();
            timestamp.to_rfc3339()
        })
        .unwrap_or_else(|_| Local::now().to_rfc3339())
}

fn format_approx_size(size: u64) -> String {
    if size < 1024 {
        format!("{size} B")
    } else if size < 1024 * 1024 {
        format!("{:.1} KB", size as f64 / 1024.0)
    } else {
        format!("{:.1} MB", size as f64 / (1024.0 * 1024.0))
    }
}

fn restore_trashed_session_sync(
    paths: &CodeDwellerPaths,
    trash_id: &str,
) -> CommandResult<RestoreTrashSessionResult> {
    let source = trash_path(paths, trash_id)?;
    if !source.is_file() {
        return Err(CommandError::SessionFailed(format!(
            "trash session not found: {trash_id}"
        )));
    }
    let session = read_session_file(&source)?;
    if session.run.is_some() {
        return Err(CommandError::SessionFailed(
            "delegated runs are restored from their parent roster".to_string(),
        ));
    }
    let session_lock = session_write_lock(&session.session_id)?;
    let _session_guard = session_lock.lock().map_err(|error| {
        CommandError::SessionFailed(format!("lock trash restore: {error}"))
    })?;
    let locked_session = read_session_file(&source)?;
    if locked_session.session_id != session.session_id
        || locked_session.created_at != session.created_at
    {
        return Err(CommandError::SessionFailed(
            "trash session lifecycle changed while restore was acquiring ownership".to_string(),
        ));
    }
    crate::tracked_folders::recover_pending_delete_for_session(paths, &session.session_id)?;
    let target = session_path(paths, &session.session_id)?;
    if target.exists() {
        return Err(CommandError::SessionFailed(format!(
            "active session already exists: {}",
            session.session_id
        )));
    }
    clear_trash_metadata(&source)?;
    fs::rename(&source, &target)
        .map_err(|error| CommandError::SessionFailed(format!("restore session: {error}")))?;
    invalidate_run_parent_index(paths);
    Ok(RestoreTrashSessionResult {
        trash_id: trash_id.to_string(),
        session_id: session.session_id,
        restored: true,
        session_path: target.to_string_lossy().to_string(),
    })
}

pub(crate) fn publish_worker_result_for_explicit_discard(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
    parent_session_id: &str,
    run: &AgentRun,
) -> CommandResult<Option<u32>> {
    let Some(lease) = run.capability_lease.as_ref() else {
        return Ok(None); // legacy pre-P6.5 run
    };
    let target = run.target_binding.as_ref().ok_or_else(|| {
        CommandError::SessionFailed(format!(
            "run {run_session_id} has a capability lease but no bound target"
        ))
    })?;
    let mut source_context = crate::workspace_assignment::result_source_context(paths, run_session_id)
        .map_err(CommandError::from)?;
    let expected_source_disposition = source_context.source_disposition;
    let marker = format!("explicit-discard:{parent_session_id}");
    let latest = crate::worker_results::WorkerResultStore::latest_published_revision(
        paths,
        run_session_id,
    )
    .map_err(|error| {
        CommandError::SessionFailed(format!(
            "inspect Worker Results before discarding run {run_session_id}: {error}"
        ))
    })?;

    let validate_existing = |revision: u32,
                             result: &crate::worker_results::WorkerResultRecord|
     -> CommandResult<()> {
        let source_disposition =
            crate::worker_results::WorkerResultStore::source_disposition_checked(result).map_err(
                |error| {
                    CommandError::SessionFailed(format!(
                        "validate discard Worker Result {revision} source disposition for run {run_session_id}: {error}"
                    ))
                },
            )?;
        let source_compatible = source_disposition == expected_source_disposition
            || (expected_source_disposition
                == crate::worker_results::WorkerResultSourceDisposition::PendingPrivateIntegration
                && source_disposition
                    == crate::worker_results::WorkerResultSourceDisposition::NoSourceChanges
                && result.git_source_delta.is_none());
        if result.capability_lease_revision != lease.revision
            || result.target.effective_workspace_root != target.effective_workspace_root
            || result.target.repository_root != target.repository_root
            || result.target.selected_relative_scope != target.selected_relative_scope
            || result.target.project_id != target.project_id
            || !source_compatible
        {
            return Err(CommandError::SessionFailed(format!(
                "Worker Result {revision} does not match run {run_session_id} discard authority"
            )));
        }
        Ok(())
    };

    let revision = if let Some(latest_revision) = latest {
        let existing = crate::worker_results::WorkerResultStore::load(
            paths,
            run_session_id,
            latest_revision,
        )
        .map_err(|error| {
            CommandError::SessionFailed(format!(
                "load latest Worker Result {latest_revision} before discarding run {run_session_id}: {error}"
            ))
        })?;
        if existing.evidence_references.iter().any(|value| value == &marker) {
            validate_existing(latest_revision, &existing)?;
            latest_revision
        } else {
            latest_revision.checked_add(1).ok_or_else(|| {
                CommandError::SessionFailed(format!(
                    "run {run_session_id} Worker Result revision overflow"
                ))
            })?
        }
    } else {
        1
    };

    let existing_retry = latest == Some(revision)
        && crate::worker_results::WorkerResultStore::load(paths, run_session_id, revision)
            .map(|result| result.evidence_references.iter().any(|value| value == &marker))
            .unwrap_or(false);
    if !existing_retry {
        let pending = crate::worker_results::PendingArtifactStore::open(paths, run_session_id)
            .map_err(|error| {
                CommandError::SessionFailed(format!(
                    "open pending artifact store before discarding run {run_session_id}: {error}"
                ))
            })?;
        if pending.reference() != lease.pending_artifact_ref {
            return Err(CommandError::SessionFailed(format!(
                "run {run_session_id} pending artifact store does not match its capability lease"
            )));
        }
        let managed_retained_inputs = pending.retained_inputs().map_err(|error| {
            CommandError::SessionFailed(format!(
                "freeze pending artifacts before discarding run {run_session_id}: {error}"
            ))
        })?;
        let (retained_inputs, git_source_delta) = match source_context.source_disposition {
            crate::worker_results::WorkerResultSourceDisposition::PendingPrivateIntegration => {
                let worker_root = crate::worker_workspace::worker_routed_root_for_run(
                    paths,
                    run_session_id,
                )
                .map_err(|error| {
                    CommandError::SessionFailed(format!(
                        "resolve private worker root before discarding run {run_session_id}: {error}"
                    ))
                })?;
                let retained =
                    crate::worker_results::WorkerResultStore::retained_inputs_with_mediated_writes(
                        paths,
                        run_session_id,
                        worker_root.as_deref(),
                        managed_retained_inputs,
                    )
                    .map_err(|error| {
                        CommandError::SessionFailed(format!(
                            "freeze mediated-write outputs before discarding run {run_session_id}: {error}"
                        ))
                    })?;
                let delta = crate::worker_workspace::freeze_private_worker_git_source_if_changed(
                    paths,
                    run_session_id,
                )
                    .map_err(|error| {
                        CommandError::SessionFailed(format!(
                            "freeze Git candidate before discarding run {run_session_id}: {error}"
                        ))
                    })?
                    .map(|source| crate::worker_results::WorkerGitSourceDelta {
                        baseline_commit_oid: source.baseline_commit_oid,
                        baseline_tree_oid: source.baseline_tree_oid,
                        candidate_commit_oid: source.candidate_commit_oid,
                        candidate_tree_oid: source.candidate_tree_oid,
                        candidate_ref: Some(source.candidate_ref),
                    });
                if delta.is_none() {
                    source_context.source_disposition =
                        crate::worker_results::WorkerResultSourceDisposition::NoSourceChanges;
                }
                (retained, delta)
            }
            crate::worker_results::WorkerResultSourceDisposition::AlreadyInEffectiveWorkspace
            | crate::worker_results::WorkerResultSourceDisposition::NoSourceChanges => {
                (managed_retained_inputs, None)
            }
        };
        let inherited_fallout = match latest {
            Some(previous_revision) => crate::worker_results::WorkerResultStore::load_disposition(
                paths,
                run_session_id,
                previous_revision,
            )
            .map(|disposition| disposition.fallout)
            .map_err(|error| {
                CommandError::SessionFailed(format!(
                    "load prior fallout disposition before discarding run {run_session_id}: {error}"
                ))
            })?,
            None => crate::worker_results::WorkerResultFalloutDisposition::None,
        };
        let run_command_effects =
            crate::run_evidence::assess_run_command_effects(paths, run_session_id)
                .map(|assessment| assessment.unresolved)
                .unwrap_or(true);
        let fallout_disposition = if run_command_effects
            || inherited_fallout
                == crate::worker_results::WorkerResultFalloutDisposition::Unresolved
        {
            crate::worker_results::WorkerResultFalloutDisposition::Unresolved
        } else {
            inherited_fallout
        };
        let mut evidence_references = vec![marker.clone()];
        if source_context.source_disposition
            != crate::worker_results::WorkerResultSourceDisposition::PendingPrivateIntegration
        {
            evidence_references.extend(
                crate::worker_results::WorkerResultStore::mediated_write_evidence_references(
                    paths,
                    run_session_id,
                )
                .map_err(|error| {
                    CommandError::SessionFailed(format!(
                        "load mediated-write evidence before discarding run {run_session_id}: {error}"
                    ))
                })?,
            );
        }
        if let Some(previous_revision) = latest {
            evidence_references.push(format!("supersedes-result:{previous_revision}"));
        }
        crate::worker_results::WorkerResultStore::publish(
            paths,
            run_session_id,
            revision,
            crate::worker_results::WorkerResultDraft {
                capability_lease_revision: lease.revision,
                target: crate::worker_results::WorkerResultTargetIdentity {
                    effective_workspace_root: target.effective_workspace_root.clone(),
                    repository_root: target.repository_root.clone(),
                    selected_relative_scope: target.selected_relative_scope.clone(),
                    project_id: target.project_id.clone(),
                    integration_target:
                        crate::workspace_assignment::integration_target_for_result_publication(
                            paths,
                            run_session_id,
                        )
                        .map_err(CommandError::from)?,
                },
                source_disposition: source_context.source_disposition,
                observed_source_revision: Some(source_context.observed_source_revision.clone()),
                git_source_delta,
                evidence_references,
                fallout_disposition,
            },
            &retained_inputs,
        )
        .map_err(|error| {
            CommandError::SessionFailed(format!(
                "publish discard Worker Result {revision} for run {run_session_id}: {error}"
            ))
        })?;
    }

    let result = crate::worker_results::WorkerResultStore::load(paths, run_session_id, revision)
        .map_err(|error| {
            CommandError::SessionFailed(format!(
                "reload discard Worker Result {revision} for run {run_session_id}: {error}"
            ))
        })?;
    validate_existing(revision, &result)?;
    let disposition = crate::worker_results::WorkerResultStore::load_disposition(
        paths,
        run_session_id,
        revision,
    )
    .map_err(|error| {
        CommandError::SessionFailed(format!(
            "load discard Worker Result {revision} disposition for run {run_session_id}: {error}"
        ))
    })?;
    let source_disposition =
        crate::worker_results::WorkerResultStore::source_disposition_checked(&result).map_err(
            |error| {
                CommandError::SessionFailed(format!(
                    "validate discard Worker Result {revision} source disposition for run {run_session_id}: {error}"
                ))
            },
        )?;
    let desired_git = match source_disposition {
        crate::worker_results::WorkerResultSourceDisposition::PendingPrivateIntegration => {
            crate::worker_results::WorkerResultPortionDisposition::Discarded
        }
        crate::worker_results::WorkerResultSourceDisposition::AlreadyInEffectiveWorkspace
        | crate::worker_results::WorkerResultSourceDisposition::NoSourceChanges => {
            crate::worker_results::WorkerResultPortionDisposition::NotApplicable
        }
    };
    let desired_retained = if result.retained_entries.is_empty() {
        crate::worker_results::WorkerResultPortionDisposition::NotApplicable
    } else {
        crate::worker_results::WorkerResultPortionDisposition::Discarded
    };
    if disposition.review != crate::worker_results::WorkerResultReviewDisposition::Discarded
        || disposition.git != desired_git
        || disposition.retained != desired_retained
        || disposition.fallout != result.fallout_disposition
    {
        crate::worker_results::WorkerResultStore::update_disposition(
            paths,
            run_session_id,
            revision,
            disposition.disposition_revision,
            crate::worker_results::WorkerResultDispositionUpdate {
                review: crate::worker_results::WorkerResultReviewDisposition::Discarded,
                git: desired_git,
                retained: desired_retained,
                fallout: result.fallout_disposition,
            },
        )
        .map_err(|error| {
            CommandError::SessionFailed(format!(
                "persist discard disposition for Worker Result {revision} run {run_session_id}: {error}"
            ))
        })?;
    }
    Ok(Some(revision))
}

/// All authorized permanent-deletion branches converge here. Atomically
/// retire the session into a cleanup tombstone BEFORE deleting its result
/// evidence. Until that rename succeeds the original session and all result
/// bytes remain available for the ordinary lifecycle checks and retry.
fn retire_delegated_run_for_permanent_delete(
    paths: &CodeDwellerPaths,
    parent_session_id: &str,
    run_session_id: &str,
) -> CommandResult<()> {
    // Releasing a private checkout no longer acknowledges unknown command
    // effects. Keep the existing full-settlement boundary for permanent
    // erasure of accepted result history; a released workspace is not proof
    // that its historical fallout has been reviewed.
    if let Some(meta) = crate::worker_workspace::load_meta(paths, run_session_id)
        .map_err(CommandError::SessionFailed)?
    {
        if let Some(cleanup) = meta.cleanup.as_ref().filter(|cleanup| {
            meta.state == crate::worker_workspace::WorkspaceState::Released
                && cleanup.disposal_reason == Some(crate::worker_workspace::DisposalReason::AcceptedResult)
        }) {
            if let Some(revision) = cleanup.result_revision {
                if !crate::worker_results::WorkerResultStore::accepted_result_cleanup_eligible(paths, run_session_id, revision)
                    .map_err(|error| CommandError::SessionFailed(format!("verify accepted result history before permanent deletion: {error}")))?
                {
                    return Err(CommandError::SessionFailed(format!("accepted Worker Result {revision} for {run_session_id} has unsettled history; review its command fallout before permanently deleting it")));
                }
            }
        }
    }
    crate::session_loops::retire_session_loops(paths, run_session_id)?;
    crate::image_generation::remove_session_images(paths, run_session_id)?;
    let root = crate::worker_results::run_deletion_tombstone_directory(paths, true)
        .map_err(CommandError::SessionFailed)?.expect("created deletion directory");
    let source = session_path(paths, run_session_id)?;
    let tombstone = root.join(format!("{run_session_id}.json"));
    let lock = session_write_lock(run_session_id)?;
    {
        let _guard = lock.lock().map_err(|error| CommandError::SessionFailed(format!("lock delegated run deletion: {error}")))?;
        crate::worker_results::verify_run_deletion_tombstone(&paths.sessions, &source)
            .map_err(CommandError::SessionFailed)?;
        let session = read_session_file(&source)?;
        if session.session_id != run_session_id || !session.run.as_ref().is_some_and(|run| {
            run.parent_session_id == parent_session_id && run.active_request_id.is_none()
        }) {
            return Err(CommandError::SessionFailed(format!("delegated run {run_session_id} changed before permanent deletion")));
        }
        match fs::symlink_metadata(&tombstone) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Ok(_) => return Err(CommandError::SessionFailed(format!("deletion tombstone already exists for live run {run_session_id}"))),
            Err(error) => return Err(CommandError::SessionFailed(format!("inspect deletion tombstone: {error}"))),
        }
        fs::rename(&source, &tombstone).map_err(|error| CommandError::SessionFailed(format!("retire delegated run {run_session_id} for permanent deletion: {error}")))?;
        invalidate_run_parent_index(paths);
    }
    finish_delegated_run_deletion(paths, &root, &tombstone, Some(parent_session_id))
}

fn finish_delegated_run_deletion(
    paths: &CodeDwellerPaths,
    root: &Path,
    tombstone: &Path,
    parent_filter: Option<&str>,
) -> CommandResult<()> {
    crate::worker_results::verify_run_deletion_tombstone(root, tombstone)
        .map_err(CommandError::SessionFailed)?;
    let run_session_id = tombstone.file_stem().and_then(|name| name.to_str())
        .ok_or_else(|| CommandError::SessionFailed("invalid delegated-run deletion tombstone name".into()))?;
    let source = session_path(paths, run_session_id)?;
    let session = read_session_file(tombstone)?;
    let run = session.run.as_ref().ok_or_else(|| CommandError::SessionFailed("deletion tombstone is not a delegated run".into()))?;
    if session.session_id != run_session_id || run.active_request_id.is_some() {
        return Err(CommandError::SessionFailed(format!("invalid deletion tombstone identity for {run_session_id}")));
    }
    if parent_filter.is_some_and(|parent| parent != run.parent_session_id) {
        return Ok(());
    }
    let lock = session_write_lock(run_session_id)?;
    let _guard = lock.lock().map_err(|error| CommandError::SessionFailed(format!("lock delegated run deletion recovery: {error}")))?;
    // A restored/recreated live session always wins over old deletion evidence.
    match fs::symlink_metadata(&source) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Ok(_) => return Err(CommandError::SessionFailed(format!("live session {run_session_id} exists beside deletion tombstone"))),
        Err(error) => return Err(CommandError::SessionFailed(format!("inspect live session before result deletion: {error}"))),
    }
    crate::worker_workspace::purge_released_worker_metadata_for_permanent_delete(paths, run_session_id)
        .map_err(CommandError::SessionFailed)?;
    crate::worker_results::purge_run_storage_for_permanent_delete(paths, run_session_id)
        .map_err(CommandError::SessionFailed)?;
    crate::run_evidence::remove_run_command_effect_state(paths, run_session_id)
        .map_err(|error| CommandError::SessionFailed(format!("remove command-effect state for delegated run {run_session_id}: {error}")))?;
    crate::turn_edits::remove_session_evidence(paths, run_session_id)
        .map_err(|error| CommandError::SessionFailed(format!("remove turn edit evidence: {error}")))?;
    fs::remove_file(tombstone).map_err(|error| CommandError::SessionFailed(format!("remove completed deletion tombstone: {error}")))?;
    Ok(())
}

fn recover_delegated_run_deletions(paths: &CodeDwellerPaths, parent_filter: Option<&str>) -> CommandResult<()> {
    let Some(root) = crate::worker_results::run_deletion_tombstone_directory(paths, false)
        .map_err(CommandError::SessionFailed)? else { return Ok(()); };
    let mut first_error = None;
    for entry in fs::read_dir(&root).map_err(|error| CommandError::SessionFailed(format!("read delegated-run deletion tombstones: {error}")))? {
        let entry = entry.map_err(|error| CommandError::SessionFailed(format!("read delegated-run deletion entry: {error}")))?;
        let path = entry.path();
        if path.extension().is_some_and(|extension| extension == "json") {
            if let Err(error) = finish_delegated_run_deletion(paths, &root, &path, parent_filter) {
                eprintln!("[worker-results] delegated-run deletion deferred: {error:?}");
                if first_error.is_none() { first_error = Some(error); }
            }
        }
    }
    first_error.map_or(Ok(()), Err)
}

pub(crate) fn recover_delegated_run_deletions_after_restart(paths: &CodeDwellerPaths) {
    if let Err(error) = recover_delegated_run_deletions(paths, None) {
        eprintln!("[worker-results] pending permanent deletion recovery deferred: {error:?}");
    }
}

/// Permanently remove the delegated-run history owned by a parent that is
/// itself being permanently deleted. Soft delete intentionally keeps these
/// terminal records beside the trashed parent so restore can recover the full
/// roster; permanent deletion is the ownership boundary where they must go.
fn permanently_delete_delegated_run_family(
    paths: &CodeDwellerPaths,
    parent_session_id: &str,
) -> CommandResult<()> {
    recover_delegated_run_deletions(paths, Some(parent_session_id))?;
    let runs = agent_runs_for_parent(paths, parent_session_id)?;
    if let Some((run_session_id, _)) = runs.iter().find(|(_, run)| run.active_request_id.is_some()) {
        return Err(CommandError::SessionFailed(format!(
            "cannot permanently delete parent {parent_session_id} while delegated run {run_session_id} is still live; restore the parent and stop the run first"
        )));
    }
    for (run_session_id, run) in runs {
        let durable_assignment = if run.capability_lease.is_some() {
            let state = read_session_workspace_state(paths, &run_session_id)?
                .ok_or_else(|| {
                    CommandError::SessionFailed(format!(
                        "modern delegated run {run_session_id} has no durable session state"
                    ))
                })?;
            crate::workspace_assignment::decode_assignment(&state)
                .map_err(CommandError::from)?
        } else {
            None
        };

        let missing_modern_assignment =
            run.capability_lease.is_some() && durable_assignment.is_none();
        let missing_workspace_record = match durable_assignment.as_ref() {
            Some(assignment) => crate::workspace_assignment::load_workspace_record(
                paths,
                &assignment.workspace.workspace_id,
            )
            .map_err(CommandError::from)?
            .is_none(),
            None => false,
        };
        if missing_modern_assignment || missing_workspace_record {
            if let Some(assignment) = durable_assignment.as_ref() {
                if !matches!(
                    assignment.placement,
                    crate::workspace_assignment::WorkspacePlacement::PrivateChild
                        | crate::workspace_assignment::WorkspacePlacement::SharedParent
                ) {
                    return Err(CommandError::SessionFailed(format!(
                        "modern delegated run {run_session_id} has unrecoverable placement {:?}; permanent deletion stays blocked",
                        assignment.placement
                    )));
                }
            }

            let private_workspace = durable_assignment.as_ref().and_then(|assignment| {
                (assignment.placement
                    == crate::workspace_assignment::WorkspacePlacement::PrivateChild)
                    .then_some(&assignment.workspace)
            });
            crate::worker_workspace::purge_unresolvable_run_workspace_for_permanent_delete(
                paths,
                &run_session_id,
                private_workspace,
            )?;
            if let Some(assignment) = durable_assignment.as_ref().filter(|assignment| {
                assignment.placement
                    == crate::workspace_assignment::WorkspacePlacement::PrivateChild
            }) {
                crate::runtime_facade::remove_workspace_cache(
                    &paths.data_root,
                    &assignment.workspace,
                )
                .map_err(|error| {
                    CommandError::SessionFailed(format!(
                        "remove stale private workspace cache for {run_session_id}: {error}"
                    ))
                })?;
            }
            retire_delegated_run_for_permanent_delete(paths, parent_session_id, &run_session_id)?;
            continue;
        }

        // A settled SharedParent run may legitimately outlive the workspace
        // record it observed: F5 can retire M after the member detached. At
        // permanent-delete time that run owns only metadata, not source. Prove
        // the exact immutable result/assignment is settled without resolving
        // the retired workspace back into live execution authority.
        let settled_shared_result = if let Some(assignment) = durable_assignment.as_ref()
            .filter(|assignment| {
                assignment.placement
                    == crate::workspace_assignment::WorkspacePlacement::SharedParent
            })
        {
            let selected = run.takeover_result_revision.or(run.review_result_revision);
            let settled = if let Some(revision) = selected {
                let result = crate::worker_results::WorkerResultStore::load(
                    paths,
                    &run_session_id,
                    revision,
                )
                .map_err(|error| {
                    CommandError::SessionFailed(format!(
                        "load shared Worker Result {revision} before permanent deletion of {run_session_id}: {error}"
                    ))
                })?;
                if let Some(mismatch) =
                    crate::worker_workspace::worker_result_authority_mismatch(&run, &result)
                {
                    return Err(CommandError::SessionFailed(format!(
                        "shared Worker Result {revision} authority mismatch before permanent deletion of {run_session_id}: {mismatch:?}"
                    )));
                }
                let source_disposition =
                    crate::worker_results::WorkerResultStore::source_disposition_checked(&result)
                        .map_err(|error| {
                            CommandError::SessionFailed(format!(
                                "validate shared Worker Result {revision} before permanent deletion of {run_session_id}: {error}"
                            ))
                        })?;
                if !matches!(
                    source_disposition,
                    crate::worker_results::WorkerResultSourceDisposition::AlreadyInEffectiveWorkspace
                        | crate::worker_results::WorkerResultSourceDisposition::NoSourceChanges
                ) {
                    return Err(CommandError::SessionFailed(format!(
                        "shared run {run_session_id} Worker Result {revision} still owns private source integration"
                    )));
                }
                if result
                    .observed_source_revision
                    .as_ref()
                    .map(|observed| &observed.workspace)
                    != Some(&assignment.workspace)
                {
                    return Err(CommandError::SessionFailed(format!(
                        "shared run {run_session_id} Worker Result {revision} does not prove the exact durable workspace assignment"
                    )));
                }
                let disposition = crate::worker_results::WorkerResultStore::load_disposition(
                    paths,
                    &run_session_id,
                    revision,
                )
                .map_err(|error| {
                    CommandError::SessionFailed(format!(
                        "load shared Worker Result {revision} disposition before permanent deletion of {run_session_id}: {error}"
                    ))
                })?;
                let cleanup_eligible = match disposition.review {
                    crate::worker_results::WorkerResultReviewDisposition::Accepted => {
                        crate::worker_results::WorkerResultStore::accepted_result_cleanup_eligible(
                            paths,
                            &run_session_id,
                            revision,
                        )
                    }
                    crate::worker_results::WorkerResultReviewDisposition::Discarded => {
                        crate::worker_results::WorkerResultStore::discarded_result_cleanup_eligible(
                            paths,
                            &run_session_id,
                            revision,
                        )
                    }
                    crate::worker_results::WorkerResultReviewDisposition::PendingReview
                    | crate::worker_results::WorkerResultReviewDisposition::RetainedForRecovery => {
                        Ok(false)
                    }
                }
                .map_err(|error| {
                    CommandError::SessionFailed(format!(
                        "verify shared Worker Result {revision} cleanup eligibility before permanent deletion of {run_session_id}: {error}"
                    ))
                })?;
                cleanup_eligible.then_some(revision)
            } else {
                None
            };
            if !assignment.membership_attached && settled.is_none() {
                return Err(CommandError::SessionFailed(format!(
                    "detached shared run {run_session_id} has no fully settled immutable Worker Result; permanent deletion stays blocked"
                )));
            }
            settled
        } else {
            None
        };

        if let Some(revision) = settled_shared_result {
            if durable_assignment
                .as_ref()
                .is_some_and(|assignment| assignment.membership_attached)
            {
                crate::worker_workspace::release_shared_run_ownership(
                    paths,
                    &run_session_id,
                    revision,
                )?;
                crate::workspace_assignment::detach_shared_membership(paths, &run_session_id)
                    .map_err(CommandError::from)?;
            }
            retire_delegated_run_for_permanent_delete(paths, parent_session_id, &run_session_id)?;
            continue;
        }

        let workspace_released = crate::worker_workspace::load_meta(paths, &run_session_id)
            .map_err(CommandError::SessionFailed)?
            .is_some_and(|meta| meta.state == crate::worker_workspace::WorkspaceState::Released);
        let discard_result_revision = if workspace_released {
            None
        } else {
            publish_worker_result_for_explicit_discard(
                paths,
                &run_session_id,
                parent_session_id,
                &run,
            )?
        };
        // Checked disposal (P1): the run session file is deleted only after
        // its workspace was verifiably destroyed. A cleanup failure RETAINS
        // the run record and blocks the parent deletion, so pending work and
        // retry eligibility survive (spec T-29/T-31).
        let release = crate::worker_workspace::release_worker_workspace_with_result(
            paths,
            &run_session_id,
            crate::worker_workspace::DisposalReason::ExplicitDiscard,
            discard_result_revision,
        );
        match release {
            Ok(outcome) if outcome.removed => {
                // Pre-P6.5 delegated runs have no durable WorkspaceAssignment.
                // Their cleanup authorization above already followed the legacy
                // compatibility path, so there is no F6 shared membership to
                // detach. Modern leased runs must still prove their assignment
                // and fail closed if it is missing/corrupt.
                if durable_assignment.as_ref().is_some_and(|assignment| {
                    assignment.placement
                        == crate::workspace_assignment::WorkspacePlacement::SharedParent
                }) {
                    crate::workspace_assignment::detach_shared_membership(paths, &run_session_id)
                        .map_err(CommandError::from)?;
                }
            }
            Ok(outcome) => {
                let detail = outcome
                    .failure
                    .map(|failure| format!("{:?}: {}", failure.category, failure.detail))
                    .unwrap_or_else(|| "unverified removal".to_string());
                return Err(CommandError::SessionFailed(format!(
                    "workspace cleanup for delegated run {run_session_id} failed ({detail}); the parent was not deleted. Release the files and retry."
                )));
            }
            Err(error) => {
                return Err(CommandError::SessionFailed(format!(
                    "workspace cleanup for delegated run {run_session_id} could not start ({error:?}); the parent was not deleted. Retry after resolving the blocker."
                )));
            }
        }
        retire_delegated_run_for_permanent_delete(paths, parent_session_id, &run_session_id)?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn permanently_delete_delegated_run_family_for_test(
    paths: &CodeDwellerPaths,
    parent_session_id: &str,
) -> CommandResult<()> {
    permanently_delete_delegated_run_family(paths, parent_session_id)
}

fn permanently_delete_trashed_session_sync(
    paths: &CodeDwellerPaths,
    trash_id: &str,
) -> CommandResult<PermanentDeleteSessionResult> {
    let source = trash_path(paths, trash_id)?;
    if !source.is_file() {
        return Ok(PermanentDeleteSessionResult {
            trash_id: trash_id.to_string(),
            deleted: false,
        });
    }
    let session = read_session_file(&source)?;
    if session.run.is_some() {
        return Err(CommandError::SessionFailed(
            "delegated runs are deleted from their parent roster".to_string(),
        ));
    }
    let workspace_state = SessionWorkspaceState::from_session(&session);
    crate::workspace_assignment::ensure_session_source_storage_deletion_safe(
        paths,
        &workspace_state,
    )
    .map_err(CommandError::from)?;
    cleanup_main_execution_identity_before_session_delete(paths, &session.session_id)?;
    permanently_delete_delegated_run_family(paths, &session.session_id)?;
    let deleted = delete_trashed_session_file_sync(paths, &source, &session.session_id)?;
    Ok(PermanentDeleteSessionResult {
        trash_id: trash_id.to_string(),
        deleted,
    })
}

fn delete_trashed_session_file_sync(
    paths: &CodeDwellerPaths,
    source: &Path,
    session_id: &str,
) -> CommandResult<bool> {
    let session_lock = session_write_lock(session_id)?;
    let _session_guard = session_lock.lock().map_err(|error| {
        CommandError::SessionFailed(format!("lock permanent session deletion: {error}"))
    })?;
    crate::tracked_folders::recover_pending_delete_for_session(paths, session_id)?;
    if !source.is_file() {
        return Ok(false);
    }
    let session = read_session_file(source)?;
    if session.session_id != session_id {
        return Err(CommandError::SessionFailed(format!(
            "permanent session deletion source no longer belongs to {session_id}"
        )));
    }
    crate::image_generation::remove_session_images(paths, session_id)?;
    crate::tracked_folders::unlink_session_file_with_composition(
        paths,
        session_id,
        &session.created_at,
        source,
        "permanently delete session",
    )?;
    // Turn-edit evidence has the same lifetime as a permanently deleted
    // session. Soft-trash paths never call this boundary, so historical cards
    // remain renderable while a chat is recoverable.
    crate::turn_edits::remove_session_evidence(paths, session_id)
        .map_err(|error| CommandError::SessionFailed(format!("remove turn edit evidence: {error}")))?;
    Ok(true)
}

fn delete_trash_item_sync(
    paths: &CodeDwellerPaths,
    item: &TrashSessionMetadata,
) -> CommandResult<bool> {
    let source = trash_path(paths, &item.trash_id)?;
    let session = read_session_file(&source)?;
    if session.session_id != item.session_id || session.run.is_some() {
        return Err(CommandError::SessionFailed(format!(
            "trash item {} no longer matches ordinary session {}",
            item.trash_id, item.session_id
        )));
    }
    let workspace_state = SessionWorkspaceState::from_session(&session);
    crate::workspace_assignment::ensure_session_source_storage_deletion_safe(
        paths,
        &workspace_state,
    )
    .map_err(CommandError::from)?;
    cleanup_main_execution_identity_before_session_delete(paths, &item.session_id)?;
    permanently_delete_delegated_run_family(paths, &item.session_id)?;
    delete_trashed_session_file_sync(paths, &source, &item.session_id)
}

fn delete_trash_items_sync(
    paths: &CodeDwellerPaths,
    items: Vec<TrashSessionMetadata>,
) -> CommandResult<EmptySessionTrashResult> {
    if items.is_empty() {
        return Ok(EmptySessionTrashResult {
            deleted_count: 0,
            trash_ids: Vec::new(),
        });
    }
    let mut deleted = Vec::new();
    let mut failures = Vec::new();
    for item in items {
        match delete_trash_item_sync(paths, &item) {
            Ok(true) => deleted.push(item.trash_id),
            Ok(false) => {}
            Err(error) => failures.push((item.trash_id, format!("{error:?}"))),
        }
    }
    if let Some((trash_id, detail)) = failures.first() {
        return Err(CommandError::SessionFailed(format!(
            "Empty Trash deleted {} item(s), but {} item(s) are blocked. First blocker {trash_id}: {detail}",
            deleted.len(),
            failures.len()
        )));
    }
    Ok(EmptySessionTrashResult {
        deleted_count: deleted.len(),
        trash_ids: deleted,
    })
}

fn default_trash_settings() -> SessionTrashSettings {
    SessionTrashSettings {
        auto_purge_enabled: false,
        auto_purge_days: 30,
    }
}

fn trash_settings_path(paths: &CodeDwellerPaths) -> PathBuf {
    paths.config.join("session-trash-settings.json")
}

fn normalize_auto_purge_days(days: u32) -> CommandResult<u32> {
    match days {
        7 | 30 | 90 => Ok(days),
        _ => Err(CommandError::SessionFailed(format!(
            "invalid auto-purge days: {days}"
        ))),
    }
}

fn read_trash_settings(paths: &CodeDwellerPaths) -> CommandResult<SessionTrashSettings> {
    let path = trash_settings_path(paths);
    if !path.is_file() {
        return Ok(default_trash_settings());
    }
    let mut settings: SessionTrashSettings =
        serde_json::from_str(&fs::read_to_string(&path).map_err(|error| {
            CommandError::SessionFailed(format!("read trash settings: {error}"))
        })?)
        .map_err(|error| CommandError::SessionFailed(format!("parse trash settings: {error}")))?;
    settings.auto_purge_days = normalize_auto_purge_days(settings.auto_purge_days).unwrap_or(30);
    Ok(settings)
}

pub(crate) fn session_recency_days(paths: &CodeDwellerPaths) -> u32 {
    read_trash_settings(paths)
        .map(|settings| settings.auto_purge_days)
        .unwrap_or(30)
}

pub(crate) fn session_path_within_recency_horizon(
    paths: &CodeDwellerPaths,
    path: &Path,
) -> bool {
    let Ok(modified) = path.metadata().and_then(|metadata| metadata.modified()) else {
        // If the filesystem cannot tell us the age, fail open and let normal
        // recovery inspect it rather than silently skipping potentially-live
        // work.
        return true;
    };
    let modified: chrono::DateTime<Local> = modified.into();
    Local::now().signed_duration_since(modified)
        < ChronoDuration::days(session_recency_days(paths) as i64)
}

fn write_trash_settings(
    paths: &CodeDwellerPaths,
    settings: &SessionTrashSettings,
) -> CommandResult<()> {
    fs::create_dir_all(&paths.config)
        .map_err(|error| CommandError::SessionFailed(format!("create config dir: {error}")))?;
    fs::write(
        trash_settings_path(paths),
        serde_json::to_vec_pretty(settings).map_err(|error| {
            CommandError::SessionFailed(format!("serialize trash settings: {error}"))
        })?,
    )
    .map_err(|error| CommandError::SessionFailed(format!("write trash settings: {error}")))
}

fn trash_item_is_older_than(item: &TrashSessionMetadata, days: u32) -> bool {
    chrono::DateTime::parse_from_rfc3339(&item.deleted_at)
        .map(|deleted| {
            Local::now().signed_duration_since(deleted.with_timezone(&Local))
                >= ChronoDuration::days(days as i64)
        })
        .unwrap_or(false)
}

pub(crate) fn run_session_trash_auto_purge_sync(
    paths: &CodeDwellerPaths,
) -> CommandResult<AutoPurgeSessionTrashResult> {
    let settings = read_trash_settings(paths)?;
    if !settings.auto_purge_enabled {
        return Ok(AutoPurgeSessionTrashResult {
            settings,
            purged_count: 0,
            trash_ids: Vec::new(),
        });
    }
    let candidates: Vec<_> = list_trashed_session_metadata(paths)?
        .into_iter()
        .filter(|item| trash_item_is_older_than(item, settings.auto_purge_days))
        .collect();
    let result = delete_trash_items_sync(paths, candidates)?;
    Ok(AutoPurgeSessionTrashResult {
        settings,
        purged_count: result.deleted_count,
        trash_ids: result.trash_ids,
    })
}

#[cfg(test)]
mod session_trash_deletion_tests {
    use super::*;

    fn test_paths(root: &Path) -> CodeDwellerPaths {
        let paths = CodeDwellerPaths::from_roots(
            root.to_path_buf(),
            "session-trash-test".to_string(),
            root.to_path_buf(),
        );
        paths.ensure_directories().unwrap();
        paths
    }

    fn write_trash_file(
        paths: &CodeDwellerPaths,
        trash_id: &str,
        session_id: &str,
    ) -> PathBuf {
        let path = trash_path(paths, trash_id).unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut session = blank_session();
        session.session_id = session_id.to_string();
        session.title = "Trash".to_string();
        let live = session_path(paths, session_id).unwrap();
        write_session_file(paths, &session).unwrap();
        fs::rename(live, &path).unwrap();
        path
    }

    #[test]
    fn moving_a_legacy_session_to_trash_redacts_native_tool_transcript_secrets() {
        let root = tempfile::tempdir().unwrap();
        let paths = test_paths(root.path());
        let session_id = "sess-legacy-transcript";
        let secret = "sk_live_abcdef0123456789ABCD";
        let mut session = serde_json::to_value(blank_session()).unwrap();
        session["sessionId"] = Value::String(session_id.to_string());
        session["messages"] = json!([{
            "id": "assistant-1",
            "role": "assistant",
            "content": "done",
            "nativeToolTranscript": [{
                "role": "assistant",
                "tool_calls": [{ "function": { "arguments": {
                    "api_key": secret,
                    "safe": "keep this"
                } } }]
            }]
        }]);
        let live = session_path(&paths, session_id).unwrap();
        fs::write(&live, serde_json::to_vec_pretty(&session).unwrap()).unwrap();

        let trashed = move_session_to_trash(&paths, &live, session_id).unwrap();
        let raw = fs::read_to_string(&trashed).unwrap();
        assert!(!raw.contains(secret), "raw transcript secret survived trash move: {raw}");
        let stored: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(
            stored["messages"][0]["nativeToolTranscript"][0]["tool_calls"][0]["function"]
                ["arguments"]["api_key"],
            "[REDACTED SECRET]"
        );
        assert_eq!(
            stored["messages"][0]["nativeToolTranscript"][0]["tool_calls"][0]["function"]
                ["arguments"]["safe"],
            "keep this"
        );
    }

    fn write_tracked_composition(paths: &CodeDwellerPaths, session_id: &str) -> PathBuf {
        let path = paths
            .config
            .join("tracked-folder-compositions")
            .join(format!("{session_id}.json"));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            serde_json::to_vec_pretty(&serde_json::json!({
                "schemaVersion": 1,
                "revision": 3,
                "folders": []
            }))
            .unwrap(),
        )
        .unwrap();
        path
    }

    fn write_attachment(
        paths: &CodeDwellerPaths,
        session_id: &str,
        asset_id: &str,
        bytes: &[u8],
    ) -> PathBuf {
        let path = paths
            .sessions
            .join("images")
            .join(session_id)
            .join("attachments")
            .join(format!("{asset_id}.png"));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        path
    }

    fn block_tracked_composition_cleanup(
        paths: &CodeDwellerPaths,
        session_id: &str,
    ) -> PathBuf {
        let path = paths
            .config
            .join("tracked-folder-compositions")
            .join(format!("{session_id}.json"));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn permanent_delete_helper_removes_only_the_deleted_sessions_images() {
        let root = tempfile::tempdir().unwrap();
        let paths = test_paths(root.path());
        let trash_path = write_trash_file(&paths, "sess-1-trashed.json", "sess-1");
        let session_1_asset = write_attachment(&paths, "sess-1", "asset-1", b"session-1");
        let session_2_asset = write_attachment(&paths, "sess-2", "asset-2", b"session-2");

        let deleted =
            delete_trashed_session_file_sync(&paths, &trash_path, "sess-1").unwrap();

        assert!(deleted);
        assert!(!trash_path.exists());
        assert!(!session_1_asset.exists());
        assert_eq!(fs::read(session_2_asset).unwrap(), b"session-2");
    }

    #[test]
    fn cleanup_failure_keeps_the_trash_file_available_for_retry() {
        let root = tempfile::tempdir().unwrap();
        let paths = test_paths(root.path());
        let trash_path = write_trash_file(&paths, "sess-1-retry.json", "sess-1");
        let image_path = paths.sessions.join("images").join("sess-1");
        fs::create_dir_all(image_path.parent().unwrap()).unwrap();
        fs::write(&image_path, b"not a directory").unwrap();

        assert!(delete_trashed_session_file_sync(&paths, &trash_path, "sess-1").is_err());
        assert!(trash_path.is_file());

        fs::remove_file(image_path).unwrap();
        assert!(delete_trashed_session_file_sync(&paths, &trash_path, "sess-1").unwrap());
        assert!(!trash_path.exists());
    }

    #[test]
    fn permanent_delete_is_final_and_does_not_create_a_snapshot() {
        let root = tempfile::tempdir().unwrap();
        let paths = test_paths(root.path());
        let trash_id = "sess-no-snapshot.json";
        let trash_path = write_trash_file(&paths, trash_id, "sess-no-snapshot");

        let result = permanently_delete_trashed_session_sync(&paths, trash_id).unwrap();

        assert!(result.deleted);
        assert!(!trash_path.exists());
        let snapshot_count = fs::read_dir(&paths.snapshots)
            .map(|entries| entries.flatten().count())
            .unwrap_or(0);
        assert_eq!(snapshot_count, 0, "permanent Session Trash deletion must not create a recovery snapshot");
    }

    #[test]
    fn tracked_cleanup_failure_keeps_the_trash_file_available_for_retry() {
        let root = tempfile::tempdir().unwrap();
        let paths = test_paths(root.path());
        let trash_path = write_trash_file(
            &paths,
            "sess-tracked-retry.json",
            "sess-tracked-retry",
        );
        let blocked = block_tracked_composition_cleanup(&paths, "sess-tracked-retry");

        assert!(
            delete_trashed_session_file_sync(&paths, &trash_path, "sess-tracked-retry")
                .is_err()
        );
        assert!(
            trash_path.is_file(),
            "tracked metadata cleanup failure must leave permanent deletion retryable"
        );

        fs::remove_dir(&blocked).unwrap();
        assert!(
            delete_trashed_session_file_sync(&paths, &trash_path, "sess-tracked-retry")
                .unwrap()
        );
        assert!(!trash_path.exists());
    }

    #[test]
    fn empty_trash_deletes_safe_items_even_when_one_item_is_blocked() {
        let root = tempfile::tempdir().unwrap();
        let paths = test_paths(root.path());
        let safe_path = write_trash_file(&paths, "sess-safe.json", "sess-safe");
        let blocked_path = write_trash_file(&paths, "sess-blocked.json", "sess-blocked");
        let blocked = block_tracked_composition_cleanup(&paths, "sess-blocked");
        let items = list_trashed_session_metadata(&paths).unwrap();

        let error = delete_trash_items_sync(&paths, items).unwrap_err();
        let message = format!("{error:?}");

        assert!(!safe_path.exists(), "safe trash items should still be deleted");
        assert!(blocked_path.exists(), "blocked trash item must remain retryable");
        assert!(message.contains("deleted 1 item(s)"), "{message}");
        assert!(message.contains("1 item(s) are blocked"), "{message}");
        fs::remove_dir(&blocked).unwrap();
    }

    #[test]
    fn tracked_cleanup_failure_keeps_empty_session_available_for_retry() {
        let root = tempfile::tempdir().unwrap();
        let paths = test_paths(root.path());
        let session_id = "sess-empty-tracked-retry";
        ensure_session(&paths, session_id, "Empty").unwrap();
        let live_path = session_path(&paths, session_id).unwrap();
        let blocked = block_tracked_composition_cleanup(&paths, session_id);

        assert!(discard_empty_session_core(&paths, session_id).is_err());
        assert!(
            live_path.is_file(),
            "tracked metadata cleanup failure must not unlink the only retry source"
        );

        fs::remove_dir(&blocked).unwrap();
        assert!(discard_empty_session_core(&paths, session_id).unwrap());
        assert!(!live_path.exists());
    }

    #[test]
    fn final_trash_unlink_failure_restores_tracked_composition_and_keeps_restore_valid() {
        let root = tempfile::tempdir().unwrap();
        let paths = test_paths(root.path());
        let session_id = "sess-tracked-unlink-rollback";
        let trash_id = "sess-tracked-unlink-rollback.json";
        let trash_path = write_trash_file(&paths, trash_id, session_id);
        let composition_path = write_tracked_composition(&paths, session_id);
        let composition_before: serde_json::Value =
            serde_json::from_slice(&fs::read(&composition_path).unwrap()).unwrap();

        crate::tracked_folders::fail_session_source_unlink_for_test(session_id, true);
        let result = delete_trashed_session_file_sync(&paths, &trash_path, session_id);
        crate::tracked_folders::fail_session_source_unlink_for_test(session_id, false);

        assert!(result.is_err());
        assert!(trash_path.is_file(), "failed final unlink must retain the trash source");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(&composition_path).unwrap())
                .unwrap(),
            composition_before,
            "failed final unlink must roll tracked composition back before returning"
        );
        assert!(
            !paths
                .config
                .join("tracked-folder-delete-intents")
                .join(format!("{session_id}.json"))
                .exists(),
            "successful rollback should clear its durable delete intent"
        );

        let restored = restore_trashed_session_sync(&paths, trash_id).unwrap();
        assert!(restored.restored);
        assert_eq!(restored.session_id, session_id);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(&composition_path).unwrap())
                .unwrap(),
            composition_before
        );
    }

    #[test]
    fn final_empty_session_unlink_failure_preserves_tracked_composition_for_retry() {
        let root = tempfile::tempdir().unwrap();
        let paths = test_paths(root.path());
        let session_id = "sess-empty-unlink-rollback";
        ensure_session(&paths, session_id, "Empty").unwrap();
        let live_path = session_path(&paths, session_id).unwrap();
        let composition_path = write_tracked_composition(&paths, session_id);
        let composition_before: serde_json::Value =
            serde_json::from_slice(&fs::read(&composition_path).unwrap()).unwrap();

        crate::tracked_folders::fail_session_source_unlink_for_test(session_id, true);
        let result = discard_empty_session_core(&paths, session_id);
        crate::tracked_folders::fail_session_source_unlink_for_test(session_id, false);

        assert!(result.is_err());
        assert!(live_path.is_file());
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(&composition_path).unwrap())
                .unwrap(),
            composition_before
        );

        assert!(discard_empty_session_core(&paths, session_id).unwrap());
        assert!(!live_path.exists());
        assert!(!composition_path.exists());
    }

    #[test]
    fn invalid_session_id_keeps_unbound_images_and_trash_available() {
        let root = tempfile::tempdir().unwrap();
        let paths = test_paths(root.path());
        let trash_path = write_trash_file(&paths, "sess-1-invalid.json", "sess-1");
        let unbound_asset = write_attachment(&paths, "unbound", "asset-1", b"unbound");

        assert!(delete_trashed_session_file_sync(&paths, &trash_path, "../escape").is_err());
        assert!(trash_path.is_file());
        assert_eq!(fs::read(unbound_asset).unwrap(), b"unbound");
    }
}

#[cfg(test)]
mod agent_run_session_tests {
    use super::*;

    fn test_paths(label: &str) -> (PathBuf, CodeDwellerPaths) {
        let root = std::env::temp_dir().join(format!(
            "code-dweller-agent-runs-{label}-{}",
            unique_stamp()
        ));
        let paths = CodeDwellerPaths::from_roots(
            root.join("data"),
            "agent-run-session-test".to_string(),
            root.join("source"),
        );
        paths.ensure_directories().unwrap();
        (root, paths)
    }

    fn shared_discard_run_fixture(
        root: &Path,
        paths: &CodeDwellerPaths,
        label: &str,
    ) -> (String, String) {
        let project = root.join(format!("workspace-{label}"));
        fs::create_dir_all(&project).unwrap();
        let registered = ensure_project_registered(paths, &project.to_string_lossy())
            .unwrap()
            .workspace_root;
        let parent = format!("sess-{label}-parent");
        ensure_session(paths, &parent, "Parent").unwrap();
        set_session_workspace_root_raw(paths, &parent, Some(registered.clone())).unwrap();
        crate::workspace_assignment::update_session_workspace_policy(paths, &parent, 1, false, false)
            .unwrap();
        let binding = crate::workspace_assignment::bind_session_for_project_operation(
            paths,
            &parent,
            None,
            crate::workspace_assignment::ProjectOperation::Delegation,
        )
        .unwrap()
        .unwrap();
        let target = crate::worker_workspace::resolve_run_target_binding(&registered, None).unwrap();
        let lease = RunCapabilityLease {
            schema_version: RUN_CAPABILITY_LEASE_SCHEMA_VERSION,
            revision: 1,
            requested_profile: "execute".to_string(),
            requested_requirements: vec!["process_execution".to_string()],
            spawn_tool_ceiling: vec!["run_command".to_string()],
            authority_summary: vec!["project_read".to_string()],
            workspace_requirement: RunWorkspaceRequirement::SharedProjectReadWrite,
            matrix_fingerprint: format!("matrix-{label}"),
            manifest_fingerprint_at_revision: format!("manifest-{label}"),
            pending_artifact_ref: String::new(),
            created_at: crate::worker_workspace::now_stamp_public(),
        };
        let run_id = create_run_session_with_authority(
            paths,
            &parent,
            "CODING",
            label,
            Some(RunCreationAuthority {
                target: target.clone(),
                lease: lease.clone(),
            }),
        )
        .unwrap()
        .session_id()
        .to_string();
        crate::workspace_assignment::record_delegation_assignment(
            paths,
            &run_id,
            &binding,
            crate::workspace_assignment::DelegationIsolationRequest::Omitted,
            &target,
            RunWorkspaceRequirement::SharedProjectReadWrite,
            lease.revision,
        )
        .unwrap();
        (parent, run_id)
    }

    #[test]
    fn explicit_discard_publication_uses_authoritative_command_effect_policy() {
        let (root, paths) = test_paths("command-effect-discard");
        for (label, class, expected) in [
            (
                "bounded-command",
                crate::run_evidence::CommandEffectClass::BoundedCleanupContained,
                crate::worker_results::WorkerResultFalloutDisposition::None,
            ),
            (
                "unknown-command",
                crate::run_evidence::CommandEffectClass::UnknownOrConsequential,
                crate::worker_results::WorkerResultFalloutDisposition::Unresolved,
            ),
        ] {
            let (parent, run_id) = shared_discard_run_fixture(&root, &paths, label);
            let event = crate::execution_stream::ExecutionEvent {
                event_type: crate::execution_stream::ExecutionEventType::ToolExecuted,
                payload: json!({
                    "toolCallId": format!("{label}-call"),
                    "toolName": "run_command",
                    "sessionId": run_id,
                    "requestId": format!("{label}-request"),
                    "status": "success",
                    "ok": true,
                    "commandEffectPolicy": crate::run_evidence::CommandEffectPolicy::new(
                        class,
                        crate::run_evidence::CommandEffectLifetime::Foreground
                    )
                }),
            };
            crate::execution_stream::append_daily_log_line(
                &paths,
                &serde_json::to_value(event).unwrap(),
            )
            .unwrap();
            let run = read_agent_run(&paths, &run_id).unwrap().unwrap();
            let revision = publish_worker_result_for_explicit_discard(
                &paths,
                &run_id,
                &parent,
                &run,
            )
            .unwrap()
            .expect("modern explicit discard publishes a Worker Result");
            let result = crate::worker_results::WorkerResultStore::load(
                &paths,
                &run_id,
                revision,
            )
            .unwrap();
            assert_eq!(result.fallout_disposition, expected, "{label}");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ordinary_listing_stays_clean_while_roster_reopens_all_subagents() {
        let (root, paths) = test_paths("isolation");
        ensure_session(&paths, "sess-parent-1", "Parent").unwrap();
        for index in 0..6 {
            create_legacy_run_session_fixture(
                &paths,
                "sess-parent-1",
                "CODING",
                &format!("Objective {index}"),
            )
            .unwrap();
        }

        let ordinary = list_session_metadata(&paths).unwrap();
        assert_eq!(ordinary.len(), 1);
        assert_eq!(ordinary[0].session_id, "sess-parent-1");
        assert_eq!(ordinary_session_files(&paths).unwrap().len(), 1);
        let runs = agent_runs_for_parent(&paths, "sess-parent-1").unwrap();
        assert_eq!(runs.len(), 6);
        let mut labels = runs
            .iter()
            .map(|(_, run)| run.display_name.as_str())
            .collect::<Vec<_>>();
        labels.sort_unstable();
        assert_eq!(
            labels,
            vec!["CODING 1", "CODING 2", "CODING 3", "CODING 4", "CODING 5", "CODING 6"]
        );

        // Re-reading from disk models restart/reload: the parent association is
        // not supplied by a process-local roster.
        let reopened = list_all_session_metadata(&paths).unwrap();
        assert_eq!(
            reopened
                .iter()
                .filter(|session| session.run.as_ref().is_some_and(|run| run.run.parent_session_id == "sess-parent-1"))
                .count(),
            6
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn parent_scoped_roster_matches_full_catalog_and_observes_live_status_writes() {
        let (root, paths) = test_paths("parent-scoped-roster");
        let parent = "sess-roster-parent";
        ensure_session(&paths, parent, "Main").unwrap();
        ensure_session(&paths, "sess-unrelated-parent", "Other Main").unwrap();
        let mut run_ids = Vec::new();
        for n in 0..4 {
            let run = create_legacy_run_session_fixture(
                &paths, parent, "CODING", &format!("Inspect {n}"),
            ).unwrap();
            run_ids.push(run.session_id().to_string());
        }
        for n in 0..5 {
            create_legacy_run_session_fixture(
                &paths, "sess-unrelated-parent", "RESEARCH", &format!("Unrelated {n}"),
            ).unwrap();
        }

        let mut expected = list_all_session_metadata(&paths).unwrap()
            .into_iter()
            .filter(|session| session.run.as_ref().is_some_and(|run| {
                run.run.parent_session_id == parent
            }))
            .collect::<Vec<_>>();
        expected.sort_by_key(|session| session.run.as_ref().unwrap().run.status.is_terminal());
        let mut actual = parent_run_metadata(&paths, parent).unwrap();
        actual.sort_by_key(|session| session.run.as_ref().unwrap().run.status.is_terminal());
        assert_eq!(serde_json::to_value(&actual).unwrap(), serde_json::to_value(&expected).unwrap());

        // A warm roster refresh must still observe new durable worker state,
        // not rely on stale metadata copied into the parent index.
        set_run_status(&paths, &run_ids[0], RunStatus::Stopped).unwrap();
        let refreshed = parent_run_metadata(&paths, parent).unwrap();
        let stopped = refreshed.iter().find(|row| row.session_id == run_ids[0]).unwrap();
        assert_eq!(stopped.run.as_ref().unwrap().run.status, RunStatus::Stopped);

        // The run index is an acceleration hint only. New delegated workers
        // written through the normal API must immediately appear.
        let additional = create_legacy_run_session_fixture(
            &paths, parent, "CODING", "Added after warm roster",
        ).unwrap();
        assert!(parent_run_metadata(&paths, parent).unwrap().iter()
            .any(|row| row.session_id == additional.session_id()));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn warm_roster_does_not_scan_or_decode_unrelated_session_files() {
        let (root, paths) = test_paths("warm-roster-scope");
        let parent = "sess-roster-scope-parent";
        ensure_session(&paths, parent, "Main").unwrap();
        let child = create_legacy_run_session_fixture(
            &paths, parent, "CODING", "Inspect",
        ).unwrap();
        // The first read seeds a complete durable parent index.
        assert_eq!(parent_run_metadata(&paths, parent).unwrap().len(), 1);
        let unrelated = "sess-corrupt-unrelated";
        ensure_session(&paths, unrelated, "Other").unwrap();
        fs::write(session_path(&paths, unrelated).unwrap(), b"not json").unwrap();
        assert!(list_all_session_metadata(&paths).is_err());
        let roster = parent_run_metadata(&paths, parent).unwrap();
        assert_eq!(roster.len(), 1);
        assert_eq!(roster[0].session_id, child.session_id());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn partial_boot_index_never_hides_older_children_from_parent_roster() {
        let (root, paths) = test_paths("partial-parent-index");
        let parent = "sess-partial-index-parent";
        ensure_session(&paths, parent, "Main").unwrap();
        let recent = create_legacy_run_session_fixture(&paths, parent, "CODING", "Recent").unwrap();
        let older = create_legacy_run_session_fixture(&paths, parent, "CODING", "Older").unwrap();
        seed_run_parent_index(&paths, &[ScannedSession {
            session_id: recent.session_id().to_string(),
            run: recent.run.clone(),
            has_unread: false,
            read_error: None,
        }], false);
        let roster = parent_run_metadata(&paths, parent).unwrap();
        assert_eq!(roster.len(), 2);
        assert!(roster.iter().any(|session| session.session_id == recent.session_id()));
        assert!(roster.iter().any(|session| session.session_id == older.session_id()));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn soft_deleted_parent_keeps_terminal_run_history_recoverable_on_restore() {
        let (root, paths) = test_paths("parent-trash-restore");
        ensure_session(&paths, "sess-parent-trash", "Parent").unwrap();
        let run = create_legacy_run_session_fixture(&paths, "sess-parent-trash", "CODING", "Objective").unwrap();
        let run_id = run.session_id().to_string();
        set_run_status(&paths, &run_id, RunStatus::Stopped).unwrap();

        let parent_path = session_path(&paths, "sess-parent-trash").unwrap();
        let trashed = move_session_to_trash(&paths, &parent_path, "sess-parent-trash").unwrap();
        assert!(!parent_path.exists());
        assert!(session_path(&paths, &run_id).unwrap().is_file());

        let trash_id = trashed.file_name().unwrap().to_string_lossy().to_string();
        restore_trashed_session_sync(&paths, &trash_id).unwrap();

        assert!(parent_path.is_file());
        let restored_runs = agent_runs_for_parent(&paths, "sess-parent-trash").unwrap();
        assert_eq!(restored_runs.len(), 1);
        assert_eq!(restored_runs[0].0, run_id);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn f6_soft_delete_restore_preserves_shared_assignment_result_and_fallout() {
        let (root, paths) = test_paths("f6-shared-trash-restore");
        let project = root.join("workspace");
        fs::create_dir_all(&project).unwrap();
        let registered = ensure_project_registered(&paths, &project.to_string_lossy())
            .unwrap()
            .workspace_root;
        let parent = "sess-f6-shared-trash-parent";
        ensure_session(&paths, parent, "Parent").unwrap();
        set_session_workspace_root_raw(&paths, parent, Some(registered.clone())).unwrap();
        crate::workspace_assignment::update_session_workspace_policy(
            &paths,
            parent,
            1,
            false,
            false,
        )
        .unwrap();
        let binding = crate::workspace_assignment::bind_session_for_project_operation(
            &paths,
            parent,
            None,
            crate::workspace_assignment::ProjectOperation::Delegation,
        )
        .unwrap()
        .unwrap();
        let target = crate::worker_workspace::resolve_run_target_binding(&registered, None).unwrap();
        let lease = RunCapabilityLease {
            schema_version: RUN_CAPABILITY_LEASE_SCHEMA_VERSION,
            revision: 1,
            requested_profile: "edit".to_string(),
            requested_requirements: Vec::new(),
            spawn_tool_ceiling: vec!["write_file".to_string()],
            authority_summary: vec!["project_read".to_string(), "project_write".to_string()],
            workspace_requirement: RunWorkspaceRequirement::SharedProjectReadWrite,
            matrix_fingerprint: "f6-shared-trash-restore".to_string(),
            manifest_fingerprint_at_revision: "f6-shared-trash-restore".to_string(),
            pending_artifact_ref: String::new(),
            created_at: crate::worker_workspace::now_stamp_public(),
        };
        let run_id = create_run_session_with_authority(
            &paths,
            parent,
            "CODING",
            "shared trash restore",
            Some(RunCreationAuthority {
                target: target.clone(),
                lease: lease.clone(),
            }),
        )
        .unwrap()
        .session_id()
        .to_string();
        crate::workspace_assignment::record_delegation_assignment(
            &paths,
            &run_id,
            &binding,
            crate::workspace_assignment::DelegationIsolationRequest::Omitted,
            &target,
            RunWorkspaceRequirement::SharedProjectReadWrite,
            lease.revision,
        )
        .unwrap();
        set_run_status(&paths, &run_id, RunStatus::Stopped).unwrap();

        let source_context = crate::workspace_assignment::result_source_context(&paths, &run_id)
            .unwrap();
        assert_eq!(
            source_context.source_disposition,
            crate::worker_results::WorkerResultSourceDisposition::AlreadyInEffectiveWorkspace
        );
        crate::worker_results::WorkerResultStore::publish(
            &paths,
            &run_id,
            1,
            crate::worker_results::WorkerResultDraft {
                capability_lease_revision: lease.revision,
                target: crate::worker_results::WorkerResultTargetIdentity {
                    effective_workspace_root: target.effective_workspace_root.clone(),
                    repository_root: target.repository_root.clone(),
                    selected_relative_scope: target.selected_relative_scope.clone(),
                    project_id: target.project_id.clone(),
                    integration_target:
                        crate::workspace_assignment::integration_target_for_result_publication(
                            &paths,
                            &run_id,
                        )
                        .unwrap(),
                },
                source_disposition: source_context.source_disposition,
                observed_source_revision: Some(source_context.observed_source_revision.clone()),
                git_source_delta: None,
                evidence_references: vec!["request:f6-shared-trash-restore".to_string()],
                fallout_disposition:
                    crate::worker_results::WorkerResultFalloutDisposition::Unresolved,
            },
            &[],
        )
        .unwrap();
        let assignment_before =
            crate::workspace_assignment::resolve_execution_assignment(&paths, &run_id).unwrap();
        let durable_before = crate::workspace_assignment::decode_assignment(
            &read_session_workspace_state(&paths, &run_id)
                .unwrap()
                .expect("shared run session state exists before trash"),
        )
        .unwrap()
        .expect("shared run has a durable assignment before trash");
        let result_before = crate::worker_results::WorkerResultStore::load(&paths, &run_id, 1)
            .unwrap();
        let disposition_before =
            crate::worker_results::WorkerResultStore::load_disposition(&paths, &run_id, 1)
                .unwrap();

        let parent_path = session_path(&paths, parent).unwrap();
        let trashed = move_session_to_trash(&paths, &parent_path, parent).unwrap();
        assert!(!parent_path.exists());
        assert!(session_path(&paths, &run_id).unwrap().is_file());
        let trash_id = trashed.file_name().unwrap().to_string_lossy().to_string();
        restore_trashed_session_sync(&paths, &trash_id).unwrap();

        let assignment_after =
            crate::workspace_assignment::resolve_execution_assignment(&paths, &run_id).unwrap();
        let durable_after = crate::workspace_assignment::decode_assignment(
            &read_session_workspace_state(&paths, &run_id)
                .unwrap()
                .expect("shared run session state exists after restore"),
        )
        .unwrap()
        .expect("shared run has a durable assignment after restore");
        let result_after = crate::worker_results::WorkerResultStore::load(&paths, &run_id, 1)
            .unwrap();
        let disposition_after =
            crate::worker_results::WorkerResultStore::load_disposition(&paths, &run_id, 1)
                .unwrap();
        assert_eq!(assignment_after.workspace, assignment_before.workspace);
        assert_eq!(assignment_after.placement, assignment_before.placement);
        assert_eq!(durable_after.workspace, durable_before.workspace);
        assert_eq!(durable_after.placement, durable_before.placement);
        assert_eq!(
            durable_after.membership_attached,
            durable_before.membership_attached
        );
        assert_eq!(result_after, result_before);
        assert_eq!(disposition_after, disposition_before);
        assert_eq!(
            disposition_after.fallout,
            crate::worker_results::WorkerResultFalloutDisposition::Unresolved
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn permanent_parent_deletion_purges_its_terminal_run_record() {
        let (root, paths) = test_paths("parent-permanent-delete");
        ensure_session(&paths, "sess-parent-permanent", "Parent").unwrap();
        let run = create_legacy_run_session_fixture(&paths, "sess-parent-permanent", "CODING", "Objective").unwrap();
        let run_id = run.session_id().to_string();
        let pending = crate::worker_results::PendingArtifactStore::create(&paths, &run_id).unwrap();
        let staged = pending.resolve_cave_relative("old-report.txt").unwrap();
        fs::write(staged.pending_path(), b"old result").unwrap();
        crate::run_evidence::initialize_run_command_effect_state(&paths, &run_id).unwrap();
        set_run_status(&paths, &run_id, RunStatus::Stopped).unwrap();
        let parent_path = session_path(&paths, "sess-parent-permanent").unwrap();
        move_session_to_trash(&paths, &parent_path, "sess-parent-permanent").unwrap();

        permanently_delete_delegated_run_family(&paths, "sess-parent-permanent").unwrap();

        assert!(!session_path(&paths, &run_id).unwrap().exists());
        assert!(!pending.pending_root().exists());
        assert!(!paths.data_root.join("worker-results").join(".history").join(&run_id).exists());
        assert!(
            crate::run_evidence::cached_run_command_effects(&paths, &run_id)
                .unwrap()
                .is_none()
        );
        assert!(agent_runs_for_parent(&paths, "sess-parent-permanent").unwrap().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn permanent_run_deletion_recovery_keeps_live_records_and_finishes_interrupted_cleanup() {
        let (root, paths) = test_paths("run-deletion-recovery");
        let parent = "sess-parent-deletion-recovery";
        ensure_session(&paths, parent, "Parent").unwrap();
        let run = create_legacy_run_session_fixture(&paths, parent, "CODING", "Objective").unwrap();
        let run_id = run.session_id().to_string();
        set_run_status(&paths, &run_id, RunStatus::Stopped).unwrap();
        let pending = crate::worker_results::PendingArtifactStore::create(&paths, &run_id).unwrap();
        let output = pending.resolve_cave_relative("report.txt").unwrap();
        fs::write(output.pending_path(), b"recoverable evidence").unwrap();
        let tombstone_root = crate::worker_results::run_deletion_tombstone_directory(&paths, true).unwrap().unwrap();
        let tombstone = tombstone_root.join(format!("{run_id}.json"));
        let source = session_path(&paths, &run_id).unwrap();
        let original = fs::read(&source).unwrap();
        fs::copy(&source, &tombstone).unwrap();
        assert!(recover_delegated_run_deletions(&paths, Some(parent)).is_err());
        assert_eq!(fs::read(&source).unwrap(), original);
        assert_eq!(fs::read(output.pending_path()).unwrap(), b"recoverable evidence");
        fs::remove_file(&tombstone).unwrap();
        // The verified permanent-delete rename completed, but the process
        // stopped before any result storage could be removed.
        fs::rename(&source, &tombstone).unwrap();
        recover_delegated_run_deletions(&paths, Some("sess-unrelated-parent")).unwrap();
        assert!(tombstone.exists());
        assert!(output.pending_path().exists());
        recover_delegated_run_deletions_after_restart(&paths);
        assert!(!source.exists());
        assert!(!tombstone.exists());
        assert!(!pending.pending_root().exists());
        assert!(!paths.data_root.join("worker-results").join(".history").join(&run_id).exists());
        recover_delegated_run_deletions(&paths, Some(parent)).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn permanent_parent_deletion_recovers_modern_run_with_missing_assignment_when_no_source_remains() {
        let (root, paths) = test_paths("parent-permanent-delete-missing-assignment");
        let project = root.join("workspace");
        fs::create_dir_all(&project).unwrap();
        let parent = "sess-parent-missing-assignment";
        ensure_session(&paths, parent, "Parent").unwrap();
        let target =
            crate::worker_workspace::resolve_run_target_binding(&project.to_string_lossy(), None)
                .unwrap();
        let lease = RunCapabilityLease {
            schema_version: RUN_CAPABILITY_LEASE_SCHEMA_VERSION,
            revision: 1,
            requested_profile: "execute".to_string(),
            requested_requirements: vec!["command_execute".to_string()],
            spawn_tool_ceiling: vec!["run_command".to_string()],
            authority_summary: vec!["command_execute".to_string()],
            workspace_requirement: RunWorkspaceRequirement::SharedProjectReadOnly,
            matrix_fingerprint: "missing-assignment".to_string(),
            manifest_fingerprint_at_revision: "missing-assignment".to_string(),
            pending_artifact_ref: String::new(),
            created_at: crate::worker_workspace::now_stamp_public(),
        };
        let run_id = create_run_session_with_authority(
            &paths,
            parent,
            "CODING",
            "missing assignment cleanup",
            Some(RunCreationAuthority {
                target,
                lease,
            }),
        )
        .unwrap()
        .session_id()
        .to_string();
        set_run_status(&paths, &run_id, RunStatus::Stopped).unwrap();
        assert!(
            paths
                .data_root
                .join("worker-results")
                .join(".history")
                .join(&run_id)
                .is_dir(),
            "modern run fixture should own pending result storage"
        );
        let state = read_session_workspace_state(&paths, &run_id)
            .unwrap()
            .expect("run state");
        assert!(
            crate::workspace_assignment::decode_assignment(&state)
                .unwrap()
                .is_none(),
            "fixture intentionally models a missing modern assignment"
        );

        permanently_delete_delegated_run_family(&paths, parent).unwrap();

        assert!(!session_path(&paths, &run_id).unwrap().exists());
        assert!(
            !paths
                .data_root
                .join("worker-results")
                .join(".history")
                .join(&run_id)
                .exists(),
            "recovery purge removes backend-owned pending/result storage"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn f6_permanent_family_cleanup_of_shared_run_preserves_external_source_and_main_assignment() {
        let (root, paths) = test_paths("f6-shared-family-cleanup");
        let project = root.join("workspace");
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join("keep-shared.txt"), b"already in R\n").unwrap();
        let registered = ensure_project_registered(&paths, &project.to_string_lossy())
            .unwrap()
            .workspace_root;
        let parent = "sess-f6-shared-family-parent";
        ensure_session(&paths, parent, "Parent").unwrap();
        set_session_workspace_root_raw(&paths, parent, Some(registered.clone())).unwrap();
        crate::workspace_assignment::update_session_workspace_policy(
            &paths,
            parent,
            1,
            false,
            false,
        )
        .unwrap();
        let binding = crate::workspace_assignment::bind_session_for_project_operation(
            &paths,
            parent,
            None,
            crate::workspace_assignment::ProjectOperation::Delegation,
        )
        .unwrap()
        .unwrap();
        let target = crate::worker_workspace::resolve_run_target_binding(&registered, None).unwrap();
        let lease = RunCapabilityLease {
            schema_version: RUN_CAPABILITY_LEASE_SCHEMA_VERSION,
            revision: 1,
            requested_profile: "edit".to_string(),
            requested_requirements: Vec::new(),
            spawn_tool_ceiling: vec!["write_file".to_string()],
            authority_summary: vec!["project_read".to_string(), "project_write".to_string()],
            workspace_requirement: RunWorkspaceRequirement::SharedProjectReadWrite,
            matrix_fingerprint: "f6-shared-family-cleanup".to_string(),
            manifest_fingerprint_at_revision: "f6-shared-family-cleanup".to_string(),
            pending_artifact_ref: String::new(),
            created_at: crate::worker_workspace::now_stamp_public(),
        };
        let run_id = create_run_session_with_authority(
            &paths,
            parent,
            "CODING",
            "shared cleanup",
            Some(RunCreationAuthority {
                target: target.clone(),
                lease: lease.clone(),
            }),
        )
        .unwrap()
        .session_id()
        .to_string();
        crate::workspace_assignment::record_delegation_assignment(
            &paths,
            &run_id,
            &binding,
            crate::workspace_assignment::DelegationIsolationRequest::Omitted,
            &target,
            RunWorkspaceRequirement::SharedProjectReadWrite,
            lease.revision,
        )
        .unwrap();
        set_run_status(&paths, &run_id, RunStatus::Stopped).unwrap();

        let main_before = crate::workspace_assignment::resolve_execution_assignment(&paths, parent)
            .unwrap();
        let shared_before =
            crate::workspace_assignment::resolve_execution_assignment(&paths, &run_id).unwrap();
        assert_eq!(main_before.workspace, shared_before.workspace);
        assert_eq!(
            shared_before.placement,
            crate::workspace_assignment::WorkspacePlacement::SharedParent
        );
        assert!(crate::worker_workspace::load_meta(&paths, &run_id).unwrap().is_none());

        permanently_delete_delegated_run_family(&paths, parent).unwrap();

        assert!(!session_path(&paths, &run_id).unwrap().exists());
        assert!(session_path(&paths, parent).unwrap().is_file());
        assert!(!paths.data_root.join("worker-results").join(".history").join(&run_id).exists());
        assert_eq!(
            fs::read(project.join("keep-shared.txt")).unwrap(),
            b"already in R\n",
            "deleting the shared run record must never delete or roll back external R"
        );
        let main_after = crate::workspace_assignment::resolve_execution_assignment(&paths, parent)
            .unwrap();
        assert_eq!(main_after.workspace, main_before.workspace);
        assert_eq!(main_after.effective_root, main_before.effective_root);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn permanent_shared_run_purge_survives_already_missing_workspace_record() {
        let (root, paths) = test_paths("shared-missing-workspace-record");
        let (parent, run_id) =
            shared_discard_run_fixture(&root, &paths, "shared-missing-workspace-record");
        set_run_status(&paths, &run_id, RunStatus::Stopped).unwrap();

        let project = root.join("workspace-shared-missing-workspace-record");
        let sentinel = project.join("keep-source.txt");
        fs::write(&sentinel, b"external source stays\n").unwrap();

        let state = read_session_workspace_state(&paths, &run_id)
            .unwrap()
            .expect("shared run session state");
        let assignment = crate::workspace_assignment::decode_assignment(&state)
            .unwrap()
            .expect("shared run assignment");
        assert_eq!(
            assignment.placement,
            crate::workspace_assignment::WorkspacePlacement::SharedParent
        );
        assert!(crate::worker_workspace::load_meta(&paths, &run_id)
            .unwrap()
            .is_none());
        let workspace_record = paths
            .data_root
            .join("workspace-records")
            .join(format!("{}.json", assignment.workspace.workspace_id));
        fs::remove_file(&workspace_record).unwrap();
        assert!(crate::workspace_assignment::load_workspace_record(
            &paths,
            &assignment.workspace.workspace_id,
        )
        .unwrap()
        .is_none());

        permanently_delete_delegated_run_family(&paths, &parent).unwrap();

        assert!(!session_path(&paths, &run_id).unwrap().exists());
        assert_eq!(
            fs::read(&sentinel).unwrap(),
            b"external source stays\n",
            "final trash purge must never delete SharedParent source"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn permanent_private_run_purge_uses_physical_truth_when_workspace_record_is_missing() {
        let (root, paths) = test_paths("private-missing-workspace-record");
        let project = root.join("workspace");
        fs::create_dir_all(&project).unwrap();
        let sentinel = project.join("keep-source.txt");
        fs::write(&sentinel, b"parent source stays\n").unwrap();
        let registered = ensure_project_registered(&paths, &project.to_string_lossy())
            .unwrap()
            .workspace_root;
        let parent = "sess-private-missing-workspace-parent";
        ensure_session(&paths, parent, "Parent").unwrap();
        set_session_workspace_root_raw(&paths, parent, Some(registered.clone())).unwrap();
        crate::workspace_assignment::update_session_workspace_policy(
            &paths,
            parent,
            1,
            false,
            false,
        )
        .unwrap();
        let binding = crate::workspace_assignment::bind_session_for_project_operation(
            &paths,
            parent,
            None,
            crate::workspace_assignment::ProjectOperation::Delegation,
        )
        .unwrap()
        .unwrap();
        let target =
            crate::worker_workspace::resolve_run_target_binding(&registered, None).unwrap();
        let lease = RunCapabilityLease {
            schema_version: RUN_CAPABILITY_LEASE_SCHEMA_VERSION,
            revision: 1,
            requested_profile: "edit".to_string(),
            requested_requirements: vec!["project_write".to_string()],
            spawn_tool_ceiling: vec!["write_file".to_string()],
            authority_summary: vec!["project_write".to_string()],
            workspace_requirement: RunWorkspaceRequirement::Isolated,
            matrix_fingerprint: "private-missing-record".to_string(),
            manifest_fingerprint_at_revision: "private-missing-record".to_string(),
            pending_artifact_ref: String::new(),
            created_at: crate::worker_workspace::now_stamp_public(),
        };
        let run_id = create_run_session_with_authority(
            &paths,
            parent,
            "CODING",
            "private stale cleanup",
            Some(RunCreationAuthority {
                target: target.clone(),
                lease: lease.clone(),
            }),
        )
        .unwrap()
        .session_id()
        .to_string();

        let metadata_dir = paths.data_root.join("worker-workspaces").join(&run_id);
        fs::create_dir_all(&metadata_dir).unwrap();
        let checkout = paths
            .data_root
            .join("worker-roots")
            .join("p-fixture")
            .join(&run_id)
            .join("checkout");
        let meta = crate::worker_workspace::WorkerWorkspaceMeta {
            schema: 2,
            run_session_id: run_id.clone(),
            parent_session_id: parent.to_string(),
            soul_id: "CODING".to_string(),
            display_name: "CODING 1".to_string(),
            objective: "private stale cleanup".to_string(),
            repo_root: root.join("missing-repo").to_string_lossy().to_string(),
            workspace_root: registered.clone(),
            workspace_relative: String::new(),
            parent_head_sha: None,
            parent_branch: None,
            parent_unborn: false,
            baseline_commit: "fixture-baseline".to_string(),
            worker_ref: crate::worker_workspace::head_ref(&run_id),
            baseline_ref: crate::worker_workspace::baseline_ref(&run_id),
            worktree_path: checkout.to_string_lossy().to_string(),
            state: crate::worker_workspace::WorkspaceState::Stopped,
            conflict: None,
            integrated_commit: None,
            integration: None,
            cleanup: None,
            damaged_discard_workspace_id: None,
            project_id: target.project_id.clone(),
            placement: None,
            environment: None,
            created_at: crate::worker_workspace::now_stamp_public(),
            updated_at: crate::worker_workspace::now_stamp_public(),
        };
        fs::write(
            metadata_dir.join("workspace.json"),
            serde_json::to_vec_pretty(&meta).unwrap(),
        )
        .unwrap();
        let assignment = crate::workspace_assignment::record_delegation_assignment(
            &paths,
            &run_id,
            &binding,
            crate::workspace_assignment::DelegationIsolationRequest::Omitted,
            &target,
            RunWorkspaceRequirement::Isolated,
            lease.revision,
        )
        .unwrap();
        set_run_status(&paths, &run_id, RunStatus::Stopped).unwrap();

        let workspace_record = paths
            .data_root
            .join("workspace-records")
            .join(format!("{}.json", assignment.workspace.workspace_id));
        fs::remove_file(&workspace_record).unwrap();
        let orphan_dir = paths
            .data_root
            .join("worker-workspaces")
            .join(format!("orphan-{run_id}-fixture"));
        fs::rename(&metadata_dir, &orphan_dir).unwrap();
        assert!(!checkout.exists(), "fixture has no private source left to preserve");

        permanently_delete_delegated_run_family(&paths, parent).unwrap();

        assert!(!session_path(&paths, &run_id).unwrap().exists());
        assert!(!orphan_dir.exists(), "stale backend workspace metadata is purged");
        assert!(
            !paths
                .data_root
                .join("worker-results")
                .join(".history")
                .join(&run_id)
                .exists(),
            "stale pending/result storage is purged"
        );
        assert_eq!(fs::read(&sentinel).unwrap(), b"parent source stays\n");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn subagent_ordinals_are_per_soul_and_never_reused() {
        let (root, paths) = test_paths("subagent-ordinals");
        ensure_session(&paths, "sess-parent-1", "Parent").unwrap();

        let research_1 = create_legacy_run_session_fixture(&paths, "sess-parent-1", "RESEARCH", "First").unwrap();
        let coding_1 = create_legacy_run_session_fixture(&paths, "sess-parent-1", "CODING", "Second").unwrap();
        let research_2 = create_legacy_run_session_fixture(&paths, "sess-parent-1", "RESEARCH", "Third").unwrap();
        set_run_status(
            &paths,
            research_1.session_id(),
            RunStatus::Completed,
        )
        .unwrap();
        let research_3 = create_legacy_run_session_fixture(&paths, "sess-parent-1", "RESEARCH", "Fourth").unwrap();

        assert_eq!(research_1.run.as_ref().unwrap().display_name, "RESEARCH 1");
        assert_eq!(coding_1.run.as_ref().unwrap().display_name, "CODING 1");
        assert_eq!(research_2.run.as_ref().unwrap().display_name, "RESEARCH 2");
        assert_eq!(research_3.run.as_ref().unwrap().display_name, "RESEARCH 3");

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn legacy_subagent_names_migrate_to_durable_soul_ordinals() {
        let (root, paths) = test_paths("legacy-subagent-identity");
        ensure_session(&paths, "sess-parent-1", "Parent").unwrap();
        let legacy = create_legacy_run_session_fixture(&paths, "sess-parent-1", "RESEARCH", "First").unwrap();
        let legacy_id = legacy.session_id().to_string();

        let parent_path = session_path(&paths, "sess-parent-1").unwrap();
        let mut parent = read_session_file(&parent_path).unwrap();
        parent.subagent_ordinals.clear();
        write_session_atomic(&paths, &mut parent).unwrap();
        let legacy_path = session_path(&paths, &legacy_id).unwrap();
        let mut legacy = read_session_file(&legacy_path).unwrap();
        let run = legacy.run.as_mut().unwrap();
        run.ordinal = 0;
        run.display_name = "Alice".to_string();
        legacy.title = "Alice".to_string();
        write_session_atomic(&paths, &mut legacy).unwrap();

        migrate_subagent_identities(&paths, "sess-parent-1").unwrap();
        let migrated = read_session_file(&legacy_path).unwrap();
        let migrated_run = migrated.run.unwrap();
        assert_eq!(migrated_run.ordinal, 1);
        assert_eq!(migrated_run.display_name, "RESEARCH 1");
        assert_eq!(migrated.title, "RESEARCH 1");
        let next = create_legacy_run_session_fixture(&paths, "sess-parent-1", "RESEARCH", "Second").unwrap();
        assert_eq!(next.run.unwrap().display_name, "RESEARCH 2");

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn subagent_attachment_context_is_durable_without_expanding_visible_text() {
        let (root, paths) = test_paths("subagent-attachments");
        ensure_session(&paths, "sess-parent-1", "Parent").unwrap();
        let run = create_legacy_run_session_fixture(&paths, "sess-parent-1", "RESEARCH", "Inspect input").unwrap();
        let run_id = run.session_id().to_string();
        append_run_message(
            &paths,
            &run_id,
            PersistedMessage::agent_user_turn(
                "user-with-input",
                "Inspect this",
                Some(json!([{ "filename": "notes.txt", "text": "evidence" }])),
                Some("Inspect this\n\nAttached context:\nnotes.txt: evidence".to_string()),
            ),
        )
        .unwrap();

        let loaded = read_session_file(&session_path(&paths, &run_id).unwrap()).unwrap();
        let visible = loaded
            .messages
            .iter()
            .find(|message| message.id == "user-with-input")
            .unwrap();
        assert_eq!(visible.content, "Inspect this");
        assert!(visible.attachments.is_some());
        let model = run_model_messages(&paths, &run_id).unwrap();
        assert_eq!(
            model.last().unwrap()["content"],
            "Inspect this\n\nAttached context:\nnotes.txt: evidence"
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn delegated_runs_cannot_become_nested_run_parents() {
        let (root, paths) = test_paths("no-nested-runs");
        ensure_session(&paths, "sess-parent-1", "Parent").unwrap();
        let child = create_legacy_run_session_fixture(
            &paths,
            "sess-parent-1",
            "CODING",
            "Objective",
        )
        .unwrap();
        assert!(create_legacy_run_session_fixture(
            &paths,
            child.session_id(),
            "CODING",
            "Should be rejected",
        )
        .is_err());
        assert_eq!(agent_runs_for_parent(&paths, "sess-parent-1").unwrap().len(), 1);
        assert_eq!(list_all_session_metadata(&paths).unwrap().len(), 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn delegated_runs_fall_back_to_the_parent_model_when_no_worker_route_exists() {
        let (root, paths) = test_paths("model-fallback");
        ensure_session(&paths, "sess-parent-1", "Parent").unwrap();
        mutate_session_bindings(&paths, "sess-parent-1", |session| {
            session.set_model_binding(
                false,
                Some(PersistedModelBinding {
                    kind: "subscription".to_string(),
                    provider_id: "chatgpt".to_string(),
                    model_id: "gpt-5.6-luna".to_string(),
                    context_max: 272_000,
                }),
            );
        })
        .unwrap();

        let child = create_legacy_run_session_fixture(
            &paths,
            "sess-parent-1",
            "GENERALIST",
            "Inspect the repository",
        )
        .unwrap();
        assert_eq!(
            child
                .main_model_binding
                .as_ref()
                .map(|binding| binding.model_id.as_str()),
            Some("gpt-5.6-luna")
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn delegated_runs_inherit_parent_interaction_mode_at_launch() {
        let (root, paths) = test_paths("run-mode");
        ensure_session(&paths, "sess-parent-1", "Parent").unwrap();
        for mode in ["code", "agentic", "caveman"] {
            mutate_session_bindings(&paths, "sess-parent-1", |session| {
                session.interaction_mode = mode.to_string();
            }).unwrap();
            let child = create_legacy_run_session_fixture(&paths, "sess-parent-1", "CODING", "Objective").unwrap();
            assert_eq!(child.interaction_mode, mode);
            assert_eq!(session_interaction_mode(&paths, child.session_id()).unwrap(), mode);
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn parent_delivery_is_idempotent_and_survives_a_normal_session_save() {
        let (root, paths) = test_paths("delivery");
        ensure_session(&paths, "sess-parent-1", "Parent").unwrap();
        let report = "child report";
        assert!(append_run_report(
            &paths,
            "sess-parent-1",
            "run-report:child-1:0:ReadyForReview",
            report,
        )
        .unwrap());
        assert!(!append_run_report(
            &paths,
            "sess-parent-1",
            "run-report:child-1:0:ReadyForReview",
            report,
        )
        .unwrap());
        assert_eq!(pending_run_reports(&paths, "sess-parent-1").unwrap().len(), 1);

        // A regular save carries the backend-owned ledger forward rather than
        // replacing it with renderer-shaped session data.
        let on_disk = read_session_file(&session_path(&paths, "sess-parent-1").unwrap()).unwrap();
        assert!(on_disk.agent_run_delivery.is_some());
        acknowledge_run_reports(
            &paths,
            "sess-parent-1",
            &["run-report:child-1:0:ReadyForReview".to_string()],
        )
        .unwrap();
        assert!(pending_run_reports(&paths, "sess-parent-1").unwrap().is_empty());
        assert!(!append_run_report(
            &paths,
            "sess-parent-1",
            "run-report:child-1:0:ReadyForReview",
            "duplicate",
        )
        .unwrap());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn completed_subagent_turn_persists_its_own_accounting() {
        let (root, paths) = test_paths("subagent-accounting");
        ensure_session(&paths, "sess-parent-1", "Parent").unwrap();
        let run = create_legacy_run_session_fixture(&paths, "sess-parent-1", "RESEARCH", "Objective").unwrap();
        let run_id = run.session_id().to_string();
        mark_run_working(&paths, &run_id, "request-1", "answer-1").unwrap();
        assert!(complete_run_turn(
            &paths,
            &run_id,
            "request-1",
            None,
            PersistedMessage::agent_turn("answer-1", "assistant", "Done"),
            Some(RunSessionAccounting {
                token_count: 321,
                context_size: 123,
                model_id: Some("model-a".to_string()),
                model_route: Some("frontier".to_string()),
                model_context_max: Some(200_000),
                context_composition: None,
                session_usage: None,
            }),
        )
        .unwrap());
        let saved = read_session_file(&session_path(&paths, &run_id).unwrap()).unwrap();
        assert_eq!(saved.token_count, 321);
        assert_eq!(saved.context_size, 123);
        assert_eq!(saved.model_id.as_deref(), Some("model-a"));
        assert_eq!(saved.model_route.as_deref(), Some("frontier"));
        assert_eq!(saved.model_context_max, Some(200_000));
        assert_eq!(saved.run.unwrap().status, RunStatus::ReadyForReview);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_provisional_checkpoint_never_overwrites_the_real_run_final() {
        let (root, paths) = test_paths("provisional-run-final");
        ensure_session(&paths, "sess-parent-1", "Parent").unwrap();
        let run = create_legacy_run_session_fixture(&paths, "sess-parent-1", "CODING", "Objective")
            .unwrap();
        let run_id = run.session_id().to_string();
        mark_run_working(&paths, &run_id, "request-1", "answer-1").unwrap();

        let path = session_path(&paths, &run_id).unwrap();
        let mut session = read_session_file(&path).unwrap();
        let shell = session
            .messages
            .iter_mut()
            .find(|message| message.id == "answer-1")
            .unwrap();
        let digest = "[This turn executed 2 tool operations but its final answer was never committed.]";
        shell.content = digest.to_string();
        shell.provisional_content = Some(PersistedProvisionalContent {
            kind: "toolTimelineDigest".to_string(),
            version: 1,
            text: digest.to_string(),
            request_id: Some("request-1".to_string()),
        });
        write_session_atomic(&paths, &mut session).unwrap();

        assert!(complete_run_turn(
            &paths,
            &run_id,
            "request-1",
            None,
            PersistedMessage::agent_turn("answer-1", "assistant", "The real final answer"),
            None,
        )
        .unwrap());

        let saved = read_session_file(&path).unwrap();
        let message = saved
            .messages
            .iter()
            .find(|message| message.id == "answer-1")
            .unwrap();
        assert_eq!(message.content, "The real final answer");
        assert!(message.provisional_content.is_none());
        assert_eq!(message.request_id.as_deref(), Some("request-1"));
        assert_eq!(
            run_last_assistant_message(&paths, &run_id).unwrap().as_deref(),
            Some("The real final answer")
        );
        let _ = fs::remove_dir_all(root);
    }

    /// A delegated run's context breakdown survives the process that measured it.
    ///
    /// Composition and cumulative usage are computed in memory per prepared
    /// request. The renderer's `save_session` persists both for a chat session,
    /// but a run session is written only by `complete_run_turn`, which carried a
    /// fixed field set that did not include them — so reopening a run after a
    /// restart showed the occupancy headline with nothing beneath it.
    ///
    /// The second turn also pins the carry-forward rule: a turn that measured
    /// neither keeps what the run already stored, rather than blanking it.
    #[test]
    fn completed_subagent_turn_persists_its_context_breakdown() {
        let (root, paths) = test_paths("subagent-breakdown");
        ensure_session(&paths, "sess-parent-1", "Parent").unwrap();
        let run = create_legacy_run_session_fixture(&paths, "sess-parent-1", "CODING", "Objective").unwrap();
        let run_id = run.session_id().to_string();

        mark_run_working(&paths, &run_id, "request-1", "answer-1").unwrap();
        assert!(complete_run_turn(
            &paths,
            &run_id,
            "request-1",
            None,
            PersistedMessage::agent_turn("answer-1", "assistant", "Done"),
            Some(RunSessionAccounting {
                token_count: 321,
                context_size: 6_000,
                model_id: Some("model-a".to_string()),
                model_route: Some("frontier".to_string()),
                model_context_max: Some(200_000),
                context_composition: Some(
                    json!({ "systemPromptTokens": 945, "toolsTokens": 5019, "messagesTokens": 36 }),
                ),
                session_usage: Some(json!({ "inputTokens": 4321, "outputTokens": 6 })),
            }),
        )
        .unwrap());

        let saved = read_session_file(&session_path(&paths, &run_id).unwrap()).unwrap();
        let composition = saved.context_composition.clone().expect("breakdown persisted");
        assert_eq!(composition["systemPromptTokens"], json!(945));
        assert_eq!(composition["toolsTokens"], json!(5_019));
        assert_eq!(composition["messagesTokens"], json!(36));
        assert_eq!(saved.session_usage.clone().unwrap()["inputTokens"], json!(4_321));

        // A later turn that measured nothing keeps the stored breakdown.
        mark_run_working(&paths, &run_id, "request-2", "answer-2").unwrap();
        assert!(complete_run_turn(
            &paths,
            &run_id,
            "request-2",
            None,
            PersistedMessage::agent_turn("answer-2", "assistant", "Again"),
            Some(RunSessionAccounting {
                token_count: 400,
                context_size: 6_100,
                model_id: Some("model-a".to_string()),
                model_route: Some("frontier".to_string()),
                model_context_max: Some(200_000),
                context_composition: None,
                session_usage: None,
            }),
        )
        .unwrap());
        let saved = read_session_file(&session_path(&paths, &run_id).unwrap()).unwrap();
        assert_eq!(
            saved.context_composition.expect("breakdown retained")["toolsTokens"],
            json!(5_019),
        );
        assert!(saved.session_usage.is_some());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn stale_completion_cannot_append_after_stop_and_native_pairs_replay() {
        let (root, paths) = test_paths("completion");
        ensure_session(&paths, "sess-parent-1", "Parent").unwrap();
        let run = create_legacy_run_session_fixture(&paths, "sess-parent-1", "CODING", "Objective").unwrap();
        let run_id = run.session_id().to_string();
        append_run_message(
            &paths,
            &run_id,
            PersistedMessage::agent_turn("objective", "user", "Objective"),
        )
        .unwrap();
        mark_run_working(&paths, &run_id, "request-1", "answer-1").unwrap();
        let working = read_agent_run(&paths, &run_id).unwrap().unwrap();
        assert_eq!(working.active_request_id.as_deref(), Some("request-1"));
        assert_eq!(
            working.active_assistant_message_id.as_deref(),
            Some("answer-1")
        );
        set_run_status(&paths, &run_id, RunStatus::Stopped).unwrap();
        let stopped = read_agent_run(&paths, &run_id).unwrap().unwrap();
        assert!(stopped.active_request_id.is_none());
        assert!(stopped.active_assistant_message_id.is_none());
        assert!(!complete_run_turn(
            &paths,
            &run_id,
            "request-1",
            None,
            PersistedMessage::agent_turn_with_execution(
                "late-answer",
                "assistant",
                "late",
                Some("reasoning".to_string()),
                Some(vec![
                    json!({ "type": "function_call", "call_id": "call-1", "name": "read_file" }),
                    json!({ "type": "function_call_output", "call_id": "call-1", "output": "body" }),
                ]),
            ),
            None,
        )
        .unwrap());
        assert!(run_model_messages(&paths, &run_id).unwrap().iter().all(|message| {
            message["content"] != "late"
        }));

        let run2 = create_legacy_run_session_fixture(&paths, "sess-parent-1", "CODING", "Objective 2").unwrap();
        let run2_id = run2.session_id().to_string();
        append_run_message(
            &paths,
            &run2_id,
            PersistedMessage::agent_turn_with_execution(
                "answer-2",
                "assistant",
                "done",
                Some("thinking".to_string()),
                Some(vec![
                    json!({ "type": "function_call", "call_id": "call-2", "name": "read_file" }),
                    json!({ "type": "function_call_output", "call_id": "call-2", "output": "body" }),
                ]),
            ),
        )
        .unwrap();
        let history = run_model_messages(&paths, &run2_id).unwrap();
        assert_eq!(history[0]["type"], "function_call");
        assert_eq!(history[1]["type"], "function_call_output");
        assert_eq!(history[2]["content"], "done");
        fs::remove_dir_all(root).unwrap();
    }

    /// TEST 4 — Parent task completion blocked while delegated AgentRuns are non-terminal
    #[test]
    fn test_parent_task_completion_gate() {
        let (root, paths) = test_paths("parent-gate");
        ensure_session(&paths, "sess-parent-gate", "Parent Task").unwrap();
        let run = create_legacy_run_session_fixture(&paths, "sess-parent-gate", "CODING", "Sub task").unwrap();
        let run_id = run.session_id().to_string();

        // 1. Working -> parent task completion fails
        mark_run_working(&paths, &run_id, "req-1", "ans-1").unwrap();
        let res = ensure_parent_delegated_runs_terminal(&paths, "sess-parent-gate");
        assert!(res.is_err(), "Parent task completion must be blocked when run is Working");

        // 2. ReadyForReview -> parent task completion fails
        complete_run_turn(
            &paths,
            &run_id,
            "req-1",
            None,
            PersistedMessage::agent_turn("ans-1", "assistant", "Check my work"),
            None,
        )
        .unwrap();
        let res = ensure_parent_delegated_runs_terminal(&paths, "sess-parent-gate");
        assert!(res.is_err(), "Parent task completion must be blocked when run is ReadyForReview");

        // 3. Correcting -> parent task completion fails
        set_run_status(&paths, &run_id, RunStatus::Correcting).unwrap();
        let res = ensure_parent_delegated_runs_terminal(&paths, "sess-parent-gate");
        assert!(res.is_err(), "Parent task completion must be blocked when run is Correcting");

        // 4. Completed -> parent task completion succeeds
        set_run_status(&paths, &run_id, RunStatus::Completed).unwrap();
        let res = ensure_parent_delegated_runs_terminal(&paths, "sess-parent-gate");
        assert!(res.is_ok(), "Parent task completion succeeds when all runs are Completed");

        // 5. Stopped is paused unresolved work; parent completion stays blocked.
        let paused = create_legacy_run_session_fixture(&paths, "sess-parent-gate", "CODING", "Paused sub task").unwrap();
        let paused_id = paused.session_id().to_string();
        mark_run_working(&paths, &paused_id, "req-2", "ans-2").unwrap();
        set_run_status(&paths, &paused_id, RunStatus::Stopped).unwrap();
        assert!(ensure_parent_delegated_runs_terminal(&paths, "sess-parent-gate").is_err());

        // 6. TakenOver permanently resolves that retained worker obligation.
        set_run_status(&paths, &paused_id, RunStatus::TakenOver).unwrap();
        assert!(ensure_parent_delegated_runs_terminal(&paths, "sess-parent-gate").is_ok());

        fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod main_agent_identity_tests {
    use super::*;

    fn test_paths(label: &str) -> (PathBuf, CodeDwellerPaths) {
        let root = std::env::temp_dir().join(format!(
            "code-dweller-main-agent-identity-{label}-{}",
            unique_stamp()
        ));
        let paths = CodeDwellerPaths::from_roots(
            root.join("data"),
            "main-agent-identity-test".to_string(),
            root.join("source"),
        );
        paths.ensure_directories().unwrap();
        (root, paths)
    }

    fn set_agent_name(paths: &CodeDwellerPaths, name: &str) {
        fs::write(
            paths.config.join("app.json"),
            serde_json::to_vec_pretty(&json!({ "agentName": name })).unwrap(),
        )
        .unwrap();
    }

    fn set_soul_model_defaults(paths: &CodeDwellerPaths, defaults: &Value) {
        fs::write(paths.config.join("soul-model-preferences.json"),
            serde_json::to_vec_pretty(defaults).unwrap()).unwrap();
    }

    fn soul_route(model_id: &str) -> Value {
        json!({
            "modelBinding": { "kind": "subscription", "providerId": "chatgpt",
                              "modelId": model_id, "contextMax": 262_144 },
            "reasoningEffort": "high"
        })
    }

    #[test]
    fn new_sessions_use_their_main_soul_model_but_existing_sessions_keep_the_original_choice() {
        let (root, paths) = test_paths("soul-model-per-mode");
        let unconfigured = create_ordinary_session(&paths, Some("caveman")).unwrap();
        assert!(unconfigured.main_model_binding.is_none());
        set_soul_model_defaults(&paths, &json!({
            "CAVEMAN": soul_route("caveman-first"),
            "AGENTIC_CAVEMAN": soul_route("agentic-default"),
            "CODE_DWELLER": soul_route("code-default")
        }));
        for (mode, expected) in [
            ("caveman", "caveman-first"),
            ("agentic", "agentic-default"),
            ("code", "code-default"),
        ] {
            let created = create_ordinary_session(&paths, Some(mode)).unwrap();
            assert_eq!(created.main_model_binding.as_ref().unwrap().model_id, expected);
            assert_eq!(created.caveman_reasoning_effort.as_deref(), Some("high"));
            assert!(!created.composer_shared_subagent_override);
            let persisted = read_session_file(&session_path(&paths, &created.session_id).unwrap()).unwrap();
            assert_eq!(persisted.main_model_binding, created.main_model_binding);
        }
        let first = create_ordinary_session(&paths, Some("caveman")).unwrap();
        set_soul_model_defaults(&paths, &json!({ "CAVEMAN": soul_route("caveman-second") }));
        let after_change = create_ordinary_session(&paths, Some("caveman")).unwrap();
        assert_eq!(after_change.main_model_binding.unwrap().model_id, "caveman-second");
        let still_original = read_session_file(&session_path(&paths, &first.session_id).unwrap()).unwrap();
        assert_eq!(still_original.main_model_binding.unwrap().model_id, "caveman-first");
        assert!(read_session_file(&session_path(&paths, &unconfigured.session_id).unwrap()).unwrap()
            .main_model_binding.is_none());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn worker_soul_model_is_default_but_composer_subagent_and_both_choices_win() {
        let (root, paths) = test_paths("soul-model-worker-override");
        crate::soul_defaults::ensure_seeded(&paths).unwrap();
        set_soul_model_defaults(&paths, &json!({
            "CAVEMAN": soul_route("main-soul-model"),
            "CODING": soul_route("coding-soul-model")
        }));
        let parent = create_ordinary_session(&paths, Some("caveman")).unwrap();
        let default_worker = create_run_session_with_authority(&paths, &parent.session_id, "CODING", "task one", None).unwrap();
        assert_eq!(default_worker.main_model_binding.as_ref().unwrap().model_id, "coding-soul-model");
        assert_eq!(default_worker.subagent_reasoning_effort.as_deref(), Some("high"));

        mutate_session_bindings(&paths, &parent.session_id, |session| {
            session.set_model_binding(true, Some(PersistedModelBinding {
                kind: "subscription".into(), provider_id: "chatgpt".into(),
                model_id: "manual-subagent".into(), context_max: 64_000,
            }));
            session.subagent_reasoning_effort = Some("medium".into());
        }).unwrap();
        let manual_sub = create_run_session_with_authority(&paths, &parent.session_id, "CODING", "task two", None).unwrap();
        assert_eq!(manual_sub.main_model_binding.as_ref().unwrap().model_id, "manual-subagent");
        assert_eq!(manual_sub.subagent_reasoning_effort.as_deref(), Some("medium"));

        mutate_session_bindings(&paths, &parent.session_id, |session| {
            session.set_model_binding(false, Some(PersistedModelBinding {
                kind: "subscription".into(), provider_id: "chatgpt".into(),
                model_id: "manual-both".into(), context_max: 128_000,
            }));
            session.set_model_binding(true, None);
            session.composer_shared_subagent_override = true;
            session.caveman_reasoning_effort = Some("max".into());
            session.subagent_reasoning_effort = None;
        }).unwrap();
        let manual_both = create_run_session_with_authority(&paths, &parent.session_id, "CODING", "task three", None).unwrap();
        assert_eq!(manual_both.main_model_binding.as_ref().unwrap().model_id, "manual-both");
        assert_eq!(manual_both.subagent_reasoning_effort.as_deref(), Some("max"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ranked_soul_models_are_snapshotted_and_can_advance_without_restarting_the_session() {
        let (root, paths) = test_paths("ranked-soul-fallback");
        crate::soul_defaults::ensure_seeded(&paths).unwrap();
        set_soul_model_defaults(&paths, &json!({
            "CAVEMAN": [soul_route("main-first"), soul_route("main-second"), soul_route("main-third")],
            "CODING": [soul_route("worker-first"), soul_route("worker-second")],
        }));
        let first = create_ordinary_session(&paths, Some("caveman")).unwrap();
        assert_eq!(first.main_model_binding.as_ref().unwrap().model_id, "main-first");
        assert_eq!(first.soul_model_fallback.len(), 3);
        let first_binding = first.main_model_binding.clone().unwrap();
        let second = next_soul_model_route(&paths, &first.session_id, &first_binding).unwrap();
        assert_eq!((second.failed_rank, second.next_rank), (0, 1));
        assert_eq!(second.next.model_binding.model_id, "main-second");
        assert!(switch_soul_main_route_if_current(&paths, &first.session_id, &first_binding, &second.next).unwrap());
        assert!(!switch_soul_main_route_if_current(&paths, &first.session_id, &first_binding, &second.next).unwrap(),
            "a stale failed request must not consume another fallback");
        let third = next_soul_model_route(&paths, &first.session_id, &second.next.model_binding).unwrap();
        assert_eq!(third.next.model_binding.model_id, "main-third");
        assert!(switch_soul_main_route_if_current(&paths, &first.session_id, &second.next.model_binding, &third.next).unwrap());
        assert!(next_soul_model_route(&paths, &first.session_id, &third.next.model_binding).is_none());

        let worker = create_run_session_with_authority(&paths, &first.session_id, "CODING", "worker task", None).unwrap();
        assert_eq!(worker.main_model_binding.as_ref().unwrap().model_id, "worker-first");
        assert_eq!(worker.soul_model_fallback.len(), 2);
        assert_eq!(next_soul_model_route(&paths, &worker.session_id,
            worker.main_model_binding.as_ref().unwrap()).unwrap().next.model_binding.model_id, "worker-second");

        set_soul_model_defaults(&paths, &json!({ "CAVEMAN": [soul_route("new-first"), soul_route("new-second")] }));
        assert!(next_soul_model_route(&paths, &first.session_id, &third.next.model_binding).is_none());
        let new_session = create_ordinary_session(&paths, Some("caveman")).unwrap();
        assert_eq!(new_session.main_model_binding.as_ref().unwrap().model_id, "new-first");
        assert_eq!(new_session.soul_model_fallback[1].model_binding.model_id, "new-second");
        fs::remove_dir_all(root).unwrap();
    }

    fn identity_json(session: &SessionData) -> (Option<u64>, Option<String>) {
        let value = serde_json::to_value(session).unwrap();
        (
            value.get("mainAgentOrdinal").and_then(Value::as_u64),
            value
                .get("mainAgentDisplayName")
                .and_then(Value::as_str)
                .map(str::to_string),
        )
    }

    #[test]
    fn ordinary_sessions_get_monotonic_persisted_main_agent_identities() {
        let (root, paths) = test_paths("monotonic");
        set_agent_name(&paths, "  TROG  ");

        let first = create_ordinary_session(&paths, None).unwrap();
        let second = create_ordinary_session(&paths, None).unwrap();

        assert_eq!(identity_json(&first), (Some(1), Some("TROG 1".to_string())));
        assert_eq!(identity_json(&second), (Some(2), Some("TROG 2".to_string())));
        let first_meta = metadata_for(&first);
        let metadata_json = serde_json::to_value(first_meta).unwrap();
        assert_eq!(metadata_json["mainAgentOrdinal"], 1);
        assert_eq!(metadata_json["mainAgentDisplayName"], "TROG 1");

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ordinary_session_creation_persists_the_requested_interaction_mode() {
        let (root, paths) = test_paths("initial-interaction-mode");
        for (requested, expected) in [("code", "code"), ("agentic", "agentic"), ("caveman", "caveman"), ("invalid", "caveman")] {
            let session = create_ordinary_session(&paths, Some(requested)).unwrap();
            assert_eq!(session.interaction_mode, expected);
            let stored: Value = serde_json::from_str(
                &fs::read_to_string(session_path(&paths, &session.session_id).unwrap()).unwrap(),
            ).unwrap();
            assert_eq!(stored["interactionMode"], expected);
        }
        assert_eq!(create_ordinary_session(&paths, None).unwrap().interaction_mode, "caveman");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pulse_mode_picker_updates_only_its_owned_session_and_rejects_invalid_modes() {
        let (root, paths) = test_paths("pulse-interaction-mode");
        ensure_session(&paths, "sess-pulse-mode", "Pulse").unwrap();
        ensure_session(&paths, "sess-unrelated", "Other").unwrap();
        assert_eq!(session_interaction_mode(&paths, "sess-pulse-mode").unwrap(), "caveman");
        for mode in ["agentic", "code", "caveman"] {
            set_automation_interaction_mode(&paths, "sess-pulse-mode", mode).unwrap();
            assert_eq!(session_interaction_mode(&paths, "sess-pulse-mode").unwrap(), mode);
            assert_eq!(session_interaction_mode(&paths, "sess-unrelated").unwrap(), "caveman");
        }
        assert!(set_automation_interaction_mode(&paths, "sess-pulse-mode", "ask").is_err());
        assert_eq!(session_interaction_mode(&paths, "sess-pulse-mode").unwrap(), "caveman");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn deleting_an_ordinary_session_never_releases_its_main_agent_ordinal() {
        let (root, paths) = test_paths("delete-no-reuse");

        let first = create_ordinary_session(&paths, None).unwrap();
        let first_path = session_path(&paths, &first.session_id).unwrap();
        fs::remove_file(first_path).unwrap();

        let second = create_ordinary_session(&paths, None).unwrap();

        assert_eq!(identity_json(&first).0, Some(1));
        assert_eq!(identity_json(&second).0, Some(2));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reserved_ordinal_is_not_reused_if_session_durability_never_happens() {
        let (root, paths) = test_paths("reservation-gap");

        assert_eq!(reserve_main_agent_ordinal(&paths).unwrap(), 1);
        let next = create_ordinary_session(&paths, None).unwrap();

        assert_eq!(identity_json(&next).0, Some(2));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn delegated_runs_do_not_advance_the_main_agent_high_water_mark() {
        let (root, paths) = test_paths("delegated-does-not-consume");
        let parent = create_ordinary_session(&paths, None).unwrap();
        let parent_id = parent.session_id.clone();
        assert_eq!(identity_json(&parent).0, Some(1));

        let coding = create_legacy_run_session_fixture(&paths, &parent_id, "CODING", "one").unwrap();
        create_legacy_run_session_fixture(&paths, &parent_id, "RESEARCH", "two").unwrap();
        assert_eq!(identity_json(&coding), (None, None));
        assert_eq!(session_display_name(&paths, coding.session_id()), "CODING 1");

        let next = create_ordinary_session(&paths, None).unwrap();
        assert_eq!(identity_json(&next).0, Some(2));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn subsystem_owned_ordinary_session_writes_do_not_consume_main_agent_ordinals() {
        let (root, paths) = test_paths("subsystem-does-not-consume");
        ensure_session(&paths, "sess-subsystem-owned", "Subsystem").unwrap();
        let subsystem = read_session_file(&session_path(&paths, "sess-subsystem-owned").unwrap()).unwrap();
        assert_eq!(identity_json(&subsystem), (None, None));

        let first_user_session = create_ordinary_session(&paths, None).unwrap();
        assert_eq!(identity_json(&first_user_session).0, Some(1));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pulse_owned_session_load_does_not_consume_main_agent_ordinal() {
        let (root, paths) = test_paths("pulse-load-does-not-consume");
        ensure_session(&paths, "sess-pulse-home", "Pulse home").unwrap();
        fs::create_dir_all(&paths.pulse).unwrap();
        fs::write(
            paths.pulse.join("pulses.json"),
            serde_json::to_vec_pretty(&json!({
                "schemaVersion": 3,
                "pulseSeq": 1,
                "pulses": [{
                    "id": "pulse-one",
                    "sessionId": "sess-pulse-home",
                    "title": "Pulse",
                    "behavior": "custom_task",
                    "intervalSeconds": 60,
                    "intervalCount": 1,
                    "intervalUnit": "minutes",
                    "startAtHour": 0,
                    "startAtMinute": 0,
                    "missedRunBehavior": "skip",
                    "enabled": true,
                    "requireUserReview": false,
                    "notifyOnFailure": true,
                    "deferWhenBusy": true,
                    "deferRetrySeconds": 60,
                    "failureThreshold": 3,
                    "lastRunAt": null,
                    "nextRunAt": null,
                    "consecutiveFailures": 0,
                    "pausedReason": null,
                    "createdAt": Local::now().to_rfc3339(),
                    "updatedAt": Local::now().to_rfc3339()
                }]
            }))
            .unwrap(),
        )
        .unwrap();

        let path = session_path(&paths, "sess-pulse-home").unwrap();
        let mut loaded = read_session_file(&path).unwrap();
        assert!(!ensure_main_agent_identity_on_load(&paths, &mut loaded).unwrap());
        assert_eq!(identity_json(&loaded), (None, None));
        assert!(!main_agent_identity_state_path(&paths).exists());

        let first_user_session = create_ordinary_session(&paths, None).unwrap();
        assert_eq!(identity_json(&first_user_session).0, Some(1));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn messaging_bridge_home_load_does_not_consume_main_agent_ordinal() {
        let (root, paths) = test_paths("bridge-load-does-not-consume");
        ensure_session(&paths, "sess-bridge-whatsapp", "whatsapp bridge").unwrap();

        let path = session_path(&paths, "sess-bridge-whatsapp").unwrap();
        let mut loaded = read_session_file(&path).unwrap();
        assert!(!ensure_main_agent_identity_on_load(&paths, &mut loaded).unwrap());
        assert_eq!(identity_json(&loaded), (None, None));
        assert!(!main_agent_identity_state_path(&paths).exists());

        let first_user_session = create_ordinary_session(&paths, None).unwrap();
        assert_eq!(identity_json(&first_user_session).0, Some(1));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn identified_main_agent_load_does_not_consult_subsystem_rosters() {
        let (root, paths) = test_paths("identified-load-skips-subsystem-rosters");
        let created = create_ordinary_session(&paths, None).unwrap();
        fs::create_dir_all(&paths.pulse).unwrap();
        fs::write(paths.pulse.join("pulses.json"), b"not valid pulse json").unwrap();

        let path = session_path(&paths, &created.session_id).unwrap();
        let mut loaded = read_session_file(&path).unwrap();
        assert!(!ensure_main_agent_identity_on_load(&paths, &mut loaded).unwrap());
        assert_eq!(identity_json(&loaded), identity_json(&created));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn legacy_identity_is_assigned_only_on_load_migration_and_then_stays_fixed() {
        let (root, paths) = test_paths("legacy-lazy");
        set_agent_name(&paths, "CAVEMAN");
        ensure_session(&paths, "sess-legacy-main-agent", "Legacy").unwrap();
        let state_path = main_agent_identity_state_path(&paths);

        let listed = list_session_metadata(&paths).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].main_agent_ordinal, None);
        assert!(!state_path.exists(), "listing legacy sessions must not allocate identities");

        let path = session_path(&paths, "sess-legacy-main-agent").unwrap();
        let mut loaded = read_session_file(&path).unwrap();
        assert!(ensure_main_agent_identity_on_load(&paths, &mut loaded).unwrap());
        write_session_side_channel(&paths, &mut loaded).unwrap();
        assert_eq!(identity_json(&loaded), (Some(1), Some("CAVEMAN 1".to_string())));

        set_agent_name(&paths, "RENAMED");
        let mut reopened = read_session_file(&path).unwrap();
        assert!(!ensure_main_agent_identity_on_load(&paths, &mut reopened).unwrap());
        assert_eq!(identity_json(&reopened), (Some(1), Some("CAVEMAN 1".to_string())));
        assert_eq!(read_main_agent_identity_state(&paths).unwrap().high_water_mark, 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn renderer_save_cannot_author_or_erase_backend_owned_main_agent_identity() {
        let (root, paths) = test_paths("save-protection");
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        let created = create_ordinary_session(&paths, None).unwrap();
        let original = identity_json(&created);

        let malicious: SessionSaveInput = serde_json::from_value(json!({
            "sessionId": created.session_id,
            "messages": [],
            "expectedRevision": created.revision,
            "mainAgentOrdinal": 9999,
            "mainAgentDisplayName": "HACKED 9999"
        }))
        .unwrap();
        let saved = commit_session_save(&paths, &vault, malicious).unwrap();

        assert_eq!(identity_json(&saved), original);
        assert_eq!(
            identity_json(&read_session_file(&session_path(&paths, &saved.session_id).unwrap()).unwrap()),
            original
        );

        append_run_message(
            &paths,
            &saved.session_id,
            PersistedMessage::agent_turn("backend-append", "assistant", "newer write"),
        )
        .unwrap();
        let stale: SessionSaveInput = serde_json::from_value(json!({
            "sessionId": saved.session_id,
            "messages": [],
            "expectedRevision": saved.revision,
            "mainAgentOrdinal": 1234,
            "mainAgentDisplayName": "HACKED AGAIN"
        }))
        .unwrap();
        assert!(matches!(
            commit_session_save(&paths, &vault, stale),
            Err(CommandError::SessionRevisionConflict(_))
        ));
        assert_eq!(
            identity_json(&read_session_file(&session_path(&paths, &created.session_id).unwrap()).unwrap()),
            original
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn persisted_display_name_survives_preference_rename_and_reopen() {
        let (root, paths) = test_paths("rename-stable");
        set_agent_name(&paths, "  CAVEMAN  ");
        let session = create_ordinary_session(&paths, None).unwrap();
        let session_id = session.session_id.clone();
        let before = identity_json(&session);

        set_agent_name(&paths, "NEANDERTHAL");
        let reopened = read_session_file(&session_path(&paths, &session_id).unwrap()).unwrap();

        assert_eq!(identity_json(&reopened), before);
        assert_eq!(session_display_name(&paths, &session_id), "CAVEMAN 1");
        fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod agent_address_resolution_tests {
    use super::*;

    fn test_paths(label: &str) -> (PathBuf, CodeDwellerPaths) {
        let root = std::env::temp_dir().join(format!(
            "code-dweller-agent-address-{label}-{}",
            unique_stamp()
        ));
        let paths = CodeDwellerPaths::from_roots(
            root.join("data"),
            "agent-address-test".to_string(),
            root.join("source"),
        );
        paths.ensure_directories().unwrap();
        (root, paths)
    }

    fn resolved_id(target: ResolvedAgentTarget) -> String {
        target.session_id().to_string()
    }

    #[test]
    fn main_handle_resolution_is_exact_case_insensitive_and_accepts_one_at_prefix() {
        let (root, paths) = test_paths("main-handle");
        let first = create_ordinary_session(&paths, None).unwrap();
        let second = create_ordinary_session(&paths, None).unwrap();

        assert_eq!(
            resolved_id(resolve_agent_target(&paths, "@cAvEmAn 2").unwrap()),
            second.session_id
        );
        assert_eq!(
            resolved_id(resolve_agent_target(&paths, &first.session_id).unwrap()),
            first.session_id
        );
        assert!(
            resolve_agent_target(&paths, &format!("@{}", first.session_id)).is_err(),
            "@ is only valid for human-facing handles/paths, never immutable ids"
        );
        assert!(resolve_agent_target(&paths, "CAVEMAN").is_err());
        assert!(resolve_agent_target(&paths, "CAVEMAN 2 extra").is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn full_subagent_path_is_scoped_by_parent_main_handle() {
        let (root, paths) = test_paths("subagent-path");
        let first = create_ordinary_session(&paths, None).unwrap();
        let second = create_ordinary_session(&paths, None).unwrap();
        let mut first_third = String::new();
        let mut second_third = String::new();
        for index in 1..=3 {
            let run = create_legacy_run_session_fixture(&paths, &first.session_id, "CODING", "one").unwrap();
            if index == 3 {
                first_third = run.session_id.clone();
            }
            let run = create_legacy_run_session_fixture(&paths, &second.session_id, "CODING", "two").unwrap();
            if index == 3 {
                second_third = run.session_id.clone();
            }
        }

        assert_eq!(
            resolved_id(resolve_agent_target(&paths, "@caveman 2 · coding 3").unwrap()),
            second_third
        );
        assert_ne!(first_third, second_third);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn ambiguous_persisted_main_handle_fails_closed() {
        let (root, paths) = test_paths("ambiguous");
        let first = create_ordinary_session(&paths, None).unwrap();
        let second = create_ordinary_session(&paths, None).unwrap();
        let second_path = session_path(&paths, &second.session_id).unwrap();
        let mut second_data = read_session_file(&second_path).unwrap();
        second_data.main_agent_display_name = first.main_agent_display_name.clone();
        write_session_side_channel(&paths, &mut second_data).unwrap();

        let error = resolve_agent_target(&paths, "CAVEMAN 1").unwrap_err();
        assert!(format!("{error:?}").contains("ambiguous"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn persisted_main_identity_lookup_never_migrates_internal_sessions() {
        let (root, paths) = test_paths("source-authorization");
        ensure_session(&paths, "sess-internal", "Internal").unwrap();
        assert_eq!(persisted_main_agent_identity(&paths, "sess-internal").unwrap(), None);

        let main = create_ordinary_session(&paths, None).unwrap();
        assert_eq!(
            persisted_main_agent_identity(&paths, &main.session_id).unwrap(),
            Some((1, "CAVEMAN 1".to_string()))
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn exact_run_id_is_not_addressable_when_its_parent_is_not_a_persisted_main_agent() {
        let (root, paths) = test_paths("internal-run-not-addressable");
        ensure_session(&paths, "sess-internal-parent", "Internal").unwrap();
        let run = create_legacy_run_session_fixture(&paths, "sess-internal-parent", "CODING", "internal work").unwrap();

        let error = resolve_agent_target(&paths, &run.session_id).unwrap_err();
        assert!(format!("{error:?}").contains("addressable Main Agent"));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn delivery_route_requires_persisted_main_source_and_refuses_self_target() {
        let (root, paths) = test_paths("delivery-authorization");
        ensure_session(&paths, "sess-internal", "Internal").unwrap();
        let target = create_ordinary_session(&paths, None).unwrap();

        let internal_error = resolve_agent_delivery_route(
            &paths,
            "sess-internal",
            target.main_agent_display_name.as_deref().unwrap(),
        )
        .unwrap_err();
        assert!(format!("{internal_error:?}").contains("persisted Main Agent identity"));

        let self_error = resolve_agent_delivery_route(
            &paths,
            &target.session_id,
            target.main_agent_display_name.as_deref().unwrap(),
        )
        .unwrap_err();
        assert!(format!("{self_error:?}").contains("self-delivery"));

        fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod permission_mode_ownership_tests {
    use super::*;

    #[test]
    fn new_session_copies_each_default_permission_mode_once() {
        for mode in ["ask", "autonomous", "fafo"] {
            let session = blank_session_with_permission_mode(mode);
            assert_eq!(session.permission_mode, mode);
        }

        let existing = blank_session_with_permission_mode("autonomous");
        let later = blank_session_with_permission_mode("fafo");
        assert_eq!(existing.permission_mode, "autonomous");
        assert_eq!(later.permission_mode, "fafo");
    }

    #[test]
    fn changing_default_does_not_mutate_existing_sessions() {
        let root = std::env::temp_dir().join(format!("code-dweller-permission-default-{}", unique_stamp()));
        let paths = CodeDwellerPaths::from_roots(root.join("data"), "test".to_string(), root.join("source"));
        paths.ensure_directories().unwrap();

        fs::write(paths.config.join("app.json"), br#"{"defaultPermissionMode":"autonomous"}"#).unwrap();
        let mut session_a = blank_session_with_permission_mode(&crate::boot::default_permission_mode(&paths));
        let session_a_id = session_a.session_id.clone();
        write_session_atomic(&paths, &mut session_a).unwrap();

        fs::write(paths.config.join("app.json"), br#"{"defaultPermissionMode":"fafo"}"#).unwrap();
        let session_c = blank_session_with_permission_mode(&crate::boot::default_permission_mode(&paths));
        assert_eq!(session_c.permission_mode, "fafo");
        assert_eq!(read_session_file(&session_path(&paths, &session_a_id).unwrap()).unwrap().permission_mode, "autonomous");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn changing_one_session_mode_affects_only_that_session() {
        let root = std::env::temp_dir().join(format!("code-dweller-permission-isolation-{}", unique_stamp()));
        let paths = CodeDwellerPaths::from_roots(root.join("data"), "test".to_string(), root.join("source"));
        paths.ensure_directories().unwrap();
        let mut session_a = blank_session_with_permission_mode("autonomous");
        let mut session_b = blank_session_with_permission_mode("fafo");
        let a_id = session_a.session_id.clone();
        let b_id = session_b.session_id.clone();
        write_session_atomic(&paths, &mut session_a).unwrap();
        write_session_atomic(&paths, &mut session_b).unwrap();

        set_session_permission_mode(&paths, &a_id, "ask").unwrap();

        assert_eq!(read_session_file(&session_path(&paths, &a_id).unwrap()).unwrap().permission_mode, "ask");
        assert_eq!(read_session_file(&session_path(&paths, &b_id).unwrap()).unwrap().permission_mode, "fafo");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn stored_permission_mode_survives_restart_style_reload() {
        let root = std::env::temp_dir().join(format!("code-dweller-permission-mode-{}", unique_stamp()));
        let paths = CodeDwellerPaths::from_roots(root.join("data"), "test".to_string(), root.join("source"));
        paths.ensure_directories().unwrap();
        let mut session = blank_session_with_permission_mode("fafo");
        let id = session.session_id.clone();
        write_session_atomic(&paths, &mut session).unwrap();

        let loaded = read_session_file(&session_path(&paths, &id).unwrap()).unwrap();
        assert_eq!(loaded.permission_mode, "fafo");
        let _ = fs::remove_dir_all(root);
    }
}

#[cfg(test)]
mod project_registry_tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn test_paths(label: &str) -> (PathBuf, CodeDwellerPaths) {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "code-dweller-projects-{label}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let data_root = root.join("data");
        let source_root = root.join("source");
        fs::create_dir_all(&source_root).unwrap();
        let paths = CodeDwellerPaths::from_roots(
            data_root,
            "project-registry-test".to_string(),
            source_root,
        );
        paths.ensure_directories().unwrap();
        (root, paths)
    }

    #[test]
    fn empty_project_is_persisted_and_deduplicated_by_canonical_root() {
        let (root, paths) = test_paths("empty");
        let project = root.join("workspace");
        fs::create_dir_all(&project).unwrap();

        let first = ensure_project_registered(&paths, &project.to_string_lossy()).unwrap();
        let second = ensure_project_registered(&paths, &project.to_string_lossy()).unwrap();
        assert_eq!(first.workspace_root, second.workspace_root);

        let projects = list_project_records(&paths).unwrap();
        assert_eq!(projects, vec![first]);
        assert!(project_registry_path(&paths).is_file());
        let reopened = read_project_registry(&paths).unwrap();
        assert_eq!(reopened.projects.len(), 1);

        fs::remove_dir_all(root).unwrap();
    }

    fn seed_session(paths: &CodeDwellerPaths, id: &str, workspace_root: Option<&str>) {
        let now = Local::now().to_rfc3339();
        let mut session = SessionData {
            session_id: id.to_string(),
            created_at: now.clone(),
            updated_at: now,
            main_agent_ordinal: None,
            main_agent_display_name: None,
            messages: Vec::new(),
            attention: Vec::new(),
            token_count: 0,
            context_size: 0,
            context_composition: None,
            session_usage: None,
            compact_boundary_message_count: 0,
            title: format!("session {id}"),
            title_locked: false,
            interaction_mode: default_interaction_mode(),
            permission_mode: default_session_permission_mode(),
            workspace_root: workspace_root.map(str::to_string),
            workspace_selection: Some(if workspace_root.is_some() {
                WorkspaceSelection::Project
            } else {
                WorkspaceSelection::Unselected
            }),
            project_id: None,
            edit_policy: default_edit_policy(),
            session_goal: None,
            session_goal_timer: None,
            pinned: false,
            archived: false,
            plan_first_armed: false,
            frontier_token_usage: None,
            frontier_cost: None,
            revision: 0,
            model_id: None,
            model_route: None,
            model_context_max: None,
            main_model_binding: None,
            subagent_model_binding: None,
            model_explicitly_unbound: false,
            composer_shared_subagent_override: false,
            soul_reasoning_preference_seeded: false,
            soul_model_fallback: Vec::new(),
            caveman_reasoning_effort: None,
            subagent_reasoning_effort: None,
            run: None,
            execution_hold: None,
            subagent_ordinals: HashMap::new(),
            agent_run_delivery: None,
            inbox: None,
        active_takeover_run_id: None,
            workspace_policy: None,
            workspace_assignment: None,
        };
        write_session_atomic(paths, &mut session).unwrap();
    }

    /// Removing without deleting must **detach** the sessions, not merely
    /// unregister the folder. `list_project_records` synthesises a project for any
    /// session still carrying a root, so unregistering alone puts the project
    /// straight back on the next read — the removal would silently undo itself.
    #[test]
    fn removing_a_project_detaches_its_sessions_and_the_project_stays_gone() {
        let (root, paths) = test_paths("detach");
        let project = root.join("workspace");
        fs::create_dir_all(&project).unwrap();
        let registered = ensure_project_registered(&paths, &project.to_string_lossy())
            .unwrap()
            .workspace_root;
        seed_session(&paths, "sess-detach-1", Some(&registered));
        seed_session(&paths, "sess-detach-2", Some(&registered));
        seed_session(&paths, "sess-detach-loose", None);

        let background = crate::background_commands::BackgroundCommandState::default();
        let sidecar = crate::sidecar::LlamaSidecarState::default();
        let outcome = remove_project_records(&paths, &background, &sidecar, &registered, false).unwrap();
        assert!(outcome.unregistered);
        assert_eq!(outcome.sessions_detached, 2);
        assert_eq!(outcome.sessions_trashed, 0);

        assert!(list_project_records(&paths).unwrap().is_empty(), "project came back");
        let sessions = list_session_metadata(&paths).unwrap();
        assert_eq!(sessions.len(), 3, "detaching must not lose a session");
        assert!(sessions.iter().all(|session| session.workspace_root.is_none()));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn delete_all_sessions_retires_all_associated_loops() {
        let (root, paths) = test_paths("delete-all-loops");
        seed_session(&paths, "sess-delete-all-a", None);
        seed_session(&paths, "sess-delete-all-b", None);
        let timestamp = Local::now().to_rfc3339();
        fs::write(
            paths.data_root.join("session-loops.json"),
            serde_json::to_vec_pretty(&json!({
                "schemaVersion": 1,
                "loops": [
                    {"id":"loop-delete-all-a","sessionId":"sess-delete-all-a","prompt":"A","intervalCount":1,"intervalUnit":"minutes","intervalSeconds":60,"enabled":true,"nextRunAt":timestamp,"createdAt":timestamp,"updatedAt":timestamp},
                    {"id":"loop-delete-all-b","sessionId":"sess-delete-all-b","prompt":"B","intervalCount":1,"intervalUnit":"minutes","intervalSeconds":60,"enabled":true,"nextRunAt":timestamp,"createdAt":timestamp,"updatedAt":timestamp}
                ]
            })).unwrap(),
        ).unwrap();

        let background = crate::background_commands::BackgroundCommandState::default();
        let sidecar = crate::sidecar::LlamaSidecarState::default();
        let outcome = delete_all_session_records(&paths, &background, &sidecar).unwrap();

        assert_eq!(outcome.deleted_count, 2);
        assert!(list_session_metadata(&paths).unwrap().is_empty());
        let loop_store: Value = serde_json::from_slice(
            &fs::read(paths.data_root.join("session-loops.json")).unwrap(),
        ).unwrap();
        assert!(loop_store["loops"].as_array().unwrap().is_empty());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn deleting_a_project_trashes_its_sessions_and_leaves_others_alone() {
        let (root, paths) = test_paths("delete");
        let project = root.join("workspace");
        let other = root.join("other");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&other).unwrap();
        let doomed = ensure_project_registered(&paths, &project.to_string_lossy())
            .unwrap()
            .workspace_root;
        let kept = ensure_project_registered(&paths, &other.to_string_lossy())
            .unwrap()
            .workspace_root;
        seed_session(&paths, "sess-doomed", Some(&doomed));
        seed_session(&paths, "sess-kept", Some(&kept));
        let timestamp = Local::now().to_rfc3339();
        fs::write(
            paths.data_root.join("session-loops.json"),
            serde_json::to_vec_pretty(&json!({
                "schemaVersion": 1,
                "loops": [
                    {"id":"loop-doomed","sessionId":"sess-doomed","prompt":"D","intervalCount":1,"intervalUnit":"minutes","intervalSeconds":60,"enabled":true,"nextRunAt":timestamp,"createdAt":timestamp,"updatedAt":timestamp},
                    {"id":"loop-kept","sessionId":"sess-kept","prompt":"K","intervalCount":1,"intervalUnit":"minutes","intervalSeconds":60,"enabled":true,"nextRunAt":timestamp,"createdAt":timestamp,"updatedAt":timestamp}
                ]
            })).unwrap(),
        ).unwrap();

        let background = crate::background_commands::BackgroundCommandState::default();
        let sidecar = crate::sidecar::LlamaSidecarState::default();
        let (job, _) = background
            .start("sess-doomed".to_string(), "request-doomed".to_string())
            .unwrap();
        let outcome = remove_project_records(&paths, &background, &sidecar, &doomed, true).unwrap();
        assert_eq!(outcome.sessions_trashed, 1);
        assert_eq!(outcome.sessions_detached, 0);
        assert!(background.is_cancel_requested(&job));

        let sessions = list_session_metadata(&paths).unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].session_id, "sess-kept");
        // Trashed, not destroyed — the confirm promises it is restorable.
        assert_eq!(list_trashed_session_metadata(&paths).unwrap().len(), 1);
        assert_eq!(list_project_records(&paths).unwrap().len(), 1);
        let loop_store: Value = serde_json::from_slice(
            &fs::read(paths.data_root.join("session-loops.json")).unwrap(),
        ).unwrap();
        let loop_sessions = loop_store["loops"]
            .as_array().unwrap()
            .iter()
            .filter_map(|record| record["sessionId"].as_str())
            .collect::<Vec<_>>();
        assert_eq!(loop_sessions, vec!["sess-kept"]);

        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn deleting_main_session_revokes_only_main_execution_containment() {
        let (root, paths) = test_paths("delete-main-containment");
        let project = root.join("workspace");
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join("keep.txt"), b"parent bytes\n").unwrap();
        let registered = ensure_project_registered(&paths, &project.to_string_lossy())
            .unwrap()
            .workspace_root;
        let parent = "sess-delete-main-containment";
        ensure_session(&paths, parent, "Delete Main containment").unwrap();
        set_session_workspace_root_raw(&paths, parent, Some(registered.clone())).unwrap();
        crate::workspace_assignment::update_session_workspace_policy(
            &paths,
            parent,
            1,
            false,
            false,
        )
        .unwrap();

        let binding = crate::workspace_assignment::bind_session_for_project_operation(
            &paths,
            parent,
            None,
            crate::workspace_assignment::ProjectOperation::Delegation,
        )
        .unwrap()
        .unwrap();
        let target = crate::worker_workspace::resolve_run_target_binding(&registered, None).unwrap();
        let lease = RunCapabilityLease {
            schema_version: RUN_CAPABILITY_LEASE_SCHEMA_VERSION,
            revision: 1,
            requested_profile: "execute".to_string(),
            requested_requirements: vec!["command_execute".to_string()],
            spawn_tool_ceiling: vec!["run_command".to_string()],
            authority_summary: vec!["project_read".to_string(), "command_execute".to_string()],
            workspace_requirement: RunWorkspaceRequirement::SharedProjectReadWrite,
            matrix_fingerprint: "f3-main-delete".to_string(),
            manifest_fingerprint_at_revision: "f3-main-delete".to_string(),
            pending_artifact_ref: String::new(),
            created_at: crate::worker_workspace::now_stamp_public(),
        };
        let sibling = create_run_session_with_authority(
            &paths,
            parent,
            "CODING",
            "shared sibling",
            Some(RunCreationAuthority {
                target: target.clone(),
                lease: lease.clone(),
            }),
        )
        .unwrap()
        .session_id()
        .to_string();
        crate::workspace_assignment::record_delegation_assignment(
            &paths,
            &sibling,
            &binding,
            crate::workspace_assignment::DelegationIsolationRequest::Omitted,
            &target,
            RunWorkspaceRequirement::SharedProjectReadWrite,
            lease.revision,
        )
        .unwrap();

        let main_assignment =
            crate::workspace_assignment::resolve_execution_assignment(&paths, parent).unwrap();
        let sibling_assignment =
            crate::workspace_assignment::resolve_execution_assignment(&paths, &sibling).unwrap();
        assert_eq!(main_assignment.workspace, sibling_assignment.workspace);
        let stable_account_sid = crate::agent_subprocess::generate_worker_workspace_sid()
            .expect("Windows stable-account cleanup regression needs a SID");
        let main_holder = crate::sandbox_account::SandboxOrdinaryAccessHolder::workspace(
            parent,
            &main_assignment.workspace.workspace_id,
            &main_assignment.workspace.incarnation,
        );
        let sibling_holder = crate::sandbox_account::SandboxOrdinaryAccessHolder::workspace(
            &sibling,
            &sibling_assignment.workspace.workspace_id,
            &sibling_assignment.workspace.incarnation,
        );
        let main_authorization =
            crate::workspace_assignment::WorkspaceGrantAuthorization::from_assignment(
                &main_assignment,
            )
            .unwrap();
        let sibling_authorization =
            crate::workspace_assignment::WorkspaceGrantAuthorization::from_assignment(
                &sibling_assignment,
            )
            .unwrap();
        crate::sandbox_account::acquire_sandbox_ordinary_access(
            &paths,
            &stable_account_sid,
            1,
            &main_holder,
            &main_assignment.effective_root,
            &main_authorization,
        )
        .unwrap();
        crate::sandbox_account::acquire_sandbox_ordinary_access(
            &paths,
            &stable_account_sid,
            1,
            &sibling_holder,
            &sibling_assignment.effective_root,
            &sibling_authorization,
        )
        .unwrap();
        assert_eq!(
            crate::sandbox_account::load_sandbox_ordinary_access_record(
                &paths.data_root,
                &main_assignment.effective_root,
            )
            .unwrap()
            .unwrap()
            .holders
            .len(),
            2
        );
        let main_launch = crate::worker_execution::prepare_worker_execution_launch_with_cancel(
            &paths,
            parent,
            crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
            &"1".repeat(64),
            &"a".repeat(64),
            None,
        )
        .unwrap()
        .unwrap();
        crate::worker_execution::finalize_execution_owner(
            &paths,
            &main_launch.owner_id,
            main_launch.owner_revision,
            crate::worker_execution::ExecutionFinalizationKind::LaunchFailedBeforeProcess,
            "test setup provisioned Main containment without spawning",
        )
        .unwrap();
        let sibling_launch = crate::worker_execution::prepare_worker_execution_launch_with_cancel(
            &paths,
            &sibling,
            crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
            &"2".repeat(64),
            &"b".repeat(64),
            None,
        )
        .unwrap()
        .unwrap();
        crate::worker_execution::finalize_execution_owner(
            &paths,
            &sibling_launch.owner_id,
            sibling_launch.owner_revision,
            crate::worker_execution::ExecutionFinalizationKind::LaunchFailedBeforeProcess,
            "test setup provisioned sibling containment without spawning",
        )
        .unwrap();
        let main_identity = crate::worker_execution::load_worker_containment_identity(&paths, parent)
            .unwrap()
            .unwrap();
        let sibling_identity =
            crate::worker_execution::load_worker_containment_identity(&paths, &sibling)
                .unwrap()
                .unwrap();
        assert_ne!(main_identity.workspace_sid, sibling_identity.workspace_sid);

        let background = crate::background_commands::BackgroundCommandState::default();
        let sidecar = crate::sidecar::LlamaSidecarState::default();
        let outcome =
            remove_project_records(&paths, &background, &sidecar, &registered, true).unwrap();
        assert_eq!(outcome.sessions_trashed, 1);
        assert!(
            crate::worker_execution::load_worker_containment_identity(&paths, parent)
                .unwrap()
                .is_none(),
            "Main containment identity must be revoked before its session is trashed"
        );
        assert!(
            crate::worker_execution::load_worker_containment_identity(&paths, &sibling)
                .unwrap()
                .is_some(),
            "deleting Main must not revoke a shared sibling's owner-specific containment"
        );
        let stable_access = crate::sandbox_account::load_sandbox_ordinary_access_record(
            &paths.data_root,
            &sibling_assignment.effective_root,
        )
        .unwrap()
        .expect("shared sibling must retain stable-account ordinary access");
        assert_eq!(stable_access.holders, vec![sibling_holder]);
        assert!(project.join("keep.txt").is_file(), "shared R remains user-owned and intact");

        crate::worker_execution::revoke_worker_containment_identity(&paths, &sibling).unwrap();
        crate::sandbox_account::release_all_sandbox_ordinary_access_for_owner(
            &paths.data_root,
            &sibling,
        )
        .unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    /// A folder that has been moved or deleted is exactly the entry most in need of
    /// removing, and canonicalising would fail on it.
    #[test]
    fn a_project_whose_folder_no_longer_exists_can_still_be_removed() {
        let (root, paths) = test_paths("missing");
        let project = root.join("workspace");
        fs::create_dir_all(&project).unwrap();
        let registered = ensure_project_registered(&paths, &project.to_string_lossy())
            .unwrap()
            .workspace_root;
        fs::remove_dir_all(&project).unwrap();

        let background = crate::background_commands::BackgroundCommandState::default();
        let sidecar = crate::sidecar::LlamaSidecarState::default();
        let outcome = remove_project_records(&paths, &background, &sidecar, &registered, false).unwrap();
        assert!(outcome.unregistered);
        assert!(list_project_records(&paths).unwrap().is_empty());

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reordering_persists_and_a_new_project_appends_without_resorting() {
        let (root, paths) = test_paths("reorder");
        let mut roots = Vec::new();
        for name in ["alpha", "bravo", "charlie"] {
            let dir = root.join(name);
            fs::create_dir_all(&dir).unwrap();
            roots.push(
                ensure_project_registered(&paths, &dir.to_string_lossy())
                    .unwrap()
                    .workspace_root,
            );
        }
        let label = |records: &[ProjectRecord]| -> Vec<String> {
            records
                .iter()
                .map(|record| {
                    record.workspace_root.replace('\\', "/").rsplit('/').next().unwrap().to_string()
                })
                .collect()
        };
        assert_eq!(label(&list_project_records(&paths).unwrap()), ["alpha", "bravo", "charlie"]);

        let desired = vec![roots[2].clone(), roots[0].clone(), roots[1].clone()];
        let reordered = reorder_project_records(&paths, &desired).unwrap();
        assert_eq!(label(&reordered), ["charlie", "alpha", "bravo"]);
        // Persisted, not just returned.
        assert_eq!(label(&list_project_records(&paths).unwrap()), ["charlie", "alpha", "bravo"]);

        // Adding must append, never re-sort — re-sorting would discard the order
        // the user just chose.
        let late = root.join("delta");
        fs::create_dir_all(&late).unwrap();
        ensure_project_registered(&paths, &late.to_string_lossy()).unwrap();
        assert_eq!(
            label(&list_project_records(&paths).unwrap()),
            ["charlie", "alpha", "bravo", "delta"]
        );

        // A stale client that has not seen `delta` must not drop it.
        let stale = vec![roots[1].clone(), roots[0].clone(), roots[2].clone()];
        assert_eq!(
            label(&reorder_project_records(&paths, &stale).unwrap()),
            ["bravo", "alpha", "charlie", "delta"]
        );

        fs::remove_dir_all(root).unwrap();
    }

    // Chat Run Ownership and Save Integrity §6 step 1 — the guard itself.
    // `save_session` is a `#[tauri::command]` needing an AppHandle, so the
    // decision is tested through the extracted helper it delegates to.
    #[test]
    fn revision_guard_rejects_only_a_moved_revision() {
        // Converted caller, nobody else wrote: proceed.
        assert!(check_revision_guard(Some(4), 4, "sess-guard").is_ok());
        // Unconverted caller: historical last-writer-wins is preserved, so a
        // stale-looking disk state must NOT fail.
        assert!(check_revision_guard(None, 9, "sess-guard").is_ok());
        // First write against a file that does not exist yet.
        assert!(check_revision_guard(Some(0), 0, "sess-guard").is_ok());

        // The motivating case: caller read revision 4, someone committed 5.
        let conflict = check_revision_guard(Some(4), 5, "sess-guard");
        assert!(matches!(
            conflict,
            Err(CommandError::SessionRevisionConflict(_))
        ));

        // A caller ahead of disk is equally a conflict, not a silent pass —
        // it means the file was replaced or rolled back underneath them.
        assert!(matches!(
            check_revision_guard(Some(7), 2, "sess-guard"),
            Err(CommandError::SessionRevisionConflict(_))
        ));
    }

    fn new_session_for_test(session_id: &str) -> SessionData {
        let now = Local::now().to_rfc3339();
        SessionData {
            session_id: session_id.to_string(),
            created_at: now.clone(),
            updated_at: now,
            main_agent_ordinal: None,
            main_agent_display_name: None,
            messages: Vec::new(),
            attention: Vec::new(),
            token_count: 0,
            context_size: 0,
            context_composition: None,
            session_usage: None,
            compact_boundary_message_count: 0,
            title: "Test".to_string(),
            title_locked: false,
            interaction_mode: "caveman".to_string(),
            permission_mode: default_session_permission_mode(),
            workspace_root: None,
            workspace_selection: Some(WorkspaceSelection::Unselected),
            project_id: None,
            edit_policy: default_edit_policy(),
            session_goal: None,
            session_goal_timer: None,
            pinned: false,
            archived: false,
            plan_first_armed: false,
            frontier_token_usage: None,
            frontier_cost: None,
            revision: 0,
            model_id: None,
            model_route: None,
            model_context_max: None,
            main_model_binding: None,
            subagent_model_binding: None,
            model_explicitly_unbound: false,
            composer_shared_subagent_override: false,
            soul_reasoning_preference_seeded: false,
            soul_model_fallback: Vec::new(),
            caveman_reasoning_effort: None,
            subagent_reasoning_effort: None,
            run: None,
            execution_hold: None,
            subagent_ordinals: HashMap::new(),
            agent_run_delivery: None,
            inbox: None,
        active_takeover_run_id: None,
            workspace_policy: None,
            workspace_assignment: None,
        }
    }

    // Chat Run Ownership §6.1 — the stamp follows the accounting.
    #[test]
    fn model_stamp_follows_the_accounting_it_describes() {
        let stamp = || {
            (
                Some("model-y".to_string()),
                Some("frontier".to_string()),
                Some(200_000),
            )
        };

        // No accounting and nothing on disk: stays unstamped, so the
        // model-change gate cannot fire on a session with nothing to
        // invalidate. This is the append-on-send case — session written before
        // inference ran.
        assert_eq!(resolve_model_stamp(0, 0, stamp(), None), (None, None, None));

        // Accounting present: the model that produced it is recorded.
        assert_eq!(resolve_model_stamp(500, 400, stamp(), None), stamp());

        // Context alone counts as accounting — a restored session can have
        // occupancy without fresh spend.
        assert_eq!(resolve_model_stamp(0, 400, stamp(), None), stamp());
    }

    #[test]
    fn a_metadata_only_save_never_erases_an_existing_stamp() {
        let (root, paths) = test_paths("stamp-preserve");
        let mut existing = new_session_for_test("sess-stamp-1");
        existing.token_count = 900;
        existing.model_id = Some("model-x".to_string());
        existing.model_route = Some("local".to_string());
        existing.model_context_max = Some(1_000_000);

        // A rename / pin / mode-switch save carries no accounting and names no
        // model. It must inherit, not clear: an unstamped session is treated as
        // safe to resume, so clearing here would silently disarm the gate.
        assert_eq!(
            resolve_model_stamp(0, 0, (None, None, None), Some(&existing)),
            (
                Some("model-x".to_string()),
                Some("local".to_string()),
                Some(1_000_000)
            )
        );

        // Accounting present but no model named — same reasoning.
        assert_eq!(
            resolve_model_stamp(50, 50, (None, None, None), Some(&existing)),
            (
                Some("model-x".to_string()),
                Some("local".to_string()),
                Some(1_000_000)
            )
        );

        // Accounting present and a new model named: the stamp moves.
        assert_eq!(
            resolve_model_stamp(
                50,
                50,
                (Some("model-y".to_string()), Some("frontier".to_string()), Some(200_000)),
                Some(&existing)
            ),
            (
                Some("model-y".to_string()),
                Some("frontier".to_string()),
                Some(200_000)
            )
        );

        fs::remove_dir_all(root).unwrap();
        let _ = paths;
    }

    // A session file written before this field existed must load as revision 0
    // rather than failing to parse, and must survive a round-trip.
    #[test]
    fn legacy_session_file_without_revision_loads_as_zero() {
        let (root, paths) = test_paths("legacy-revision");
        let legacy = serde_json::json!({
            "sessionId": "sess-legacy-rev-1",
            "createdAt": "2026-01-01T00:00:00+00:00",
            "updatedAt": "2026-01-01T00:00:00+00:00",
            "messages": [],
            "title": "Legacy",
            "interactionMode": "caveman",
        });
        let path = session_path(&paths, "sess-legacy-rev-1").unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, serde_json::to_string_pretty(&legacy).unwrap()).unwrap();

        let loaded = read_session_file(&path).unwrap();
        assert_eq!(loaded.revision, 0, "missing revision must default to 0");
        // And a legacy file is therefore writable by a converted caller that
        // states revision 0 — legacy sessions are not locked out.
        assert!(check_revision_guard(Some(0), loaded.revision, "sess-legacy-rev-1").is_ok());

        fs::remove_dir_all(root).unwrap();
    }

    // Frontier Cache and Token Accounting Spec v0.2 §15.4/§23.15 — a session
    // reload rebuilds `frontierTokenUsage` from the ledger rather than
    // trusting whatever was last cached in session JSON. Exercises the same
    // read-ledger + rebuild-projection composition `load_session` performs,
    // without going through the `#[tauri::command]` State plumbing.
    #[test]
    fn session_reload_rebuilds_frontier_usage_from_ledger() {
        let (root, paths) = test_paths("frontier-reconcile");
        let now = Local::now().to_rfc3339();
        let mut session = SessionData {
            session_id: "sess-frontier-1".to_string(),
            created_at: now.clone(),
            updated_at: now,
            main_agent_ordinal: None,
            main_agent_display_name: None,
            messages: Vec::new(),
            attention: Vec::new(),
            token_count: 500,
            context_size: 0,
            context_composition: None,
            session_usage: None,
            compact_boundary_message_count: 0,
            title: "Frontier reconcile test".to_string(),
            title_locked: false,
            interaction_mode: "caveman".to_string(),
            permission_mode: default_session_permission_mode(),
            workspace_root: None,
            workspace_selection: Some(WorkspaceSelection::Unselected),
            project_id: None,
            edit_policy: default_edit_policy(),
            session_goal: None,
            session_goal_timer: None,
            pinned: false,
            archived: false,
            plan_first_armed: false,
            frontier_token_usage: None,
            frontier_cost: None,
            revision: 0,
            model_id: None,
            model_route: None,
            model_context_max: None,
            main_model_binding: None,
            subagent_model_binding: None,
            model_explicitly_unbound: false,
            composer_shared_subagent_override: false,
            soul_reasoning_preference_seeded: false,
            soul_model_fallback: Vec::new(),
            caveman_reasoning_effort: None,
            subagent_reasoning_effort: None,
            run: None,
            execution_hold: None,
            subagent_ordinals: HashMap::new(),
            agent_run_delivery: None,
            inbox: None,
        active_takeover_run_id: None,
            workspace_policy: None,
            workspace_assignment: None,
        };
        write_session_atomic(&paths, &mut session).unwrap();

        let record = |usage_record_id: &str, total: u64| crate::frontier_usage::FrontierPassUsage {
            schema_version: crate::frontier_usage::FRONTIER_SCHEMA_VERSION,
            usage_record_id: usage_record_id.to_string(),
            session_id: Some(session.session_id.clone()),
            request_id: "req-1".to_string(),
            pass_index: 0,
            provider_request_id: None,
            provider_id: "anthropic".to_string(),
            api_family: "anthropic-messages".to_string(),
            requested_model_id: "claude-sonnet-5".to_string(),
            resolved_provider_id: None,
            resolved_model_id: None,
            service_tier: None,
            region: None,
            context_pricing_tier: None,
            input: crate::frontier_usage::FrontierInputUsage::unknown(),
            output: crate::frontier_usage::FrontierOutputUsage::unknown(),
            provider_total_tokens: crate::frontier_usage::TokenMetric::unknown(),
            provider_total_scope: None,
            total_processed_tokens: crate::frontier_usage::TokenMetric::reported(total),
            reconciliation_delta_tokens: None,
            unattributed_processed_tokens: crate::frontier_usage::TokenMetric::not_applicable(),
            billing_quantities: Vec::new(),
            cost: crate::frontier_usage::FrontierPassCost::unavailable(),
            quality: crate::frontier_usage::UsageRecordQuality::Provider,
            completion_state: crate::frontier_usage::FrontierPassCompletionState::Completed,
            model_facing_payload_tokens: None,
            retired_payload_tokens: None,
            raw_usage: None,
            pricing_snapshot_id: None,
            completed_at: "2026-07-19T00:00:00Z".to_string(),
        };
        crate::frontier_usage::append_pass(&paths, &session.session_id, &record("usage-a", 120))
            .unwrap();
        crate::frontier_usage::append_pass(&paths, &session.session_id, &record("usage-b", 80))
            .unwrap();

        // Same composition `load_session` runs: load ledger, rebuild
        // projection, and persist the reconciled result back.
        let loaded = crate::frontier_usage::load_ledger(&paths, &session.session_id).unwrap();
        assert_eq!(loaded.records.len(), 2);
        let rebuilt = crate::frontier_usage::rebuild_projection(&loaded.records);
        assert_eq!(rebuilt.total_processed_tokens, 200);
        assert_eq!(rebuilt.provider_pass_count, 2);

        let mut data = read_session_file(&session_path(&paths, &session.session_id).unwrap()).unwrap();
        // The all-route legacy counter must not be touched by frontier reconciliation.
        assert_eq!(data.token_count, 500);
        data.frontier_token_usage = Some(rebuilt);
        write_session_atomic(&paths, &mut data).unwrap();

        let reread = read_session_file(&session_path(&paths, &session.session_id).unwrap()).unwrap();
        assert_eq!(
            reread.frontier_token_usage.map(|u| u.total_processed_tokens),
            Some(200)
        );
        assert_eq!(reread.token_count, 500);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn persisted_session_project_becomes_the_runtime_project_root() {
        let (root, paths) = test_paths("session-root");
        let project = root.join("workspace");
        fs::create_dir_all(&project).unwrap();
        let registered = ensure_project_registered(&paths, &project.to_string_lossy()).unwrap();
        let now = Local::now().to_rfc3339();
        let mut session = SessionData {
            session_id: "sess-project-root-1".to_string(),
            created_at: now.clone(),
            updated_at: now,
            main_agent_ordinal: None,
            main_agent_display_name: None,
            messages: Vec::new(),
            attention: Vec::new(),
            token_count: 0,
            context_size: 0,
            context_composition: None,
            session_usage: None,
            compact_boundary_message_count: 0,
            title: "Project session".to_string(),
            title_locked: false,
            interaction_mode: "caveman".to_string(),
            permission_mode: default_session_permission_mode(),
            workspace_root: Some(registered.workspace_root.clone()),
            workspace_selection: Some(WorkspaceSelection::Project),
            project_id: None,
            edit_policy: default_edit_policy(),
            session_goal: None,
            session_goal_timer: None,
            pinned: false,
            archived: false,
            plan_first_armed: false,
            frontier_token_usage: None,
            frontier_cost: None,
            revision: 0,
            model_id: None,
            model_route: None,
            model_context_max: None,
            main_model_binding: None,
            subagent_model_binding: None,
            model_explicitly_unbound: false,
            composer_shared_subagent_override: false,
            soul_reasoning_preference_seeded: false,
            soul_model_fallback: Vec::new(),
            caveman_reasoning_effort: None,
            subagent_reasoning_effort: None,
            run: None,
            execution_hold: None,
            subagent_ordinals: HashMap::new(),
            agent_run_delivery: None,
            inbox: None,
        active_takeover_run_id: None,
            workspace_policy: None,
            workspace_assignment: None,
        };
        write_session_atomic(&paths, &mut session).unwrap();

        let resolved = session_project_root(&paths, &session.session_id)
            .unwrap()
            .expect("session should resolve its project root");
        assert_eq!(project_key(&resolved.to_string_lossy()), project_key(&registered.workspace_root));

        fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod project_identity_tests {
    use super::*;

    fn test_paths(label: &str) -> (tempfile::TempDir, CodeDwellerPaths) {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            root.path().join("data"),
            format!("project-identity-{label}"),
            root.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        (root, paths)
    }

    fn new_session(session_id: &str) -> SessionData {
        let now = Local::now().to_rfc3339();
        SessionData {
            session_id: session_id.to_string(),
            created_at: now.clone(),
            updated_at: now,
            main_agent_ordinal: None,
            main_agent_display_name: None,
            messages: Vec::new(),
            attention: Vec::new(),
            token_count: 0,
            context_size: 0,
            context_composition: None,
            session_usage: None,
            compact_boundary_message_count: 0,
            title: "Test".to_string(),
            title_locked: false,
            interaction_mode: default_interaction_mode(),
            permission_mode: default_session_permission_mode(),
            workspace_root: None,
            workspace_selection: Some(WorkspaceSelection::Unselected),
            project_id: None,
            edit_policy: default_edit_policy(),
            session_goal: None,
            session_goal_timer: None,
            pinned: false,
            archived: false,
            plan_first_armed: false,
            frontier_token_usage: None,
            frontier_cost: None,
            revision: 0,
            model_id: None,
            model_route: None,
            model_context_max: None,
            main_model_binding: None,
            subagent_model_binding: None,
            model_explicitly_unbound: false,
            composer_shared_subagent_override: false,
            soul_reasoning_preference_seeded: false,
            soul_model_fallback: Vec::new(),
            caveman_reasoning_effort: None,
            subagent_reasoning_effort: None,
            run: None,
            execution_hold: None,
            subagent_ordinals: HashMap::new(),
            agent_run_delivery: None,
            inbox: None,
        active_takeover_run_id: None,
            workspace_policy: None,
            workspace_assignment: None,
        }
    }

    #[test]
    fn legacy_rootless_session_loads_with_null_project_id() {
        let (_root, paths) = test_paths("legacy-rootless");
        let raw = serde_json::json!({
            "sessionId": "sess-legacy-project",
            "createdAt": "2026-01-01T00:00:00+00:00",
            "updatedAt": "2026-01-01T00:00:00+00:00",
            "messages": [],
            "title": "Legacy",
            "interactionMode": "caveman"
        });
        let path = session_path(&paths, "sess-legacy-project").unwrap();
        fs::write(&path, serde_json::to_string(&raw).unwrap()).unwrap();

        let loaded = read_session_file(&path).unwrap();
        assert_eq!(loaded.workspace_root, None);
        assert_eq!(loaded.project_id, None);
    }

    #[test]
    fn new_rootless_session_has_no_project_or_inherited_workspace_root() {
        let session = new_session("sess-rootless-project");
        assert_eq!(session.workspace_root, None);
        assert_eq!(session.project_id, None);
    }

    #[test]
    fn project_bound_session_migration_assigns_a_stable_project_id() {
        let (_root, paths) = test_paths("bound");
        let workspace = paths.source_root.join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        let mut session = new_session("sess-bound-project");
        session.workspace_root = Some(workspace.to_string_lossy().to_string());

        assert!(migrate_session_project_identity(&paths, &mut session).unwrap());
        let first = session.project_id.clone().expect("migration assigns project id");
        assert!(!first.trim().is_empty());
        write_session_atomic(&paths, &mut session).unwrap();

        let path = session_path(&paths, &session.session_id).unwrap();
        let mut reopened = read_session_file(&path).unwrap();
        let changed = migrate_session_project_identity(&paths, &mut reopened).unwrap();
        assert!(!changed);
        assert_eq!(reopened.project_id.as_deref(), Some(first.as_str()));
    }

    #[test]
    fn project_identity_is_not_reused_for_a_different_effective_root() {
        let (_root, paths) = test_paths("effective-root-binding");
        let root_a = paths.source_root.join("workspace-a");
        let root_b = paths.source_root.join("workspace-b");
        fs::create_dir_all(&root_a).unwrap();
        fs::create_dir_all(&root_b).unwrap();

        let mut session = new_session("sess-effective-root-binding");
        session.workspace_root = Some(root_a.to_string_lossy().to_string());
        session.project_id = Some("project-a".to_string());
        write_session_atomic(&paths, &mut session).unwrap();

        assert_eq!(
            session_project_id_for_workspace(
                &paths,
                &session.session_id,
                &root_a.to_string_lossy(),
            )
            .unwrap()
            .as_deref(),
            Some("project-a")
        );
        assert_eq!(
            session_project_id_for_workspace(
                &paths,
                &session.session_id,
                &root_b.to_string_lossy(),
            )
            .unwrap(),
            None,
            "a current effective root must never inherit another root's project identity"
        );

        let registered_b = ensure_project_registered(&paths, &root_b.to_string_lossy()).unwrap();
        let project_b = registered_b
            .project_id
            .clone()
            .expect("registered project B receives its own durable identity");
        assert_ne!(project_b, "project-a");
        assert_eq!(
            project_id_for_workspace_target(
                &paths,
                &session.session_id,
                &root_b.to_string_lossy(),
            )
            .unwrap(),
            project_b
        );
        assert_eq!(
            project_id_for_workspace_target(
                &paths,
                &session.session_id,
                &root_b.to_string_lossy(),
            )
            .unwrap(),
            project_b,
            "effective target identity is stable across repeated preflight"
        );
    }

    fn run_authority(workspace: &Path, project_id: Option<&str>) -> RunCreationAuthority {
        RunCreationAuthority {
            target: RunTargetBinding {
                schema_version: RUN_TARGET_BINDING_SCHEMA_VERSION,
                effective_workspace_root: workspace.to_string_lossy().to_string(),
                repository_root: Some(workspace.to_string_lossy().to_string()),
                selected_relative_scope: Some(String::new()),
                project_id: project_id.map(str::to_string),
            },
            lease: RunCapabilityLease {
                schema_version: RUN_CAPABILITY_LEASE_SCHEMA_VERSION,
                revision: 1,
                requested_profile: "inspect".to_string(),
                requested_requirements: vec!["project_read".to_string()],
                spawn_tool_ceiling: vec!["read_file".to_string()],
                authority_summary: vec!["project_read".to_string()],
                workspace_requirement: RunWorkspaceRequirement::SharedProjectReadOnly,
                matrix_fingerprint: "matrix-test".to_string(),
                manifest_fingerprint_at_revision: "manifest-test".to_string(),
                pending_artifact_ref: String::new(),
                created_at: Local::now().to_rfc3339(),
            },
        }
    }

    #[test]
    fn run_creation_persists_target_and_exact_lease_revision_before_execution() {
        let (_root, paths) = test_paths("run-authority-persist");
        let workspace = paths.source_root.join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        let mut parent = new_session("sess-run-authority-parent");
        parent.workspace_root = Some(workspace.to_string_lossy().to_string());
        parent.project_id = Some("project-authority".to_string());
        write_session_atomic(&paths, &mut parent).unwrap();

        let created = create_run_session_with_authority(
            &paths,
            &parent.session_id,
            "CODING",
            "inspect",
            Some(run_authority(&workspace, Some("project-authority"))),
        )
        .unwrap();
        let run_id = created.session_id().to_string();
        let persisted = read_agent_run(&paths, &run_id)
            .unwrap()
            .expect("delegated run is persisted");

        assert_eq!(persisted.status, RunStatus::WaitingCapacity);
        assert_eq!(persisted.target_binding.as_ref().unwrap().project_id.as_deref(), Some("project-authority"));
        let lease = persisted.capability_lease.expect("capability lease is persisted");
        assert_eq!(lease.revision, 1);
        assert_eq!(lease.spawn_tool_ceiling, vec!["read_file".to_string()]);
        assert!(
            !lease.pending_artifact_ref.trim().is_empty(),
            "backend must persist the run-owned pending artifact reference before execution"
        );
    }

    #[test]
    fn authoritative_run_requires_and_binds_exact_worker_result_before_review() {
        let (_root, paths) = test_paths("review-result-boundary");
        let workspace = paths.source_root.join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        let mut parent = new_session("sess-review-result-parent");
        parent.workspace_root = Some(workspace.to_string_lossy().to_string());
        parent.project_id = Some("project-review-result".to_string());
        write_session_atomic(&paths, &mut parent).unwrap();

        let created = create_run_session_with_authority(
            &paths,
            &parent.session_id,
            "RESEARCH",
            "inspect",
            Some(run_authority(&workspace, Some("project-review-result"))),
        )
        .unwrap();
        let run_id = created.session_id().to_string();
        mark_run_working(&paths, &run_id, "request-1", "answer-1").unwrap();

        let missing = complete_run_turn(
            &paths,
            &run_id,
            "request-1",
            None,
            PersistedMessage::agent_turn("answer-1", "assistant", "Done"),
            None,
        )
        .expect_err("authoritative run cannot enter review without a frozen result");
        assert!(matches!(
            missing,
            CommandError::SessionFailed(message)
                if message.contains("cannot enter ready_for_review without an immutable Worker Result")
        ));

        let run = read_agent_run(&paths, &run_id).unwrap().unwrap();
        let lease = run.capability_lease.as_ref().unwrap();
        let target = run.target_binding.as_ref().unwrap();
        crate::worker_results::WorkerResultStore::publish(
            &paths,
            &run_id,
            1,
            crate::worker_results::WorkerResultDraft {
                capability_lease_revision: lease.revision,
                target: crate::worker_results::WorkerResultTargetIdentity {
                    effective_workspace_root: target.effective_workspace_root.clone(),
                    repository_root: target.repository_root.clone(),
                    selected_relative_scope: target.selected_relative_scope.clone(),
                    project_id: target.project_id.clone(),
                    integration_target: None,
                },
                source_disposition:
                    crate::worker_results::WorkerResultSourceDisposition::NoSourceChanges,
                observed_source_revision: None,
                git_source_delta: None,
                evidence_references: vec!["request:request-1".to_string()],
                fallout_disposition: crate::worker_results::WorkerResultFalloutDisposition::None,
            },
            &[],
        )
        .unwrap();

        assert!(complete_run_turn(
            &paths,
            &run_id,
            "request-1",
            Some(1),
            PersistedMessage::agent_turn("answer-1", "assistant", "Done"),
            None,
        )
        .unwrap());
        let ready = read_agent_run(&paths, &run_id).unwrap().unwrap();
        assert_eq!(ready.status, RunStatus::ReadyForReview);
        assert_eq!(ready.review_result_revision, Some(1));
    }

    fn test_capability_transition(
        transition_id: &str,
        prior_status: RunStatus,
        prior_workspace_root: Option<String>,
        successor_lease: RunCapabilityLease,
    ) -> RunCapabilityTransition {
        let now = Local::now().to_rfc3339();
        RunCapabilityTransition {
            schema_version: RUN_CAPABILITY_TRANSITION_SCHEMA_VERSION,
            transition_id: transition_id.to_string(),
            from_revision: 1,
            to_revision: 2,
            requested_profile: "edit".to_string(),
            requested_requirements: vec!["project_read".to_string(), "source_write".to_string()],
            successor_lease: Some(successor_lease),
            prior_status,
            prior_workspace_root,
            prepared_workspace_root: None,
            state: RunCapabilityTransitionState::Requested,
            failure: None,
            created_at: now.clone(),
            updated_at: now,
        }
    }

    fn successor_edit_lease(active: &RunCapabilityLease) -> RunCapabilityLease {
        let mut successor = active.clone();
        successor.revision = 2;
        successor.requested_profile = "edit".to_string();
        successor.requested_requirements =
            vec!["project_read".to_string(), "source_write".to_string()];
        successor.spawn_tool_ceiling = vec!["read_file".to_string(), "write_file".to_string()];
        successor.authority_summary =
            vec!["project_read".to_string(), "source_write".to_string()];
        successor.workspace_requirement = RunWorkspaceRequirement::Isolated;
        successor.created_at = Local::now().to_rfc3339();
        successor
    }

    #[test]
    fn capability_transition_is_single_writer_and_commits_lease_with_route_atomically() {
        let (_root, paths) = test_paths("capability-transition-cas");
        let shared = paths.source_root.join("shared");
        let isolated = paths.source_root.join("isolated");
        fs::create_dir_all(&shared).unwrap();
        fs::create_dir_all(&isolated).unwrap();
        let mut parent = new_session("sess-transition-parent");
        parent.workspace_root = Some(shared.to_string_lossy().to_string());
        parent.project_id = Some("project-transition".to_string());
        write_session_atomic(&paths, &mut parent).unwrap();
        let created = create_run_session_with_authority(
            &paths,
            &parent.session_id,
            "CODING",
            "inspect",
            Some(run_authority(&shared, Some("project-transition"))),
        )
        .unwrap();
        let run_id = created.session_id().to_string();
        let initial = read_agent_run(&paths, &run_id).unwrap().unwrap();
        let active = initial.capability_lease.clone().unwrap();
        let successor = successor_edit_lease(&active);
        let prior_root = session_workspace_root(&paths, &run_id).unwrap();
        test_mutate_agent_run(&paths, &run_id, |run| {
            run.review_result_revision = Some(41);
        })
        .unwrap();

        begin_run_capability_transition(
            &paths,
            &run_id,
            test_capability_transition(
                "transition-one",
                initial.status,
                prior_root.clone(),
                successor.clone(),
            ),
        )
        .unwrap();
        assert!(run_capability_transition_pending(&paths, &run_id).unwrap());
        let second = begin_run_capability_transition(
            &paths,
            &run_id,
            test_capability_transition(
                "transition-two",
                initial.status,
                prior_root.clone(),
                successor.clone(),
            ),
        )
        .unwrap_err();
        assert!(format!("{second:?}").contains("already has a capability transition"));
        assert_eq!(session_workspace_root(&paths, &run_id).unwrap(), prior_root);
        assert_eq!(
            read_agent_run(&paths, &run_id)
                .unwrap()
                .unwrap()
                .capability_lease
                .unwrap()
                .revision,
            1
        );

        advance_run_capability_transition(
            &paths,
            &run_id,
            "transition-one",
            &[RunCapabilityTransitionState::Requested],
            RunCapabilityTransitionState::WorkspacePrepared,
            Some(&isolated.to_string_lossy()),
            None,
        )
        .unwrap();
        commit_run_capability_transition(
            &paths,
            &run_id,
            "transition-one",
            successor,
            Some(&isolated.to_string_lossy()),
        )
        .unwrap();

        let committed = read_agent_run(&paths, &run_id).unwrap().unwrap();
        assert_eq!(committed.capability_lease.as_ref().unwrap().revision, 2);
        assert_eq!(
            committed.review_result_revision,
            None,
            "successor authority must invalidate the prior lease's selected review result"
        );
        assert_eq!(
            committed.capability_transition.as_ref().unwrap().state,
            RunCapabilityTransitionState::LeaseCommitted
        );
        assert_eq!(
            session_workspace_root(&paths, &run_id).unwrap().as_deref(),
            Some(isolated.to_string_lossy().as_ref())
        );
        assert!(run_capability_transition_pending(&paths, &run_id).unwrap());

        let resumed = finish_run_capability_transition(&paths, &run_id, "transition-one").unwrap();
        assert_eq!(resumed.status, RunStatus::WaitingCapacity);
        assert_eq!(
            resumed.capability_transition.as_ref().unwrap().state,
            RunCapabilityTransitionState::Resumed
        );
        assert!(!run_capability_transition_pending(&paths, &run_id).unwrap());
        assert!(capability_transition_recovery_run_ids(&paths).contains(&run_id));
        set_run_status(&paths, &run_id, RunStatus::Stopped).unwrap();
        assert!(!capability_transition_recovery_run_ids(&paths).contains(&run_id),
            "a stopped run with an already-resumed transition must not retry startup scheduling");
    }

    #[test]
    fn failed_transition_keeps_old_lease_and_never_restores_fake_working_state() {
        let (_root, paths) = test_paths("capability-transition-failure");
        let shared = paths.source_root.join("shared");
        fs::create_dir_all(&shared).unwrap();
        let mut parent = new_session("sess-transition-failure-parent");
        parent.workspace_root = Some(shared.to_string_lossy().to_string());
        parent.project_id = Some("project-transition-failure".to_string());
        write_session_atomic(&paths, &mut parent).unwrap();
        let created = create_run_session_with_authority(
            &paths,
            &parent.session_id,
            "CODING",
            "inspect",
            Some(run_authority(&shared, Some("project-transition-failure"))),
        )
        .unwrap();
        let run_id = created.session_id().to_string();
        let active = read_agent_run(&paths, &run_id)
            .unwrap()
            .unwrap()
            .capability_lease
            .unwrap();
        set_run_status(&paths, &run_id, RunStatus::Working).unwrap();
        let prior_root = session_workspace_root(&paths, &run_id).unwrap();

        begin_run_capability_transition(
            &paths,
            &run_id,
            test_capability_transition(
                "transition-failed",
                RunStatus::Working,
                prior_root.clone(),
                successor_edit_lease(&active),
            ),
        )
        .unwrap();
        let failed = fail_run_capability_transition(
            &paths,
            &run_id,
            "transition-failed",
            "workspace provision failed",
        )
        .unwrap();

        assert_eq!(failed.status, RunStatus::WaitingCapacity);
        assert_eq!(failed.capability_lease.as_ref().unwrap().revision, 1);
        assert_eq!(
            failed.capability_transition.as_ref().unwrap().state,
            RunCapabilityTransitionState::Failed
        );
        assert_eq!(session_workspace_root(&paths, &run_id).unwrap(), prior_root);
        assert!(failed.active_request_id.is_none());
        assert!(!run_capability_transition_pending(&paths, &run_id).unwrap());
    }

    #[test]
    fn ordinary_run_status_changes_preserve_the_capability_lease_revision() {
        let (_root, paths) = test_paths("run-authority-stable");
        let workspace = paths.source_root.join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        let mut parent = new_session("sess-run-authority-stable-parent");
        parent.workspace_root = Some(workspace.to_string_lossy().to_string());
        parent.project_id = Some("project-authority-stable".to_string());
        write_session_atomic(&paths, &mut parent).unwrap();
        let created = create_run_session_with_authority(
            &paths,
            &parent.session_id,
            "CODING",
            "inspect",
            Some(run_authority(&workspace, Some("project-authority-stable"))),
        )
        .unwrap();
        let run_id = created.session_id().to_string();
        let before = read_agent_run(&paths, &run_id)
            .unwrap()
            .unwrap()
            .capability_lease
            .unwrap();

        mark_run_working(&paths, &run_id, "request-1", "answer-1").unwrap();
        set_run_status(&paths, &run_id, RunStatus::Correcting).unwrap();
        set_run_status(&paths, &run_id, RunStatus::Stopped).unwrap();

        let after = read_agent_run(&paths, &run_id)
            .unwrap()
            .unwrap()
            .capability_lease
            .unwrap();
        assert_eq!(after, before, "status/correction lifecycle must not silently create or widen a lease revision");
    }

    #[test]
    fn owner_append_is_idempotent_and_preserves_existing_session_data() {
        let (_root, paths) = test_paths("owner-append");
        let mut session = new_session("sess-owner-append");
        session.title = "Owner delivery".to_string();
        session.token_count = 42;
        write_session_atomic(&paths, &mut session).unwrap();

        let message = PersistedMessage::workflow_assistant(
            "workflow-message-1",
            "finished",
            1,
            Some(serde_json::json!({ "kind": "workflow_completed" })),
        );
        let appended = append_owned_assistant_message(
            &paths,
            &session.session_id,
            message.clone(),
        )
        .unwrap();
        assert_eq!(appended.messages.len(), 1);
        assert_eq!(appended.token_count, 42);
        assert_eq!(appended.title, "Owner delivery");

        let replay = append_owned_assistant_message(&paths, &session.session_id, message).unwrap();
        assert_eq!(replay.messages.len(), 1);
        assert_eq!(replay.messages[0].id, "workflow-message-1");
    }
}

#[cfg(test)]
mod timeline_persistence_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn generated_ui_state_round_trips_as_display_only_session_data() {
        let mut message = PersistedMessage::agent_turn("assistant-1", "assistant", "Answer");
        message.openui_state = Some(json!({ "0": { "$choice": "Quiet", "budget": 1200 } }));
        let json = serde_json::to_value(&message).expect("serialize");
        assert_eq!(json["openuiState"]["0"]["$choice"], "Quiet");
        let restored: PersistedMessage = serde_json::from_value(json).expect("deserialize");
        assert_eq!(
            restored.openui_state.unwrap()["0"]["budget"],
            1200
        );
    }

    fn message_json_with_timeline(timeline: serde_json::Value) -> serde_json::Value {
        json!({
            "id": "assistant-1",
            "role": "assistant",
            "content": "done",
            "toolTimeline": timeline,
        })
    }

    fn valid_timeline_json() -> serde_json::Value {
        json!({
            "schemaVersion": 1,
            "host": { "messageId": "assistant-1", "source": "chat", "requestId": "chat-req-1" },
            "items": [{
                "kind": "toolGroup",
                "id": "group-1",
                "title": "Read 1 file",
                "tools": [{
                    "toolCallId": "call-1",
                    "toolName": "read_file",
                    "status": "success",
                    "target": { "path": "E:\\src\\main.ts", "summary": "Read main.ts" },
                    "correlation": { "toolCallId": "call-1", "hostMessageId": "assistant-1" }
                }]
            }]
        })
    }

    fn parse_message(value: serde_json::Value) -> PersistedMessage {
        serde_json::from_value(value).expect("message must deserialize")
    }

    // ---- Save concurrency: a stale renderer copy may never erase a backend
    // append. These exercise `commit_session_save`, which is the whole of the
    // renderer save path minus its Tauri edges.

    fn save_paths(label: &str) -> (PathBuf, CodeDwellerPaths) {
        let root = std::env::temp_dir()
            .join(format!("code-dweller-save-race-{label}-{}", unique_stamp()));
        let paths =
            CodeDwellerPaths::from_roots(root.clone(), "test".to_string(), root.clone());
        paths.ensure_directories().unwrap();
        (root, paths)
    }

    /// A renderer save payload carrying exactly these message ids.
    fn save_input(
        session_id: &str,
        message_ids: &[&str],
        expected_revision: Option<u64>,
    ) -> SessionSaveInput {
        let messages: Vec<serde_json::Value> = message_ids
            .iter()
            .map(|id| json!({ "id": id, "role": "user", "content": format!("text {id}") }))
            .collect();
        serde_json::from_value(json!({
            "sessionId": session_id,
            "messages": messages,
            "expectedRevision": expected_revision,
        }))
        .expect("save input must deserialize")
    }

    fn message_ids_on_disk(paths: &CodeDwellerPaths, session_id: &str) -> Vec<String> {
        let path = session_path(paths, session_id).unwrap();
        read_session_file(&path)
            .unwrap()
            .messages
            .iter()
            .map(|message| message.id.clone())
            .collect()
    }

    fn queued_followup_after_stalled_run(
        paths: &CodeDwellerPaths,
        vault: &crate::secret_vault::SecretVault,
        session_id: &str,
    ) -> String {
        let original: SessionSaveInput = serde_json::from_value(json!({
            "sessionId": session_id,
            "messages": [
                {"id":"user-first", "role":"user", "content":"Central Park route?"},
                {"id":"assistant-first", "role":"assistant", "content":"original response"}
            ]
        })).unwrap();
        commit_session_save(paths, vault, original).unwrap();
        let mut stored = read_session_file(&session_path(paths, session_id).unwrap()).unwrap();
        stored.messages.push(parse_message(json!({
            "id":"user-followup", "role":"user", "content":"are you stuck?"
        })));
        let mut input = crate::session_inbox::new_item(
            crate::session_inbox::InputKind::Human,
            session_id,
            "are you stuck?",
        );
        input.message_id = Some("user-followup".to_string());
        input.priority = crate::session_inbox::InputPriority::Now;
        input.state = crate::session_inbox::InputState::QueuedToRequest {
            request_id: "cancelled-run".to_string(),
            leased_at: "before-cancellation".to_string(),
            already_in_context: false,
        };
        let item_id = input.item_id.clone();
        stored.inbox = Some(crate::session_inbox::SessionInbox {
            items: vec![input],
            ..Default::default()
        });
        write_session_atomic(paths, &mut stored).unwrap();
        item_id
    }

    #[test]
    fn editing_earlier_prompt_retires_cancelled_followup_without_replaying_it() {
        let (root, paths) = save_paths("rewind-discard-injected-followup");
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        let session_id = "sess-rewind-injected";
        let item_id = queued_followup_after_stalled_run(&paths, &vault, session_id);
        // The original steer was leased but the run was cancelled; it is unread.
        crate::session_inbox::release_leases_for_request(
            &paths, session_id, "cancelled-run",
        ).unwrap();
        let unread = crate::session_inbox::unread_items(&paths, session_id).unwrap();
        assert_eq!(unread.len(), 1);
        assert_eq!(unread[0].item_id, item_id);

        let prior = read_session_file(&session_path(&paths, session_id).unwrap()).unwrap();
        // Ordinary saves still protect unread messages against omission.
        let normal: SessionSaveInput = serde_json::from_value(json!({
            "sessionId": session_id,
            "expectedRevision": prior.revision,
            "messages": [{"id":"user-first", "role":"user", "content":"Central Park route?"}]
        })).unwrap();
        let normal_saved = commit_session_save(&paths, &vault, normal).unwrap();
        assert!(normal_saved.messages.iter().any(|m| m.id == "user-followup"));

        // Edit the FIRST prompt, retrying the identical text as in the repro.
        let rewrite: SessionSaveInput = serde_json::from_value(json!({
            "sessionId": session_id,
            "expectedRevision": normal_saved.revision,
            "rewindFromMessageId": "user-first",
            "messages": [
                {"id":"user-first", "role":"user", "content":"Central Park route?"},
                {"id":"assistant-retry", "role":"assistant", "content":"fresh answer"}
            ]
        })).unwrap();
        let rewritten = commit_session_save(&paths, &vault, rewrite).unwrap();
        assert_eq!(rewritten.messages.iter().map(|m|m.id.as_str()).collect::<Vec<_>>(),
            vec!["user-first", "assistant-retry"]);
        assert!(crate::session_inbox::unread_items(&paths, session_id).unwrap().is_empty());
        let ledger = read_session_inbox(&paths, session_id).unwrap();
        assert!(ledger.items.is_empty());
        assert!(ledger.retired_keys.contains(&"msg:user-followup".to_string()));
        assert!(ledger.deleted_queued_message_ids.contains(&"user-followup".to_string()));

        // A later stale metadata/transcript save cannot resurrect that bubble.
        let stale: SessionSaveInput = serde_json::from_value(json!({
            "sessionId": session_id,
            "messages": [
                {"id":"user-first", "role":"user", "content":"Central Park route?"},
                {"id":"user-followup", "role":"user", "content":"are you stuck?"},
                {"id":"assistant-retry", "role":"assistant", "content":"fresh answer"}
            ]
        })).unwrap();
        let after_stale = commit_session_save(&paths, &vault, stale).unwrap();
        assert!(!after_stale.messages.iter().any(|m| m.id == "user-followup"));
        assert!(crate::session_inbox::unread_items(&paths, session_id).unwrap().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rewind_rejects_live_leases_and_revisionless_destructive_saves() {
        let (root, paths) = save_paths("rewind-reject-active-followup");
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        let session_id = "sess-rewind-guard";
        queued_followup_after_stalled_run(&paths, &vault, session_id);
        let before = read_session_file(&session_path(&paths, session_id).unwrap()).unwrap();
        let make_rewrite = |revision: Option<u64>| -> SessionSaveInput {
            serde_json::from_value(json!({
                "sessionId": session_id,
                "expectedRevision": revision,
                "rewindFromMessageId": "user-first",
                "messages": [{"id":"user-first", "role":"user", "content":"same prompt"}]
            })).unwrap()
        };
        assert!(commit_session_save(&paths, &vault, make_rewrite(None)).is_err());
        assert!(commit_session_save(&paths, &vault, make_rewrite(Some(before.revision))).is_err());
        assert_eq!(message_ids_on_disk(&paths, session_id),
            vec!["user-first", "assistant-first", "user-followup"]);
        let inbox = read_session_inbox(&paths, session_id).unwrap();
        assert_eq!(inbox.items.len(), 1);
        assert!(matches!(inbox.items[0].state,
            crate::session_inbox::InputState::QueuedToRequest { .. }));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn tier16_catalog_lists_valid_sessions() {
        let (root, paths) = save_paths("tier16-catalog-valid");
        ensure_session(&paths, "sess-tier16-valid", "Valid session").unwrap();

        let ordinary = list_session_metadata(&paths).unwrap();
        let all = list_all_session_metadata(&paths).unwrap();
        assert_eq!(ordinary.len(), 1);
        assert_eq!(ordinary[0].session_id, "sess-tier16-valid");
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].session_id, "sess-tier16-valid");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn tier16_catalog_missing_session_directory_is_empty() {
        let (root, mut paths) = save_paths("tier16-catalog-missing");
        paths.sessions = root.join("missing-sessions");

        assert!(list_session_metadata(&paths).unwrap().is_empty());
        assert!(list_all_session_metadata(&paths).unwrap().is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    fn assert_tier16_catalog_rejects_bytes(label: &str, bytes: &[u8]) {
        let (root, paths) = save_paths(label);
        ensure_session(&paths, "sess-tier16-valid", "Valid session").unwrap();
        let corrupt_path = session_path(&paths, "sess-tier16-corrupt").unwrap();
        fs::write(&corrupt_path, bytes).unwrap();

        for result in [list_session_metadata(&paths), list_all_session_metadata(&paths)] {
            let error = result.expect_err("corrupt session must not disappear from the catalog");
            let message = match error {
                CommandError::SessionFailed(message) => message,
                other => panic!("unexpected catalog error: {other:?}"),
            };
            assert!(message.contains("sess-tier16-corrupt.json"));
        }
        assert_eq!(fs::read(&corrupt_path).unwrap(), bytes);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn tier16_catalog_malformed_json_is_not_silently_omitted() {
        assert_tier16_catalog_rejects_bytes("tier16-catalog-json", b"{ not session json");
    }

    #[test]
    fn tier16_catalog_invalid_utf8_is_not_silently_omitted() {
        assert_tier16_catalog_rejects_bytes("tier16-catalog-utf8", &[0xff, 0xfe, 0x80]);
    }

    #[test]
    fn tier16_recovery_does_not_treat_decode_failure_as_no_session() {
        let (root, paths) = save_paths("tier16-recovery-corrupt");
        let session_id = "sess-tier16-corrupt";
        let path = session_path(&paths, session_id).unwrap();
        let corrupt = b"{ broken run and inbox";
        fs::write(&path, corrupt).unwrap();

        assert!(matches!(
            agent_runs_for_parent(&paths, "sess-tier16-parent"),
            Err(CommandError::SessionFailed(_))
        ));
        assert!(matches!(
            read_session_inbox(&paths, session_id),
            Err(CommandError::SessionFailed(_))
        ));
        assert!(matches!(
            live_agent_run_count(&paths),
            Err(CommandError::SessionFailed(_))
        ));
        assert!(boot_wake_set(&paths).contains(&session_id.to_string()));
        assert!(sessions_owing_turns(&paths).contains(&session_id.to_string()));
        assert!(sessions_with_interrupted_input(&paths).contains(&session_id.to_string()));
        assert_eq!(fs::read(&path).unwrap(), corrupt);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn tier16_recovery_does_not_cache_valid_runs_over_decode_failure() {
        let (root, paths) = save_paths("tier16-recovery-index-corrupt");
        let parent_id = "sess-tier16-parent";
        ensure_session(&paths, parent_id, "Parent").unwrap();
        create_legacy_run_session_fixture(&paths, parent_id, "CODING", "Valid run").unwrap();
        let corrupt_id = "sess-tier16-corrupt";
        fs::write(
            session_path(&paths, corrupt_id).unwrap(),
            b"{ broken sibling run",
        )
        .unwrap();

        assert!(boot_wake_set(&paths).contains(&corrupt_id.to_string()));
        assert!(matches!(
            agent_runs_for_parent(&paths, parent_id),
            Err(CommandError::SessionFailed(_))
        ));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn tier16_malformed_timeline_load_keeps_durable_evidence() {
        let (root, paths) = save_paths("tier16-timeline-corrupt");
        let session_id = "sess-tier16-timeline";
        ensure_session(&paths, session_id, "Timeline").unwrap();
        let path = session_path(&paths, session_id).unwrap();
        let mut raw: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let mut invalid = valid_timeline_json();
        invalid["items"][0]["tools"][0]["status"] = json!("broken_status");
        raw["messages"] = json!([message_json_with_timeline(invalid)]);
        let bytes = serde_json::to_vec_pretty(&raw).unwrap();
        fs::write(&path, &bytes).unwrap();

        let loaded = read_session_file(&path).expect("one bad timeline must not brick the session");
        assert!(loaded.messages[0].tool_timeline.is_none());
        let quarantine = paths.sessions.join(".quarantine");
        assert!(fs::read_dir(&quarantine).unwrap().any(|entry| {
            fs::read(entry.unwrap().path()).unwrap() == bytes
        }));

        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        commit_session_save(&paths, &vault, save_input(session_id, &["assistant-1"], None))
            .unwrap();
        assert!(fs::read_dir(&quarantine).unwrap().any(|entry| {
            fs::read(entry.unwrap().path()).unwrap() == bytes
        }));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn tier16_valid_timeline_save_reload_is_unchanged() {
        let (root, paths) = save_paths("tier16-timeline-valid");
        let session_id = "sess-tier16-valid-timeline";
        let timeline = valid_timeline_json();
        let input: SessionSaveInput = serde_json::from_value(json!({
            "sessionId": session_id,
            "messages": [message_json_with_timeline(timeline.clone())],
        }))
        .unwrap();
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();

        commit_session_save(&paths, &vault, input).unwrap();
        let loaded = read_session_file(&session_path(&paths, session_id).unwrap()).unwrap();
        assert_eq!(
            serde_json::to_value(loaded.messages[0].tool_timeline.as_ref().unwrap()).unwrap(),
            timeline
        );
        assert!(!paths.sessions.join(".quarantine").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn persisted_corruption_save_missing_session_keeps_first_save_behavior() {
        let (root, paths) = save_paths("corruption-missing");
        let session_id = "sess-corruption-missing";
        let path = session_path(&paths, session_id).unwrap();
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        assert!(!path.exists());

        let saved = commit_session_save(&paths, &vault, save_input(session_id, &["A"], None))
            .expect("missing session permits first save");
        assert_eq!(saved.session_id, session_id);
        assert!(path.is_file());
        assert_eq!(message_ids_on_disk(&paths, session_id), vec!["A".to_string()]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn untrusted_vault_opens_redacted_session_view_without_touching_original_and_blocks_save() {
        let (root, paths) = save_paths("degraded-vault-session-view");
        let session_id = "sess-degraded-vault-view";
        ensure_session(&paths, session_id, "Preserved original chat").unwrap();
        let path = session_path(&paths, session_id).unwrap();
        let mut saved = read_session_file(&path).unwrap();
        saved.messages = serde_json::from_value(json!([{
            "id": "user-1",
            "role": "user",
            "content": "Read this AWS key AKIAIOSFODNN7EXAMPLE",
            "attachments": {"apiKey": "AKIAIOSFODNN7EXAMPLE"},
            "nativeToolTranscript": [{"output": "AKIAIOSFODNN7EXAMPLE"}]
        }])).unwrap();
        write_session_atomic(&paths, &mut saved).unwrap();
        let original_bytes = fs::read(&path).unwrap();
        let vault_index = paths.config.join("secret-vault-index.json");
        fs::create_dir_all(&paths.config).unwrap();
        fs::write(&vault_index, vec![0u8; 2048]).unwrap();
        let vault = crate::secret_vault::SecretVault::new(vault_index);
        assert!(vault.index_is_untrusted());

        let displayed = inspect_session_with_untrusted_vault(&path).unwrap();
        assert_eq!(displayed.title, "Preserved original chat");
        let body = serde_json::to_string(&displayed.messages).unwrap();
        assert!(!body.contains("AKIAIOSFODNN7EXAMPLE"));
        assert!(body.contains("[REDACTED SECRET]"));
        assert_eq!(fs::read(&path).unwrap(), original_bytes);

        let rejected = commit_session_save(&paths, &vault, save_input(session_id, &["new-turn"], None));
        assert!(format!("{:?}", rejected.unwrap_err()).contains("read-only"));
        assert_eq!(fs::read(&path).unwrap(), original_bytes);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn persisted_corruption_save_valid_session_keeps_backend_owned_state() {
        let (root, paths) = save_paths("corruption-valid");
        let session_id = "sess-corruption-valid";
        let path = session_path(&paths, session_id).unwrap();
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        ensure_session(&paths, session_id, "Existing").unwrap();
        let mut existing = read_session_file(&path).unwrap();
        existing.caveman_reasoning_effort = Some("high".to_string());
        write_session_atomic(&paths, &mut existing).unwrap();
        let expected = read_session_file(&path).unwrap();

        let saved = commit_session_save(
            &paths,
            &vault,
            save_input(session_id, &["A"], Some(expected.revision)),
        ).expect("valid session saves normally");
        assert_eq!(saved.caveman_reasoning_effort, expected.caveman_reasoning_effort);
        assert_eq!(saved.workspace_policy, expected.workspace_policy);
        assert_eq!(saved.workspace_assignment, expected.workspace_assignment);
        assert!(saved.revision > expected.revision);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn persisted_corruption_save_malformed_session_preserves_bytes() {
        let (root, paths) = save_paths("corruption-malformed");
        let session_id = "sess-corruption-malformed";
        let path = session_path(&paths, session_id).unwrap();
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        let corrupt = b"{ not valid session json";
        fs::write(&path, corrupt).unwrap();

        // No revision guard: this used to accept corruption as a new session.
        let result = commit_session_save(&paths, &vault, save_input(session_id, &["A"], None));
        assert!(matches!(result, Err(CommandError::SessionFailed(_))));
        assert_eq!(fs::read(&path).unwrap(), corrupt);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn persisted_corruption_save_unreadable_text_preserves_bytes() {
        let (root, paths) = save_paths("corruption-unreadable-text");
        let session_id = "sess-corruption-unreadable-text";
        let path = session_path(&paths, session_id).unwrap();
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        // Invalid UTF-8 deterministically makes read_to_string fail with an
        // I/O error on every platform, without altering filesystem ACLs.
        let unreadable = [0xff, 0xfe, 0x80];
        fs::write(&path, unreadable).unwrap();

        let result = commit_session_save(&paths, &vault, save_input(session_id, &["A"], None));
        assert!(matches!(result, Err(CommandError::SessionFailed(_))));
        assert_eq!(fs::read(&path).unwrap(), unreadable);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn persisted_corruption_save_non_file_target_preserves_evidence() {
        let (root, paths) = save_paths("corruption-non-file");
        let session_id = "sess-corruption-non-file";
        let path = session_path(&paths, session_id).unwrap();
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        fs::create_dir(&path).unwrap();
        let evidence = path.join("evidence");
        fs::write(&evidence, b"leave intact").unwrap();

        let result = commit_session_save(&paths, &vault, save_input(session_id, &["A"], None));
        assert!(matches!(result, Err(CommandError::SessionFailed(_))));
        assert!(path.is_dir());
        assert_eq!(fs::read(&evidence).unwrap(), b"leave intact");
        fs::remove_dir_all(root).unwrap();
    }

    /// THE regression. Backend appends C while the renderer still holds A,B;
    /// the renderer's save must not be able to delete C.
    ///
    /// This failed before `write_session_atomic` owned the revision bump: the
    /// append left the counter frozen, so the stale payload's
    /// `expectedRevision` still compared equal and the guard waved it through.
    #[test]
    fn a_backend_append_makes_a_stale_renderer_save_a_conflict_instead_of_a_deletion() {
        let (_root, paths) = save_paths("stale");
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        let session_id = "sess-save-race-1";
        ensure_session(&paths, session_id, "Race").unwrap();

        // Renderer establishes A, B and reads the revision back.
        let saved =
            commit_session_save(&paths, &vault, save_input(session_id, &["A", "B"], None)).unwrap();
        let renderer_revision = saved.revision;

        // Backend appends C. The renderer knows nothing about it.
        append_run_message(
            &paths,
            session_id,
            PersistedMessage::agent_turn("C", "assistant", "backend-authored"),
        )
        .unwrap();
        assert_eq!(
            message_ids_on_disk(&paths, session_id),
            vec!["A", "B", "C"],
            "precondition: the append reached disk"
        );

        // The stale save must be refused.
        let conflict = commit_session_save(
            &paths,
            &vault,
            save_input(session_id, &["A", "B"], Some(renderer_revision)),
        );
        assert!(
            matches!(conflict, Err(CommandError::SessionRevisionConflict(_))),
            "a save built before the append must be rejected, got {conflict:?}"
        );
        assert_eq!(
            message_ids_on_disk(&paths, session_id),
            vec!["A", "B", "C"],
            "the backend-authored message must survive the rejected save"
        );
    }

    /// The guard must reject only STALE saves. A renderer that re-reads after
    /// the conflict and saves against the current revision has to succeed, or
    /// the fix would simply wedge the app.
    #[test]
    fn a_save_stating_the_current_revision_succeeds_and_keeps_the_appended_message() {
        let (_root, paths) = save_paths("fresh");
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        let session_id = "sess-save-race-2";
        ensure_session(&paths, session_id, "Race").unwrap();
        commit_session_save(&paths, &vault, save_input(session_id, &["A", "B"], None)).unwrap();
        append_run_message(
            &paths,
            session_id,
            PersistedMessage::agent_turn("C", "assistant", "backend-authored"),
        )
        .unwrap();

        // Re-read (what the frontend does on conflict), then save the merged list.
        let path = session_path(&paths, session_id).unwrap();
        let current = read_session_file(&path).unwrap().revision;
        let saved = commit_session_save(
            &paths,
            &vault,
            save_input(session_id, &["A", "B", "C"], Some(current)),
        )
        .unwrap();

        assert_eq!(message_ids_on_disk(&paths, session_id), vec!["A", "B", "C"]);
        assert!(
            saved.revision > current,
            "a committed save must advance the revision it was written against"
        );
    }

    #[test]
    fn a_renderer_save_cannot_undo_a_queued_edit_or_resurrect_a_removed_bubble() {
        let (_root, paths) = save_paths("queued-mutation-save-guard");
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        let id = "sess-queued-mutation-save-guard";
        ensure_session(&paths, id, "Chat").unwrap();
        let mut item = crate::session_inbox::new_item(
            crate::session_inbox::InputKind::Human, id, "old words",
        );
        item.message_id = Some("user-queued".to_string());
        let (outcome, _, _, _) = commit_queued_human_input(
            &paths, id, item, "user-queued", "old words", None, None, None,
        ).unwrap();
        let item_id = outcome.item_id().unwrap();
        let (edit_revision, _) = mutate_pending_human_input(
            &paths, id, item_id, "user-queued", "old words", Some("new words"), None,
        ).unwrap();

        // Simulate a renderer snapshot prepared before the edit but saving
        // after it learned the current revision (e.g., conflict recovery).
        let mut stale = save_input(id, &["user-queued"], Some(edit_revision));
        stale.messages[0].content = "old words".to_string();
        commit_session_save(&paths, &vault, stale).unwrap();
        let disk = read_session_file(&session_path(&paths, id).unwrap()).unwrap();
        assert_eq!(disk.messages[0].content, "new words");

        let (delete_revision, _) = mutate_pending_human_input(
            &paths, id, item_id, "user-queued", "new words", None, None,
        ).unwrap();
        let stale_again = save_input(id, &["user-queued"], Some(delete_revision));
        commit_session_save(&paths, &vault, stale_again).unwrap();
        assert!(message_ids_on_disk(&paths, id).is_empty(),
            "a delayed renderer save must never restore deleted queued input");
    }

    /// Every durable write moves the counter — not just the renderer's own
    /// save path. Without this the guard is blind to precisely the writes it
    /// needs to see.
    #[test]
    /// `revision` versions the MESSAGE ARRAY, and only that.
    ///
    /// Both halves of this matter and they pull in opposite directions. A
    /// message append MUST move it, or a stale renderer save silently deletes
    /// the appended message — the bug this counter exists to catch. A
    /// side-channel write must NOT move it: run status, custody and inbox
    /// bookkeeping all rewrite the file without touching a message, and
    /// `save_session` carries every one of them forward from disk rather than
    /// accepting them from the renderer. Bumping for those would invalidate a
    /// renderer copy over state it neither holds nor can conflict with, and
    /// turn every ordinary turn into a save conflict.
    fn the_revision_tracks_message_changes_and_nothing_else() {
        let (_root, paths) = save_paths("bump");
        let session_id = "sess-save-race-3";
        ensure_session(&paths, session_id, "Race").unwrap();
        let path = session_path(&paths, session_id).unwrap();
        let start = read_session_file(&path).unwrap().revision;

        append_run_message(
            &paths,
            session_id,
            PersistedMessage::agent_turn("m1", "assistant", "one"),
        )
        .unwrap();
        let after_append = read_session_file(&path).unwrap().revision;
        assert!(
            after_append > start,
            "appending a message must move the revision — otherwise a stale save deletes it"
        );

        set_session_active_takeover_run_id(&paths, session_id, Some("sess-run-x".to_string()))
            .unwrap();
        assert_eq!(
            read_session_file(&path).unwrap().revision,
            after_append,
            "custody is backend-owned side-channel state; it must not invalidate a renderer copy"
        );

        set_run_status_is_side_channel(&paths, session_id, after_append);
    }

    /// Reconciling a session on load is a READ. It may rewrite the file —
    /// rebuilding the frontier projection, assigning a project id — but it
    /// changes no message, so it must not advance the message revision.
    ///
    /// `frontier_changed` is set on every load of any session with a non-empty
    /// ledger, so this was not a corner case: merely OPENING a conversation
    /// bumped the counter, and a renderer that reconciled without adopting the
    /// new number was stale purely from having read.
    #[test]
    fn reconciling_a_session_on_load_does_not_move_the_message_revision() {
        let (_root, paths) = save_paths("loadrev");
        let session_id = "sess-load-rev";
        ensure_session(&paths, session_id, "Chat").unwrap();
        append_run_message(
            &paths,
            session_id,
            PersistedMessage::agent_turn("m1", "assistant", "hello"),
        )
        .unwrap();
        let path = session_path(&paths, session_id).unwrap();
        let before = read_session_file(&path).unwrap().revision;

        // Exercise the side-channel branch load_session takes when only the
        // frontier projection or project identity changed.
        let mut data = read_session_file(&path).unwrap();
        data.project_id = Some(generate_project_id());
        write_session_side_channel(&paths, &mut data).unwrap();

        assert_eq!(
            read_session_file(&path).unwrap().revision,
            before,
            "reconciliation is not a transcript change; bumping here makes a reader stale"
        );
    }

    /// Split out only to keep the assertion above readable.
    fn set_run_status_is_side_channel(
        paths: &CodeDwellerPaths,
        session_id: &str,
        expected: u64,
    ) {
        let path = session_path(paths, session_id).unwrap();
        crate::session_inbox::enqueue(
            paths,
            session_id,
            crate::session_inbox::new_item(
                crate::session_inbox::InputKind::Workflow,
                session_id,
                "runtime fact",
            ),
        )
        .unwrap();
        assert_eq!(
            read_session_file(&path).unwrap().revision,
            expected,
            "queueing runtime state is not a transcript change"
        );
    }

    /// The inbox is backend-owned. A renderer save is not allowed to un-park a
    /// message a person typed while the agent was busy.
    #[test]
    fn a_renderer_save_cannot_erase_parked_input() {
        let (_root, paths) = save_paths("inbox");
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        let session_id = "sess-save-race-4";
        ensure_session(&paths, session_id, "Race").unwrap();

        let item = crate::session_inbox::new_item(
            crate::session_inbox::InputKind::Human,
            session_id,
            "parked while busy",
        );
        crate::session_inbox::enqueue(&paths, session_id, item).unwrap();

        let path = session_path(&paths, session_id).unwrap();
        let current = read_session_file(&path).unwrap().revision;
        commit_session_save(
            &paths,
            &vault,
            save_input(session_id, &["A"], Some(current)),
        )
        .unwrap();

        let inbox = read_session_inbox(&paths, session_id).unwrap();
        assert_eq!(
            inbox.unread().len(),
            1,
            "unread input must survive a renderer save that knows nothing about it"
        );
    }

    #[test]
    fn user_secret_is_absent_from_persisted_session_json() {
        // F3 durable-write invariant: a sent user secret (in content or an
        // attachment) must be replaced by an opaque handle before serialization,
        // regardless of what the renderer sent.
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        let mut messages = vec![parse_message(json!({
            "id": "m1",
            "role": "user",
            "content": "deploy with AKIAIOSFODNN7EXAMPLE then continue",
            "attachments": [{ "text": "stripe sk_live_abcdef0123456789ABCD here" }],
        }))];
        let changed = sanitize_persisted_messages(&mut messages, &vault).unwrap();
        assert!(changed);
        let serialized = serde_json::to_string(&messages).unwrap();
        assert!(
            !serialized.contains("AKIAIOSFODNN7EXAMPLE"),
            "raw user secret persisted to session JSON: {serialized}"
        );
        assert!(
            !serialized.contains("sk_live_abcdef0123456789ABCD"),
            "raw attachment secret persisted to session JSON"
        );
        assert!(serialized.contains("{{secret:ref-"));
    }

    #[test]
    fn native_tool_transcript_is_recursively_vaulted_and_round_trips_on_save() {
        let (_root, paths) = save_paths("native-transcript");
        let session_id = "sess-save-transcript";
        ensure_session(&paths, session_id, "Transcript").unwrap();
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        let secret = "sk_live_abcdef0123456789ABCD";
        let transcript = json!([
            {
                "role": "assistant",
                "tool_calls": [{
                    "function": { "name": "lookup", "arguments": [
                        { "nested": { "api_key": secret, "note": "harmless detail" } },
                        { "text": format!("result mentions {secret}") }
                    ] }
                }]
            },
            { "role": "tool", "content": [{ "text": "harmless result" }] }
        ]);
        let input: SessionSaveInput = serde_json::from_value(json!({
            "sessionId": session_id,
            "messages": [{
                "id": "assistant-1",
                "role": "assistant",
                "content": "done",
                "nativeToolTranscript": transcript
            }]
        }))
        .unwrap();

        let saved = commit_session_save(&paths, &vault, input).unwrap();
        let path = session_path(&paths, session_id).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        assert!(!raw.contains(secret), "raw transcript secret reached disk: {raw}");

        let stored: Value = serde_json::from_str(&raw).unwrap();
        let stored_transcript = &stored["messages"][0]["nativeToolTranscript"];
        assert_eq!(stored_transcript[0]["role"], "assistant");
        assert_eq!(
            stored_transcript[0]["tool_calls"][0]["function"]["arguments"][0]["nested"]["note"],
            "harmless detail"
        );
        assert!(stored_transcript[0]["tool_calls"][0]["function"]["arguments"][0]["nested"]["api_key"]
            .as_str()
            .unwrap()
            .starts_with("{{secret:ref-"));
        assert!(stored_transcript[0]["tool_calls"][0]["function"]["arguments"][1]["text"]
            .as_str()
            .unwrap()
            .contains("{{secret:ref-"));
        assert_eq!(stored_transcript[1]["content"][0]["text"], "harmless result");

        let reloaded = read_session_file(&path).unwrap();
        assert_eq!(
            reloaded.messages[0].native_tool_transcript.as_ref(),
            Some(stored_transcript)
        );
        assert_eq!(
            saved.messages[0].native_tool_transcript.as_ref(),
            Some(stored_transcript)
        );
    }

    /// DB-SEC-04 (Step 13): a tool-call `arguments` object is authored by the
    /// model, so its KEYS are model-controlled and are persisted verbatim. A
    /// secret placed only in a key must not survive to disk.
    #[test]
    fn native_tool_transcript_secrets_in_object_keys_are_redacted_on_save() {
        const SECRET: &str = "sk_live_abcdef0123456789ABCD";
        let (_root, paths) = save_paths("native-transcript-keys");
        let session_id = "sess-save-transcript-keys";
        ensure_session(&paths, session_id, "Transcript").unwrap();
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();

        // Two keys that differ ONLY by the secret span: a naive replacement
        // would collapse them and lose a field.
        let transcript = json!([
            {
                "role": "assistant",
                "tool_calls": [{
                    "function": { "name": "lookup", "arguments": [
                        { "auth": { format!("{SECRET}-alpha"): "a", format!("{SECRET}-beta"): "b" } },
                        { "deep": [[[{ "nested": { format!("{SECRET}"): "leaf-value" } }]]] }
                    ] }
                }]
            }
        ]);
        let input: SessionSaveInput = serde_json::from_value(json!({
            "sessionId": session_id,
            "messages": [{
                "id": "assistant-1",
                "role": "assistant",
                "content": "done",
                "nativeToolTranscript": transcript
            }]
        }))
        .unwrap();

        commit_session_save(&paths, &vault, input).unwrap();
        let path = session_path(&paths, session_id).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        // Raw-byte scan of the whole durable file, not one parsed field.
        assert!(!raw.contains(SECRET), "a secret in an object key reached disk: {raw}");
        assert!(
            !raw.contains("-alpha") && !raw.contains("-beta"),
            "the secret tail must not survive inside a key: {raw}"
        );

        let stored: Value = serde_json::from_str(&raw).unwrap();
        let arguments = &stored["messages"][0]["nativeToolTranscript"][0]["tool_calls"][0]
            ["function"]["arguments"];
        let auth = arguments[0]["auth"].as_object().expect("auth object survives");
        assert_eq!(auth.len(), 2, "distinct keys must not collapse: {auth:?}");
        let values: Vec<&Value> = auth.values().collect();
        assert!(values.contains(&&json!("a")) && values.contains(&&json!("b")));
        // Deeply nested mixed structure still parses and keeps its shape.
        assert_eq!(
            arguments[1]["deep"][0][0][0]["nested"][format!("{SECRET}")]
                .as_str(),
            None,
            "the raw key must not survive at depth"
        );
        let deep = arguments[1]["deep"][0][0][0]["nested"].as_object().unwrap();
        assert_eq!(deep.len(), 1, "deep object keeps its single field: {deep:?}");
        assert_eq!(deep.values().next().unwrap(), &json!("leaf-value"));
        assert_eq!(
            stored["messages"][0]["nativeToolTranscript"][0]["tool_calls"][0]["function"]
                ["name"],
            "lookup"
        );
    }

    /// DB-SEC-04 (Step 6): re-running the durable guard over an already
    /// sanitized envelope must be a byte-for-byte no-op, so recovery and
    /// re-save never re-wrap a marker or mutate a vault handle.
    #[test]
    fn native_tool_transcript_redaction_is_idempotent_over_durable_envelopes() {
        const SECRET: &str = "sk_live_abcdef0123456789ABCD";
        let (_root, paths) = save_paths("native-transcript-idempotent");
        let session_id = "sess-transcript-idempotent";
        ensure_session(&paths, session_id, "Transcript").unwrap();
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        let input: SessionSaveInput = serde_json::from_value(json!({
            "sessionId": session_id,
            "messages": [{
                "id": "assistant-1",
                "role": "assistant",
                "content": "done",
                "nativeToolTranscript": [{
                    "role": "assistant",
                    "tool_calls": [{ "function": { "arguments": [
                        { "nested": [{ "api_key": SECRET }, { "note": "harmless detail" }] }
                    ] } }]
                }]
            }]
        }))
        .unwrap();
        commit_session_save(&paths, &vault, input).unwrap();
        let path = session_path(&paths, session_id).unwrap();

        let raw = fs::read_to_string(&path).unwrap();
        let mut envelope: Value = serde_json::from_str(&raw).unwrap();
        let transcript_before = envelope["messages"][0]["nativeToolTranscript"].clone();
        for _ in 0..3 {
            redact_native_tool_transcripts(&mut envelope);
        }
        assert_eq!(
            transcript_before,
            envelope["messages"][0]["nativeToolTranscript"],
            "redaction must be idempotent"
        );
        assert_eq!(
            serde_json::to_vec_pretty(&envelope).unwrap(),
            raw.as_bytes(),
            "a re-redacted envelope must re-serialize to identical durable bytes"
        );
    }


    #[test]
    fn ordinary_message_is_not_altered_by_sanitizer() {
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        let mut messages = vec![parse_message(json!({
            "id": "m2",
            "role": "user",
            "content": "Please refactor the build script for clarity.",
        }))];
        let changed = sanitize_persisted_messages(&mut messages, &vault).unwrap();
        assert!(!changed);
        assert_eq!(
            messages[0].content,
            "Please refactor the build script for clarity."
        );
    }

    #[test]
    fn absent_timeline_loads_as_none() {
        let message = parse_message(json!({
            "id": "assistant-1", "role": "assistant", "content": "hello",
        }));
        assert!(message.tool_timeline.is_none());
    }

    #[test]
    fn valid_v1_timeline_loads_typed() {
        let message = parse_message(message_json_with_timeline(valid_timeline_json()));
        let timeline = message.tool_timeline.expect("valid timeline loads as Some");
        assert_eq!(timeline.schema_version, 1);
        assert_eq!(timeline.items.len(), 1);
    }

    #[test]
    fn missing_schema_version_is_quarantined() {
        let mut timeline = valid_timeline_json();
        timeline.as_object_mut().unwrap().remove("schemaVersion");
        let message = parse_message(message_json_with_timeline(timeline));
        // Quarantined to None — the message still loads, bad data not accepted.
        assert!(message.tool_timeline.is_none());
        assert_eq!(message.content, "done");
    }

    #[test]
    fn unknown_schema_version_is_quarantined() {
        let mut timeline = valid_timeline_json();
        timeline
            .as_object_mut()
            .unwrap()
            .insert("schemaVersion".to_string(), json!(999));
        let message = parse_message(message_json_with_timeline(timeline));
        assert!(message.tool_timeline.is_none());
        assert_eq!(message.content, "done");
    }

    #[test]
    fn malformed_timeline_is_quarantined_without_failing_message() {
        // `status` is not a valid ToolCallStatus -> serde shape error -> quarantine.
        let bad = json!({
            "schemaVersion": 1,
            "host": { "messageId": "assistant-1", "source": "chat" },
            "items": [{
                "kind": "toolGroup", "id": "g1", "title": "x",
                "tools": [{
                    "toolCallId": "c1", "toolName": "read_file",
                    "status": "not_a_real_status",
                    "target": { "summary": "Read file" },
                    "correlation": { "toolCallId": "c1" }
                }]
            }]
        });
        let message = parse_message(message_json_with_timeline(bad));
        assert!(message.tool_timeline.is_none());
        assert_eq!(message.content, "done");
    }

    #[test]
    fn legacy_execution_failed_timeline_loads_and_saves_as_failed() {
        let mut timeline = valid_timeline_json();
        timeline["items"][0]["tools"][0]["status"] = json!("execution_failed");
        let message = parse_message(message_json_with_timeline(timeline));
        let restored = message
            .tool_timeline
            .as_ref()
            .expect("legacy execution_failed timeline should be migrated, not quarantined");
        assert_eq!(restored.items.len(), 1);
        let serialized = serde_json::to_string(&message).expect("serialize migrated message");
        assert!(serialized.contains("\"status\":\"failed\""));
        assert!(!serialized.contains("execution_failed"));
    }

    // §6.4: "durable retention" has to survive the one event most likely to
    // break it — a reload. A verbatim turn that came back compact would be an
    // undeclared downgrade of a setting whose whole promise is that nothing is
    // compacted.
    #[test]
    fn native_tool_transcript_round_trips_through_session_persistence() {
        let message = parse_message(json!({
            "id": "a1",
            "role": "assistant",
            "content": "answer",
            "nativeToolTranscript": [
                { "role": "assistant", "content": "", "tool_calls": [{ "id": "call-1" }] },
                { "role": "tool", "tool_call_id": "call-1", "content": "out" },
            ],
        }));
        let transcript = message
            .native_tool_transcript
            .as_ref()
            .expect("captured transcript survives the load boundary");
        assert_eq!(transcript.as_array().map(Vec::len), Some(2));
        let serialized = serde_json::to_string(&message).expect("serialize");
        assert!(serialized.contains("\"nativeToolTranscript\""));
        assert!(serialized.contains("call-1"));
    }

    #[test]
    fn a_message_without_a_captured_transcript_stays_absent_not_empty() {
        // Forward-only (§6.4): a turn recorded while the setting was off — or
        // any pre-setting session — restores to None and serializes the key
        // away entirely. An empty array would read as "verbatim mode recorded
        // no tool work here", which is the exact ambiguity §6.1's counts exist
        // to prevent.
        let message = parse_message(json!({ "id": "a1", "role": "assistant", "content": "x" }));
        assert!(message.native_tool_transcript.is_none());
        let serialized = serde_json::to_string(&message).expect("serialize");
        assert!(!serialized.contains("nativeToolTranscript"));
    }

    #[test]
    fn completed_file_creation_evidence_survives_session_message_json_round_trip() {
        let path = r"E:\project\the_cave\comparison.md";
        let message = parse_message(json!({
            "id": "assistant-created-report",
            "role": "assistant",
            "status": "ready",
            "content": "[Comparison](the_cave/comparison.md)",
            "producedArtifactPaths": [path],
        }));
        assert_eq!(message.produced_artifact_paths, vec![path]);
        let saved = serde_json::to_string(&message).expect("serialize produced artifacts");
        assert!(saved.contains("producedArtifactPaths"));
        let restored: PersistedMessage = serde_json::from_str(&saved).expect("restore produced artifacts");
        assert_eq!(restored.produced_artifact_paths, vec![path]);
        let legacy = parse_message(json!({ "id": "legacy", "role": "assistant", "content": "hi" }));
        assert!(legacy.produced_artifact_paths.is_empty());
    }

    #[test]
    fn saved_json_uses_camelcase_tooltimeline_and_typed_fields() {
        let message = parse_message(message_json_with_timeline(valid_timeline_json()));
        let serialized = serde_json::to_string(&message).expect("serialize");
        assert!(serialized.contains("\"toolTimeline\""));
        assert!(serialized.contains("\"schemaVersion\":1"));
        assert!(serialized.contains("\"hostMessageId\":\"assistant-1\""));
        assert!(serialized.contains("\"toolCallId\":\"call-1\""));
        assert!(serialized.contains("\"status\":\"success\""));
        // Round-trips back into the typed schema unchanged.
        let again: PersistedMessage =
            serde_json::from_str(&serialized).expect("round-trip deserialize");
        assert!(again.tool_timeline.is_some());
    }

    #[test]
    fn interrupted_run_permission_recovers_as_lost_without_inventing_a_decision() {
        let mut pending = valid_timeline_json();
        pending["items"][0]["tools"][0]["status"] = json!("permission_required");
        pending["items"][0]["tools"][0]["toolName"] = json!("language_server_launch");
        pending["items"][0]["tools"][0]["permission"] = json!({"actionClass":"run"});
        let mut stopped = parse_message(json!({
            "id":"assistant-1", "role":"assistant", "status":"stopped",
            "content":"interrupted", "requestId":"chat-req-1", "toolTimeline": pending,
        }));
        let active = std::collections::HashSet::from(["chat-req-1".to_string()]);
        assert!(!retire_stopped_tool_rows(std::slice::from_mut(&mut stopped), &active));
        assert_eq!(serde_json::to_value(&stopped).unwrap()["toolTimeline"]["items"][0]["tools"][0]["status"], "permission_required");

        assert!(retire_stopped_tool_rows(std::slice::from_mut(&mut stopped), &Default::default()));
        let saved = serde_json::to_value(&stopped).unwrap();
        let row = &saved["toolTimeline"]["items"][0]["tools"][0];
        assert_eq!(row["status"], "lost");
        assert!(row["error"].as_str().unwrap().contains("no decision was recorded"));
        assert!(row["permission"].get("decision").is_none());
        assert!(!retire_stopped_tool_rows(std::slice::from_mut(&mut stopped), &Default::default()));

        let mut completed = parse_message(json!({
            "id":"assistant-1", "role":"assistant", "status":"stopped",
            "requestId":"chat-req-1", "content":"completed", "toolTimeline": valid_timeline_json(),
        }));
        assert!(!retire_stopped_tool_rows(std::slice::from_mut(&mut completed), &Default::default()));
        let mut repaired = valid_timeline_json();
        repaired["items"][0]["tools"][0]["status"] = json!("repaired");
        let mut repaired_message = parse_message(json!({
            "id":"assistant-1", "role":"assistant", "status":"stopped",
            "requestId":"chat-req-1", "content":"repaired", "toolTimeline": repaired,
        }));
        assert!(!retire_stopped_tool_rows(std::slice::from_mut(&mut repaired_message), &Default::default()));
        let mut still_ready = parse_message(json!({
            "id":"assistant-1", "role":"assistant", "status":"ready",
            "requestId":"chat-req-1", "content":"ready",
            "toolTimeline": {
                "schemaVersion":1,"host":{"messageId":"assistant-1","source":"chat"},
                "items":[{"kind":"toolGroup","id":"g","title":"Run","tools":[{
                    "toolCallId":"call-1","toolName":"language_server_launch",
                    "status":"permission_required","target":{"summary":"Run Rust Analyzer"},
                    "correlation":{"toolCallId":"call-1"}}]}]
            },
        }));
        assert!(!retire_stopped_tool_rows(std::slice::from_mut(&mut still_ready), &Default::default()));
    }

    #[test]
    fn message_without_timeline_omits_field_in_saved_json() {
        let message = parse_message(json!({
            "id": "u1", "role": "user", "content": "hi",
        }));
        let serialized = serde_json::to_string(&message).expect("serialize");
        assert!(!serialized.contains("toolTimeline"));
    }

    #[test]
    fn legacy_session_without_tooltimeline_still_loads() {
        let legacy = json!({
            "sessionId": "sess-legacy",
            "createdAt": "2026-01-01T00:00:00+00:00",
            "updatedAt": "2026-01-01T00:00:00+00:00",
            "messages": [
                { "id": "u1", "role": "user", "content": "hello" },
                { "id": "a1", "role": "assistant", "content": "hi there" }
            ],
            "title": "Legacy session"
        });
        let data: SessionData = serde_json::from_value(legacy).expect("legacy session loads");
        assert_eq!(data.messages.len(), 2);
        assert!(data.messages.iter().all(|m| m.tool_timeline.is_none()));
    }

    #[test]
    fn provisional_content_and_request_id_round_trip_through_the_save_boundary() {
        let digest = "[This turn executed 3 tool operations but its final answer was never committed.]";
        let message = parse_message(json!({
            "id": "assistant-1",
            "role": "assistant",
            "content": digest,
            "requestId": "request-1",
            "provisionalContent": {
                "kind": "toolTimelineDigest",
                "version": 1,
                "text": digest,
                "requestId": "request-1"
            }
        }));
        let serialized = serde_json::to_string(&message).expect("serialize");
        assert!(serialized.contains("\"requestId\":\"request-1\""));
        assert!(serialized.contains("\"provisionalContent\""));
        let again: PersistedMessage =
            serde_json::from_str(&serialized).expect("round-trip deserialize");
        assert_eq!(again.request_id.as_deref(), Some("request-1"));
        assert!(again.carries_provisional_content());
    }

    #[test]
    fn save_boundary_quarantines_invalid_timeline() {
        // A message holding a structurally-invalid timeline (empty toolCallId)
        // built in-process — the save guard drops it with a diagnostic.
        let mut timeline = valid_timeline_json();
        timeline["items"][0]["tools"][0]["toolCallId"] = json!("");
        timeline["items"][0]["tools"][0]["correlation"]["toolCallId"] = json!("");
        // Bypass the load deserializer to simulate a runtime-built bad timeline.
        let parsed: ToolTimeline = serde_json::from_value(timeline).expect("shape ok");
        let mut messages = vec![PersistedMessage {
            id: "a1".to_string(),
            role: "assistant".to_string(),
            content: "x".to_string(),
            reasoning_content: None,
            previous_response: None,
            attachments: None,
            model_content: None,
            bridge_source: None,
            bridge_sender_id: None,
            status: None,
            stopped: None,
            created_at: None,
            request_id: None,
            provisional_content: None,
            tool_timeline: Some(parsed),
            openui_state: None,
            produced_artifact_paths: Vec::new(),
            workflow_artifact: None,
            plan_intake: None,
            native_tool_transcript: None,
            record_kind: None,
            record_note: None,
            turn_performance: None,
            generation_elapsed_ms: None,
            output_tokens: None,
            tokens_per_second: None,
            quota_retry: None,
        }];
        quarantine_invalid_message_timelines(&mut messages);
        assert!(messages[0].tool_timeline.is_none());
    }
}

#[cfg(test)]
mod workspace_context_tests {
    use super::*;

    #[test]
    fn workspace_inputs_are_attachments_not_prompt_messages() {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            root.path().join("data"),
            "workspace-context-test".to_string(),
            root.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        let mut session = blank_session();
        let session_id = session.session_id.clone();
        session.messages.push(PersistedMessage::agent_user_turn(
            "user-1",
            "the prompt itself is not an input",
            Some(json!([
                { "filename": "notes.md", "kind": "document" },
                { "filename": "skill:some-skill", "kind": "document" },
                { "filename": "screen.png", "kind": "image", "imageMeta": { "mimeType": "image/png" } }
            ])),
            None,
        ));
        write_session_atomic(&paths, &mut session).unwrap();

        let inputs = run_input_messages(&paths, &session_id).unwrap();
        assert_eq!(inputs.len(), 2);
        assert_eq!(inputs[0]["content"], "notes.md");
        assert_eq!(inputs[0]["kind"], "document");
        assert_eq!(inputs[1]["content"], "screen.png");
        assert_eq!(inputs[1]["kind"], "image");
        assert!(!inputs.iter().any(|input| input["content"] == "the prompt itself is not an input"));
    }
}

#[cfg(test)]
mod run_transition_recovery_tests {
    use super::*;

    fn paths_for(root: &tempfile::TempDir, name: &str) -> CodeDwellerPaths {
        CodeDwellerPaths::from_roots(
            root.path().join("data"),
            name.to_string(),
            root.path().join("source"),
        )
    }

    /// Create a run under a fresh parent and drive it to `status`.
    fn run_fixture(paths: &CodeDwellerPaths, parent: &str, status: RunStatus) -> String {
        ensure_session(paths, parent, "Parent").unwrap();
        let run = create_legacy_run_session_fixture(paths, parent, "CODING", "objective").unwrap();
        let run_session_id = run.session_id().to_string();
        mark_run_working(paths, &run_session_id, "request-1", "answer-1").unwrap();
        if status != RunStatus::Working {
            set_run_status(paths, &run_session_id, status).unwrap();
        }
        run_session_id
    }

    #[test]
    fn live_run_checkpoint_preserves_permission_required_tool_state() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths_for(&root, "live-permission-checkpoint");
        ensure_session(&paths, "sess-parent-live-permission", "Parent").unwrap();
        let run = create_legacy_run_session_fixture(&paths, "sess-parent-live-permission", "CODING", "objective").unwrap();
        let run_session_id = run.session_id().to_string();
        let request_id = "request-live-permission";
        let message_id = "run-turn:request-live-permission";
        mark_run_working(&paths, &run_session_id, request_id, message_id).unwrap();

        register_live_run_turn(&run_session_id, request_id, message_id);
        checkpoint_run_tool_event(&paths, &json!({
            "type": "toolCallStarted",
            "hostRequestId": request_id,
            "toolCallId": "call-1",
            "toolName": "run_command",
            "status": "running",
            "targetView": { "summary": "Run cargo test" },
            "timestamp": "2026-09-04T12:00:00Z"
        }))
        .unwrap();
        checkpoint_run_tool_event(&paths, &json!({
            "type": "permissionRequested",
            "hostRequestId": request_id,
            "requestId": "toolperm-1",
            "toolCallId": "call-1",
            "toolName": "run_command",
            "actionClass": "process_execution",
            "userFacingTitle": "Run command",
            "userFacingRisk": "Runs a local process",
            "reason": "Needed to verify the change",
            "targetView": { "summary": "Run cargo test" },
            "timestamp": "2026-09-04T12:00:01Z"
        }))
        .unwrap();

        let session = read_session_file(&session_path(&paths, &run_session_id).unwrap()).unwrap();
        let message = session.messages.iter().find(|message| message.id == message_id).unwrap();
        let timeline = message.tool_timeline.as_ref().unwrap();
        let row = timeline.items.iter().find_map(|item| match item {
            crate::tool_timeline::ToolTimelineItem::ToolGroup { tools, .. } => tools.first(),
            _ => None,
        }).unwrap();
        assert_eq!(row.status, crate::tool_timeline::ToolCallStatus::PermissionRequired);
        let permission = row.permission.as_ref().expect("permission details survive Stop checkpointing");
        assert_eq!(permission.action_class, "process_execution");
        assert_eq!(permission.user_facing_title.as_deref(), Some("Run command"));
        assert_eq!(permission.reason.as_deref(), Some("Needed to verify the change"));

        checkpoint_run_tool_event(&paths, &json!({
            "type": "permissionResolved",
            "hostRequestId": request_id,
            "requestId": "toolperm-1",
            "toolCallId": "call-1",
            "allowed": true,
            "decision": "allow",
            "timestamp": "2026-09-04T12:00:02Z"
        }))
        .unwrap();
        checkpoint_run_tool_event(&paths, &json!({
            "type": "toolExecuted",
            "hostRequestId": request_id,
            "toolCallId": "call-1",
            "toolName": "run_command",
            "status": "success",
            "ok": true,
            "timestamp": "2026-09-04T12:00:03Z"
        }))
        .unwrap();
        // A late intermediate event can never regress an already-terminal row.
        checkpoint_run_tool_event(&paths, &json!({
            "type": "permissionTimedOut",
            "hostRequestId": request_id,
            "toolCallId": "call-1",
            "timestamp": "2026-09-04T12:00:04Z"
        }))
        .unwrap();
        let session = read_session_file(&session_path(&paths, &run_session_id).unwrap()).unwrap();
        let message = session.messages.iter().find(|message| message.id == message_id).unwrap();
        let row = message.tool_timeline.as_ref().unwrap().items.iter().find_map(|item| match item {
            crate::tool_timeline::ToolTimelineItem::ToolGroup { tools, .. } => tools.first(),
            _ => None,
        }).unwrap();
        assert_eq!(row.status, crate::tool_timeline::ToolCallStatus::Success);
    }

    #[test]
    fn live_run_checkpoint_persists_code_written_diff_cards() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths_for(&root, "live-diff-checkpoint");
        ensure_session(&paths, "sess-parent-live-diff", "Parent").unwrap();
        let run = create_legacy_run_session_fixture(
            &paths,
            "sess-parent-live-diff",
            "CODING",
            "objective",
        )
        .unwrap();
        let run_session_id = run.session_id().to_string();
        let request_id = "request-live-diff";
        let message_id = "run-turn:request-live-diff";
        mark_run_working(&paths, &run_session_id, request_id, message_id).unwrap();
        register_live_run_turn(&run_session_id, request_id, message_id);

        checkpoint_run_tool_event(
            &paths,
            &json!({
                "type": "codeWritten",
                "hostRequestId": request_id,
                "codeModeEvent": "codeModeDiffApplied",
                "evidenceId": "evidence-live-diff",
                "payload": {
                    "path": "src/main.rs",
                    "added": 8,
                    "removed": 3,
                    "coverage": "tracked"
                }
            }),
        )
        .unwrap();

        // A later lifecycle event may carry ownership/evidence but no line
        // counts (for example generic apply_patch bookkeeping). It must not
        // erase the real counts already checkpointed for the file.
        checkpoint_run_tool_event(
            &paths,
            &json!({
                "type": "codeWritten",
                "hostRequestId": request_id,
                "codeModeEvent": "codeModeDiffApplied",
                "evidenceId": "evidence-live-diff",
                "payload": {
                    "path": "src/main.rs",
                    "coverage": "tracked"
                }
            }),
        )
        .unwrap();

        let session = read_session_file(&session_path(&paths, &run_session_id).unwrap()).unwrap();
        let message = session
            .messages
            .iter()
            .find(|message| message.id == message_id)
            .unwrap();
        let diff = message
            .tool_timeline
            .as_ref()
            .unwrap()
            .items
            .iter()
            .find_map(|item| match item {
                crate::tool_timeline::ToolTimelineItem::DiffCard {
                    path,
                    added,
                    removed,
                    lifecycle,
                    evidence_id,
                    coverage,
                    ..
                } => Some((
                    path,
                    *added,
                    *removed,
                    *lifecycle,
                    evidence_id.as_deref(),
                    coverage.as_deref(),
                )),
                _ => None,
            })
            .expect("codeWritten event persists as a diff card");
        assert_eq!(diff.0, "src/main.rs");
        assert_eq!(diff.1, 8);
        assert_eq!(diff.2, 3);
        assert_eq!(diff.3, crate::tool_timeline::DiffCardLifecycle::Applied);
        assert_eq!(diff.4, Some("evidence-live-diff"));
        assert_eq!(diff.5, Some("tracked"));

        // The checkpoint is only useful if normal worker completion preserves
        // it. `complete_run_turn` also has a request-wide evidence rebuild path
        // (which intentionally contains tool rows, not diff cards), so exercise
        // the real retirement/reload boundary rather than stopping at the
        // intermediate live shell.
        flush_live_run_turn(&paths, request_id, true).unwrap();
        assert!(complete_run_turn(
            &paths,
            &run_session_id,
            request_id,
            None,
            PersistedMessage::agent_turn_with_execution(
                message_id,
                "assistant",
                "worker finished",
                None,
                None,
            ),
            None,
        )
        .unwrap());
        let completed =
            read_session_file(&session_path(&paths, &run_session_id).unwrap()).unwrap();
        let completed_message = completed
            .messages
            .iter()
            .find(|message| message.id == message_id)
            .expect("completed worker message survives reload");
        assert!(completed_message
            .tool_timeline
            .as_ref()
            .is_some_and(|timeline| timeline.items.iter().any(|item| matches!(
                item,
                crate::tool_timeline::ToolTimelineItem::DiffCard {
                    path,
                    lifecycle: crate::tool_timeline::DiffCardLifecycle::Applied,
                    evidence_id: Some(evidence_id),
                    ..
                } if path == "src/main.rs" && evidence_id == "evidence-live-diff"
            ))));
    }

    #[test]
    fn live_run_render_roll_persists_a1_agent_a2_chronology_and_moves_checkpoint_host() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths_for(&root, "live-agent-render-roll");
        ensure_session(&paths, "sess-parent-render-roll", "Parent").unwrap();
        let run = create_legacy_run_session_fixture(
            &paths,
            "sess-parent-render-roll",
            "CODING",
            "objective",
        )
        .unwrap();
        let run_session_id = run.session_id().to_string();
        let request_id = "request-render-roll";
        let a1 = "assistant-a1";
        let agent_message = "message-agent-1";
        let a2 = "assistant-a2";

        mark_run_working(&paths, &run_session_id, request_id, a1).unwrap();
        register_live_run_turn(&run_session_id, request_id, a1);
        checkpoint_run_token(&paths, request_id, "content", "before peer").unwrap();
        append_run_message(
            &paths,
            &run_session_id,
            PersistedMessage::agent_user_turn(
                agent_message,
                "Peer correction.",
                None,
                Some("[Message from Main]\nPeer correction.".to_string()),
            ),
        )
        .unwrap();

        checkpoint_run_render_segment_roll(
            &paths,
            request_id,
            a1,
            a2,
            &[agent_message.to_string()],
        )
        .unwrap();
        checkpoint_run_token(&paths, request_id, "content", "after peer").unwrap();
        commit_run_render_segment_roll(request_id);
        flush_live_run_turn(&paths, request_id, false).unwrap();

        let snapshot = live_run_turn_completion_snapshot(request_id).unwrap();
        assert_eq!(snapshot.0, a2);
        assert_eq!(snapshot.1, "after peer");

        let session =
            read_session_file(&session_path(&paths, &run_session_id).unwrap()).unwrap();
        assert_eq!(
            session
                .run
                .as_ref()
                .unwrap()
                .active_assistant_message_id
                .as_deref(),
            Some(a2)
        );
        let ids = session
            .messages
            .iter()
            .map(|message| message.id.as_str())
            .collect::<Vec<_>>();
        let a1_index = ids.iter().position(|id| *id == a1).unwrap();
        let agent_index = ids.iter().position(|id| *id == agent_message).unwrap();
        let a2_index = ids.iter().position(|id| *id == a2).unwrap();
        assert!(a1_index < agent_index && agent_index < a2_index);
        assert_eq!(
            session
                .messages
                .iter()
                .find(|message| message.id == a1)
                .unwrap()
                .content,
            "before peer"
        );
        assert_eq!(
            session
                .messages
                .iter()
                .find(|message| message.id == a2)
                .unwrap()
                .content,
            "after peer"
        );

        flush_live_run_turn(&paths, request_id, true).unwrap();
        assert!(complete_run_turn(
            &paths,
            &run_session_id,
            request_id,
            None,
            PersistedMessage::agent_turn_with_execution(
                a2,
                "assistant",
                "request-global fallback must not replace A2",
                Some("final reasoning".to_string()),
                None,
            ),
            None,
        )
        .unwrap());
        let completed =
            read_session_file(&session_path(&paths, &run_session_id).unwrap()).unwrap();
        let a2_message = completed
            .messages
            .iter()
            .find(|message| message.id == a2)
            .unwrap();
        assert_eq!(a2_message.content, "after peer");
        let a2_timeline = a2_message
            .tool_timeline
            .as_ref()
            .expect("A2 keeps its segment-local timeline");
        assert_eq!(
            a2_timeline.items.len(),
            1,
            "A2 must keep only its own streamed progress row, not A1/request-wide tool rows"
        );
        assert!(matches!(
            &a2_timeline.items[0],
            crate::tool_timeline::ToolTimelineItem::Progress { content, .. }
                if content == "after peer"
        ));
        assert_eq!(completed.run.as_ref().unwrap().status, RunStatus::ReadyForReview);
    }

    #[test]
    fn unconsumed_render_roll_retracts_empty_a2_and_restores_a1() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths_for(&root, "live-agent-render-roll-rollback");
        ensure_session(&paths, "sess-parent-render-rollback", "Parent").unwrap();
        let run = create_legacy_run_session_fixture(
            &paths,
            "sess-parent-render-rollback",
            "CODING",
            "objective",
        )
        .unwrap();
        let run_session_id = run.session_id().to_string();
        let request_id = "request-render-rollback";
        let a1 = "assistant-a1";
        let agent_message = "message-agent-rollback";
        let a2 = "assistant-a2";

        mark_run_working(&paths, &run_session_id, request_id, a1).unwrap();
        register_live_run_turn(&run_session_id, request_id, a1);
        checkpoint_run_token(&paths, request_id, "content", "durable A1").unwrap();
        append_run_message(
            &paths,
            &run_session_id,
            PersistedMessage::agent_user_turn(
                agent_message,
                "Peer message not yet consumed.",
                None,
                None,
            ),
        )
        .unwrap();
        checkpoint_run_render_segment_roll(
            &paths,
            request_id,
            a1,
            a2,
            &[agent_message.to_string()],
        )
        .unwrap();

        rollback_pending_run_render_segment_roll(&paths, request_id).unwrap();

        let snapshot = live_run_turn_completion_snapshot(request_id).unwrap();
        assert_eq!(snapshot.0, a1);
        assert_eq!(snapshot.1, "durable A1");
        let session =
            read_session_file(&session_path(&paths, &run_session_id).unwrap()).unwrap();
        assert!(session.messages.iter().all(|message| message.id != a2));
        assert_eq!(
            session
                .run
                .as_ref()
                .unwrap()
                .active_assistant_message_id
                .as_deref(),
            Some(a1)
        );
        assert_eq!(
            session
                .messages
                .iter()
                .find(|message| message.id == a1)
                .unwrap()
                .content,
            "durable A1"
        );
    }

    #[test]
    fn normal_stop_preserves_the_same_live_assistant_message_and_tool_timeline() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths_for(&root, "live-stop-same-message");
        ensure_session(&paths, "sess-parent-live-stop", "Parent").unwrap();
        let run = create_legacy_run_session_fixture(&paths, "sess-parent-live-stop", "CODING", "objective").unwrap();
        let run_session_id = run.session_id().to_string();
        let request_id = "request-live-stop";
        let message_id = "run-turn:request-live-stop";
        mark_run_working(&paths, &run_session_id, request_id, message_id).unwrap();
        register_live_run_turn(&run_session_id, request_id, message_id);
        checkpoint_run_token(&paths, request_id, "content", "partial worker answer").unwrap();
        checkpoint_run_tool_event(&paths, &json!({
            "type": "toolCallStarted",
            "hostRequestId": request_id,
            "toolCallId": "call-live-stop",
            "toolName": "read_file",
            "status": "running",
            "targetView": { "summary": "Read src/main.rs", "path": "src/main.rs" },
            "timestamp": "2026-09-04T12:00:00Z"
        }))
        .unwrap();
        flush_live_run_turn(&paths, request_id, true).unwrap();
        set_run_status(&paths, &run_session_id, RunStatus::Stopped).unwrap();

        assert!(commit_run_abandoned_turn(
            &paths,
            &run_session_id,
            request_id,
            AbandonReason::Stopped,
            AbandonedTurnRecord::HostRecoveredEvidence {
                summary: "fallback should not replace live turn".to_string(),
                note: "host fallback".to_string(),
            },
        )
        .unwrap());

        let session = read_session_file(&session_path(&paths, &run_session_id).unwrap()).unwrap();
        assert!(session.messages.iter().all(|message| message.id != format!("run-abandoned:{request_id}")));
        let message = session.messages.iter().find(|message| message.id == message_id).unwrap();
        assert_eq!(message.content, "partial worker answer");
        assert_eq!(message.status.as_deref(), Some("stopped"));
        assert_eq!(message.stopped, Some(true));
        let tool_count: usize = message.tool_timeline.as_ref().unwrap().items.iter().map(|item| match item {
            crate::tool_timeline::ToolTimelineItem::ToolGroup { tools, .. } => tools.len(),
            _ => 0,
        }).sum();
        assert_eq!(tool_count, 1);
    }

    #[test]
    fn worker_reasoning_progress_survives_restart_in_order_with_tool_rows() {
        use crate::tool_timeline::ToolTimelineItem;
        let root = tempfile::tempdir().unwrap();
        let paths = paths_for(&root, "worker-reasoning-restart");
        ensure_session(&paths, "sess-parent-reasoning", "Parent").unwrap();
        let run = create_legacy_run_session_fixture(&paths, "sess-parent-reasoning", "CODING", "objective").unwrap();
        let session_id = run.session_id().to_string();
        let request_id = "request-reasoning-restart";
        let message_id = "run-turn:request-reasoning-restart";
        mark_run_working(&paths, &session_id, request_id, message_id).unwrap();
        register_live_run_turn(&session_id, request_id, message_id);
        checkpoint_run_token(&paths, request_id, "reasoning", "Verifying document ").unwrap();
        checkpoint_run_token(&paths, request_id, "reasoning", "line count").unwrap();
        checkpoint_run_tool_event(&paths, &json!({
            "type": "toolCallStarted", "hostRequestId": request_id,
            "toolCallId": "call-line-count", "toolName": "read_file",
            "status": "running", "targetView": { "summary": "Read document" },
            "timestamp": "2026-11-13T04:00:00Z"
        })).unwrap();
        checkpoint_run_token(&paths, request_id, "reasoning", "Reviewing final diff").unwrap();
        flush_live_run_turn(&paths, request_id, true).unwrap();
        let reloaded = read_session_file(&session_path(&paths, &session_id).unwrap()).unwrap();
        let message = reloaded.messages.iter().find(|m| m.id == message_id).unwrap();
        assert_eq!(message.reasoning_content.as_deref(),
            Some("Verifying document line countReviewing final diff"));
        let items = &message.tool_timeline.as_ref().unwrap().items;
        assert_eq!(items.len(), 3);
        assert!(matches!(&items[0], ToolTimelineItem::Reasoning { content, .. }
            if content == "Verifying document line count"));
        assert!(matches!(&items[1], ToolTimelineItem::ToolGroup { .. }));
        assert!(matches!(&items[2], ToolTimelineItem::Reasoning { content, .. }
            if content == "Reviewing final diff"));
    }

    #[test]
    fn successful_completion_preserves_the_exact_live_checkpoint_in_the_same_message() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths_for(&root, "live-complete-same-message");
        ensure_session(&paths, "sess-parent-live-complete", "Parent").unwrap();
        let run = create_legacy_run_session_fixture(&paths, "sess-parent-live-complete", "CODING", "objective").unwrap();
        let run_session_id = run.session_id().to_string();
        let request_id = "request-live-complete";
        let message_id = "run-turn:request-live-complete";
        mark_run_working(&paths, &run_session_id, request_id, message_id).unwrap();
        register_live_run_turn(&run_session_id, request_id, message_id);
        checkpoint_run_token(&paths, request_id, "reasoning", "exact reasoning").unwrap();
        checkpoint_run_token(&paths, request_id, "content", "exact streamed answer").unwrap();
        checkpoint_run_tool_event(&paths, &json!({
            "type": "toolExecuted",
            "hostRequestId": request_id,
            "toolCallId": "call-live-complete",
            "toolName": "read_file",
            "status": "success",
            "ok": true,
            "targetView": { "summary": "Read src/lib.rs", "path": "src/lib.rs" },
            "outputView": { "text": "body" },
            "timestamp": "2026-09-04T12:00:00Z"
        }))
        .unwrap();
        flush_live_run_turn(&paths, request_id, true).unwrap();

        assert!(complete_run_turn(
            &paths,
            &run_session_id,
            request_id,
            None,
            PersistedMessage::agent_turn_with_execution(
                message_id,
                "assistant",
                "shorter fallback answer",
                Some("shorter fallback reasoning".to_string()),
                None,
            ),
            None,
        )
        .unwrap());

        let session = read_session_file(&session_path(&paths, &run_session_id).unwrap()).unwrap();
        let matching: Vec<_> = session.messages.iter().filter(|message| message.id == message_id).collect();
        assert_eq!(matching.len(), 1);
        let message = matching[0];
        assert_eq!(message.content, "exact streamed answer");
        assert_eq!(message.reasoning_content.as_deref(), Some("exact reasoning"));
        let tool_count: usize = message.tool_timeline.as_ref().unwrap().items.iter().map(|item| match item {
            crate::tool_timeline::ToolTimelineItem::ToolGroup { tools, .. } => tools.len(),
            _ => 0,
        }).sum();
        assert_eq!(tool_count, 1);
        let run = session.run.as_ref().unwrap();
        assert_eq!(run.status, RunStatus::ReadyForReview);
        assert!(run.active_request_id.is_none());
    }

    /// C0 Case A: the actual partial model output is persisted verbatim, flagged
    /// as partial, and stays a genuine assistant turn in model-facing history.
    #[test]
    fn partial_model_output_commits_verbatim_flagged_and_idempotent() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths_for(&root, "partial-commit");
        let run_session_id = run_fixture(&paths, "sess-parent-partial", RunStatus::Stopped);

        let secret = "sk_live_abcdef0123456789ABCD";
        let transcript = vec![
            json!({
                "role": "assistant",
                "tool_calls": [{ "function": { "arguments": [
                    { "safe": "keep this" },
                    { "nested": [
                        { "api_key": secret },
                        { "text": format!("tool input includes {secret}") }
                    ] }
                ] } }]
            }),
            json!({ "role": "tool", "content": "harmless result" }),
        ];
        let committed = commit_run_abandoned_turn(
            &paths,
            &run_session_id,
            "request-1",
            AbandonReason::Stopped,
            AbandonedTurnRecord::PartialModelOutput {
                content: "I was mid-way through editing".to_string(),
                reasoning: Some("partial reasoning".to_string()),
                native_tool_transcript: Some(transcript.clone()),
                note: "Stopped mid-turn: partial model output, possibly truncated.".to_string(),
            },
        )
        .unwrap();
        assert!(committed);

        let path = session_path(&paths, &run_session_id).unwrap();
        let session = read_session_file(&path).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        assert!(!raw.contains(secret), "raw recovery transcript reached disk: {raw}");
        let message = session
            .messages
            .iter()
            .find(|message| message.id == "run-abandoned:request-1")
            .expect("partial record persisted");
        assert_eq!(message.role, "assistant");
        assert_eq!(message.record_kind.as_deref(), Some(PARTIAL_MODEL_OUTPUT_RECORD_KIND));
        assert_eq!(message.content, "I was mid-way through editing");
        assert_eq!(
            message.native_tool_transcript,
            Some(json!([
                {
                    "role": "assistant",
                    "tool_calls": [{ "function": { "arguments": [
                        { "safe": "keep this" },
                        { "nested": [
                            { "api_key": "[REDACTED SECRET]" },
                            { "text": "tool input includes [REDACTED SECRET]" }
                        ] }
                    ] } }]
                },
                { "role": "tool", "content": "harmless result" }
            ]))
        );

        // Idempotent: a racing second commit for the same request is a no-op.
        let again = commit_run_abandoned_turn(
            &paths,
            &run_session_id,
            "request-1",
            AbandonReason::Stopped,
            AbandonedTurnRecord::PartialModelOutput {
                content: "different".to_string(),
                reasoning: None,
                native_tool_transcript: None,
                note: "different".to_string(),
            },
        )
        .unwrap();
        assert!(!again);

        // Status untouched: recovery is evidence, not continuation.
        let run = read_agent_run(&paths, &run_session_id).unwrap().unwrap();
        assert_eq!(run.status, RunStatus::Stopped);

        // Genuine model output stays in model-facing history.
        let model_messages = run_model_messages(&paths, &run_session_id).unwrap();
        assert!(model_messages.iter().any(|message| {
            message["role"] == "assistant" && message["content"] == "I was mid-way through editing"
        }));
    }

    /// C0 Case B: host-synthesized evidence is a distinct record type, excluded
    /// from model-facing history, and surfaced with provenance by the readers.
    #[test]
    fn host_recovered_evidence_is_distinct_and_never_enters_model_history() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths_for(&root, "host-recovered");
        let run_session_id = run_fixture(&paths, "sess-parent-host", RunStatus::TakenOver);

        let committed = commit_run_abandoned_turn(
            &paths,
            &run_session_id,
            "request-1",
            AbandonReason::TakenOver,
            AbandonedTurnRecord::HostRecoveredEvidence {
                summary: "Recovered 6 durable tool execution record(s); files changed: src/a.rs, src/b.rs.".to_string(),
                note: "HOST-RECOVERED EVIDENCE — synthesized by the host from durable execution records; not worker-authored output.".to_string(),
            },
        )
        .unwrap();
        assert!(committed);

        let session = read_session_file(&session_path(&paths, &run_session_id).unwrap()).unwrap();
        let message = session
            .messages
            .iter()
            .find(|message| message.id == "run-abandoned:request-1")
            .expect("host record persisted");
        assert_eq!(message.role, "host");
        assert_eq!(message.record_kind.as_deref(), Some(HOST_RECOVERED_RECORD_KIND));

        // Never in model-facing history: it would masquerade as worker output.
        let model_messages = run_model_messages(&paths, &run_session_id).unwrap();
        assert!(model_messages
            .iter()
            .all(|message| message["content"] != "Recovered 6 durable tool execution record(s); files changed: src/a.rs, src/b.rs."));

        // Ordinary assistant-message readers ignore it.
        assert_eq!(run_last_assistant_message(&paths, &run_session_id).unwrap(), None);

        // Provenance-tagged readers expose it.
        let recovered = run_host_recovered_records(&paths, &run_session_id).unwrap();
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0]["provenance"], "host_recovered_evidence");
        assert!(recovered[0]["summary"]
            .as_str()
            .unwrap()
            .starts_with("Recovered 6 durable tool execution record(s)"));
        let summary = run_last_recovered_summary(&paths, &run_session_id).unwrap().unwrap();
        assert!(summary.starts_with("[HOST-RECOVERED EVIDENCE"));
        assert!(summary.contains("not worker-authored output"));
    }

    #[test]
    fn program_approval_audit_is_durable_idempotent_and_never_model_facing() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths_for(&root, "program-approval-audit");
        let session_id = run_fixture(&paths, "sess-parent-program-audit", RunStatus::Working);
        let requested = PersistedMessage::program_approval_record(
            "program-approval:flintcap-123:requested",
            "Program approval requested: lsp_lifecycle_test",
            "Host-recorded decision",
        );
        append_run_message(&paths, &session_id, requested.clone()).unwrap();
        append_run_message(&paths, &session_id, requested).unwrap();
        append_run_message(
            &paths,
            &session_id,
            PersistedMessage::program_approval_record(
                "program-approval:flintcap-123:approved",
                "Program approval approved: lsp_lifecycle_test",
                "Host-recorded decision",
            ),
        ).unwrap();
        let session = read_session_file(&session_path(&paths, &session_id).unwrap()).unwrap();
        let records: Vec<_> = session.messages.iter()
            .filter(|message| message.record_kind.as_deref() == Some(PROGRAM_APPROVAL_RECORD_KIND))
            .collect();
        assert_eq!(records.len(), 2);
        assert!(records.iter().all(|message| message.role == "host"));
        let model = run_model_messages(&paths, &session_id).unwrap();
        assert!(model.iter().all(|message| !message["content"].as_str().unwrap_or_default().contains("Program approval")));
    }

    /// The handoff fallback is still an ANSWER surface: a recovery digest is
    /// display text for a checkpointed turn, so it is excluded from both
    /// handoff readers even when a persisted record is tagged as one. A
    /// takeover/stop handoff can never present it as what the worker said.
    #[test]
    fn a_recovery_digest_is_never_a_handoff_answer() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths_for(&root, "handoff-digest");
        let run_session_id = run_fixture(&paths, "sess-parent-digest", RunStatus::TakenOver);
        let digest = "12 tool calls checkpointed (3 file edits) — provisional";

        // A real answer first, then the newer provisional digest.
        append_run_message(
            &paths,
            &run_session_id,
            PersistedMessage::agent_turn("real-answer", "assistant", "The worker's real answer."),
        )
        .unwrap();
        append_provisional_recovery_digest_for_test(
            &paths,
            &run_session_id,
            "digest-checkpoint",
            digest,
        )
        .unwrap();
        assert_eq!(
            run_last_assistant_message(&paths, &run_session_id)
                .unwrap()
                .as_deref(),
            Some("The worker's real answer."),
            "the digest never becomes the handoff answer"
        );

        // A host record that is ALSO tagged as a digest stays excluded, so the
        // fallback cannot surface display prose either.
        let mut host = PersistedMessage::host_recovered_record(
            "host-digest",
            digest.to_string(),
            "HOST-RECOVERED EVIDENCE",
        );
        host.provisional_content = Some(PersistedProvisionalContent {
            kind: "toolTimelineDigest".to_string(),
            version: 1,
            text: digest.to_string(),
            request_id: None,
        });
        append_run_message(&paths, &run_session_id, host).unwrap();
        assert_eq!(
            run_last_recovered_summary(&paths, &run_session_id).unwrap(),
            None,
            "a digest-tagged host record is not a handoff summary"
        );

        // With the real answer removed, the handoff chain reports "no summary"
        // rather than inventing one out of the digest.
        let run_file = session_path(&paths, &run_session_id).unwrap();
        let mut session = read_session_file(&run_file).unwrap();
        session
            .messages
            .retain(|message| message.id != "real-answer");
        write_session_atomic(&paths, &mut session).unwrap();
        assert_eq!(
            run_last_assistant_message(&paths, &run_session_id).unwrap(),
            None
        );
        assert_eq!(
            run_last_recovered_summary(&paths, &run_session_id).unwrap(),
            None
        );
    }

    #[test]
    fn host_recovered_evidence_keeps_more_than_one_hundred_renderable_tool_rows() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths_for(&root, "host-recovered-many-tools");
        paths.ensure_directories().unwrap();
        let run_session_id = run_fixture(&paths, "sess-parent-host-many", RunStatus::TakenOver);
        for index in 0..105 {
            crate::execution_stream::append_daily_log_line(&paths, &json!({
                "type": "toolExecuted",
                "sessionId": run_session_id,
                "requestId": "request-1",
                "hostRequestId": "request-1",
                "hostMessageId": "answer-1",
                "toolCallId": format!("call-{index:03}"),
                "toolName": "read_file",
                "status": "success",
                "ok": true,
                "targetView": { "summary": format!("Read file {index:03}"), "path": format!("src/file-{index:03}.rs") },
                "outputView": { "text": "ok" },
                "timestamp": "2026-09-04T12:00:00Z"
            }))
            .unwrap();
        }

        assert!(commit_run_abandoned_turn(
            &paths,
            &run_session_id,
            "request-1",
            AbandonReason::TakenOver,
            AbandonedTurnRecord::HostRecoveredEvidence {
                summary: "Recovered durable tool evidence".to_string(),
                note: "HOST-RECOVERED EVIDENCE".to_string(),
            },
        )
        .unwrap());
        let session = read_session_file(&session_path(&paths, &run_session_id).unwrap()).unwrap();
        let message = session.messages.iter().find(|message| message.id == "run-abandoned:request-1").unwrap();
        assert_eq!(message.record_kind.as_deref(), Some(HOST_RECOVERED_RECORD_KIND));
        let tool_count: usize = message.tool_timeline.as_ref().unwrap().items.iter().map(|item| match item {
            crate::tool_timeline::ToolTimelineItem::ToolGroup { tools, .. } => tools.len(),
            _ => 0,
        }).sum();
        assert_eq!(tool_count, 105);
    }

    /// The commit only lands on a run in the matching abandoned-turn status —
    /// never on a live run, never under a different reason.
    #[test]
    fn abandoned_commit_requires_matching_abandoned_status() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths_for(&root, "reason-guard");
        let live_run = run_fixture(&paths, "sess-parent-live", RunStatus::Working);
        let record = || AbandonedTurnRecord::HostRecoveredEvidence {
            summary: "evidence".to_string(),
            note: "note".to_string(),
        };

        let on_live = commit_run_abandoned_turn(
            &paths,
            &live_run,
            "request-1",
            AbandonReason::Stopped,
            record(),
        )
        .unwrap();
        assert!(!on_live, "a live run has no abandoned turn to commit");

        let stopped_run = run_fixture(&paths, "sess-parent-stopped", RunStatus::Stopped);
        let wrong_reason = commit_run_abandoned_turn(
            &paths,
            &stopped_run,
            "request-1",
            AbandonReason::TakenOver,
            record(),
        )
        .unwrap();
        assert!(!wrong_reason, "a stopped run does not accept a takeover recovery");
    }

    /// C3: a taken-over run is frozen history — mark_run_working cannot
    /// resurrect it into a new turn.
    #[test]
    fn mark_run_working_cannot_resurrect_taken_over_run() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths_for(&root, "resurrect-guard");
        let run_session_id = run_fixture(&paths, "sess-parent-taken", RunStatus::TakenOver);

        let result = mark_run_working(&paths, &run_session_id, "request-2", "answer-2");
        assert!(result.is_err(), "a taken-over run must not start a new turn");
        let run = read_agent_run(&paths, &run_session_id).unwrap().unwrap();
        assert_eq!(run.status, RunStatus::TakenOver);
    }

    // ---- Worker workspace routing helpers (Section H) ----

    #[test]
    fn run_session_workspace_root_routes_to_the_worker_checkout() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths_for(&root, "routing");
        ensure_session(&paths, "sess-routing-parent", "Parent").unwrap();
        let run = create_legacy_run_session_fixture(&paths, "sess-routing-parent", "CODING", "objective").unwrap();
        let run_id = run.session_id().to_string();
        assert_eq!(session_workspace_root(&paths, &run_id).unwrap(), None);

        let checkout = root.path().join("worker-checkout");
        std::fs::create_dir_all(&checkout).unwrap();
        set_session_workspace_root_raw(
            &paths,
            &run_id,
            Some(checkout.to_string_lossy().to_string()),
        )
        .unwrap();
        assert_eq!(
            session_workspace_root(&paths, &run_id).unwrap().as_deref(),
            Some(checkout.to_string_lossy().as_ref())
        );

        // Returning to None restores rootless behavior (used when a run ends
        // routed nowhere).
        set_session_workspace_root_raw(&paths, &run_id, None).unwrap();
        assert_eq!(session_workspace_root(&paths, &run_id).unwrap(), None);
    }

    #[test]
    fn takeover_custody_marker_roundtrips_on_the_parent_session() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths_for(&root, "custody");
        ensure_session(&paths, "sess-custody-parent", "Parent").unwrap();
        assert_eq!(
            session_active_takeover_run_id(&paths, "sess-custody-parent").unwrap(),
            None
        );
        set_session_active_takeover_run_id(
            &paths,
            "sess-custody-parent",
            Some("sess-run-77".to_string()),
        )
        .unwrap();
        assert_eq!(
            session_active_takeover_run_id(&paths, "sess-custody-parent")
                .unwrap()
                .as_deref(),
            Some("sess-run-77")
        );
        // Returning custody clears the marker.
        set_session_active_takeover_run_id(&paths, "sess-custody-parent", None).unwrap();
        assert_eq!(
            session_active_takeover_run_id(&paths, "sess-custody-parent").unwrap(),
            None
        );
    }

    #[test]
    fn session_exists_distinguishes_present_and_absent_sessions() {
        let root = tempfile::tempdir().unwrap();
        let paths = paths_for(&root, "existence");
        ensure_session(&paths, "sess-here", "Here").unwrap();
        assert!(session_exists(&paths, "sess-here"));
        assert!(!session_exists(&paths, "sess-gone"));
    }

    /// Architecture guard (C0/C3 review, correction 2): the durable
    /// run-transition primitives stay pure persistence. sessions.rs as a
    /// module legitimately uses AppHandle/State in its Tauri command wrappers,
    /// so this is scoped to the enumerated function bodies, not the file. A new
    /// durable run-transition primitive must be added to this list.
    #[test]
    fn run_transition_primitives_stay_pure() {
        let source = include_str!("sessions.rs");
        for name in [
            "set_run_status",
            "complete_run_turn",
            "commit_run_abandoned_turn",
            "mark_run_working",
            "append_run_report",
        ] {
            let body = top_level_fn_body(source, name)
                .unwrap_or_else(|| panic!("expected to find top-level fn {name} in sessions.rs"));
            for forbidden in [
                "AppHandle",
                "tauri::State",
                "State<",
                "RunSignalHub",
                ".state::<",
                "emit_",
                "run_signals",
            ] {
                assert!(
                    !body.contains(forbidden),
                    "fn {name} must stay a pure persistence primitive but references '{forbidden}'"
                );
            }
        }
    }

    /// Extract a top-level `fn name(...) -> ... { ... }` body by brace depth.
    /// Top-level items close at column 0; the scan tolerates balanced braces
    /// inside string literals (format args) but would mis-scan unbalanced ones.
    /// If this test fails after adding such a string, extract the body by hand —
    /// never weaken the forbidden-token list.
    fn top_level_fn_body(source: &str, name: &str) -> Option<String> {
        let marker = format!("fn {name}(");
        let mut search_from = 0usize;
        let start = loop {
            let found = source[search_from..].find(&marker)? + search_from;
            let line_start = source[..found].rfind('\n').map(|index| index + 1).unwrap_or(0);
            let prefix = source[line_start..found].trim();
            if prefix.is_empty() || prefix.ends_with("pub(crate)") || prefix.ends_with("pub") {
                break found;
            }
            search_from = found + marker.len();
        };
        let rest = &source[start..];
        let mut depth = 0usize;
        let mut seen_open = false;
        for (index, character) in rest.char_indices() {
            match character {
                '{' => {
                    depth += 1;
                    seen_open = true;
                }
                '}' => {
                    depth -= 1;
                    if seen_open && depth == 0 {
                        return Some(rest[..=index].to_string());
                    }
                }
                _ => {}
            }
        }
        None
    }
}

/// F/G. TURN METRICS SURVIVE THE DISK.
///
/// `SessionSaveInput.messages` is `Vec<PersistedMessage>`, so that DTO is the
/// whole storage contract: a field it does not declare is dropped by serde the
/// moment the save payload is deserialized, before anything reaches disk. The
/// frontend had been sending `turnPerformance`, `generationElapsedMs`,
/// `outputTokens` and `tokensPerSecond` since the footer shipped and none of
/// them were ever written — which is why the footer survived a session switch
/// (still in the renderer's memory) and died on restart.
///
/// These drive the real boundary in both directions: the exact camelCase JSON
/// the frontend sends, through the actual save DTO, onto disk as the app
/// writes it, and back through the loader.
#[cfg(test)]
mod turn_metric_persistence_tests {
    use super::*;

    fn metric_paths(tag: &str) -> (tempfile::TempDir, CodeDwellerPaths) {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            root.path().join("data"),
            format!("turn-metrics-{tag}"),
            root.path().join("cache"),
        );
        paths.ensure_directories().unwrap();
        (root, paths)
    }

    /// The frontend's own payload shape, verbatim from `serializeSessionMessages`.
    fn save_payload(session_id: &str) -> serde_json::Value {
        serde_json::json!({
            "sessionId": session_id,
            "messages": [{
                "id": "assistant-1",
                "role": "assistant",
                "content": "done",
                "status": "ready",
                "createdAt": 1_788_382_950_718_u64,
                "generationElapsedMs": 954_321,
                "outputTokens": 18_402,
                "tokensPerSecond": 90.4,
                "turnPerformance": {
                    "rounds": 102,
                    "modelWaitMs": 1_285_000,
                    "toolPhaseMs": 126_000,
                    "ttftMs": 4_000,
                    "ttftTotalMs": 408_000,
                    "ttftSamples": 102,
                    "decodeMs": 204_000,
                    "outputTokens": 18_402
                }
            }]
        })
    }

    /// Write a session the way `save_session` does, minus the Tauri command
    /// wrapper this test cannot construct: the messages it stores are the DTO's
    /// own, untouched.
    fn persist(paths: &CodeDwellerPaths, session_id: &str, messages: Vec<PersistedMessage>) {
        let mut session = blank_session();
        session.session_id = session_id.to_string();
        session.messages = messages;
        write_session_atomic(paths, &mut session).expect("session writes");
    }

    #[test]
    fn the_save_dto_keeps_every_turn_metric_the_frontend_sends() {
        // The IPC boundary — where all four used to vanish silently.
        let input: SessionSaveInput =
            serde_json::from_value(save_payload("sess-dto")).expect("the save payload parses");
        let message = input.messages.first().expect("one message");
        assert_eq!(message.generation_elapsed_ms, Some(954_321));
        assert_eq!(message.output_tokens, Some(18_402));
        assert_eq!(message.tokens_per_second, Some(90.4));
        let performance = message
            .turn_performance
            .as_ref()
            .expect("turn performance survives deserialization");
        assert_eq!(performance["rounds"], serde_json::json!(102));
        assert_eq!(performance["ttftSamples"], serde_json::json!(102));
        assert_eq!(performance["ttftTotalMs"], serde_json::json!(408_000));
    }

    #[test]
    fn turn_metrics_round_trip_through_the_session_file() {
        let (_root, paths) = metric_paths("roundtrip");
        let input: SessionSaveInput =
            serde_json::from_value(save_payload("sess-metrics")).expect("parses");
        persist(&paths, "sess-metrics", input.messages);

        // The raw JSON on disk actually carries them. Asserting only on the
        // reloaded struct would pass even if serialization dropped them and
        // deserialization re-defaulted them to None.
        let raw: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(session_path(&paths, "sess-metrics").unwrap()).unwrap(),
        )
        .unwrap();
        let stored = &raw["messages"][0];
        assert_eq!(stored["generationElapsedMs"], serde_json::json!(954_321));
        assert_eq!(stored["outputTokens"], serde_json::json!(18_402));
        assert_eq!(stored["tokensPerSecond"], serde_json::json!(90.4));
        assert_eq!(stored["turnPerformance"]["rounds"], serde_json::json!(102));
        assert_eq!(
            stored["turnPerformance"]["toolPhaseMs"],
            serde_json::json!(126_000)
        );

        // The reload the renderer hydrates from.
        let reloaded = read_session_file(&session_path(&paths, "sess-metrics").unwrap())
            .expect("session loads")
            .messages
            .into_iter()
            .next()
            .expect("the assistant turn is still there");
        assert_eq!(reloaded.generation_elapsed_ms, Some(954_321));
        assert_eq!(reloaded.output_tokens, Some(18_402));
        assert_eq!(reloaded.tokens_per_second, Some(90.4));
        assert_eq!(
            reloaded.turn_performance.expect("performance reloads")["rounds"],
            serde_json::json!(102)
        );
    }

    /// The rows under the occupancy headline survive a restart.
    ///
    /// Composition and session usage are measured per prepared request and
    /// live in memory, so a reopened session used to show a correct headline
    /// with nothing explaining it: `11,220 / 272,000 · 4%` and no System /
    /// Tools / Messages beneath. They are persisted beside the `context_size`
    /// they describe.
    #[test]
    fn the_breakdown_under_the_headline_round_trips() {
        let (_root, paths) = metric_paths("composition");
        let input: SessionSaveInput = serde_json::from_value(serde_json::json!({
            "sessionId": "sess-rows",
            "contextSize": 11_220,
            "contextComposition": {
                "systemPromptTokens": 2_122,
                "toolsTokens": 8_946,
                "messagesTokens": 19,
                "source": "preparedRequest"
            },
            "sessionUsage": {
                "inputTokens": 8_100,
                "outputTokens": 177,
                "uncachedInputTokens": 8_100,
                "cacheReadTokens": 0,
                "cacheWriteTokens": 0,
                "cacheHitPercent": 0
            }
        }))
        .expect("the save payload parses");

        let mut session = blank_session();
        session.session_id = "sess-rows".to_string();
        session.context_size = input.context_size;
        session.context_composition = input.context_composition.clone();
        session.session_usage = input.session_usage.clone();
        write_session_atomic(&paths, &mut session).expect("writes");

        let raw: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(session_path(&paths, "sess-rows").unwrap()).unwrap(),
        )
        .unwrap();
        assert_eq!(raw["contextComposition"]["toolsTokens"], serde_json::json!(8_946));
        assert_eq!(raw["sessionUsage"]["inputTokens"], serde_json::json!(8_100));

        let reloaded = read_session_file(&session_path(&paths, "sess-rows").unwrap()).unwrap();
        let composition = reloaded.context_composition.expect("breakdown reloads");
        assert_eq!(composition["systemPromptTokens"], serde_json::json!(2_122));
        assert_eq!(composition["toolsTokens"], serde_json::json!(8_946));
        assert_eq!(composition["messagesTokens"], serde_json::json!(19));
        // 2,122 + 8,946 + 19 = 11,087, and the headline it explains is 11,220 —
        // the residual is the request envelope, not a missing row.
        assert_eq!(reloaded.context_size, 11_220);
        assert!(reloaded.session_usage.is_some());
    }

    /// A session written before these fields existed must load unchanged.
    #[test]
    fn sessions_without_turn_metrics_still_load() {
        let legacy: PersistedMessage = serde_json::from_value(serde_json::json!({
            "id": "assistant-legacy",
            "role": "assistant",
            "content": "older turn",
            "status": "ready"
        }))
        .expect("a legacy message parses");
        assert!(legacy.turn_performance.is_none());
        assert!(legacy.generation_elapsed_ms.is_none());
        assert!(legacy.output_tokens.is_none());
        assert!(legacy.tokens_per_second.is_none());
        // And it serializes back without inventing the fields.
        let encoded = serde_json::to_value(&legacy).unwrap();
        assert!(encoded.get("turnPerformance").is_none());
        assert!(encoded.get("generationElapsedMs").is_none());
    }

    /// G. SUBAGENT PARITY — a delegated run's completed turn carries the same
    /// measured footer through the same disk contract. Its completion path is
    /// separate (`complete_run_turn` / `agent_turn_with_execution`) and simply
    /// never carried the recorder's snapshot.
    #[test]
    fn a_completed_subagent_turn_persists_its_turn_performance() {
        let (_root, paths) = metric_paths("subagent");
        let performance = crate::turn_performance::TurnPerformance {
            rounds: 7,
            model_wait_ms: 61_000,
            tool_phase_ms: 12_500,
            ttft_ms: Some(3_100),
            ttft_total_ms: 21_700,
            ttft_samples: 7,
            decode_ms: 39_000,
            output_tokens: 3_510,
        };
        let turn = PersistedMessage::agent_turn_with_execution(
            "run-assistant-1",
            "assistant",
            "run summary",
            None,
            None,
        )
        .with_turn_performance(Some(&performance));
        persist(&paths, "sess-run", vec![turn]);

        let reloaded = read_session_file(&session_path(&paths, "sess-run").unwrap())
            .expect("run session loads")
            .messages
            .into_iter()
            .next()
            .expect("the run turn is there");
        let stored = reloaded
            .turn_performance
            .expect("a subagent turn carries the same footer a main-agent turn does");
        assert_eq!(stored["rounds"], serde_json::json!(7));
        assert_eq!(stored["toolPhaseMs"], serde_json::json!(12_500));
        // The session-wide aggregate needs the numerator and denominator, not
        // the per-turn mean, so both must reach disk on this path too.
        assert_eq!(stored["ttftSamples"], serde_json::json!(7));
        assert_eq!(stored["ttftTotalMs"], serde_json::json!(21_700));
        assert_eq!(stored["decodeMs"], serde_json::json!(39_000));
    }

    /// A turn with no measured performance (a user message, a correction)
    /// persists nothing rather than a zeroed record that would poison a
    /// session aggregate.
    #[test]
    fn turns_without_measured_performance_persist_nothing() {
        let turn =
            PersistedMessage::agent_turn_with_execution("run-user-1", "user", "objective", None, None)
                .with_turn_performance(None);
        let encoded = serde_json::to_value(&turn).unwrap();
        assert!(encoded.get("turnPerformance").is_none());
    }

    /// H. A run inherits the reasoning of the model it was actually given.
    ///
    /// In BOTH/shared mode the UI offers one reasoning control, which writes
    /// `caveman_reasoning_effort`; `subagent_reasoning_effort` is never set. The
    /// spawn only ever read the sub-agent field, so it copied `None` and
    /// generation fell through to the global role default — a shared
    /// configuration set to Max spawned workers running whatever the
    /// preference said.
    #[test]
    fn a_run_inherits_the_reasoning_of_the_binding_it_was_given() {
        let (_root, paths) = metric_paths("reasoning");

        // BOTH / shared: one model, one reasoning control.
        let mut shared = blank_session();
        shared.session_id = "sess-both".to_string();
        shared.main_model_binding = Some(PersistedModelBinding {
            kind: "subscription".to_string(),
            provider_id: "chatgpt".to_string(),
            model_id: "gpt-5.6-luna".to_string(),
            context_max: 272_000,
        });
        shared.subagent_model_binding = None;
        shared.caveman_reasoning_effort = Some("max".to_string());
        shared.subagent_reasoning_effort = None;
        write_session_atomic(&paths, &mut shared).unwrap();

        let run = create_legacy_run_session_fixture(&paths, "sess-both", "CODING", "objective").unwrap();
        assert_eq!(
            run.caveman_reasoning_effort.as_deref(),
            Some("max"),
            "the shared control IS the sub-agent's selection in BOTH mode",
        );
        assert_eq!(run.subagent_reasoning_effort.as_deref(), Some("max"));

        // SEPARATE: the sub-agent row has its own model and its own control.
        let mut separate = blank_session();
        separate.session_id = "sess-separate".to_string();
        separate.main_model_binding = Some(PersistedModelBinding {
            kind: "subscription".to_string(),
            provider_id: "chatgpt".to_string(),
            model_id: "gpt-5.6-luna".to_string(),
            context_max: 272_000,
        });
        separate.subagent_model_binding = Some(PersistedModelBinding {
            kind: "local".to_string(),
            provider_id: String::new(),
            model_id: "qwen3-coder".to_string(),
            context_max: 131_072,
        });
        separate.caveman_reasoning_effort = Some("max".to_string());
        separate.subagent_reasoning_effort = Some("low".to_string());
        write_session_atomic(&paths, &mut separate).unwrap();

        let run = create_legacy_run_session_fixture(&paths, "sess-separate", "CODING", "objective").unwrap();
        assert_eq!(
            run.subagent_reasoning_effort.as_deref(),
            Some("low"),
            "an explicit sub-agent choice is never overridden by the main one",
        );
        assert_eq!(run.caveman_reasoning_effort.as_deref(), Some("low"));

        // Seeded, not owned: the run's value is its own from here, and editing
        // it must not reach back into the parent.
        let mut owned = read_session_file(&session_path(&paths, &run.session_id).unwrap()).unwrap();
        owned.set_reasoning_effort(false, Some("high".to_string()));
        owned.set_reasoning_effort(true, Some("high".to_string()));
        write_session_atomic(&paths, &mut owned).unwrap();

        let parent = read_session_file(&session_path(&paths, "sess-separate").unwrap()).unwrap();
        assert_eq!(parent.caveman_reasoning_effort.as_deref(), Some("max"));
        assert_eq!(parent.subagent_reasoning_effort.as_deref(), Some("low"));
        let reloaded_run =
            read_session_file(&session_path(&paths, &run.session_id).unwrap()).unwrap();
        assert_eq!(reloaded_run.caveman_reasoning_effort.as_deref(), Some("high"));
    }
}

/// P9.1 roster truth. `list_all_session_metadata` is the production source of
/// every roster row — `list_agent_runs` filters its output verbatim — so these
/// tests assert on its serialized rows: the exact JSON the frontend receives.
/// The durable `AgentRun` record must stay free of projection fields; worker
/// truth rides on the ephemeral projection only.
#[cfg(test)]
mod roster_worker_truth_tests {
    use super::*;

    use crate::worker_results::{
        WorkerResultConflictPolicy, WorkerResultDraft, WorkerResultFalloutDisposition,
        WorkerResultRetainedInput, WorkerResultRetainedProvenance, WorkerResultStore,
        WorkerResultTargetIdentity,
    };
    use crate::worker_workspace::{
        CleanupFailure, CleanupFailureCategory, CleanupRecord, CleanupStatus, ConflictRecord,
        DisposalReason, WorkspaceState, save_meta, test_workspace_meta, test_workspace_meta_path,
    };

    fn test_paths(label: &str) -> (tempfile::TempDir, CodeDwellerPaths) {
        let root = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            root.path().join("data"),
            format!("roster-truth-{label}"),
            root.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        (root, paths)
    }

    fn new_session(session_id: &str) -> SessionData {
        let now = Local::now().to_rfc3339();
        SessionData {
            session_id: session_id.to_string(),
            created_at: now.clone(),
            updated_at: now,
            main_agent_ordinal: None,
            main_agent_display_name: None,
            messages: Vec::new(),
            attention: Vec::new(),
            token_count: 0,
            context_size: 0,
            context_composition: None,
            session_usage: None,
            compact_boundary_message_count: 0,
            title: "Test".to_string(),
            title_locked: false,
            interaction_mode: default_interaction_mode(),
            permission_mode: default_session_permission_mode(),
            workspace_root: None,
            workspace_selection: Some(WorkspaceSelection::Unselected),
            project_id: None,
            edit_policy: default_edit_policy(),
            session_goal: None,
            session_goal_timer: None,
            pinned: false,
            archived: false,
            plan_first_armed: false,
            frontier_token_usage: None,
            frontier_cost: None,
            revision: 0,
            model_id: None,
            model_route: None,
            model_context_max: None,
            main_model_binding: None,
            subagent_model_binding: None,
            model_explicitly_unbound: false,
            composer_shared_subagent_override: false,
            soul_reasoning_preference_seeded: false,
            soul_model_fallback: Vec::new(),
            caveman_reasoning_effort: None,
            subagent_reasoning_effort: None,
            run: None,
            execution_hold: None,
            subagent_ordinals: HashMap::new(),
            agent_run_delivery: None,
            inbox: None,
            active_takeover_run_id: None,
            workspace_policy: None,
            workspace_assignment: None,
        }
    }

    fn seeded_parent(paths: &CodeDwellerPaths, session_id: &str) {
        let mut parent = new_session(session_id);
        parent.main_agent_display_name = Some("CAVEMAN 2".to_string());
        parent.main_agent_ordinal = Some(2);
        write_session_atomic(paths, &mut parent).unwrap();
    }

    fn run_session(paths: &CodeDwellerPaths, parent_id: &str, label: &str) -> String {
        seeded_parent(paths, parent_id);
        create_legacy_run_session_fixture(paths, parent_id, "CODING", label)
            .unwrap()
            .session_id()
            .to_string()
    }

    /// The serialized roster row for one run session — the exact JSON shape
    /// the frontend's `SessionMetadata.run` receives.
    fn roster_row(paths: &CodeDwellerPaths, run_id: &str) -> serde_json::Value {
        let rows = list_all_session_metadata(paths).unwrap();
        let serialized = serde_json::to_value(&rows).unwrap();
        serialized
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["sessionId"] == serde_json::json!(run_id))
            .unwrap_or_else(|| panic!("run session {run_id} missing from roster"))
            .clone()
    }

    fn set_review_revision(paths: &CodeDwellerPaths, run_id: &str, revision: Option<u32>) {
        let mut session = read_session_file(&session_path(paths, run_id).unwrap()).unwrap();
        session.run.as_mut().unwrap().review_result_revision = revision;
        write_session_atomic(paths, &mut session).unwrap();
    }

    fn set_takeover_revision(paths: &CodeDwellerPaths, run_id: &str, revision: Option<u32>) {
        let mut session = read_session_file(&session_path(paths, run_id).unwrap()).unwrap();
        session.run.as_mut().unwrap().takeover_result_revision = revision;
        write_session_atomic(paths, &mut session).unwrap();
    }

    fn publish_result(
        paths: &CodeDwellerPaths,
        run_id: &str,
        revision: u32,
        fallout: WorkerResultFalloutDisposition,
    ) {
        WorkerResultStore::publish(
            paths,
            run_id,
            revision,
            WorkerResultDraft {
                capability_lease_revision: 1,
                target: WorkerResultTargetIdentity {
                    effective_workspace_root: "\\\\?\\C:\\fixture\\repo".to_string(),
                    repository_root: None,
                    selected_relative_scope: None,
                    project_id: None,
                    integration_target: None,
                },
                source_disposition:
                    crate::worker_results::WorkerResultSourceDisposition::NoSourceChanges,
                observed_source_revision: None,
                git_source_delta: None,
                evidence_references: vec!["request:fixture".to_string()],
                fallout_disposition: fallout,
            },
            &[],
        )
        .unwrap();
    }

    fn publish_result_with_retained(
        paths: &CodeDwellerPaths,
        run_id: &str,
        revision: u32,
        fallout: WorkerResultFalloutDisposition,
        source_path: &std::path::Path,
    ) -> crate::worker_results::WorkerResultRecord {
        WorkerResultStore::publish(
            paths,
            run_id,
            revision,
            WorkerResultDraft {
                capability_lease_revision: 1,
                target: WorkerResultTargetIdentity {
                    effective_workspace_root: "\\\\?\\C:\\fixture\\repo".to_string(),
                    repository_root: None,
                    selected_relative_scope: None,
                    project_id: None,
                    integration_target: None,
                },
                source_disposition:
                    crate::worker_results::WorkerResultSourceDisposition::NoSourceChanges,
                observed_source_revision: None,
                git_source_delta: None,
                evidence_references: vec!["request:fixture".to_string()],
                fallout_disposition: fallout,
            },
            &[WorkerResultRetainedInput {
                logical_destination: "the_cave/report.md".to_string(),
                source_path: source_path.to_path_buf(),
                provenance: WorkerResultRetainedProvenance::MediatedWrite,
                conflict_policy: WorkerResultConflictPolicy::RefuseOverwrite,
            }],
        )
        .unwrap()
    }

    #[test]
    fn roster_row_names_the_workspace_lifecycle_state() {
        let (_root, paths) = test_paths("roster-lifecycle");
        let run_id = run_session(&paths, "sess-truth-parent", "lifecycle fixture");
        save_meta(
            &paths,
            &test_workspace_meta(&run_id, "sess-truth-parent", WorkspaceState::ReadyForReview),
        )
        .unwrap();

        let run = roster_row(&paths, &run_id)["run"].clone();
        assert_eq!(
            run["integrationState"], "ready_for_review",
            "the roster must carry the authoritative WorkspaceState, not infer it from RunStatus"
        );
        // Legacy records never gain fabricated readiness: no environment
        // record and no placement reads as "unknown", containment stays
        // "unknown" until the assessment is wired to this projection.
        assert_eq!(run["environmentState"], "unknown");
        assert_eq!(run["executionCapability"], "unknown");
    }

    #[test]
    fn roster_row_carries_recorded_conflict_paths() {
        let (_root, paths) = test_paths("roster-conflict");
        let run_id = run_session(&paths, "sess-truth-parent", "conflict fixture");
        let mut meta =
            test_workspace_meta(&run_id, "sess-truth-parent", WorkspaceState::Conflict);
        meta.conflict = Some(ConflictRecord {
            paths: vec!["src/app.tsx".to_string(), "src/lib.rs".to_string()],
            reason: "parent moved past the candidate".to_string(),
            recorded_at: crate::worker_workspace::now_stamp_public(),
        });
        save_meta(&paths, &meta).unwrap();

        let run = roster_row(&paths, &run_id)["run"].clone();
        assert_eq!(run["integrationState"], "conflict");
        assert_eq!(
            run["conflictPaths"],
            serde_json::json!(["src/app.tsx", "src/lib.rs"])
        );
    }

    #[test]
    fn roster_row_projects_cleanup_states_truthfully() {
        let (_root, paths) = test_paths("roster-cleanup");
        let parent = "sess-truth-parent";

        let failed_run = run_session(&paths, parent, "cleanup failed fixture");
        let mut failed = test_workspace_meta(&failed_run, parent, WorkspaceState::Integrated);
        failed.cleanup = Some(CleanupRecord {
            status: CleanupStatus::Failed,
            failure: Some(CleanupFailure {
                category: CleanupFailureCategory::Locked,
                detail: "worker checkout locked by a running process".to_string(),
                attempted_at: crate::worker_workspace::now_stamp_public(),
                retryable: true,
            }),
            attempts: 2,
            last_attempt_at: Some(crate::worker_workspace::now_stamp_public()),
            disposal_reason: Some(DisposalReason::AcceptedResult),
            result_revision: Some(1),
            verified_ownership: false,
            verified_path_identity: None,
        });
        save_meta(&paths, &failed).unwrap();

        let not_requested_run = run_session(&paths, parent, "cleanup absent fixture");
        save_meta(
            &paths,
            &test_workspace_meta(&not_requested_run, parent, WorkspaceState::ReadyForReview),
        )
        .unwrap();

        let removed_run = run_session(&paths, parent, "cleanup removed fixture");
        let mut removed = test_workspace_meta(&removed_run, parent, WorkspaceState::Released);
        removed.cleanup = Some(CleanupRecord {
            status: CleanupStatus::Removed,
            failure: None,
            attempts: 1,
            last_attempt_at: Some(crate::worker_workspace::now_stamp_public()),
            disposal_reason: Some(DisposalReason::AcceptedResult),
            result_revision: Some(1),
            verified_ownership: true,
            verified_path_identity: None,
        });
        save_meta(&paths, &removed).unwrap();

        let failed_row = roster_row(&paths, &failed_run)["run"].clone();
        assert_eq!(failed_row["cleanup"]["status"], "failed");
        assert_eq!(failed_row["cleanup"]["failure"]["category"], "locked");
        assert_eq!(failed_row["cleanup"]["failure"]["retryable"], true);
        assert_eq!(failed_row["cleanup"]["attempts"], 2);
        assert_eq!(
            failed_row["cleanup"]["disposalReason"], "accepted_result",
            "why the cleanup was authorized is durable truth the UI needs"
        );
        assert_eq!(failed_row["cleanup"]["resultRevision"], 1);

        let not_requested_row = roster_row(&paths, &not_requested_run)["run"].clone();
        assert_eq!(
            not_requested_row["cleanup"]["status"], "not_requested",
            "a workspace without a cleanup episode is not removed"
        );

        let removed_row = roster_row(&paths, &removed_run)["run"].clone();
        assert_eq!(removed_row["cleanup"]["status"], "removed");
        assert_eq!(removed_row["cleanup"]["disposalReason"], "accepted_result");
    }

    #[test]
    fn roster_row_omits_worker_truth_without_worker_workspace() {
        let (_root, paths) = test_paths("roster-legacy");
        // A pre-P6.5 run with no isolated workspace and no workspace meta.
        let run_id = run_session(&paths, "sess-truth-parent", "legacy fixture");

        let run = roster_row(&paths, &run_id)["run"].clone();
        for fabricated in [
            "integrationState",
            "conflictPaths",
            "cleanup",
            "environmentState",
            "executionCapability",
            "fallout",
        ] {
            assert!(
                run.get(fabricated).is_none(),
                "legacy run must not fabricate worker truth key {fabricated}"
            );
        }
    }

    #[test]
    fn roster_row_marks_worker_truth_unavailable_when_workspace_meta_is_unreadable() {
        let (_root, paths) = test_paths("roster-meta-unavailable");
        let parent = "sess-truth-parent";
        let run_id = run_session(&paths, parent, "broken meta fixture");
        save_meta(
            &paths,
            &test_workspace_meta(&run_id, parent, WorkspaceState::ReadyForReview),
        )
        .unwrap();
        std::fs::write(test_workspace_meta_path(&paths, &run_id), b"{not-json").unwrap();

        let run = roster_row(&paths, &run_id)["run"].clone();
        assert_eq!(
            run["workerTruthUnavailable"]["category"],
            "workspace_metadata",
            "a broken durable worker record must not look like a run that never had a worker workspace"
        );
        for fabricated in [
            "integrationState",
            "conflictPaths",
            "cleanup",
            "environmentState",
            "executionCapability",
            "fallout",
        ] {
            assert!(
                run.get(fabricated).is_none(),
                "unavailable worker truth must not fabricate key {fabricated}"
            );
        }
    }

    #[test]
    fn roster_row_binds_fallout_to_the_current_result_revision() {
        let (_root, paths) = test_paths("roster-fallout");
        let parent = "sess-truth-parent";
        let run_id = run_session(&paths, parent, "fallout fixture");
        save_meta(
            &paths,
            &test_workspace_meta(&run_id, parent, WorkspaceState::ReadyForReview),
        )
        .unwrap();

        // No review revision yet: the fallout projection is absent, never
        // fabricated as resolved.
        let run = roster_row(&paths, &run_id)["run"].clone();
        assert!(run.get("fallout").is_none());

        publish_result(&paths, &run_id, 1, WorkerResultFalloutDisposition::Unresolved);
        set_review_revision(&paths, &run_id, Some(1));
        let run = roster_row(&paths, &run_id)["run"].clone();
        assert_eq!(run["fallout"]["resultRevision"], 1);
        assert_eq!(run["fallout"]["disposition"], "unresolved");

        // During takeover custody the takeover result owns finalization, so
        // the projection follows it even though the older review revision
        // still exists.
        publish_result(&paths, &run_id, 2, WorkerResultFalloutDisposition::Resolved);
        set_takeover_revision(&paths, &run_id, Some(2));
        let run = roster_row(&paths, &run_id)["run"].clone();
        assert_eq!(run["fallout"]["resultRevision"], 2);
        assert_eq!(run["fallout"]["disposition"], "resolved");
        set_takeover_revision(&paths, &run_id, None);

        // A revision whose disposition cannot be loaded projects absence —
        // never a fabricated state.
        publish_result(&paths, &run_id, 3, WorkerResultFalloutDisposition::None);
        set_review_revision(&paths, &run_id, Some(9));
        let run = roster_row(&paths, &run_id)["run"].clone();
        assert!(
            run.get("fallout").is_none(),
            "a missing disposition must not be projected as resolved"
        );
    }

    #[test]
    fn roster_fallout_read_does_not_rehash_retained_result_bytes() {
        let (root, paths) = test_paths("roster-fallout-metadata-only");
        let parent = "sess-truth-parent";
        let run_id = run_session(&paths, parent, "fallout metadata fixture");
        save_meta(
            &paths,
            &test_workspace_meta(&run_id, parent, WorkspaceState::ReadyForReview),
        )
        .unwrap();

        let source = root.path().join("report.md");
        std::fs::write(&source, b"published bytes").unwrap();
        let published = publish_result_with_retained(
            &paths,
            &run_id,
            1,
            WorkerResultFalloutDisposition::Unresolved,
            &source,
        );
        let retained = WorkerResultStore::retained_path(
            &paths,
            &run_id,
            1,
            &published.retained_entries[0].retained_reference,
        )
        .unwrap();
        std::fs::write(&retained, b"tampered after publication").unwrap();
        assert!(
            WorkerResultStore::load_disposition(&paths, &run_id, 1).is_err(),
            "the full integrity read must still reject retained-byte corruption"
        );

        set_review_revision(&paths, &run_id, Some(1));
        let run = roster_row(&paths, &run_id)["run"].clone();
        assert_eq!(run["fallout"]["resultRevision"], 1);
        assert_eq!(
            run["fallout"]["disposition"],
            "unresolved",
            "roster projection should read bounded disposition metadata instead of re-hashing retained bytes"
        );
    }

    #[test]
    fn roster_fallout_metadata_read_still_requires_the_published_result_record() {
        let (root, paths) = test_paths("roster-fallout-result-identity");
        let parent = "sess-truth-parent";
        let run_id = run_session(&paths, parent, "fallout identity fixture");
        save_meta(
            &paths,
            &test_workspace_meta(&run_id, parent, WorkspaceState::ReadyForReview),
        )
        .unwrap();

        let source = root.path().join("report.md");
        std::fs::write(&source, b"published bytes").unwrap();
        let published = publish_result_with_retained(
            &paths,
            &run_id,
            1,
            WorkerResultFalloutDisposition::Unresolved,
            &source,
        );
        let retained = WorkerResultStore::retained_path(
            &paths,
            &run_id,
            1,
            &published.retained_entries[0].retained_reference,
        )
        .unwrap();
        let revision_root = retained.parent().unwrap().parent().unwrap();
        std::fs::remove_file(revision_root.join("result.json")).unwrap();

        set_review_revision(&paths, &run_id, Some(1));
        let run = roster_row(&paths, &run_id)["run"].clone();
        assert!(
            run.get("fallout").is_none(),
            "a disposition file without its published result record must not become roster truth"
        );
    }

    // P9.3: the roster row must carry the bounded run-detail projection so the
    // rail can surface operational truth without opening the run.
    #[test]
    fn roster_row_carries_p93_capability_and_workspace_facets() {
        let (_root, paths) = test_paths("roster-p93-facets");
        let parent = "sess-truth-parent";
        let run_id = run_session(&paths, parent, "p93 roster facets");
        save_meta(
            &paths,
            &test_workspace_meta(&run_id, parent, WorkspaceState::ReadyForReview),
        )
        .unwrap();
        // F7 no longer infers private placement from a lease + worker path.
        // This synthetic roster fixture intentionally has no durable
        // WorkspaceAssignment, so the UI must keep placement unavailable.
        test_mutate_agent_run(&paths, &run_id, |run| {
            run.capability_lease = Some(RunCapabilityLease {
                schema_version: RUN_CAPABILITY_LEASE_SCHEMA_VERSION,
                revision: 1,
                requested_profile: "execute".to_string(),
                requested_requirements: vec!["validation_execute".to_string()],
                spawn_tool_ceiling: Vec::new(),
                authority_summary: vec!["project_read".to_string()],
                workspace_requirement: RunWorkspaceRequirement::Isolated,
                matrix_fingerprint: "fixture-matrix".to_string(),
                manifest_fingerprint_at_revision: "fixture-manifest".to_string(),
                pending_artifact_ref: "pending:fixture".to_string(),
                created_at: Local::now().to_rfc3339(),
            });
        })
        .unwrap();

        let run = roster_row(&paths, &run_id)["run"].clone();
        let detail = run
            .get("detail")
            .unwrap_or_else(|| panic!("roster rows must carry the P9.3 detail projection"));
        assert_eq!(detail["capability"]["state"], "ready");
        assert_eq!(detail["workspace"]["kind"], "workspace_unavailable");
        assert_eq!(detail["result"]["state"], "no_result_yet");
        // The roster is the hot path: it never carries the validation facet.
        assert!(
            detail.get("validation").is_none(),
            "roster rows must omit the validation evidence facet"
        );
    }

    #[test]
    fn roster_row_keeps_legacy_runs_capability_unavailable() {
        let (_root, paths) = test_paths("roster-p93-legacy");
        let parent = "sess-truth-parent";
        let run_id = run_session(&paths, parent, "p93 legacy capability");

        let run = roster_row(&paths, &run_id)["run"].clone();
        let detail = run
            .get("detail")
            .unwrap_or_else(|| panic!("roster rows must carry the P9.3 detail projection"));
        assert_eq!(detail["capability"]["state"], "unavailable");
        assert!(
            detail.get("workspace").is_none(),
            "a legacy run with no durable workspace evidence must not claim a workspace kind"
        );
    }
}
