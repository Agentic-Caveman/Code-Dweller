//! Session-owned command state, durable output retention, and the Tauri UI bridge.

use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};
use tauri::State;
use tokio::sync::watch;
use uuid::Uuid;

const MAX_STREAM_BYTES: usize = 2 * 1024 * 1024;
const MAX_POLL_BYTES: usize = 64 * 1024;
const APPEND_CHUNK_BYTES: usize = 16 * 1024;
const MAX_INLINE_TAIL_BYTES: usize = 4 * 1024;
const MAX_LIST_TAIL_BYTES: usize = 2 * 1024;
const MAX_TERMINAL_RECORDS: usize = 256;
const OUTPUT_DIRECTORY: &str = "output";
const REGISTRY_FILE: &str = "registry.json";
const REGISTRY_VERSION: u32 = 1;
const MAX_OUTPUT_SEARCH_MATCHES: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum BackgroundCommandStatus {
    Starting,
    Running,
    Completed,
    Failed,
    Cancelled,
    Lost,
}

impl BackgroundCommandStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Lost => "lost",
        }
    }

    fn is_active(self) -> bool {
        matches!(self, Self::Starting | Self::Running)
    }

    fn is_terminal(self) -> bool {
        !self.is_active()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BackgroundTaskPresentation {
    pub activity_title: Option<String>,
    pub agent_intent: Option<String>,
}

impl BackgroundTaskPresentation {
    pub(crate) fn from_target(
        title: Option<&str>,
        intent: Option<&str>,
    ) -> Self {
        let clean = |text: &str| {
            let text = crate::secret_sanitizer::redact_detected(text);
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            (!text.is_empty()).then_some(text)
        };
        Self {
            activity_title: title.and_then(clean),
            agent_intent: intent.and_then(clean),
        }
    }
}

/// Empty activityTitle explicitly means continue the existing heading.
/// Keep only a bounded, request-scoped display history; this is not authority.
pub(crate) fn presentation_for_call(
    session: Option<&str>,
    request: Option<&str>,
    agent: Option<&str>,
    target: &crate::tool_timeline::ToolTargetView,
) -> BackgroundTaskPresentation {
    type Key = (String, String, Option<String>);
    static HEADINGS: std::sync::OnceLock<Mutex<Vec<(Key, String)>>> = std::sync::OnceLock::new();
    let mut presentation = BackgroundTaskPresentation::from_target(
        target.activity_title.as_deref(), target.agent_intent.as_deref(),
    );
    let (Some(session), Some(request)) = (session, request) else { return presentation; };
    if session.is_empty() || request.is_empty() { return presentation; }
    let key = (session.to_string(), request.to_string(), agent.map(str::to_string));
    if let Ok(mut headings) = HEADINGS.get_or_init(|| Mutex::new(Vec::new())).lock() {
        let previous = headings.iter().position(|(existing, _)| existing == &key)
            .map(|index| headings.remove(index).1);
        if presentation.activity_title.is_none() {
            presentation.activity_title = previous;
        }
        if let Some(title) = &presentation.activity_title {
            if headings.len() >= 256 { headings.remove(0); }
            headings.push((key, title.clone()));
        }
    }
    presentation
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BackgroundCommandMetadata {
    /// Display-only metadata captured from the original tool call, not inferred from the command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presentation: Option<BackgroundTaskPresentation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_security: Option<serde_json::Value>,
    pub session_id: String,
    pub request_id: String,
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_round_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_batch_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_runtime: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_cwd: Option<String>,
    pub agent_id: Option<String>,
    pub origin: Option<String>,
    pub command: String,
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dedupe_key: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct BackgroundCommandOutputPaths {
    pub stdout: PathBuf,
    pub stderr: PathBuf,
}

pub(crate) struct ManagedBackgroundCommand {
    pub handle: String,
    pub cancel: watch::Receiver<bool>,
}

#[derive(Debug, Clone)]
pub(crate) struct BackgroundCommandPromotion {
    pub handle: String,
    pub effective_lifetime: crate::run_evidence::CommandEffectLifetime,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BackgroundCommandOutputDetails {
    pub stdout_artifact_ref: Option<String>,
    pub stderr_artifact_ref: Option<String>,
    pub stdout_bytes: u64,
    pub stderr_bytes: u64,
    pub stdout_tail: String,
    pub stderr_tail: String,
    pub stdout_tail_truncated: bool,
    pub stderr_tail_truncated: bool,
    pub has_more_stdout: bool,
    pub has_more_stderr: bool,
    pub complete: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BackgroundCommandSnapshot {
    pub execution_security: Option<serde_json::Value>,
    /// handle remains compatible with the existing tool/UI contract.
    pub handle: String,
    pub job_id: String,
    pub session_id: String,
    pub request_id: String,
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing)]
    pub attempt_id: Option<String>,
    #[serde(skip_serializing)]
    pub model_round_id: Option<String>,
    #[serde(skip_serializing)]
    pub tool_batch_id: Option<String>,
    #[serde(skip_serializing)]
    pub command_runtime: Option<String>,
    #[serde(skip_serializing)]
    pub command_cwd: Option<String>,
    pub agent_id: Option<String>,
    pub origin: Option<String>,
    pub command: String,
    pub workspace: Option<String>,
    pub process_id: Option<u32>,
    pub status: String,
    /// Output since the supplied cursors; complete output is retained on disk.
    pub stdout: String,
    pub stderr: String,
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
    pub duration_ms: u64,
    pub output_details: BackgroundCommandOutputDetails,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BackgroundCommandUiJob {
    pub activity_title: Option<String>,
    pub agent_intent: Option<String>,
    pub handle: String,
    pub job_id: String,
    pub session_id: String,
    pub request_id: String,
    pub tool_call_id: Option<String>,
    pub agent_id: Option<String>,
    pub origin: Option<String>,
    pub command: String,
    pub workspace: Option<String>,
    pub process_id: Option<u32>,
    pub status: String,
    /// Bounded tails for the list view; the snapshot command pages full output.
    pub stdout: String,
    pub stderr: String,
    pub stdout_artifact_ref: Option<String>,
    pub stderr_artifact_ref: Option<String>,
    pub stdout_bytes: u64,
    pub stderr_bytes: u64,
    pub stdout_tail_truncated: bool,
    pub stderr_tail_truncated: bool,
    pub output_complete: bool,
    pub exit_code: Option<i32>,
    pub native_exit_code: Option<i32>,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BackgroundCommandJobList {
    pub jobs: Vec<BackgroundCommandUiJob>,
    pub has_history: bool,
    pub has_ever_backgrounded: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BackgroundCommandOutputPage {
    pub stdout: String,
    pub stderr: String,
    pub next_stdout_cursor: u64,
    pub next_stderr_cursor: u64,
    pub has_more_stdout: bool,
    pub has_more_stderr: bool,
    pub stdout_bytes: u64,
    pub stderr_bytes: u64,
    pub complete: bool,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BackgroundCommandOutputMatch {
    pub stream: &'static str,
    pub byte_offset: u64,
    pub snippet: String,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BackgroundCommandOutputSearch {
    pub query: String,
    pub case_sensitive: bool,
    pub matches: Vec<BackgroundCommandOutputMatch>,
    pub match_count: usize,
    pub limit: usize,
    pub limit_reached: bool,
    pub stdout_bytes: u64,
    pub stderr_bytes: u64,
}

#[derive(Debug, Clone)]
struct OutputEvent {
    cursor: u64,
    stdout: bool,
    bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
struct Entry {
    metadata: BackgroundCommandMetadata,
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
    process_id: Option<u32>,
    output_paths: Option<BackgroundCommandOutputPaths>,
    output_lock: Arc<Mutex<()>>,
    published: bool,
    notification_delivered: bool,
    cancel: watch::Sender<bool>,
    /// A durable-state-backed wake signal for optional model waits. This is
    /// separate from command cancellation and does not suspend the process.
    terminal_status: watch::Sender<BackgroundCommandStatus>,
    /// Advances on new stdout/stderr or terminal transition; used for bounded
    /// observation waits without interpreting previously-retained bytes as new.
    output_progress: watch::Sender<u64>,
    cancel_requested: Arc<AtomicBool>,
}

#[derive(Clone)]
struct SnapshotEntry {
    metadata: BackgroundCommandMetadata,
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
    process_id: Option<u32>,
    output_paths: Option<BackgroundCommandOutputPaths>,
    output_lock: Arc<Mutex<()>>,
}

impl From<&Entry> for SnapshotEntry {
    fn from(entry: &Entry) -> Self {
        Self {
            metadata: entry.metadata.clone(),
            events: if entry.output_paths.is_none() {
                entry.events.clone()
            } else {
                Vec::new()
            },
            next_stdout_cursor: entry.next_stdout_cursor,
            next_stderr_cursor: entry.next_stderr_cursor,
            stdout_bytes: entry.stdout_bytes,
            stderr_bytes: entry.stderr_bytes,
            discarded_stdout_bytes: entry.discarded_stdout_bytes,
            discarded_stderr_bytes: entry.discarded_stderr_bytes,
            truncated: entry.truncated,
            status: entry.status,
            exit_code: entry.exit_code,
            native_exit_code: entry.native_exit_code,
            started_at: entry.started_at.clone(),
            finished_at: entry.finished_at.clone(),
            process_id: entry.process_id,
            output_paths: entry.output_paths.clone(),
            output_lock: Arc::clone(&entry.output_lock),
        }
    }
}

#[derive(Debug, Clone, Hash, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HistoryKey {
    session_id: String,
    workspace: Option<String>,
}

#[derive(Debug, Clone)]
struct Storage {
    directory: PathBuf,
    output_directory: PathBuf,
    registry_path: PathBuf,
}

#[derive(Default)]
struct Registry {
    entries: HashMap<String, Entry>,
    ever_backgrounded: HashSet<HistoryKey>,
    /// Volatile reservation prevents parallel emitters. A crash clears it and
    /// leaves the persisted, unacknowledged notice available for replay.
    notification_in_flight: HashSet<String>,
    storage: Option<Storage>,
}

#[derive(Clone, Default)]
pub(crate) struct BackgroundCommandState {
    inner: Arc<Mutex<Registry>>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedRegistry {
    version: u32,
    entries: HashMap<String, PersistedEntry>,
    ever_backgrounded: HashSet<HistoryKey>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PersistedEntry {
    metadata: BackgroundCommandMetadata,
    status: BackgroundCommandStatus,
    stdout_bytes: u64,
    stderr_bytes: u64,
    discarded_stdout_bytes: u64,
    discarded_stderr_bytes: u64,
    truncated: bool,
    exit_code: Option<i32>,
    native_exit_code: Option<i32>,
    started_at: String,
    finished_at: Option<String>,
    process_id: Option<u32>,
    has_output_files: bool,
    published: bool,
    notification_delivered: bool,
}

impl BackgroundCommandState {
    /// Load state from the exact directory supplied by app setup.
    pub(crate) fn initialize(&self, directory: PathBuf) -> Result<(), String> {
        let mut current = self
            .inner
            .lock()
            .map_err(|_| "background registry lock is poisoned".to_string())?;
        if let Some(existing) = &current.storage {
            return if existing.directory == directory {
                Ok(())
            } else {
                Err("background registry was initialized with a different directory".to_string())
            };
        }
        if !current.entries.is_empty() || !current.ever_backgrounded.is_empty() {
            return Err("background registry must be initialized before jobs are added".to_string());
        }
        let output_directory = directory.join(OUTPUT_DIRECTORY);
        fs::create_dir_all(&output_directory)
            .map_err(|error| format!("create background command storage: {error}"))?;
        let storage = Storage {
            registry_path: directory.join(REGISTRY_FILE),
            directory,
            output_directory,
        };
        let persisted = if storage.registry_path.exists() {
            let bytes = fs::read(&storage.registry_path)
                .map_err(|error| format!("read background command registry: {error}"))?;
            serde_json::from_slice::<PersistedRegistry>(&bytes)
                .map_err(|error| format!("parse background command registry: {error}"))?
        } else {
            PersistedRegistry {
                version: REGISTRY_VERSION,
                entries: HashMap::new(),
                ever_backgrounded: HashSet::new(),
            }
        };
        if persisted.version != REGISTRY_VERSION {
            return Err(format!(
                "unsupported background command registry version {}",
                persisted.version
            ));
        }

        let mut restored = Registry {
            entries: HashMap::new(),
            ever_backgrounded: persisted.ever_backgrounded,
            notification_in_flight: HashSet::new(),
            storage: Some(storage.clone()),
        };
        for (handle, stored) in persisted.entries {
            validate_handle(&handle)?;
            let metadata = validate_metadata(stored.metadata)?;
            let paths = if stored.has_output_files {
                let paths = output_paths(&storage, &handle);
                fs::metadata(&paths.stdout)
                    .map_err(|error| format!("read retained stdout for {handle}: {error}"))?;
                fs::metadata(&paths.stderr)
                    .map_err(|error| format!("read retained stderr for {handle}: {error}"))?;
                Some(paths)
            } else {
                None
            };
            let (cancel, _) = watch::channel(false);
            let recovered_status = if stored.status.is_active() {
                BackgroundCommandStatus::Lost
            } else {
                stored.status
            };
            let (terminal_status, _) = watch::channel(recovered_status);
            let (output_progress, _) = watch::channel(0_u64);
            let mut entry = Entry {
                metadata,
                events: Vec::new(),
                next_stdout_cursor: match paths.as_ref() {
                    Some(paths) => output_file_len(Some(&paths.stdout))?,
                    None => stored.stdout_bytes,
                },
                next_stderr_cursor: match paths.as_ref() {
                    Some(paths) => output_file_len(Some(&paths.stderr))?,
                    None => stored.stderr_bytes,
                },
                stdout_bytes: 0,
                stderr_bytes: 0,
                discarded_stdout_bytes: stored.discarded_stdout_bytes,
                discarded_stderr_bytes: stored.discarded_stderr_bytes,
                truncated: stored.truncated,
                status: stored.status,
                exit_code: stored.exit_code,
                native_exit_code: stored.native_exit_code,
                started_at: stored.started_at,
                finished_at: stored.finished_at,
                process_id: stored.process_id,
                output_paths: paths,
                output_lock: Arc::new(Mutex::new(())),
                published: stored.published,
                notification_delivered: stored.notification_delivered,
                cancel,
                terminal_status,
                output_progress,
                cancel_requested: Arc::new(AtomicBool::new(false)),
            };
            if entry.status.is_active() {
                entry.status = BackgroundCommandStatus::Lost;
                entry.finished_at = Some(Utc::now().to_rfc3339());
            }
            restored.entries.insert(handle, entry);
        }
        let evicted = prune_terminal(&mut restored);
        persist_registry(&restored)?;
        cleanup_evicted_outputs(evicted)?;
        cleanup_orphan_outputs(&storage, &restored)?;
        *current = restored;
        Ok(())
    }

    /// Create a hidden Starting record before launching a managed process.
    pub(crate) fn prepare_managed_foreground(
        &self,
        metadata: BackgroundCommandMetadata,
    ) -> Result<ManagedBackgroundCommand, String> {
        if self
            .inner
            .lock()
            .map_err(|_| "background registry lock is poisoned".to_string())?
            .storage
            .is_none()
        {
            return Err("background command persistence is not initialized".to_string());
        }
        self.insert(metadata)
    }

    /// Legacy registration retained for existing in-memory callers.
    #[cfg(test)]
    pub(crate) fn start(
        &self,
        session_id: String,
        request_id: String,
    ) -> Result<(String, watch::Receiver<bool>), String> {
        let prepared = self.insert(BackgroundCommandMetadata {
            presentation: None,
            execution_security: None,
            session_id,
            request_id,
            tool_call_id: None,
            attempt_id: None,
            model_round_id: None,
            tool_batch_id: None,
            command_runtime: None,
            command_cwd: None,
            agent_id: None,
            origin: None,
            command: String::new(),
            workspace: None,
            dedupe_key: None,
        })?;
        Ok((prepared.handle, prepared.cancel))
    }

    fn insert(
        &self,
        metadata: BackgroundCommandMetadata,
    ) -> Result<ManagedBackgroundCommand, String> {
        let metadata = validate_metadata(metadata)?;
        let mut registry = self
            .inner
            .lock()
            .map_err(|_| "background registry lock is poisoned".to_string())?;
        let handle = format!("cmd-{}", Uuid::new_v4());
        let files = registry
            .storage
            .as_ref()
            .map(|storage| create_output_files(storage, &handle))
            .transpose()?;
        let (cancel, receiver) = watch::channel(false);
        let (terminal_status, _) = watch::channel(BackgroundCommandStatus::Starting);
        let (output_progress, _) = watch::channel(0_u64);
        registry.entries.insert(
            handle.clone(),
            Entry {
                metadata,
                events: Vec::new(),
                next_stdout_cursor: 0,
                next_stderr_cursor: 0,
                stdout_bytes: 0,
                stderr_bytes: 0,
                discarded_stdout_bytes: 0,
                discarded_stderr_bytes: 0,
                truncated: false,
                status: BackgroundCommandStatus::Starting,
                exit_code: None,
                native_exit_code: None,
                started_at: Utc::now().to_rfc3339(),
                finished_at: None,
                process_id: None,
                output_paths: files.clone(),
                output_lock: Arc::new(Mutex::new(())),
                published: false,
                notification_delivered: false,
                cancel,
                terminal_status,
                output_progress,
                cancel_requested: Arc::new(AtomicBool::new(false)),
            },
        );
        if let Err(error) = persist_registry(&registry) {
            registry.entries.remove(&handle);
            cleanup_output_paths(files.into_iter().collect())?;
            return Err(error);
        }
        Ok(ManagedBackgroundCommand {
            handle,
            cancel: receiver,
        })
    }

    pub(crate) fn attach_process(
        &self,
        handle: &str,
        process_id: u32,
    ) -> Result<BackgroundCommandOutputPaths, String> {
        if process_id == 0 {
            return Err("processId must be a real, non-zero OS process id".to_string());
        }
        self.mark_running(handle, Some(process_id))
    }

    /// Mark interpreter execution started when it has no OS PID.
    pub(crate) fn mark_execution_running(
        &self,
        handle: &str,
    ) -> Result<BackgroundCommandOutputPaths, String> {
        self.mark_running(handle, None)
    }

    fn mark_running(
        &self,
        handle: &str,
        process_id: Option<u32>,
    ) -> Result<BackgroundCommandOutputPaths, String> {
        let mut registry = self
            .inner
            .lock()
            .map_err(|_| "background registry lock is poisoned".to_string())?;
        if registry.storage.is_none() {
            return Err("background command persistence is not initialized".to_string());
        }
        let entry = registry
            .entries
            .get_mut(handle)
            .ok_or_else(|| "unknown background command handle".to_string())?;
        if entry.status != BackgroundCommandStatus::Starting {
            return Err("background command is not in Starting state".to_string());
        }
        let paths = entry
            .output_paths
            .clone()
            .ok_or_else(|| "background command output files are unavailable".to_string())?;
        let previous_status = entry.status;
        let previous_process_id = entry.process_id;
        entry.status = BackgroundCommandStatus::Running;
        entry.process_id = process_id;
        if let Err(error) = persist_registry(&registry) {
            let entry = registry.entries.get_mut(handle).expect("entry retained");
            entry.status = previous_status;
            entry.process_id = previous_process_id;
            return Err(error);
        }
        Ok(paths)
    }

    pub(crate) fn promote_managed_foreground(
        &self,
        handle: &str,
    ) -> Result<BackgroundCommandPromotion, String> {
        let mut registry = self
            .inner
            .lock()
            .map_err(|_| "background registry lock is poisoned".to_string())?;
        let entry = registry
            .entries
            .get(handle)
            .ok_or_else(|| "unknown background command handle".to_string())?;
        if entry.status != BackgroundCommandStatus::Running {
            return Err("background command must be Running before promotion".to_string());
        }
        let previous_published = entry.published;
        let key = history_key(&entry.metadata);
        let had_history = registry.ever_backgrounded.contains(&key);
        registry.entries.get_mut(handle).expect("entry checked").published = true;
        registry.ever_backgrounded.insert(key.clone());
        if let Err(error) = persist_registry(&registry) {
            registry.entries.get_mut(handle).expect("entry retained").published = previous_published;
            if !had_history {
                registry.ever_backgrounded.remove(&key);
            }
            return Err(error);
        }
        Ok(BackgroundCommandPromotion {
            handle: handle.to_string(),
            effective_lifetime: crate::run_evidence::CommandEffectLifetime::Background,
        })
    }

    pub(crate) fn append_stdout(&self, handle: &str, bytes: &[u8]) -> Result<(), String> {
        self.append(handle, bytes, true)
    }

    pub(crate) fn append_stderr(&self, handle: &str, bytes: &[u8]) -> Result<(), String> {
        self.append(handle, bytes, false)
    }

    fn append(&self, handle: &str, bytes: &[u8], stdout: bool) -> Result<(), String> {
        if bytes.is_empty() {
            return Ok(());
        }
        let (output_path, output_lock, storage_initialized) = {
            let registry = self
                .inner
                .lock()
                .map_err(|_| "background registry lock is poisoned".to_string())?;
            let entry = registry
                .entries
                .get(handle)
                .ok_or_else(|| "unknown background command handle".to_string())?;
            (
                entry
                    .output_paths
                    .as_ref()
                    .map(|paths| if stdout { paths.stdout.clone() } else { paths.stderr.clone() }),
                Arc::clone(&entry.output_lock),
                registry.storage.is_some(),
            )
        };
        if output_path.is_none() && storage_initialized {
            return Err("durable background command output path is unavailable".to_string());
        }
        for chunk in bytes.chunks(APPEND_CHUNK_BYTES) {
            let _output_guard = output_lock
                .lock()
                .map_err(|_| "background command output lock is poisoned".to_string())?;
            {
                let registry = self
                    .inner
                    .lock()
                    .map_err(|_| "background registry lock is poisoned".to_string())?;
                let entry = registry
                    .entries
                    .get(handle)
                    .ok_or_else(|| "unknown background command handle".to_string())?;
                if !entry.status.is_active() {
                    return Err("cannot append output to a terminal background command".to_string());
                }
            }
            if let Some(path) = &output_path {
                append_output_file(path, chunk)?;
            }
            let mut registry = self
                .inner
                .lock()
                .map_err(|_| "background registry lock is poisoned".to_string())?;
            let entry = registry
                .entries
                .get_mut(handle)
                .ok_or_else(|| "unknown background command handle".to_string())?;
            if !entry.status.is_active() {
                return Err("cannot append output to a terminal background command".to_string());
            }
            if output_path.is_some() {
                if stdout {
                    entry.next_stdout_cursor =
                        entry.next_stdout_cursor.saturating_add(chunk.len() as u64);
                } else {
                    entry.next_stderr_cursor =
                        entry.next_stderr_cursor.saturating_add(chunk.len() as u64);
                }
                entry.output_progress.send_modify(|revision| *revision = revision.wrapping_add(1));
                continue;
            }
            let cursor = if stdout {
                let cursor = entry.next_stdout_cursor;
                entry.next_stdout_cursor = entry.next_stdout_cursor.saturating_add(chunk.len() as u64);
                entry.stdout_bytes += chunk.len();
                cursor
            } else {
                let cursor = entry.next_stderr_cursor;
                entry.next_stderr_cursor = entry.next_stderr_cursor.saturating_add(chunk.len() as u64);
                entry.stderr_bytes += chunk.len();
                cursor
            };
            entry.events.push(OutputEvent {
                cursor,
                stdout,
                bytes: chunk.to_vec(),
            });
            trim_stream(entry, stdout);
            entry.output_progress.send_modify(|revision| *revision = revision.wrapping_add(1));
        }
        Ok(())
    }

    pub(crate) fn set_execution_security(
        &self, handle: &str, session_id: &str, request_id: &str, evidence: serde_json::Value,
    ) -> Result<(), String> {
        let mut registry = self.inner.lock().map_err(|_| "background registry lock is poisoned".to_string())?;
        let entry = registry.entries.get_mut(handle).ok_or("unknown background command handle")?;
        if entry.metadata.session_id != session_id || entry.metadata.request_id != request_id {
            return Err("background command ownership mismatch".to_string());
        }
        let previous = entry.metadata.execution_security.replace(evidence);
        if let Err(error) = persist_registry(&registry) {
            registry.entries.get_mut(handle).unwrap().metadata.execution_security = previous;
            return Err(error);
        }
        Ok(())
    }

    /// First terminal transition wins; callers use the return as their one-writer gate.
    pub(crate) fn finish(
        &self,
        handle: &str,
        status: BackgroundCommandStatus,
        exit_code: Option<i32>,
        native_exit_code: Option<i32>,
    ) -> Result<bool, String> {
        if !status.is_terminal() {
            return Err("background command finish requires a terminal status".to_string());
        }
        let output_lock = {
            let registry = self
                .inner
                .lock()
                .map_err(|_| "background registry lock is poisoned".to_string())?;
            let existing = registry
                .entries
                .get(handle)
                .ok_or_else(|| "unknown background command handle".to_string())?;
            if existing.status.is_terminal() {
                return Ok(false);
            }
            Arc::clone(&existing.output_lock)
        };
        let output_guard = output_lock
            .lock()
            .map_err(|_| "background command output lock is poisoned".to_string())?;
        let mut registry = self
            .inner
            .lock()
            .map_err(|_| "background registry lock is poisoned".to_string())?;
        let entry = registry
            .entries
            .get_mut(handle)
            .ok_or_else(|| "unknown background command handle".to_string())?;
        if entry.status.is_terminal() {
            return Ok(false);
        }
        let old_status = entry.status;
        let old_exit_code = entry.exit_code;
        let old_native_exit_code = entry.native_exit_code;
        let old_finished_at = entry.finished_at.clone();
        entry.status = status;
        entry.exit_code = exit_code;
        entry.native_exit_code = native_exit_code;
        entry.finished_at = Some(Utc::now().to_rfc3339());
        let evicted = prune_terminal(&mut registry);
        if let Err(error) = persist_registry(&registry) {
            if let Some(entry) = registry.entries.get_mut(handle) {
                entry.status = old_status;
                entry.exit_code = old_exit_code;
                entry.native_exit_code = old_native_exit_code;
                entry.finished_at = old_finished_at;
            }
            for (evicted_handle, entry) in evicted {
                registry.entries.insert(evicted_handle, entry);
            }
            return Err(error);
        }
        // Wake exactly the optional tools already awaiting this job. Sending
        // after durable persistence prevents reporting a rolled-back terminal.
        if let Some(entry) = registry.entries.get(handle) {
            entry.terminal_status.send_replace(status);
            entry.output_progress.send_modify(|revision| *revision = revision.wrapping_add(1));
        }
        drop(registry);
        drop(output_guard);
        cleanup_evicted_outputs(evicted)?;
        Ok(true)
    }

    /// Terminalize and remove a normal foreground execution after its result is
    /// consumed. Hidden commands never use the bounded background history.
    pub(crate) fn finish_foreground(
        &self,
        handle: &str,
        status: BackgroundCommandStatus,
        exit_code: Option<i32>,
        native_exit_code: Option<i32>,
    ) -> Result<bool, String> {
        if !status.is_terminal() {
            return Err("foreground finish requires a terminal status".to_string());
        }
        let output_lock = {
            let registry = self
                .inner
                .lock()
                .map_err(|_| "background registry lock is poisoned".to_string())?;
            let entry = registry
                .entries
                .get(handle)
                .ok_or_else(|| "unknown background command handle".to_string())?;
            if entry.published {
                return Err("promoted background command cannot be removed as foreground".to_string());
            }
            Arc::clone(&entry.output_lock)
        };
        let output_guard = output_lock
            .lock()
            .map_err(|_| "background command output lock is poisoned".to_string())?;
        let mut registry = self
            .inner
            .lock()
            .map_err(|_| "background registry lock is poisoned".to_string())?;
        let current = registry
            .entries
            .get(handle)
            .ok_or_else(|| "unknown background command handle".to_string())?;
        if current.published {
            return Err("promoted background command cannot be removed as foreground".to_string());
        }
        let mut entry = registry.entries.remove(handle).expect("entry checked");
        entry.status = status;
        entry.exit_code = exit_code;
        entry.native_exit_code = native_exit_code;
        entry.finished_at = Some(Utc::now().to_rfc3339());
        if let Err(error) = persist_registry(&registry) {
            registry.entries.insert(handle.to_string(), entry);
            return Err(error);
        }
        drop(registry);
        drop(output_guard);
        cleanup_evicted_outputs(vec![(handle.to_string(), entry)])?;
        Ok(true)
    }

    pub(crate) fn cancel_owned(&self, handle: &str, session_id: &str, request_id: &str) -> bool {
        let registry = match self.inner.lock() {
            Ok(registry) => registry,
            Err(poisoned) => {
                eprintln!("[background-command] registry lock poisoned during cancellation; recovering state");
                poisoned.into_inner()
            }
        };
        let Some(entry) = registry.entries.get(handle) else { return false };
        if !entry.status.is_active()
            || entry.metadata.session_id != session_id
            || entry.metadata.request_id != request_id
        {
            return false;
        }
        entry.cancel_requested.store(true, Ordering::Release);
        let _ = entry.cancel.send(true);
        true
    }

    fn cancel_unchecked(&self, handle: &str) -> bool {
        let registry = match self.inner.lock() {
            Ok(registry) => registry,
            Err(poisoned) => {
                eprintln!("[background-command] registry lock poisoned during cancellation; recovering state");
                poisoned.into_inner()
            }
        };
        let Some(entry) = registry.entries.get(handle) else { return false };
        if !entry.status.is_active() {
            return false;
        }
        entry.cancel_requested.store(true, Ordering::Release);
        let _ = entry.cancel.send(true);
        true
    }

    pub(crate) fn cancel_session(&self, session_id: &str) -> usize {
        let handles: Vec<String> = {
            let registry = match self.inner.lock() {
                Ok(registry) => registry,
                Err(poisoned) => {
                    eprintln!("[background-command] registry lock poisoned during session cancellation; recovering state");
                    poisoned.into_inner()
                }
            };
            registry
                .entries
                .iter()
                .filter(|(_, entry)| {
                    entry.status.is_active() && entry.metadata.session_id == session_id
                })
                .map(|(handle, _)| handle.clone())
                .collect()
        };
        handles
            .into_iter()
            .filter(|handle| self.cancel_unchecked(handle))
            .count()
    }

    /// Resolve caller ownership without accepting request identity from a model.
    pub(crate) fn owner_request_for_caller(
        &self,
        handle: &str,
        session_id: &str,
        agent_id: Option<&str>,
    ) -> Result<Option<String>, String> {
        let registry = self
            .inner
            .lock()
            .map_err(|_| "background registry lock is poisoned".to_string())?;
        Ok(registry.entries.get(handle).and_then(|entry| {
            (entry.metadata.session_id == session_id
                && entry.metadata.agent_id.as_deref() == agent_id)
                .then(|| entry.metadata.request_id.clone())
        }))
    }

    pub(crate) fn is_cancel_requested(&self, handle: &str) -> bool {
        let registry = match self.inner.lock() {
            Ok(registry) => registry,
            Err(poisoned) => {
                eprintln!("[background-command] registry lock poisoned while checking cancellation; recovering state");
                poisoned.into_inner()
            }
        };
        registry
            .entries
            .get(handle)
            .map(|entry| entry.cancel_requested.load(Ordering::Acquire))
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
        self.snapshot_page(handle, session_id, request_id, stream_cursors.unwrap_or((cursor, cursor)), MAX_POLL_BYTES)
    }

    /// Subscribe to a specific owned command's terminal state without polling.
    /// The watch channel holds the latest value, so subscribing after the
    /// command finishes does not miss the transition.
    pub(crate) fn terminal_receiver(
        &self,
        handle: &str,
        session_id: &str,
        request_id: &str,
    ) -> Result<watch::Receiver<BackgroundCommandStatus>, String> {
        let registry = self.inner.lock()
            .map_err(|_| "background registry lock is poisoned".to_string())?;
        Ok(owned_entry(&registry, handle, session_id, request_id)?
            .terminal_status.subscribe())
    }

    pub(crate) fn progress_receiver(
        &self,
        handle: &str,
        session_id: &str,
        request_id: &str,
    ) -> Result<watch::Receiver<u64>, String> {
        let registry = self.inner.lock()
            .map_err(|_| "background registry lock is poisoned".to_string())?;
        Ok(owned_entry(&registry, handle, session_id, request_id)?
            .output_progress.subscribe())
    }

    fn snapshot_page(
        &self,
        handle: &str,
        session_id: &str,
        request_id: &str,
        stream_cursors: (u64, u64),
        limit: usize,
    ) -> Result<BackgroundCommandSnapshot, String> {
        let entry = {
            let registry = self
                .inner
                .lock()
                .map_err(|_| "background registry lock is poisoned".to_string())?;
            SnapshotEntry::from(owned_entry(&registry, handle, session_id, request_id)?)
        };
        snapshot_entry(
            handle,
            &entry,
            stream_cursors.0,
            stream_cursors.1,
            limit,
            MAX_INLINE_TAIL_BYTES,
        )
    }

    pub(crate) fn ui_snapshot(
        &self,
        handle: &str,
        session_id: &str,
        request_id: &str,
    ) -> Result<BackgroundCommandSnapshot, String> {
        let (entry, stdout_cursor, stderr_cursor) = {
            let registry = self
                .inner
                .lock()
                .map_err(|_| "background registry lock is poisoned".to_string())?;
            let entry = owned_entry(&registry, handle, session_id, request_id)?;
            (
                SnapshotEntry::from(entry),
                entry.next_stdout_cursor,
                entry.next_stderr_cursor,
            )
        };
        snapshot_entry(
            handle,
            &entry,
            stdout_cursor,
            stderr_cursor,
            MAX_POLL_BYTES,
            MAX_INLINE_TAIL_BYTES,
        )
    }

    fn read_output_page(
        &self,
        handle: &str,
        session_id: &str,
        request_id: &str,
        stdout_cursor: u64,
        stderr_cursor: u64,
    ) -> Result<BackgroundCommandOutputPage, String> {
        let entry = {
            let registry = self
                .inner
                .lock()
                .map_err(|_| "background registry lock is poisoned".to_string())?;
            SnapshotEntry::from(owned_entry(&registry, handle, session_id, request_id)?)
        };
        let _output_guard = entry
            .output_lock
            .lock()
            .map_err(|_| "background command output lock is poisoned".to_string())?;
        let (stdout, next_stdout_cursor) = match &entry.output_paths {
            Some(paths) => poll_output_file(&paths.stdout, stdout_cursor, MAX_POLL_BYTES)?,
            None => poll_stream(&entry, stdout_cursor, true, MAX_POLL_BYTES),
        };
        let (stderr, next_stderr_cursor) = match &entry.output_paths {
            Some(paths) => poll_output_file(&paths.stderr, stderr_cursor, MAX_POLL_BYTES)?,
            None => poll_stream(&entry, stderr_cursor, false, MAX_POLL_BYTES),
        };
        Ok(BackgroundCommandOutputPage {
            stdout: String::from_utf8_lossy(&stdout).to_string(),
            stderr: String::from_utf8_lossy(&stderr).to_string(),
            next_stdout_cursor,
            next_stderr_cursor,
            has_more_stdout: next_stdout_cursor
                < output_file_len(entry.output_paths.as_ref().map(|paths| &paths.stdout))?,
            has_more_stderr: next_stderr_cursor
                < output_file_len(entry.output_paths.as_ref().map(|paths| &paths.stderr))?,
            stdout_bytes: output_file_len(entry.output_paths.as_ref().map(|paths| &paths.stdout))?,
            stderr_bytes: output_file_len(entry.output_paths.as_ref().map(|paths| &paths.stderr))?,
            complete: entry.output_paths.is_some(),
            truncated: entry.truncated && entry.output_paths.is_none(),
        })
    }

    /// Visible chat output for an in-flight managed foreground command.
    /// The handle is deliberately NOT exposed: lookup uses the exact
    /// session/request/tool-call triple, including entries not yet promoted
    /// to background. An unrelated workspace cannot borrow another command.
    fn read_tool_call_output_page(
        &self,
        session_id: &str,
        request_id: &str,
        tool_call_id: &str,
        stdout_cursor: u64,
        stderr_cursor: u64,
    ) -> Result<Option<BackgroundCommandOutputPage>, String> {
        let handle = {
            let registry = self.inner.lock().map_err(|_| "background registry lock is poisoned".to_string())?;
            registry.entries.iter().find_map(|(handle, entry)| {
                (entry.metadata.session_id == session_id
                    && entry.metadata.request_id == request_id
                    && entry.metadata.tool_call_id.as_deref() == Some(tool_call_id))
                    .then(|| handle.clone())
            })
        };
        match handle {
            Some(handle) => self.read_output_page(
                &handle, session_id, request_id, stdout_cursor, stderr_cursor,
            ).map(Some),
            None => Ok(None),
        }
    }

    pub(crate) fn search_output(
        &self,
        handle: &str,
        session_id: &str,
        request_id: &str,
        query: &str,
        case_sensitive: bool,
        requested_limit: usize,
    ) -> Result<BackgroundCommandOutputSearch, String> {
        let query = query.trim();
        if query.is_empty() {
            return Err("background output search requires a non-empty query".to_string());
        }
        let limit = requested_limit.clamp(1, MAX_OUTPUT_SEARCH_MATCHES);
        let entry = {
            let registry = self
                .inner
                .lock()
                .map_err(|_| "background registry lock is poisoned".to_string())?;
            SnapshotEntry::from(owned_entry(&registry, handle, session_id, request_id)?)
        };
        let _output_guard = entry
            .output_lock
            .lock()
            .map_err(|_| "background command output lock is poisoned".to_string())?;
        let stdout_bytes =
            output_file_len(entry.output_paths.as_ref().map(|paths| &paths.stdout))?;
        let stderr_bytes =
            output_file_len(entry.output_paths.as_ref().map(|paths| &paths.stderr))?;
        let mut matches = Vec::new();
        let mut limit_reached = false;

        match &entry.output_paths {
            Some(paths) => {
                let stdout = File::open(&paths.stdout)
                    .map_err(|error| format!("open retained stdout: {error}"))?;
                search_output_reader(
                    BufReader::new(stdout),
                    "stdout",
                    query,
                    case_sensitive,
                    limit,
                    &mut matches,
                    &mut limit_reached,
                )?;
                if !limit_reached {
                    let stderr = File::open(&paths.stderr)
                        .map_err(|error| format!("open retained stderr: {error}"))?;
                    search_output_reader(
                        BufReader::new(stderr),
                        "stderr",
                        query,
                        case_sensitive,
                        limit,
                        &mut matches,
                        &mut limit_reached,
                    )?;
                }
            }
            None => {
                let stdout = entry
                    .events
                    .iter()
                    .filter(|event| event.stdout)
                    .flat_map(|event| event.bytes.iter().copied())
                    .collect::<Vec<_>>();
                let stderr = entry
                    .events
                    .iter()
                    .filter(|event| !event.stdout)
                    .flat_map(|event| event.bytes.iter().copied())
                    .collect::<Vec<_>>();
                search_output_reader(
                    BufReader::new(std::io::Cursor::new(stdout)),
                    "stdout",
                    query,
                    case_sensitive,
                    limit,
                    &mut matches,
                    &mut limit_reached,
                )?;
                if !limit_reached {
                    search_output_reader(
                        BufReader::new(std::io::Cursor::new(stderr)),
                        "stderr",
                        query,
                        case_sensitive,
                        limit,
                        &mut matches,
                        &mut limit_reached,
                    )?;
                }
            }
        }

        Ok(BackgroundCommandOutputSearch {
            query: query.to_string(),
            case_sensitive,
            match_count: matches.len(),
            matches,
            limit,
            limit_reached,
            stdout_bytes,
            stderr_bytes,
        })
    }

    pub(crate) fn active_published_equivalent(
        &self,
        session_id: &str,
        agent_id: Option<&str>,
        dedupe_key: &str,
    ) -> Result<Option<BackgroundCommandSnapshot>, String> {
        let candidate = {
            let registry = self
                .inner
                .lock()
                .map_err(|_| "background registry lock is poisoned".to_string())?;
            registry
                .entries
                .iter()
                .find(|(_, entry)| {
                    entry.published
                        && entry.status.is_active()
                        && entry.metadata.session_id == session_id
                        && entry.metadata.agent_id.as_deref() == agent_id
                        && entry.metadata.dedupe_key.as_deref() == Some(dedupe_key)
                })
                .map(|(handle, entry)| (handle.clone(), SnapshotEntry::from(entry)))
        };
        let Some((handle, entry)) = candidate else {
            return Ok(None);
        };
        snapshot_entry(
            &handle,
            &entry,
            entry.next_stdout_cursor,
            entry.next_stderr_cursor,
            MAX_POLL_BYTES,
            MAX_INLINE_TAIL_BYTES,
        )
        .map(Some)
    }

    fn list_jobs(
        &self,
        session_id: &str,
        workspace: Option<&str>,
    ) -> Result<BackgroundCommandJobList, String> {
        let (mut visible, has_ever_backgrounded): (Vec<(String, SnapshotEntry)>, bool) = {
            let registry = self
                .inner
                .lock()
                .map_err(|_| "background registry lock is poisoned".to_string())?;
            let visible = registry
                .entries
                .iter()
                .filter(|(_, entry)| {
                    entry.published
                        && entry.metadata.session_id == session_id
                        && workspace.map_or(true, |workspace| {
                            entry.metadata.workspace.as_deref() == Some(workspace)
                        })
                })
                .map(|(handle, entry)| (handle.clone(), SnapshotEntry::from(entry)))
                .collect();
            let seen = registry.ever_backgrounded.iter().any(|key| {
                key.session_id == session_id
                    && workspace.map_or(true, |workspace| {
                        key.workspace.as_deref() == Some(workspace)
                    })
            });
            (visible, seen)
        };
        visible.sort_by(|left, right| {
            right
                .1
                .started_at
                .cmp(&left.1.started_at)
                .then_with(|| right.0.cmp(&left.0))
        });
        let jobs = visible
            .into_iter()
            .map(|(handle, entry)| {
                let snapshot = snapshot_entry(
                    &handle,
                    &entry,
                    entry.next_stdout_cursor,
                    entry.next_stderr_cursor,
                    1,
                    MAX_LIST_TAIL_BYTES,
                )?;
                Ok(BackgroundCommandUiJob {
                    activity_title: entry.metadata.presentation.as_ref().and_then(|p| p.activity_title.clone()),
                    agent_intent: entry.metadata.presentation.as_ref().and_then(|p| p.agent_intent.clone()),
                    handle: snapshot.handle,
                    job_id: snapshot.job_id,
                    session_id: snapshot.session_id,
                    request_id: snapshot.request_id,
                    tool_call_id: snapshot.tool_call_id,
                    agent_id: snapshot.agent_id,
                    origin: snapshot.origin,
                    command: snapshot.command,
                    workspace: snapshot.workspace,
                    process_id: snapshot.process_id,
                    status: snapshot.status,
                    stdout: snapshot.output_details.stdout_tail.clone(),
                    stderr: snapshot.output_details.stderr_tail.clone(),
                    stdout_artifact_ref: snapshot.output_details.stdout_artifact_ref,
                    stderr_artifact_ref: snapshot.output_details.stderr_artifact_ref,
                    stdout_bytes: snapshot.output_details.stdout_bytes,
                    stderr_bytes: snapshot.output_details.stderr_bytes,
                    stdout_tail_truncated: snapshot.output_details.stdout_tail_truncated,
                    stderr_tail_truncated: snapshot.output_details.stderr_tail_truncated,
                    output_complete: snapshot.output_details.complete,
                    exit_code: snapshot.exit_code,
                    native_exit_code: snapshot.native_exit_code,
                    started_at: snapshot.started_at,
                    finished_at: snapshot.finished_at,
                    duration_ms: snapshot.duration_ms,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(BackgroundCommandJobList {
            has_history: !jobs.is_empty(),
            jobs,
            has_ever_backgrounded,
        })
    }

    pub(crate) fn pending_terminal_notifications(
        &self,
    ) -> Result<Vec<BackgroundCommandSnapshot>, String> {
        let mut pending: Vec<(String, SnapshotEntry)> = {
            let registry = self
                .inner
                .lock()
                .map_err(|_| "background registry lock is poisoned".to_string())?;
            registry
                .entries
                .iter()
                .filter(|(_, entry)| {
                    entry.status.is_terminal() && !entry.notification_delivered
                })
                .map(|(handle, entry)| (handle.clone(), SnapshotEntry::from(entry)))
                .collect()
        };
        pending.sort_by(|left, right| {
            left.1
                .finished_at
                .cmp(&right.1.finished_at)
                .then_with(|| left.0.cmp(&right.0))
        });
        pending
            .into_iter()
            .map(|(handle, entry)| {
                snapshot_entry(
                    &handle,
                    &entry,
                    entry.next_stdout_cursor,
                    entry.next_stderr_cursor,
                    MAX_POLL_BYTES,
                    MAX_INLINE_TAIL_BYTES,
                )
            })
            .collect()
    }

    /// Reserve one in-process emitter. The reservation is volatile, so restart
    /// replay remains possible until acknowledge_terminal_notification succeeds.
    pub(crate) fn begin_terminal_notification(&self, handle: &str) -> Result<bool, String> {
        let mut registry = self
            .inner
            .lock()
            .map_err(|_| "background registry lock is poisoned".to_string())?;
        let entry = registry
            .entries
            .get(handle)
            .ok_or_else(|| "unknown background command handle".to_string())?;
        if !entry.status.is_terminal() || entry.notification_delivered {
            return Ok(false);
        }
        Ok(registry.notification_in_flight.insert(handle.to_string()))
    }

    pub(crate) fn release_terminal_notification(&self, handle: &str) -> Result<bool, String> {
        Ok(self
            .inner
            .lock()
            .map_err(|_| "background registry lock is poisoned".to_string())?
            .notification_in_flight
            .remove(handle))
    }

    /// Call only after durable tool evidence, inbox enqueue, and terminal event
    /// persistence succeed. Failed acknowledgement leaves the notice pending.
    pub(crate) fn acknowledge_terminal_notification(&self, handle: &str) -> Result<bool, String> {
        let mut registry = self
            .inner
            .lock()
            .map_err(|_| "background registry lock is poisoned".to_string())?;
        let entry = registry
            .entries
            .get(handle)
            .ok_or_else(|| "unknown background command handle".to_string())?;
        if entry.notification_delivered {
            registry.notification_in_flight.remove(handle);
            return Ok(false);
        }
        if !entry.status.is_terminal() || !registry.notification_in_flight.contains(handle) {
            return Err("background terminal notification was not reserved".to_string());
        }
        let published = entry.published;

        // A hidden foreground entry is retained only when its launching caller
        // disappeared before the ordinary tool lifecycle could write a terminal
        // record. Once that recovery record is durably delivered, retire the
        // hidden entry entirely so it never leaks into background history or
        // accumulates across sessions.
        if !published {
            let entry = registry
                .entries
                .remove(handle)
                .expect("terminal entry checked");
            if let Err(error) = persist_registry(&registry) {
                registry.entries.insert(handle.to_string(), entry);
                return Err(error);
            }
            registry.notification_in_flight.remove(handle);
            drop(registry);
            cleanup_evicted_outputs(vec![(handle.to_string(), entry)])?;
            return Ok(true);
        }

        registry
            .entries
            .get_mut(handle)
            .expect("entry checked")
            .notification_delivered = true;
        let evicted = prune_terminal(&mut registry);
        if let Err(error) = persist_registry(&registry) {
            if let Some(entry) = registry.entries.get_mut(handle) {
                entry.notification_delivered = false;
            }
            for (evicted_handle, mut entry) in evicted {
                if evicted_handle == handle {
                    entry.notification_delivered = false;
                }
                registry.entries.insert(evicted_handle, entry);
            }
            return Err(error);
        }
        registry.notification_in_flight.remove(handle);
        drop(registry);
        cleanup_evicted_outputs(evicted)?;
        Ok(true)
    }

    pub(crate) fn is_published(&self, handle: &str) -> Result<bool, String> {
        self.inner
            .lock()
            .map_err(|_| "background registry lock is poisoned".to_string())?
            .entries
            .get(handle)
            .map(|entry| entry.published)
            .ok_or_else(|| "unknown background command handle".to_string())
    }

    pub(crate) fn cancel_all(&self) {
        let handles: Vec<String> = {
            let registry = match self.inner.lock() {
                Ok(registry) => registry,
                Err(poisoned) => {
                    eprintln!("[background-command] registry lock poisoned during shutdown cancellation; recovering state");
                    poisoned.into_inner()
                }
            };
            registry.entries.keys().cloned().collect()
        };
        for handle in handles {
            let _ = self.cancel_unchecked(&handle);
        }
    }
}

#[tauri::command(async, rename_all = "camelCase")]
pub(crate) fn list_background_command_jobs(
    state: State<'_, BackgroundCommandState>,
    paths: State<'_, crate::paths::CodeDwellerPaths>,
    session_id: String,
    workspace: Option<String>,
) -> Result<BackgroundCommandJobList, String> {
    let session_id = required_owner_part(session_id, "sessionId")?;
    let mut list = state.list_jobs(&session_id, workspace.as_deref())?;
    // Older records predate presentation metadata. Recover only exact
    // session/request/tool-call matches from the already-retained timeline.
    if list.jobs.iter().any(|job| job.tool_call_id.is_some()
        && (job.activity_title.is_none() || job.agent_intent.is_none())) {
        if let Some(retained) = crate::sessions::background_task_presentations(&paths, &session_id) {
            for job in &mut list.jobs {
                let Some(id) = &job.tool_call_id else { continue; };
                let Some(presentation) = retained.get(&(job.request_id.clone(), id.clone())) else { continue; };
                if job.activity_title.is_none() { job.activity_title = presentation.activity_title.clone(); }
                if job.agent_intent.is_none() { job.agent_intent = presentation.agent_intent.clone(); }
            }
        }
    }
    Ok(list)
}

#[tauri::command(rename_all = "camelCase")]
pub(crate) fn get_background_command_job_snapshot(
    state: State<'_, BackgroundCommandState>,
    session_id: String,
    request_id: String,
    handle: String,
) -> Result<BackgroundCommandSnapshot, String> {
    let session_id = required_owner_part(session_id, "sessionId")?;
    let request_id = required_owner_part(request_id, "requestId")?;
    state.ui_snapshot(&handle, &session_id, &request_id)
}

#[tauri::command(rename_all = "camelCase")]
pub(crate) fn read_background_command_output(
    state: State<'_, BackgroundCommandState>,
    session_id: String,
    request_id: String,
    handle: String,
    stdout_cursor: u64,
    stderr_cursor: u64,
) -> Result<BackgroundCommandOutputPage, String> {
    let session_id = required_owner_part(session_id, "sessionId")?;
    let request_id = required_owner_part(request_id, "requestId")?;
    state.read_output_page(&handle, &session_id, &request_id, stdout_cursor, stderr_cursor)
}

#[tauri::command(rename_all = "camelCase")]
pub(crate) fn read_managed_tool_call_output(
    state: State<'_, BackgroundCommandState>,
    session_id: String,
    request_id: String,
    tool_call_id: String,
    stdout_cursor: u64,
    stderr_cursor: u64,
) -> Result<Option<BackgroundCommandOutputPage>, String> {
    let session_id = required_owner_part(session_id, "sessionId")?;
    let request_id = required_owner_part(request_id, "requestId")?;
    let tool_call_id = required_owner_part(tool_call_id, "toolCallId")?;
    state.read_tool_call_output_page(
        &session_id, &request_id, &tool_call_id, stdout_cursor, stderr_cursor,
    )
}

#[tauri::command(rename_all = "camelCase")]
pub(crate) fn cancel_background_command_job(
    state: State<'_, BackgroundCommandState>,
    session_id: String,
    request_id: String,
    handle: String,
) -> Result<bool, String> {
    let session_id = required_owner_part(session_id, "sessionId")?;
    let request_id = required_owner_part(request_id, "requestId")?;
    Ok(state.cancel_owned(&handle, &session_id, &request_id))
}

fn validate_metadata(mut metadata: BackgroundCommandMetadata) -> Result<BackgroundCommandMetadata, String> {
    metadata.session_id = required_owner_part(metadata.session_id, "sessionId")?;
    metadata.request_id = required_owner_part(metadata.request_id, "requestId")?;
    metadata.tool_call_id = trim_optional(metadata.tool_call_id);
    metadata.attempt_id = trim_optional(metadata.attempt_id);
    metadata.model_round_id = trim_optional(metadata.model_round_id);
    metadata.tool_batch_id = trim_optional(metadata.tool_batch_id);
    metadata.agent_id = trim_optional(metadata.agent_id);
    metadata.origin = trim_optional(metadata.origin);
    metadata.workspace = trim_optional(metadata.workspace);
    metadata.dedupe_key = trim_optional(metadata.dedupe_key);
    Ok(metadata)
}

fn trim_optional(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn required_owner_part(value: String, label: &str) -> Result<String, String> {
    let value = value.trim().to_string();
    if value.is_empty() {
        Err(format!("background command requires a non-empty {label}"))
    } else {
        Ok(value)
    }
}

fn validate_handle(handle: &str) -> Result<(), String> {
    if handle.starts_with("cmd-")
        && handle
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        Ok(())
    } else {
        Err("background registry contains an invalid command handle".to_string())
    }
}

fn history_key(metadata: &BackgroundCommandMetadata) -> HistoryKey {
    HistoryKey {
        session_id: metadata.session_id.clone(),
        workspace: metadata.workspace.clone(),
    }
}

fn output_paths(storage: &Storage, handle: &str) -> BackgroundCommandOutputPaths {
    BackgroundCommandOutputPaths {
        stdout: storage.output_directory.join(format!("{handle}.stdout")),
        stderr: storage.output_directory.join(format!("{handle}.stderr")),
    }
}

fn create_output_files(storage: &Storage, handle: &str) -> Result<BackgroundCommandOutputPaths, String> {
    validate_handle(handle)?;
    let paths = output_paths(storage, handle);
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&paths.stdout)
        .map_err(|error| format!("create retained stdout for {handle}: {error}"))?;
    if let Err(error) = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&paths.stderr)
    {
        let _ = fs::remove_file(&paths.stdout);
        return Err(format!("create retained stderr for {handle}: {error}"));
    }
    Ok(paths)
}

fn append_output_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut output = OpenOptions::new()
        .append(true)
        .open(path)
        .map_err(|error| format!("open retained command output: {error}"))?;
    output
        .write_all(bytes)
        .map_err(|error| format!("write retained command output: {error}"))
}

fn output_file_len(path: Option<&PathBuf>) -> Result<u64, String> {
    path.map(|path| {
        fs::metadata(path)
            .map(|metadata| metadata.len())
            .map_err(|error| format!("read retained command output size: {error}"))
    })
    .unwrap_or(Ok(0))
}

fn persist_registry(registry: &Registry) -> Result<(), String> {
    let Some(storage) = &registry.storage else {
        return Ok(());
    };
    let persisted = PersistedRegistry {
        version: REGISTRY_VERSION,
        entries: registry
            .entries
            .iter()
            .map(|(handle, entry)| {
                (
                    handle.clone(),
                    PersistedEntry {
                        metadata: entry.metadata.clone(),
                        status: entry.status,
                        stdout_bytes: entry.next_stdout_cursor,
                        stderr_bytes: entry.next_stderr_cursor,
                        discarded_stdout_bytes: entry.discarded_stdout_bytes,
                        discarded_stderr_bytes: entry.discarded_stderr_bytes,
                        truncated: entry.truncated,
                        exit_code: entry.exit_code,
                        native_exit_code: entry.native_exit_code,
                        started_at: entry.started_at.clone(),
                        finished_at: entry.finished_at.clone(),
                        process_id: entry.process_id,
                        has_output_files: entry.output_paths.is_some(),
                        published: entry.published,
                        notification_delivered: entry.notification_delivered,
                    },
                )
            })
            .collect(),
        ever_backgrounded: registry.ever_backgrounded.clone(),
    };
    let mut temporary = tempfile::NamedTempFile::new_in(&storage.directory)
        .map_err(|error| format!("create background registry transaction: {error}"))?;
    serde_json::to_writer(&mut temporary, &persisted)
        .map_err(|error| format!("serialize background command registry: {error}"))?;
    temporary
        .as_file()
        .sync_all()
        .map_err(|error| format!("flush background command registry: {error}"))?;
    temporary
        .persist(&storage.registry_path)
        .map_err(|error| format!("replace background command registry: {error}"))?;
    Ok(())
}

fn prune_terminal(registry: &mut Registry) -> Vec<(String, Entry)> {
    let terminal_count = registry
        .entries
        .values()
        .filter(|entry| entry.published && entry.status.is_terminal())
        .count();
    let excess = terminal_count.saturating_sub(MAX_TERMINAL_RECORDS);
    if excess == 0 {
        return Vec::new();
    }
    // ponytail: keep undelivered notices beyond the cap until durable replay succeeds.
    let mut candidates: Vec<(String, String)> = registry
        .entries
        .iter()
        .filter(|(_, entry)| {
            entry.published && entry.status.is_terminal() && entry.notification_delivered
        })
        .map(|(handle, entry)| {
            (
                handle.clone(),
                entry.finished_at.clone().unwrap_or_else(|| entry.started_at.clone()),
            )
        })
        .collect();
    candidates.sort_by(|left, right| left.1.cmp(&right.1).then_with(|| left.0.cmp(&right.0)));
    candidates
        .into_iter()
        .take(excess)
        .filter_map(|(handle, _)| {
            registry
                .entries
                .remove(&handle)
                .map(|entry| (handle, entry))
        })
        .collect()
}

fn cleanup_output_paths(paths: Vec<BackgroundCommandOutputPaths>) -> Result<(), String> {
    for path in paths {
        for file in [path.stdout, path.stderr] {
            match fs::remove_file(file) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("remove evicted command output: {error}")),
            }
        }
    }
    Ok(())
}

fn cleanup_evicted_outputs(entries: Vec<(String, Entry)>) -> Result<(), String> {
    for (_, entry) in entries {
        let _output_guard = entry
            .output_lock
            .lock()
            .map_err(|_| "background command output lock is poisoned during cleanup".to_string())?;
        if let Some(paths) = entry.output_paths {
            cleanup_output_paths(vec![paths])?;
        }
    }
    Ok(())
}

fn cleanup_orphan_outputs(storage: &Storage, registry: &Registry) -> Result<(), String> {
    let retained: HashSet<PathBuf> = registry
        .entries
        .values()
        .filter_map(|entry| entry.output_paths.as_ref())
        .flat_map(|paths| [paths.stdout.clone(), paths.stderr.clone()])
        .collect();
    for item in fs::read_dir(&storage.output_directory)
        .map_err(|error| format!("scan retained command output: {error}"))?
    {
        let path = item
            .map_err(|error| format!("read retained command output entry: {error}"))?
            .path();
        if path.is_file() && !retained.contains(&path) {
            fs::remove_file(path)
                .map_err(|error| format!("remove orphaned command output: {error}"))?;
        }
    }
    Ok(())
}

fn owned_entry<'a>(
    registry: &'a Registry,
    handle: &str,
    session_id: &str,
    request_id: &str,
) -> Result<&'a Entry, String> {
    let entry = registry
        .entries
        .get(handle)
        .ok_or_else(|| "unknown background command handle".to_string())?;
    if entry.metadata.session_id != session_id || entry.metadata.request_id != request_id {
        return Err("background command handle belongs to another session or request".to_string());
    }
    Ok(entry)
}

fn snapshot_entry(
    handle: &str,
    entry: &SnapshotEntry,
    stdout_cursor: u64,
    stderr_cursor: u64,
    requested_limit: usize,
    tail_limit: usize,
) -> Result<BackgroundCommandSnapshot, String> {
    let _output_guard = entry
        .output_lock
        .lock()
        .map_err(|_| "background command output lock is poisoned".to_string())?;
    let limit = requested_limit.clamp(1, MAX_POLL_BYTES);
    let (stdout, next_stdout_cursor) = match &entry.output_paths {
        Some(paths) => poll_output_file(&paths.stdout, stdout_cursor, limit)?,
        None => poll_stream(entry, stdout_cursor, true, limit),
    };
    let (stderr, next_stderr_cursor) = match &entry.output_paths {
        Some(paths) => poll_output_file(&paths.stderr, stderr_cursor, limit)?,
        None => poll_stream(entry, stderr_cursor, false, limit),
    };
    let (stdout_tail, stdout_tail_truncated) = match &entry.output_paths {
        Some(paths) => output_file_tail(&paths.stdout, tail_limit)?,
        None => memory_tail(entry, true, tail_limit),
    };
    let (stderr_tail, stderr_tail_truncated) = match &entry.output_paths {
        Some(paths) => output_file_tail(&paths.stderr, tail_limit)?,
        None => memory_tail(entry, false, tail_limit),
    };
    let stdout_bytes = output_file_len(entry.output_paths.as_ref().map(|paths| &paths.stdout))?;
    let stderr_bytes = output_file_len(entry.output_paths.as_ref().map(|paths| &paths.stderr))?;
    Ok(BackgroundCommandSnapshot {
        execution_security: entry.metadata.execution_security.clone(),
        handle: handle.to_string(),
        job_id: handle.to_string(),
        session_id: entry.metadata.session_id.clone(),
        request_id: entry.metadata.request_id.clone(),
        tool_call_id: entry.metadata.tool_call_id.clone(),
        attempt_id: entry.metadata.attempt_id.clone(),
        model_round_id: entry.metadata.model_round_id.clone(),
        tool_batch_id: entry.metadata.tool_batch_id.clone(),
        command_runtime: entry.metadata.command_runtime.clone(),
        command_cwd: entry.metadata.command_cwd.clone(),
        agent_id: entry.metadata.agent_id.clone(),
        origin: entry.metadata.origin.clone(),
        command: entry.metadata.command.clone(),
        workspace: entry.metadata.workspace.clone(),
        process_id: entry.process_id,
        status: entry.status.as_str().to_string(),
        stdout: String::from_utf8_lossy(&stdout).to_string(),
        stderr: String::from_utf8_lossy(&stderr).to_string(),
        next_cursor: next_stdout_cursor.max(next_stderr_cursor),
        next_stdout_cursor,
        next_stderr_cursor,
        truncated: entry.truncated && entry.output_paths.is_none(),
        discarded_stdout_bytes: entry.discarded_stdout_bytes,
        discarded_stderr_bytes: entry.discarded_stderr_bytes,
        exit_code: entry.exit_code,
        native_exit_code: entry.native_exit_code,
        started_at: entry.started_at.clone(),
        finished_at: entry.finished_at.clone(),
        duration_ms: command_duration_ms(&entry.started_at, entry.finished_at.as_deref()),
        output_details: BackgroundCommandOutputDetails {
            stdout_artifact_ref: entry
                .output_paths
                .as_ref()
                .map(|paths| paths.stdout.display().to_string()),
            stderr_artifact_ref: entry
                .output_paths
                .as_ref()
                .map(|paths| paths.stderr.display().to_string()),
            stdout_bytes,
            stderr_bytes,
            stdout_tail,
            stderr_tail,
            stdout_tail_truncated,
            stderr_tail_truncated,
            has_more_stdout: next_stdout_cursor < stdout_bytes,
            has_more_stderr: next_stderr_cursor < stderr_bytes,
            complete: entry.output_paths.is_some(),
        },
    })
}

fn command_duration_ms(started_at: &str, finished_at: Option<&str>) -> u64 {
    let Ok(started) = chrono::DateTime::parse_from_rfc3339(started_at) else {
        return 0;
    };
    let ended = finished_at
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
        .map(|value| value.with_timezone(&Utc))
        .unwrap_or_else(Utc::now);
    ended
        .signed_duration_since(started.with_timezone(&Utc))
        .num_milliseconds()
        .max(0) as u64
}

fn output_search_match_at(haystack: &[u8], needle: &[u8], case_sensitive: bool) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|window| {
        if case_sensitive {
            window == needle
        } else {
            window
                .iter()
                .zip(needle)
                .all(|(left, right)| left.eq_ignore_ascii_case(right))
        }
    })
}

fn search_output_reader<R: Read>(
    mut reader: R,
    stream: &'static str,
    query: &str,
    case_sensitive: bool,
    limit: usize,
    matches: &mut Vec<BackgroundCommandOutputMatch>,
    limit_reached: &mut bool,
) -> Result<(), String> {
    const CHUNK_BYTES: usize = 64 * 1024;
    const SNIPPET_CONTEXT_BYTES: usize = 240;
    let needle = query.as_bytes();
    let overlap = needle.len().saturating_sub(1);
    let carry_limit = overlap.max(SNIPPET_CONTEXT_BYTES);
    let mut carry = Vec::new();
    let mut chunk = vec![0u8; CHUNK_BYTES];
    let mut absolute_read = 0u64;
    let mut search_floor = 0u64;

    loop {
        let read = reader
            .read(&mut chunk)
            .map_err(|error| format!("search retained command output: {error}"))?;
        let eof = read == 0;
        if eof && carry.is_empty() {
            break;
        }

        let combined_start = absolute_read.saturating_sub(carry.len() as u64);
        let mut combined = Vec::with_capacity(carry.len() + read);
        combined.extend_from_slice(&carry);
        combined.extend_from_slice(&chunk[..read]);
        let combined_end = combined_start + combined.len() as u64;
        let safe_start_exclusive = if eof {
            combined_end
        } else {
            combined_end.saturating_sub(overlap as u64)
        };

        let mut search_from = 0usize;
        while search_from < combined.len() {
            let Some(relative) =
                output_search_match_at(&combined[search_from..], needle, case_sensitive)
            else {
                break;
            };
            let index = search_from + relative;
            let absolute = combined_start + index as u64;
            if absolute < search_floor {
                search_from = index.saturating_add(needle.len().max(1));
                continue;
            }
            if absolute >= safe_start_exclusive {
                break;
            }
            if matches.len() >= limit {
                *limit_reached = true;
                return Ok(());
            }
            let snippet_start = index.saturating_sub(SNIPPET_CONTEXT_BYTES);
            let snippet_end =
                (index + needle.len() + SNIPPET_CONTEXT_BYTES).min(combined.len());
            let raw = &combined[snippet_start..snippet_end];
            let snippet = String::from_utf8_lossy(raw).to_string();
            matches.push(BackgroundCommandOutputMatch {
                stream,
                byte_offset: absolute,
                truncated: snippet_start > 0 || snippet_end < combined.len(),
                snippet,
            });
            search_from = index.saturating_add(needle.len().max(1));
        }

        if eof {
            break;
        }
        search_floor = safe_start_exclusive;
        absolute_read = absolute_read.saturating_add(read as u64);
        let keep = combined.len().min(carry_limit);
        carry.clear();
        carry.extend_from_slice(&combined[combined.len() - keep..]);
    }
    Ok(())
}

fn poll_output_file(path: &Path, cursor: u64, limit: usize) -> Result<(Vec<u8>, u64), String> {
    let mut file = File::open(path).map_err(|error| format!("read retained command output: {error}"))?;
    let size = file
        .metadata()
        .map_err(|error| format!("read retained command output size: {error}"))?
        .len();
    if cursor >= size {
        return Ok((Vec::new(), cursor));
    }
    file.seek(SeekFrom::Start(cursor))
        .map_err(|error| format!("seek retained command output: {error}"))?;
    let mut output = vec![0; (size - cursor).min(limit as u64) as usize];
    let read = file
        .read(&mut output)
        .map_err(|error| format!("read retained command output: {error}"))?;
    output.truncate(read);
    Ok((output, cursor.saturating_add(read as u64)))
}

fn output_file_tail(path: &Path, max_bytes: usize) -> Result<(String, bool), String> {
    let mut file = File::open(path).map_err(|error| format!("read retained command output tail: {error}"))?;
    let size = file
        .metadata()
        .map_err(|error| format!("read retained command output size: {error}"))?
        .len();
    let tail_size = size.min(max_bytes as u64) as usize;
    file.seek(SeekFrom::End(-(tail_size as i64)))
        .map_err(|error| format!("seek retained command output tail: {error}"))?;
    let mut tail = vec![0; tail_size];
    file.read_exact(&mut tail)
        .map_err(|error| format!("read retained command output tail: {error}"))?;
    Ok((
        String::from_utf8_lossy(&tail).to_string(),
        size > max_bytes as u64,
    ))
}

fn memory_tail(entry: &SnapshotEntry, stdout: bool, max_bytes: usize) -> (String, bool) {
    let total = if stdout {
        entry.stdout_bytes
    } else {
        entry.stderr_bytes
    };
    let mut tail = Vec::with_capacity(total.min(max_bytes));
    for event in entry.events.iter().filter(|event| event.stdout == stdout) {
        tail.extend_from_slice(&event.bytes);
    }
    let truncated = tail.len() > max_bytes;
    if truncated {
        tail.drain(..tail.len() - max_bytes);
    }
    (String::from_utf8_lossy(&tail).to_string(), truncated)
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

fn poll_stream(entry: &SnapshotEntry, cursor: u64, stdout: bool, limit: usize) -> (Vec<u8>, u64) {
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
        let take = available.min(limit.saturating_sub(output.len()));
        if take == 0 {
            break;
        }
        output.extend_from_slice(&event.bytes[offset..offset + take]);
        next_cursor = start.saturating_add(take as u64);
        if output.len() >= limit {
            break;
        }
    }
    (output, next_cursor)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metadata(index: usize, workspace: Option<&str>) -> BackgroundCommandMetadata {
        BackgroundCommandMetadata {
            presentation: None,
            execution_security: None,
            session_id: "sess-a".to_string(),
            request_id: format!("req-{index}"),
            tool_call_id: Some(format!("tool-{index}")),
            attempt_id: Some(format!("attempt:{index}")),
            model_round_id: Some(format!("round:{index}")),
            tool_batch_id: Some(format!("batch:{index}")),
            command_runtime: Some("flint".to_string()),
            command_cwd: workspace.map(str::to_string),
            agent_id: Some("agent-a".to_string()),
            origin: Some("agent".to_string()),
            command: "echo durable".to_string(),
            workspace: workspace.map(str::to_string),
            dedupe_key: None,
        }
    }

    #[test]
    fn owned_execution_security_survives_promotion_and_restart() {
        let directory = tempfile::tempdir().unwrap();
        let state = BackgroundCommandState::default();
        state.initialize(directory.path().to_path_buf()).unwrap();
        let command = state.prepare_managed_foreground(metadata(777, None)).unwrap();
        state.mark_execution_running(&command.handle).unwrap();
        state.promote_managed_foreground(&command.handle).unwrap();
        let evidence = serde_json::json!([{"tokenRestricted":false,"launchMechanism":"CreateProcessW"}]);
        assert!(state.set_execution_security(&command.handle, "other-session", "req-777", evidence.clone()).is_err());
        assert!(state.set_execution_security(&command.handle, "sess-a", "other-request", evidence.clone()).is_err());
        state.set_execution_security(&command.handle, "sess-a", "req-777", evidence.clone()).unwrap();
        state.finish(&command.handle, BackgroundCommandStatus::Completed, Some(0), Some(0)).unwrap();
        let restored = BackgroundCommandState::default();
        restored.initialize(directory.path().to_path_buf()).unwrap();
        let snapshot = restored.ui_snapshot(&command.handle, "sess-a", "req-777").unwrap();
        assert_eq!(snapshot.execution_security, Some(evidence));
        assert!(restored.ui_snapshot(&command.handle, "other-session", "req-777").is_err());
    }

    #[test]
    fn handles_are_independent_and_cursor_reads_are_incremental() {
        let state = BackgroundCommandState::default();
        let (first, _) = state.start("sess-a".to_string(), "req-a".to_string()).unwrap();
        let (second, _) = state.start("sess-b".to_string(), "req-b".to_string()).unwrap();
        assert_eq!(state.snapshot(&first, 0, "sess-a", "req-a", None).unwrap().status, "starting");
        state.append_stdout(&first, b"one").unwrap();
        state.append_stdout(&second, b"two").unwrap();
        assert_eq!(state.snapshot(&first, 0, "sess-a", "req-a", None).unwrap().stdout, "one");
        assert_eq!(state.snapshot(&second, 0, "sess-b", "req-b", None).unwrap().stdout, "two");
        state.append_stdout(&first, b"-more").unwrap();
        assert_eq!(state.snapshot(&first, 3, "sess-a", "req-a", None).unwrap().stdout, "-more");
        assert!(state.snapshot(&first, 0, "sess-b", "req-a", None).is_err());
        assert!(state.snapshot(&first, 0, "sess-a", "req-b", None).is_err());
        assert!(state.snapshot("unknown", 0, "sess-a", "req-a", None).is_err());
    }

    #[test]
    fn unpublished_foreground_output_is_readable_only_by_owning_tool_call() {
        let state = BackgroundCommandState::default();
        let storage = tempfile::tempdir().unwrap();
        state.initialize(storage.path().to_path_buf()).unwrap();
        let managed = state.prepare_managed_foreground(metadata(42, Some("E:\\project"))).unwrap();
        state.mark_execution_running(&managed.handle).unwrap();
        state.append_stdout(&managed.handle, b"starting tests\n").unwrap();
        state.append_stderr(&managed.handle, b"compiling\n").unwrap();
        assert!(state.list_jobs("sess-a", None).unwrap().jobs.is_empty(),
            "a foreground process must not appear in the Background Tasks panel");
        let page = state.read_tool_call_output_page("sess-a", "req-42", "tool-42", 0, 0)
            .unwrap().expect("the in-flight foreground output must be accessible");
        assert_eq!(page.stdout, "starting tests\n");
        assert_eq!(page.stderr, "compiling\n");
        assert!(state.read_tool_call_output_page("sess-other", "req-42", "tool-42", 0, 0)
            .unwrap().is_none());
        assert!(state.read_tool_call_output_page("sess-a", "req-other", "tool-42", 0, 0)
            .unwrap().is_none());
        assert!(state.read_tool_call_output_page("sess-a", "req-42", "wrong-call", 0, 0)
            .unwrap().is_none());
    }

    #[test]
    fn cancellation_requires_exact_owner_pair_and_keeps_one_channel() {
        let state = BackgroundCommandState::default();
        let (handle, mut cancel) = state.start("sess-a".to_string(), "req-a".to_string()).unwrap();
        assert!(!state.cancel_owned(&handle, "sess-b", "req-a"));
        assert!(!state.cancel_owned(&handle, "sess-a", "req-b"));
        assert!(state.cancel_owned(&handle, "sess-a", "req-a"));
        assert!(*cancel.borrow_and_update());
    }

    #[tokio::test]
    async fn optional_terminal_wait_is_owned_event_driven_and_ignores_intermediate_output() {
        let state = BackgroundCommandState::default();
        let (handle, _) = state.start("sess-a".to_string(), "req-a".to_string()).unwrap();
        assert!(state.terminal_receiver(&handle, "sess-b", "req-a").is_err());
        assert!(state.terminal_receiver(&handle, "sess-a", "req-b").is_err());
        let mut terminal = state.terminal_receiver(&handle, "sess-a", "req-a").unwrap();
        let mut progress = state.progress_receiver(&handle, "sess-a", "req-a").unwrap();
        state.append_stdout(&handle, b"running tests\n").unwrap();
        tokio::time::timeout(std::time::Duration::from_millis(200), progress.changed())
            .await.unwrap().unwrap();
        assert!(tokio::time::timeout(std::time::Duration::from_millis(30), terminal.changed())
            .await.is_err(), "new output must not wake a completion-only wait");
        state.finish(&handle, BackgroundCommandStatus::Failed, Some(101), None).unwrap();
        tokio::time::timeout(std::time::Duration::from_millis(200), terminal.changed())
            .await.unwrap().unwrap();
        assert_eq!(*terminal.borrow(), BackgroundCommandStatus::Failed);
        assert_eq!(state.ui_snapshot(&handle, "sess-a", "req-a").unwrap().exit_code, Some(101));
        let late = state.terminal_receiver(&handle, "sess-a", "req-a").unwrap();
        assert_eq!(*late.borrow(), BackgroundCommandStatus::Failed);
    }

    #[test]
    fn finish_is_first_writer_wins_and_memory_output_is_bounded() {
        let state = BackgroundCommandState::default();
        let (handle, mut cancel) = state.start("sess-a".to_string(), "req-a".to_string()).unwrap();
        state.append_stderr(&handle, &vec![b'x'; MAX_STREAM_BYTES + 1]).unwrap();
        let snapshot = state.snapshot(&handle, 0, "sess-a", "req-a", None).unwrap();
        assert!(snapshot.truncated);
        assert_eq!(snapshot.stderr.len(), MAX_POLL_BYTES);
        assert_eq!(snapshot.discarded_stderr_bytes, 1);
        assert!(state.cancel_owned(&handle, "sess-a", "req-a"));
        assert!(*cancel.borrow_and_update());
        assert!(state.finish(&handle, BackgroundCommandStatus::Cancelled, None, None).unwrap());
        assert!(!state.finish(&handle, BackgroundCommandStatus::Failed, None, None).unwrap());
        assert_eq!(state.snapshot(&handle, 0, "sess-a", "req-a", None).unwrap().status, "cancelled");
        assert!(!state.cancel_owned(&handle, "sess-a", "req-a"));
        assert!(state.append_stdout(&handle, b"ignored").is_err());
    }

    #[test]
    fn streams_have_independent_cursors_and_retain_newest_memory_bytes() {
        let state = BackgroundCommandState::default();
        let (handle, _) = state.start("sess-a".to_string(), "req-a".to_string()).unwrap();
        state.append_stdout(&handle, &vec![b'a'; MAX_STREAM_BYTES]).unwrap();
        state.append_stdout(&handle, b"tail").unwrap();
        let snapshot = state
            .snapshot(&handle, 0, "sess-a", "req-a", Some((MAX_STREAM_BYTES as u64 - 4, 0)))
            .unwrap();
        assert_eq!(snapshot.stdout, "aaaa".to_string() + "tail");
        assert_eq!(snapshot.discarded_stdout_bytes, 4);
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
        let state = BackgroundCommandState::default();
        let (handle, _) = state.start("sess-main".to_string(), "req-main".to_string()).unwrap();
        assert_eq!(
            state
                .owner_request_for_caller(&handle, "sess-main", None)
                .unwrap()
                .as_deref(),
            Some("req-main")
        );
        assert_eq!(
            state
                .owner_request_for_caller(&handle, "sess-main", Some("worker-a"))
                .unwrap(),
            None
        );
    }

    #[test]
    fn incomplete_utf8_is_retained_as_bytes_until_snapshot() {
        let state = BackgroundCommandState::default();
        let (handle, _) = state.start("sess-a".to_string(), "req-a".to_string()).unwrap();
        state.append_stdout(&handle, &[0xe2]).unwrap();
        state.append_stdout(&handle, &[0x82, 0xac]).unwrap();
        assert_eq!(state.snapshot(&handle, 0, "sess-a", "req-a", None).unwrap().stdout, "€");
    }

    #[test]
    fn starting_changes_to_running_only_after_executor_start() {
        let directory = tempfile::tempdir().unwrap();
        let state = BackgroundCommandState::default();
        state.initialize(directory.path().join("background-commands")).unwrap();
        let prepared = state.prepare_managed_foreground(metadata(0, None)).unwrap();
        assert_eq!(state.snapshot(&prepared.handle, 0, "sess-a", "req-0", None).unwrap().status, "starting");
        assert!(state.mark_execution_running(&prepared.handle).is_ok());
        assert_eq!(state.snapshot(&prepared.handle, 0, "sess-a", "req-0", None).unwrap().status, "running");
        let promoted = state.promote_managed_foreground(&prepared.handle).unwrap();
        assert_eq!(promoted.handle, prepared.handle);
        assert_eq!(promoted.effective_lifetime, crate::run_evidence::CommandEffectLifetime::Background);
    }

    #[test]
    fn active_published_equivalent_reuses_only_same_session_agent_and_dedupe_key() {
        let directory = tempfile::tempdir().unwrap();
        let state = BackgroundCommandState::default();
        state
            .initialize(directory.path().join("background-commands"))
            .unwrap();

        let mut first_metadata = metadata(41, Some("E:/workspace"));
        first_metadata.dedupe_key = Some("same-command-cwd".to_string());
        let first = state.prepare_managed_foreground(first_metadata).unwrap();
        state.mark_execution_running(&first.handle).unwrap();

        assert!(
            state
                .active_published_equivalent("sess-a", Some("agent-a"), "same-command-cwd")
                .unwrap()
                .is_none(),
            "hidden foreground work is not yet a reusable managed background job"
        );

        state.promote_managed_foreground(&first.handle).unwrap();
        let reused = state
            .active_published_equivalent("sess-a", Some("agent-a"), "same-command-cwd")
            .unwrap()
            .expect("published active equivalent");
        assert_eq!(reused.handle, first.handle);

        assert!(state
            .active_published_equivalent("sess-a", Some("other-agent"), "same-command-cwd")
            .unwrap()
            .is_none());
        assert!(state
            .active_published_equivalent("other-session", Some("agent-a"), "same-command-cwd")
            .unwrap()
            .is_none());
        assert!(state
            .active_published_equivalent("sess-a", Some("agent-a"), "different")
            .unwrap()
            .is_none());
    }

    #[test]
    fn startup_restores_active_job_as_lost_and_replays_until_acknowledged() {
        let directory = tempfile::tempdir().unwrap();
        let state = BackgroundCommandState::default();
        state.initialize(directory.path().join("background-commands")).unwrap();
        let mut job_metadata = metadata(1, Some("E:/workspace"));
        job_metadata.command = format!("python -c \"{}\"\n# end", "x".repeat(4096));
        let original_command = job_metadata.command.clone();
        let target = crate::tool_timeline::ToolTargetView {
            activity_title: Some("Checking disk storage".into()),
            agent_intent: Some("Find large directories".into()),
            ..Default::default()
        };
        let first = presentation_for_call(Some("sess-a"), Some("req-1"), Some("agent-a"), &target);
        assert_eq!(first.activity_title.as_deref(), Some("Checking disk storage"));
        let continued = crate::tool_timeline::ToolTargetView {
            agent_intent: Some("Scan C drive".into()), ..Default::default()
        };
        job_metadata.presentation = Some(presentation_for_call(Some("sess-a"), Some("req-1"), Some("agent-a"), &continued));
        assert!(presentation_for_call(Some("other-session"), Some("req-1"), Some("agent-a"), &continued).activity_title.is_none());
        assert!(presentation_for_call(Some("sess-a"), Some("other-request"), Some("agent-a"), &continued).activity_title.is_none());
        let prepared = state.prepare_managed_foreground(job_metadata).unwrap();
        let output = state.attach_process(&prepared.handle, 42).unwrap();
        state.append_stdout(&prepared.handle, b"durable tail").unwrap();
        state.promote_managed_foreground(&prepared.handle).unwrap();
        assert!(output.stdout.exists());
        drop(state);

        let restored = BackgroundCommandState::default();
        restored.initialize(directory.path().join("background-commands")).unwrap();
        let list = restored.list_jobs("sess-a", Some("E:/workspace")).unwrap();
        assert_eq!(list.jobs.len(), 1);
        assert_eq!(list.jobs[0].activity_title.as_deref(), Some("Checking disk storage"));
        assert_eq!(list.jobs[0].agent_intent.as_deref(), Some("Scan C drive"));
        assert_eq!(list.jobs[0].command, original_command);
        let pending = restored.pending_terminal_notifications().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].status, "lost");
        assert_eq!(pending[0].tool_call_id.as_deref(), Some("tool-1"));
        assert_eq!(pending[0].attempt_id.as_deref(), Some("attempt:1"));
        assert_eq!(pending[0].model_round_id.as_deref(), Some("round:1"));
        assert_eq!(pending[0].tool_batch_id.as_deref(), Some("batch:1"));
        assert_eq!(pending[0].command_runtime.as_deref(), Some("flint"));
        assert_eq!(pending[0].command_cwd.as_deref(), Some("E:/workspace"));
        assert_eq!(pending[0].agent_id.as_deref(), Some("agent-a"));
        assert_eq!(pending[0].origin.as_deref(), Some("agent"));
        assert_eq!(pending[0].output_details.stdout_tail, "durable tail");
        assert_eq!(restored.owner_request_for_caller(&prepared.handle, "sess-a", Some("agent-a")).unwrap().as_deref(), Some("req-1"));
        assert_eq!(restored.owner_request_for_caller(&prepared.handle, "sess-a", Some("other-agent")).unwrap(), None);
        assert!(restored.begin_terminal_notification(&prepared.handle).unwrap());
        assert!(!restored.begin_terminal_notification(&prepared.handle).unwrap());
        assert_eq!(restored.pending_terminal_notifications().unwrap().len(), 1);
        assert!(restored.acknowledge_terminal_notification(&prepared.handle).unwrap());
        assert!(restored.pending_terminal_notifications().unwrap().is_empty());
    }

    #[test]
    fn abandoned_hidden_foreground_is_replayed_but_never_enters_background_history() {
        let directory = tempfile::tempdir().unwrap();
        let state = BackgroundCommandState::default();
        state.initialize(directory.path().join("background-commands")).unwrap();
        let prepared = state
            .prepare_managed_foreground(metadata(22, Some("E:/workspace")))
            .unwrap();
        state.mark_execution_running(&prepared.handle).unwrap();
        state
            .finish(
                &prepared.handle,
                BackgroundCommandStatus::Cancelled,
                None,
                None,
            )
            .unwrap();

        let pending = state.pending_terminal_notifications().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].handle, prepared.handle);
        assert_eq!(pending[0].status, "cancelled");
        assert!(!state.is_published(&prepared.handle).unwrap());
        let list = state.list_jobs("sess-a", Some("E:/workspace")).unwrap();
        assert!(list.jobs.is_empty());
        assert!(!list.has_ever_backgrounded);

        assert!(state.begin_terminal_notification(&prepared.handle).unwrap());
        assert!(state
            .acknowledge_terminal_notification(&prepared.handle)
            .unwrap());
        assert!(state.pending_terminal_notifications().unwrap().is_empty());
        assert!(state.is_published(&prepared.handle).is_err());
    }

    #[test]
    fn crashed_hidden_foreground_restores_as_lost_and_stays_hidden_until_delivery() {
        let directory = tempfile::tempdir().unwrap();
        let storage = directory.path().join("background-commands");
        let state = BackgroundCommandState::default();
        state.initialize(storage.clone()).unwrap();
        let prepared = state
            .prepare_managed_foreground(metadata(23, Some("E:/workspace")))
            .unwrap();
        state.mark_execution_running(&prepared.handle).unwrap();
        drop(state);

        let restored = BackgroundCommandState::default();
        restored.initialize(storage).unwrap();
        let pending = restored.pending_terminal_notifications().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].handle, prepared.handle);
        assert_eq!(pending[0].status, "lost");
        assert!(!restored.is_published(&prepared.handle).unwrap());
        assert!(restored
            .list_jobs("sess-a", Some("E:/workspace"))
            .unwrap()
            .jobs
            .is_empty());
    }

    #[test]
    fn durable_output_pages_beyond_the_in_memory_window_without_duplicate_buffers() {
        let directory = tempfile::tempdir().unwrap();
        let state = BackgroundCommandState::default();
        state.initialize(directory.path().join("background-commands")).unwrap();
        let job = state.prepare_managed_foreground(metadata(2, None)).unwrap();
        state.mark_execution_running(&job.handle).unwrap();
        state.append_stdout(&job.handle, &vec![b'x'; MAX_STREAM_BYTES + 3]).unwrap();
        let registry = state.inner.lock().unwrap();
        let entry = registry.entries.get(&job.handle).unwrap();
        assert!(entry.events.is_empty());
        drop(registry);
        let page = state
            .read_output_page(
                &job.handle,
                "sess-a",
                "req-2",
                MAX_STREAM_BYTES as u64,
                0,
            )
            .unwrap();
        assert_eq!(page.stdout, "xxx");
        assert!(!page.has_more_stdout);
        assert_eq!(page.stdout_bytes, MAX_STREAM_BYTES as u64 + 3);
    }

    #[test]
    fn retained_output_search_finds_durable_stdout_and_stderr_without_rerunning_work() {
        let directory = tempfile::tempdir().unwrap();
        let state = BackgroundCommandState::default();
        state
            .initialize(directory.path().join("background-commands"))
            .unwrap();
        let job = state
            .prepare_managed_foreground(metadata(88, Some("E:/workspace")))
            .unwrap();
        state.mark_execution_running(&job.handle).unwrap();
        state
            .append_stdout(
                &job.handle,
                b"compiling crate alpha\n46 passed, 0 failed\nfinished\n",
            )
            .unwrap();
        state
            .append_stderr(
                &job.handle,
                b"warning: unused fixture\nsummary marker: SUCCESS\n",
            )
            .unwrap();
        state.promote_managed_foreground(&job.handle).unwrap();

        let search = state
            .search_output(
                &job.handle,
                "sess-a",
                "req-88",
                "passed",
                false,
                20,
            )
            .unwrap();
        assert_eq!(search.match_count, 1);
        assert_eq!(search.matches[0].stream, "stdout");
        assert!(search.matches[0].snippet.contains("46 passed, 0 failed"));

        let case_insensitive = state
            .search_output(
                &job.handle,
                "sess-a",
                "req-88",
                "success",
                false,
                20,
            )
            .unwrap();
        assert_eq!(case_insensitive.match_count, 1);
        assert_eq!(case_insensitive.matches[0].stream, "stderr");
        assert!(case_insensitive.matches[0].snippet.contains("SUCCESS"));

        assert!(state
            .search_output(
                &job.handle,
                "different-session",
                "req-88",
                "passed",
                false,
                20,
            )
            .is_err());
    }

    #[test]
    fn hidden_foreground_work_does_not_consume_bounded_background_history() {
        let directory = tempfile::tempdir().unwrap();
        let state = BackgroundCommandState::default();
        state.initialize(directory.path().join("background-commands")).unwrap();
        let workspace = Some("E:/workspace");
        let oldest = state.prepare_managed_foreground(metadata(0, workspace)).unwrap();
        state.mark_execution_running(&oldest.handle).unwrap();
        state.promote_managed_foreground(&oldest.handle).unwrap();
        state.finish(&oldest.handle, BackgroundCommandStatus::Completed, Some(0), None).unwrap();
        assert!(state.begin_terminal_notification(&oldest.handle).unwrap());
        state.acknowledge_terminal_notification(&oldest.handle).unwrap();

        // Seed the already completed history in one write, then exercise the real eviction.
        {
            let mut registry = state.inner.lock().unwrap();
            let oldest_entry = registry.entries.get_mut(&oldest.handle).unwrap();
            let mut template = oldest_entry.clone();
            template.output_paths = None;
            oldest_entry.finished_at = Some("2000-01-01T00:00:00Z".to_string());
            for index in 1..MAX_TERMINAL_RECORDS {
                let mut entry = template.clone();
                entry.metadata = metadata(index, workspace);
                registry.entries.insert(format!("cmd-{}", Uuid::new_v4()), entry);
            }
            persist_registry(&registry).unwrap();
        }

        let overflow = state.prepare_managed_foreground(metadata(MAX_TERMINAL_RECORDS, workspace)).unwrap();
        state.mark_execution_running(&overflow.handle).unwrap();
        state.promote_managed_foreground(&overflow.handle).unwrap();
        state.finish(&overflow.handle, BackgroundCommandStatus::Completed, Some(0), None).unwrap();
        let before = state.list_jobs("sess-a", workspace).unwrap();
        assert_eq!(before.jobs.len(), MAX_TERMINAL_RECORDS);
        assert!(!before.jobs.iter().any(|job| job.handle == oldest.handle));
        assert!(before.jobs.iter().any(|job| job.handle == overflow.handle));

        let foreground = state.prepare_managed_foreground(metadata(MAX_TERMINAL_RECORDS + 1, workspace)).unwrap();
        state.mark_execution_running(&foreground.handle).unwrap();
        state
            .finish_foreground(&foreground.handle, BackgroundCommandStatus::Completed, Some(0), None)
            .unwrap();

        let after = state.list_jobs("sess-a", workspace).unwrap();
        assert!(after.has_history);
        assert!(after.has_ever_backgrounded);
        assert!(after.jobs.iter().map(|job| &job.handle).eq(before.jobs.iter().map(|job| &job.handle)));
        assert!(!state.inner.lock().unwrap().entries.contains_key(&foreground.handle));
    }
}
