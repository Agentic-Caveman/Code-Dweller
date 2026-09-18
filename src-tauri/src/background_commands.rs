//! Session-owned state for commands that outlive the model turn.
//!
//! The registry deliberately stores bytes rather than `String`s. A process can
//! write an incomplete UTF-8 sequence at a read boundary, and retaining the
//! original bytes lets the next poll observe the rest without panicking.

use chrono::Utc;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::{atomic::{AtomicBool, Ordering}, Arc, Mutex};
use tokio::sync::watch;
use uuid::Uuid;

/// A background job keeps a bounded, newest-first window for each output
/// stream. This is deliberately larger than one model poll so a slow reader
/// does not immediately lose useful command output.
const MAX_STREAM_BYTES: usize = 2 * 1024 * 1024;
const MAX_POLL_BYTES: usize = 64 * 1024;
const APPEND_CHUNK_BYTES: usize = 16 * 1024;
const MAX_HANDLES: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BackgroundCommandStatus {
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl BackgroundCommandStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone)]
struct OutputEvent {
    /// Cursor is per stream. A single global cursor cannot represent bounded
    /// polling when stdout and stderr are interleaved independently.
    cursor: u64,
    stdout: bool,
    bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
struct Entry {
    session_id: String,
    request_id: String,
    events: Vec<OutputEvent>,
    next_stdout_cursor: u64,
    next_stderr_cursor: u64,
    stdout_bytes: usize,
    stderr_bytes: usize,
    discarded_stdout_bytes: u64,
    discarded_stderr_bytes: u64,
    truncated: bool,
    status: BackgroundCommandStatus,
    exit_code: Option<i32>,
    native_exit_code: Option<i32>,
    started_at: String,
    finished_at: Option<String>,
    cancel: watch::Sender<bool>,
    cancel_requested: Arc<AtomicBool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BackgroundCommandSnapshot {
    /// `handle` remains for compatibility with the existing tool/UI contract.
    pub handle: String,
    pub job_id: String,
    pub session_id: String,
    pub request_id: String,
    pub status: String,
    pub stdout: String,
    pub stderr: String,
    /// Compatibility cursor. New callers should persist the stream-specific
    /// cursors because each stream is independently capped per poll.
    pub next_cursor: u64,
    pub next_stdout_cursor: u64,
    pub next_stderr_cursor: u64,
    pub truncated: bool,
    pub discarded_stdout_bytes: u64,
    pub discarded_stderr_bytes: u64,
    pub exit_code: Option<i32>,
    pub native_exit_code: Option<i32>,
    pub started_at: String,
    pub finished_at: Option<String>,
}

#[derive(Clone, Default)]
pub(crate) struct BackgroundCommandState {
    entries: Arc<Mutex<HashMap<String, Entry>>>,
}

impl BackgroundCommandState {
    pub(crate) fn start(
        &self,
        session_id: String,
        request_id: String,
    ) -> Result<(String, watch::Receiver<bool>), String> {
        let session_id = required_owner_part(session_id, "sessionId")?;
        let request_id = required_owner_part(request_id, "requestId")?;
        let (cancel, receiver) = watch::channel(false);
        let cancel_requested = Arc::new(AtomicBool::new(false));
        let handle = format!("cmd-{}", Uuid::new_v4());
        let entry = Entry {
            session_id,
            request_id,
            events: Vec::new(),
            next_stdout_cursor: 0,
            next_stderr_cursor: 0,
            stdout_bytes: 0,
            stderr_bytes: 0,
            discarded_stdout_bytes: 0,
            discarded_stderr_bytes: 0,
            truncated: false,
            status: BackgroundCommandStatus::Running,
            exit_code: None,
            native_exit_code: None,
            started_at: Utc::now().to_rfc3339(),
            finished_at: None,
            cancel,
            cancel_requested,
        };
        let mut entries = self.entries.lock().expect("background registry lock");
        if entries.len() >= MAX_HANDLES {
            if let Some(oldest) = entries
                .iter()
                .filter(|(_, value)| value.status != BackgroundCommandStatus::Running)
                .min_by_key(|(_, value)| value.finished_at.clone().unwrap_or_default())
                .map(|(handle, _)| handle.clone())
            {
                entries.remove(&oldest);
            }
        }
        entries.insert(handle.clone(), entry);
        Ok((handle, receiver))
    }

    pub(crate) fn append_stdout(&self, handle: &str, bytes: &[u8]) {
        self.append(handle, bytes, true);
    }

    pub(crate) fn append_stderr(&self, handle: &str, bytes: &[u8]) {
        self.append(handle, bytes, false);
    }

    fn append(&self, handle: &str, bytes: &[u8], stdout: bool) {
        let Ok(mut entries) = self.entries.lock() else { return };
        let Some(entry) = entries.get_mut(handle) else { return };
        if entry.status != BackgroundCommandStatus::Running || bytes.is_empty() {
            return;
        }
        for chunk in bytes.chunks(APPEND_CHUNK_BYTES) {
            let cursor = if stdout {
                let cursor = entry.next_stdout_cursor;
                entry.next_stdout_cursor = entry.next_stdout_cursor.saturating_add(chunk.len() as u64);
                cursor
            } else {
                let cursor = entry.next_stderr_cursor;
                entry.next_stderr_cursor = entry.next_stderr_cursor.saturating_add(chunk.len() as u64);
                cursor
            };
            if stdout {
                entry.stdout_bytes += chunk.len();
            } else {
                entry.stderr_bytes += chunk.len();
            }
            entry.events.push(OutputEvent {
                cursor,
                stdout,
                bytes: chunk.to_vec(),
            });
            trim_stream(entry, stdout);
        }
    }

    pub(crate) fn finish(
        &self,
        handle: &str,
        status: BackgroundCommandStatus,
        exit_code: Option<i32>,
        native_exit_code: Option<i32>,
    ) {
        let Ok(mut entries) = self.entries.lock() else { return };
        let Some(entry) = entries.get_mut(handle) else { return };
        if entry.status != BackgroundCommandStatus::Running {
            return;
        }
        entry.status = status;
        entry.exit_code = exit_code;
        entry.native_exit_code = native_exit_code;
        entry.finished_at = Some(Utc::now().to_rfc3339());
    }

    /// Cancel a job only when both owner components match exactly.
    pub(crate) fn cancel_owned(&self, handle: &str, session_id: &str, request_id: &str) -> bool {
        let Ok(entries) = self.entries.lock() else { return false };
        let Some(entry) = entries.get(handle) else { return false };
        if entry.status != BackgroundCommandStatus::Running
            || entry.session_id != session_id
            || entry.request_id != request_id
        {
            return false;
        }
        entry.cancel_requested.store(true, Ordering::Release);
        let _ = entry.cancel.send(true);
        true
    }

    /// Internal shutdown path. It intentionally does not accept an external
    /// identity because application shutdown owns every registry entry.
    fn cancel_unchecked(&self, handle: &str) -> bool {
        let Ok(entries) = self.entries.lock() else { return false };
        let Some(entry) = entries.get(handle) else { return false };
        if entry.status != BackgroundCommandStatus::Running {
            return false;
        }
        entry.cancel_requested.store(true, Ordering::Release);
        let _ = entry.cancel.send(true);
        true
    }

    pub(crate) fn cancel_session(&self, session_id: &str) -> usize {
        let handles: Vec<String> = self
            .entries
            .lock()
            .map(|entries| {
                entries
                    .iter()
                    .filter(|(_, entry)| entry.status == BackgroundCommandStatus::Running && entry.session_id == session_id)
                    .map(|(handle, _)| handle.clone())
                    .collect()
            })
            .unwrap_or_default();
        handles
            .into_iter()
            .filter(|handle| self.cancel_unchecked(handle))
            .count()
    }

    pub(crate) fn is_cancel_requested(&self, handle: &str) -> bool {
        self.entries
            .lock()
            .ok()
            .and_then(|entries| entries.get(handle).map(|entry| entry.cancel_requested.load(Ordering::Acquire)))
            .unwrap_or(false)
    }

    pub(crate) fn snapshot(
        &self,
        handle: &str,
        cursor: u64,
        session_id: &str,
        request_id: &str,
        stream_cursors: Option<(u64, u64)>,
    ) -> Result<BackgroundCommandSnapshot, String> {
        let entries = self
            .entries
            .lock()
            .map_err(|_| "background registry unavailable".to_string())?;
        let entry = entries
            .get(handle)
            .ok_or_else(|| "unknown background command handle".to_string())?;
        if entry.session_id != session_id || entry.request_id != request_id {
            return Err("background command handle belongs to another session or request".to_string());
        }
        let (stdout_cursor, stderr_cursor) = stream_cursors.unwrap_or((cursor, cursor));
        let (stdout, next_stdout_cursor) = poll_stream(entry, stdout_cursor, true);
        let (stderr, next_stderr_cursor) = poll_stream(entry, stderr_cursor, false);
        Ok(BackgroundCommandSnapshot {
            handle: handle.to_string(),
            job_id: handle.to_string(),
            session_id: entry.session_id.clone(),
            request_id: entry.request_id.clone(),
            status: entry.status.as_str().to_string(),
            stdout: String::from_utf8_lossy(&stdout).to_string(),
            stderr: String::from_utf8_lossy(&stderr).to_string(),
            next_cursor: next_stdout_cursor.max(next_stderr_cursor),
            next_stdout_cursor,
            next_stderr_cursor,
            truncated: entry.truncated,
            discarded_stdout_bytes: entry.discarded_stdout_bytes,
            discarded_stderr_bytes: entry.discarded_stderr_bytes,
            exit_code: entry.exit_code,
            native_exit_code: entry.native_exit_code,
            started_at: entry.started_at.clone(),
            finished_at: entry.finished_at.clone(),
        })
    }

    pub(crate) fn cancel_all(&self) {
        let handles: Vec<String> = self
            .entries
            .lock()
            .map(|entries| entries.keys().cloned().collect())
            .unwrap_or_default();
        for handle in handles {
            let _ = self.cancel_unchecked(&handle);
        }
    }
}

fn required_owner_part(value: String, label: &str) -> Result<String, String> {
    let value = value.trim().to_string();
    if value.is_empty() {
        Err(format!("background command requires a non-empty {label}"))
    } else {
        Ok(value)
    }
}

fn trim_stream(entry: &mut Entry, stdout: bool) {
    let bytes = if stdout { entry.stdout_bytes } else { entry.stderr_bytes };
    if bytes <= MAX_STREAM_BYTES {
        return;
    }
    entry.truncated = true;
    let mut remaining = bytes - MAX_STREAM_BYTES;
    let mut index = 0;
    while remaining > 0 && index < entry.events.len() {
        if entry.events[index].stdout != stdout {
            index += 1;
            continue;
        }
        let event_len = entry.events[index].bytes.len();
        let drop_len = event_len.min(remaining);
        if drop_len == event_len {
            entry.events.remove(index);
        } else {
            entry.events[index].bytes.drain(..drop_len);
            entry.events[index].cursor = entry.events[index].cursor.saturating_add(drop_len as u64);
            index += 1;
        }
        remaining -= drop_len;
        if stdout {
            entry.stdout_bytes -= drop_len;
            entry.discarded_stdout_bytes = entry.discarded_stdout_bytes.saturating_add(drop_len as u64);
        } else {
            entry.stderr_bytes -= drop_len;
            entry.discarded_stderr_bytes = entry.discarded_stderr_bytes.saturating_add(drop_len as u64);
        }
    }
}

fn poll_stream(entry: &Entry, cursor: u64, stdout: bool) -> (Vec<u8>, u64) {
    let mut output = Vec::new();
    let mut next_cursor = cursor;
    for event in entry.events.iter().filter(|event| event.stdout == stdout) {
        let event_end = event.cursor.saturating_add(event.bytes.len() as u64);
        if event_end <= cursor {
            continue;
        }
        let start = cursor.max(event.cursor);
        let offset = start.saturating_sub(event.cursor) as usize;
        let available = event.bytes.len().saturating_sub(offset);
        let take = available.min(MAX_POLL_BYTES.saturating_sub(output.len()));
        if take == 0 {
            break;
        }
        output.extend_from_slice(&event.bytes[offset..offset + take]);
        next_cursor = start.saturating_add(take as u64);
        if output.len() >= MAX_POLL_BYTES {
            break;
        }
    }
    (output, next_cursor)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner() -> (String, String) {
        ("sess-a".to_string(), "req-a".to_string())
    }

    #[test]
    fn handles_are_independent_and_cursor_reads_are_incremental() {
        let state = BackgroundCommandState::default();
        let (first, _) = state.start("sess-a".to_string(), "req-a".to_string()).unwrap();
        let (second, _) = state.start("sess-b".to_string(), "req-b".to_string()).unwrap();
        assert_eq!(state.snapshot(&first, 0, "sess-a", "req-a", None).unwrap().status, "running");
        state.append_stdout(&first, b"one");
        state.append_stdout(&second, b"two");
        let first_snapshot = state.snapshot(&first, 0, "sess-a", "req-a", None).unwrap();
        assert_eq!(first_snapshot.stdout, "one");
        assert_eq!(state.snapshot(&second, 0, "sess-b", "req-b", None).unwrap().stdout, "two");
        state.append_stdout(&first, b"-more");
        assert_eq!(state.snapshot(&first, 3, "sess-a", "req-a", None).unwrap().stdout, "-more");
        assert!(state.snapshot(&first, 0, "sess-b", "req-a", None).is_err());
        assert!(state.snapshot(&first, 0, "sess-a", "req-b", None).is_err());
        assert!(state.snapshot("unknown", 0, "sess-a", "req-a", None).is_err());
    }

    #[test]
    fn cancellation_requires_exact_owner_pair() {
        let state = BackgroundCommandState::default();
        let (handle, mut cancel) = state.start("sess-a".to_string(), "req-a".to_string()).unwrap();
        assert!(!state.cancel_owned(&handle, "sess-b", "req-a"));
        assert!(!state.cancel_owned(&handle, "sess-a", "req-b"));
        assert!(state.cancel_owned(&handle, "sess-a", "req-a"));
        assert!(*cancel.borrow_and_update());
    }

    #[test]
    fn finish_and_cancel_are_terminal_and_bounded() {
        let state = BackgroundCommandState::default();
        let (handle, mut cancel) = state.start("sess-a".to_string(), "req-a".to_string()).unwrap();
        state.append_stderr(&handle, &vec![b'x'; MAX_STREAM_BYTES + 1]);
        let snapshot = state.snapshot(&handle, 0, "sess-a", "req-a", None).unwrap();
        assert!(snapshot.truncated);
        assert_eq!(snapshot.stderr.len(), MAX_POLL_BYTES);
        assert_eq!(snapshot.discarded_stderr_bytes, 1);
        assert!(state.cancel_owned(&handle, "sess-a", "req-a"));
        assert!(*cancel.borrow_and_update());
        state.finish(&handle, BackgroundCommandStatus::Cancelled, None, None);
        assert_eq!(state.snapshot(&handle, 0, "sess-a", "req-a", None).unwrap().status, "cancelled");
        assert!(!state.cancel_owned(&handle, "sess-a", "req-a"));
        state.append_stdout(&handle, b"ignored");
        assert_eq!(state.snapshot(&handle, 0, "sess-a", "req-a", None).unwrap().stdout, "");
    }

    #[test]
    fn newest_bytes_are_retained_and_streams_have_independent_poll_cursors() {
        let state = BackgroundCommandState::default();
        let (handle, _) = state.start("sess-a".to_string(), "req-a".to_string()).unwrap();
        state.append_stdout(&handle, &vec![b'a'; MAX_STREAM_BYTES]);
        state.append_stdout(&handle, b"tail");
        let snapshot = state.snapshot(&handle, 0, "sess-a", "req-a", None).unwrap();
        assert_eq!(snapshot.discarded_stdout_bytes, 4);
        let all = state.snapshot(&handle, 0, "sess-a", "req-a", Some((MAX_STREAM_BYTES as u64 - 4, 0))).unwrap();
        assert_eq!(all.stdout, "aaaa".to_string() + "tail");
        let first_poll = state.snapshot(&handle, 0, "sess-a", "req-a", None).unwrap();
        let second_poll = state.snapshot(
            &handle,
            first_poll.next_cursor,
            "sess-a",
            "req-a",
            Some((first_poll.next_stdout_cursor, first_poll.next_stderr_cursor)),
        ).unwrap();
        assert_eq!(second_poll.stdout.len(), MAX_POLL_BYTES);
    }

    #[test]
    fn session_cancellation_only_marks_jobs_in_that_session() {
        let state = BackgroundCommandState::default();
        let (first, _) = state.start("sess-a".to_string(), "req-a".to_string()).unwrap();
        let (second, _) = state.start("sess-b".to_string(), "req-b".to_string()).unwrap();
        assert_eq!(state.cancel_session("sess-a"), 1);
        assert!(state.is_cancel_requested(&first));
        assert!(!state.is_cancel_requested(&second));
    }

    #[test]
    fn owner_identity_is_mandatory() {
        assert!(BackgroundCommandState::default().start(" ".to_string(), "req".to_string()).is_err());
        assert!(BackgroundCommandState::default().start("sess".to_string(), " ".to_string()).is_err());
        let _ = owner();
    }

    #[test]
    fn incomplete_utf8_is_retained_as_bytes_until_snapshot() {
        let state = BackgroundCommandState::default();
        let (handle, _) = state.start("sess-a".to_string(), "req-a".to_string()).unwrap();
        state.append_stdout(&handle, &[0xe2]);
        state.append_stdout(&handle, &[0x82, 0xac]);
        let snapshot = state.snapshot(&handle, 0, "sess-a", "req-a", None).unwrap();
        assert_eq!(snapshot.stdout, "€");
    }
}
