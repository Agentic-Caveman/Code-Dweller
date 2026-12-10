use crate::{
    commands::{CommandError, CommandResult},
    execution_stream::{emit_execution_event, ExecutionEvent, ExecutionEventType},
    paths::CodeDwellerPaths,
    tool_semantics::line_diff_counts,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs,
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex, OnceLock},
};
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};

const CONFIG_FILE: &str = "code-mode.json";
const MAX_WORKSPACE_PREVIEW_BYTES: u64 = 1_000_000;
const TREE_CHANGED_EVENT: &str = "codeModeTreeChanged";
const WATCH_DEBOUNCE_MS: u64 = 300;
const DEFAULT_TREE_SKIP: &[&str] = &[".git", "node_modules", "target", "dist"];
const APPLIED_DIFF_LEDGER_VERSION: u32 = 2;
const APPLIED_DIFF_UNSCOPED_STATE_KEY: &str = "<legacy-unscoped>";
static GIT_REVIEW_RECEIPT_SECRET: OnceLock<[u8; 16]> = OnceLock::new();

// The modal has already paid for the full durable-ownership scan to display
// its candidates. An exact-file preview is read-only: reuse that authenticated
// snapshot instead of scanning every historical session/log again. Commit is
// still the authority and recomputes the entire scope and revision.
fn git_review_state_cache() -> &'static Mutex<Vec<((PathBuf, String), WorkspaceGitActionState)>> {
    static CACHE: OnceLock<Mutex<Vec<((PathBuf, String), WorkspaceGitActionState)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

fn remember_git_review_state(root: &Path, session_id: &str, state: &WorkspaceGitActionState) {
    let mut cache = git_review_state_cache().lock().unwrap_or_else(|err| err.into_inner());
    let key = (root.to_path_buf(), session_id.to_string());
    cache.retain(|(existing, _)| existing != &key);
    if cache.len() >= 16 { cache.remove(0); }
    cache.push((key, state.clone()));
}

fn recent_git_review_state(root: &Path, session_id: &str, revision: &str) -> Option<WorkspaceGitActionState> {
    let cache = git_review_state_cache().lock().unwrap_or_else(|err| err.into_inner());
    cache.iter().rev().find(|((cached_root, cached_session), state)|
        cached_root == root && cached_session == session_id && state.revision == revision
    ).map(|(_, state)| state.clone())
}

#[derive(Default)]
pub struct CodeModeState {
    workspace_root: Mutex<Option<PathBuf>>,
    // The picker is a session projection. Keep the last value for each
    // session so switching sessions never makes a rootless session inherit the
    // folder that happened to be selected in another chat.
    workspace_roots: Mutex<HashMap<String, Option<PathBuf>>>,
    edit_policy: Mutex<EditPolicy>,
    edit_policies: Mutex<HashMap<String, EditPolicy>>,
    pending_diffs: Mutex<BTreeMap<String, PendingDiff>>,
    // Applied history is owned by the chat session that produced it. Two
    // sessions may intentionally point at the same checkout, so a single
    // process-wide Vec would let one session's restore overwrite another's
    // projection even if the durable ledger were correctly scoped.
    applied_diffs: Mutex<HashMap<String, Vec<AppliedDiff>>>,
    chunked_write_buffers: Mutex<BTreeMap<String, String>>,
    // One OS watcher can watch many project roots. Sessions subscribe to roots
    // independently so two chats on the same checkout both refresh, while the
    // checkout itself is watched exactly once.
    watcher: Mutex<
        Option<notify_debouncer_mini::Debouncer<notify_debouncer_mini::notify::RecommendedWatcher>>,
    >,
    watched_roots: Mutex<HashSet<PathBuf>>,
    // root -> (renderer/session consumer id -> owning session id)
    watch_subscriptions: Arc<Mutex<HashMap<PathBuf, HashMap<String, String>>>>,
    watch_consumer_roots: Mutex<HashMap<String, PathBuf>>,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum EditPolicy {
    Ledger,
    Staging,
}

impl Default for EditPolicy {
    fn default() -> Self {
        Self::Ledger
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceRootState {
    root: Option<String>,
    persisted: bool,
    dialog_available: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceFileEntry {
    path: String,
    added: u32,
    removed: u32,
    pending: bool,
    untracked: bool,
    modified: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceTree {
    root: String,
    branch: String,
    files: Vec<WorkspaceFileEntry>,
    aggregate_added: u32,
    aggregate_removed: u32,
    directory_stats: Vec<WorkspaceDirectoryStat>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceDirectoryEntry {
    name: String,
    path: String,
    is_directory: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceDirectoryListing {
    path: String,
    entries: Vec<WorkspaceDirectoryEntry>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceFileSearchResult {
    query: String,
    files: Vec<WorkspaceFileEntry>,
    directory_stats: Vec<WorkspaceDirectoryStat>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceDirectoryStat {
    path: String,
    added: u32,
    removed: u32,
    pending: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterPendingDiffInput {
    path: String,
    new_content: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingDiff {
    pub path: String,
    pub old_content: String,
    pub new_content: String,
    pub added: u32,
    pub removed: u32,
    pub registered_at: String,
    // Provenance: the assistant/host message id of the turn that created this
    // staged edit. Preserved so that accepting it later still correlates the
    // resulting AppliedDiff to the originating turn (turn-restore correctness).
    #[serde(default)]
    pub turn_id: Option<String>,
    /// Prepared, immutable evidence for a staged write.  It is promoted only
    /// when the user accepts the pending diff.
    #[serde(skip)]
    pub(crate) evidence: Option<crate::turn_edits::PreparedEvidenceOperation>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AppliedDiff {
    pub path: String,
    pub snapshot_path: String,
    pub added: u32,
    pub removed: u32,
    pub turn_id: Option<String>,
    /// Canonical assistant message id when this record was produced by the
    /// durable turn-evidence path.  Legacy path-ledger records leave it absent;
    /// they are never promoted into turn undo authority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub applied_at: String,
    pub existed: bool,
    #[serde(default)]
    pub before_hash: String,
    #[serde(default)]
    pub after_hash: String,
}

/// Durable Code Mode history. AppliedDiff remains the frontend-facing record;
/// the workspace identity lives beside it so one app-data ledger can safely
/// hold edits from multiple projects.
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct AppliedDiffLedger {
    #[serde(default = "applied_diff_ledger_version")]
    version: u32,
    #[serde(default)]
    records: Vec<PersistedAppliedDiff>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct PersistedAppliedDiff {
    /// Backend ownership key. This is deliberately separate from the
    /// frontend-facing `AppliedDiff.session_id`: legacy v1 records did not
    /// have an authoritative owner field, and flattening both under the same
    /// JSON name would make migration ambiguous.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    owner_session_id: Option<String>,
    workspace_root: String,
    #[serde(flatten)]
    diff: AppliedDiff,
}

fn applied_diff_ledger_version() -> u32 {
    APPLIED_DIFF_LEDGER_VERSION
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceFileContent {
    path: String,
    content: String,
    read_only: bool,
    too_large: bool,
    size_bytes: u64,
    limit_bytes: u64,
    message: Option<String>,
}

/// Bounded unified-diff preview reconstructed from an applied edit's snapshot
/// (old bytes) and the current on-disk file (new bytes). Never carries full
/// file contents in one payload — the diff string is capped.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppliedDiffPreview {
    path: String,
    diff: String,
    truncated: bool,
    /// The file this change was applied to is gone from disk.
    ///
    /// A deleted file is not a broken preview. Reporting it as one gave the row
    /// a red git error and left Keep and Undo both offered, when neither can
    /// act: there is nothing to keep and nothing to revert to.
    missing: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplyDiffResult {
    path: String,
    applied: bool,
    snapshot_path: Option<String>,
    tree: WorkspaceTree,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AcceptAllDiffsResult {
    applied: Vec<ApplyDiffResult>,
    tree: WorkspaceTree,
}

/// Diff scope requested by the frontend. The frontend only ever names a
/// root-relative path; it never passes raw command text.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum GitDiffScope {
    File { path: String },
    Folder { path: String },
    All,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitDiffView {
    Uncommitted,
    Unstaged,
    Staged,
    Committed,
    Branch,
}

impl GitDiffView {
    fn name(self) -> &'static str {
        match self {
            Self::Uncommitted => "uncommitted",
            Self::Unstaged => "unstaged",
            Self::Staged => "staged",
            Self::Committed => "committed",
            Self::Branch => "branch",
        }
    }
}

pub const DEFAULT_GIT_DIFF_PAGE_BYTES: usize = 64 * 1024;
const MAX_GIT_DIFF_PAGE_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceGitDiffFile {
    pub path: String,
    pub old_path: Option<String>,
    pub new_path: Option<String>,
    pub status: String,
    pub added_lines: u64,
    pub removed_lines: u64,
    pub size_bytes: Option<u64>,
    pub diff_bytes: Option<u64>,
    pub identity: Option<crate::tool_evidence::EvidenceSourceIdentity>,
    pub summary: String,
    pub body_omitted: bool,
    pub content_available: bool,
    pub content_complete: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceGitDiff {
    pub(crate) scope_kind: String,
    pub(crate) view: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) commit_oid: Option<String>,
    pub(crate) head_oid: String,
    pub(crate) path: Option<String>,
    pub(crate) diff: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) file_index: Vec<WorkspaceGitDiffFile>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) total_bytes: Option<u64>,
    pub(crate) returned_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) next_cursor: Option<String>,
    pub(crate) complete: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceGitStatus {
    current_branch: String,
    detached: bool,
    has_changes: bool,
    staged_count: u32,
    unstaged_count: u32,
    untracked_count: u32,
    ahead: Option<i64>,
    behind: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    added_lines: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    removed_lines: Option<u64>,
    #[serde(skip)]
    head_oid: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceGitBranches {
    current: Option<String>,
    local: Vec<String>,
    remote: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceGitActionFile {
    path: String,
    staged: bool,
    unstaged: bool,
    added_lines: u64,
    removed_lines: u64,
    staged_added_lines: u64,
    staged_removed_lines: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceGitPushTargetView {
    remote: String,
    branch: String,
    url: String,
    tracking_branch: Option<String>,
    github_repository: Option<String>,
    default_branch: Option<String>,
    can_push: bool,
    can_push_after_commit: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceGitActionState {
    status: WorkspaceGitStatus,
    files: Vec<WorkspaceGitActionFile>,
    /// Accepted-session edits whose current whole-file Git diff cannot be
    /// proven to contain only this session family's mutations.
    review_required_files: Vec<WorkspaceGitActionFile>,
    excluded_count: u32,
    excluded_files: Vec<WorkspaceGitActionFile>,
    can_commit: bool,
    can_push: bool,
    can_push_after_commit: bool,
    push_targets: Vec<WorkspaceGitPushTargetView>,
    push_remote: Option<String>,
    push_target: Option<String>,
    tracking_branch: Option<String>,
    github_cli_available: bool,
    github_repository: Option<String>,
    pr_base_branch: Option<String>,
    pr_blocked_reason: Option<String>,
    blocked_reason: Option<String>,
    commit_blocked_reason: Option<String>,
    push_blocked_reason: Option<String>,
    revision: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceGitPrResult {
    url: String,
    repository: String,
    base_branch: String,
    head_branch: String,
}

#[tauri::command(async)]
pub fn set_workspace_root(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    path: String,
    session_id: Option<String>,
) -> CommandResult<WorkspaceRootState> {
    let root = canonical_existing_dir(&path)?;
    if let Some(session_id) = session_id.as_deref().filter(|id| !id.trim().is_empty()) {
        // F1 (plan §2.2): a picker selection is an explicit backend root
        // command. A bound session either re-projects its already-
        // authoritative root or is refused with `workspace_already_bound`
        // before the picker cache moves, so routing never disagrees with the
        // durable assignment.
        crate::sessions::apply_session_root_command(&paths, session_id, Some(&root.to_string_lossy()))?;
    }
    // Recorded for diagnostics only. It is deliberately never read back as a
    // root: the file is written when a folder is picked and never cleared, so
    // reading it resurrected a folder into a picker showing "select root".
    write_workspace_config(&paths, &root)?;
    if let Some(session_id) = session_id.as_deref().filter(|id| !id.trim().is_empty()) {
        state
            .workspace_roots
            .lock()
            .unwrap()
            .insert(session_id.to_string(), Some(root.clone()));
    } else {
        *state.workspace_root.lock().unwrap() = Some(root.clone());
    }
    restore_applied_diffs(&paths, &state, &root, session_id.as_deref());
    Ok(WorkspaceRootState {
        root: Some(root.to_string_lossy().to_string()),
        persisted: true,
        dialog_available: false,
    })
}

/// Whether a changed path belongs to source the workspace surfaces can render,
/// i.e. whether it lies outside every `DEFAULT_TREE_SKIP` directory.
///
/// Matched on path *components* relative to the watched root, not on substrings:
/// a project legitimately named `.../target-audience/src` must not be silenced
/// because its name starts with a skip entry, and the root's own path may
/// contain a skip name (a workspace under `.../node_modules/pkg` is unusual but
/// is the user's choice) without muting the entire watch.
fn watched_path_is_visible(root: &Path, path: &Path) -> bool {
    let relative = path.strip_prefix(root).unwrap_or(path);
    // A newly created .git directory/file marks a workspace becoming a repo.
    // Wake once for that transition, but not for noisy .git internals.
    if relative.components().count() == 1
        && relative.file_name().is_some_and(|name| name.eq_ignore_ascii_case(".git"))
    {
        return true;
    }
    !relative.components().any(|component| {
        matches!(component, std::path::Component::Normal(name)
            if DEFAULT_TREE_SKIP.iter().any(|skip| name.eq_ignore_ascii_case(skip)))
    })
}

fn watch_sessions_for_changed_paths(
    subscriptions: &HashMap<PathBuf, HashMap<String, String>>,
    changed_paths: &[PathBuf],
) -> HashSet<String> {
    let mut sessions = HashSet::new();
    for (watched_root, root_sessions) in subscriptions {
        if changed_paths.iter().any(|path| {
            path.starts_with(watched_root) && watched_path_is_visible(watched_root, path)
        }) {
            sessions.extend(root_sessions.values().cloned());
        }
    }
    sessions
}

fn ensure_watcher(
    app: &AppHandle,
    state: &CodeModeState,
    root: &Path,
    session_id: &str,
    consumer_id: &str,
) -> CommandResult<()> {
    use notify_debouncer_mini::{
        new_debouncer,
        notify::RecursiveMode,
    };

    let session_id = session_id.trim();
    let consumer_id = consumer_id.trim();
    if session_id.is_empty() || consumer_id.is_empty() {
        return Err(CommandError::InvalidInput(
            "workspace watch requires sessionId and consumerId".to_string(),
        ));
    }
    let root = root.to_path_buf();

    if let Some(old_root) = state
        .watch_consumer_roots
        .lock()
        .unwrap()
        .get(consumer_id)
        .cloned()
        .filter(|old_root| old_root != &root)
    {
        release_watch_consumer(state, consumer_id)?;
        debug_assert_ne!(old_root, root);
    }

    let mut watcher_guard = state.watcher.lock().unwrap();
    if watcher_guard.is_none() {
        let app_for_watcher = app.clone();
        let subscriptions = Arc::clone(&state.watch_subscriptions);
        let debouncer = new_debouncer(
            std::time::Duration::from_millis(WATCH_DEBOUNCE_MS),
            move |events: notify_debouncer_mini::DebounceEventResult| {
                let Ok(events) = events else {
                    return;
                };
                let subscribers = subscriptions.lock().unwrap();
                let changed_paths = events
                    .iter()
                    .map(|event| event.path.clone())
                    .collect::<Vec<_>>();
                let sessions = watch_sessions_for_changed_paths(&subscribers, &changed_paths);
                drop(subscribers);
                let timestamp = Local::now().to_rfc3339();
                for session_id in sessions {
                    let _ = app_for_watcher.emit(
                        TREE_CHANGED_EVENT,
                        json!({
                            "timestamp": timestamp,
                            "sessionId": session_id,
                        }),
                    );
                }
            },
        )
        .map_err(|error| {
            CommandError::ToolFailed(format!("create workspace filesystem watcher: {error}"))
        })?;
        *watcher_guard = Some(debouncer);
    }

    {
        let mut watched_roots = state.watched_roots.lock().unwrap();
        if !watched_roots.contains(&root) {
            let watcher = watcher_guard.as_mut().ok_or_else(|| {
                CommandError::ToolFailed("workspace filesystem watcher unavailable".to_string())
            })?;
            watcher
                .watcher()
                .watch(&root, RecursiveMode::Recursive)
                .map_err(|error| {
                    CommandError::ToolFailed(format!(
                        "watch workspace {}: {error}",
                        root.display()
                    ))
                })?;
            watched_roots.insert(root.clone());
        }
    }
    // Keep the watcher lock through subscription publication. Acquire/release
    // use the same outer lock so a concurrent release cannot unwatch the root
    // in the gap between watch() succeeding and this consumer becoming visible.
    state
        .watch_subscriptions
        .lock()
        .unwrap()
        .entry(root.clone())
        .or_default()
        .insert(consumer_id.to_string(), session_id.to_string());
    state
        .watch_consumer_roots
        .lock()
        .unwrap()
        .insert(consumer_id.to_string(), root);
    drop(watcher_guard);
    Ok(())
}

fn release_watch_consumer(
    state: &CodeModeState,
    consumer_id: &str,
) -> CommandResult<()> {
    let consumer_id = consumer_id.trim();
    if consumer_id.is_empty() {
        return Ok(());
    }
    let Some(root) = state
        .watch_consumer_roots
        .lock()
        .unwrap()
        .get(consumer_id)
        .cloned()
    else {
        return Ok(());
    };

    // Serialize against acquire publishing a new consumer for this root.
    let mut watcher_guard = state.watcher.lock().unwrap();
    let last_consumer = state
        .watch_subscriptions
        .lock()
        .unwrap()
        .get(&root)
        .is_some_and(|consumers| consumers.len() == 1 && consumers.contains_key(consumer_id));

    if last_consumer && state.watched_roots.lock().unwrap().contains(&root) {
        let watcher = watcher_guard.as_mut().ok_or_else(|| {
            CommandError::ToolFailed("workspace filesystem watcher unavailable during release".to_string())
        })?;
        watcher.watcher().unwatch(&root).map_err(|error| {
            CommandError::ToolFailed(format!("unwatch workspace {}: {error}", root.display()))
        })?;
        state.watched_roots.lock().unwrap().remove(&root);
    }

    {
        let mut subscriptions = state.watch_subscriptions.lock().unwrap();
        if let Some(consumers) = subscriptions.get_mut(&root) {
            consumers.remove(consumer_id);
            if consumers.is_empty() {
                subscriptions.remove(&root);
            }
        }
    }
    state
        .watch_consumer_roots
        .lock()
        .unwrap()
        .remove(consumer_id);
    drop(watcher_guard);
    Ok(())
}

#[tauri::command]
pub fn release_workspace_watch(
    state: State<'_, CodeModeState>,
    session_id: String,
    consumer_id: Option<String>,
) -> CommandResult<()> {
    let session_id = session_id.trim();
    if session_id.is_empty() {
        return Ok(());
    }

    if let Some(consumer_id) = consumer_id.as_deref().map(str::trim).filter(|id| !id.is_empty()) {
        let belongs_to_session = state
            .watch_subscriptions
            .lock()
            .unwrap()
            .values()
            .any(|consumers| consumers.get(consumer_id).is_some_and(|owner| owner == session_id));
        if belongs_to_session {
            release_watch_consumer(&state, consumer_id)?;
        }
        return Ok(());
    }

    // Session teardown removes every renderer consumer for that session.
    let consumers = state
        .watch_subscriptions
        .lock()
        .unwrap()
        .values()
        .flat_map(|root_consumers| {
            root_consumers
                .iter()
                .filter_map(|(consumer_id, owner)| (owner == session_id).then_some(consumer_id.clone()))
        })
        .collect::<HashSet<_>>();
    for consumer_id in consumers {
        release_watch_consumer(&state, &consumer_id)?;
    }
    Ok(())
}

#[tauri::command(async)]
pub fn get_workspace_root(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    session_id: Option<String>,
) -> CommandResult<WorkspaceRootState> {
    // Display truth, not operating truth: a picker showing "select root" has to
    // be able to report nothing. Answering with the operating fallback here is
    // what would put the source root in the picker as though the user had
    // chosen it.
    let root = picker_root_for_session(paths.inner(), &state, session_id.as_deref());
    Ok(WorkspaceRootState {
        root: root.map(|path| path.to_string_lossy().to_string()),
        persisted: true,
        dialog_available: false,
    })
}

/// A durable session's selected root is presentation state; its assigned
/// execution root is independently resolved by read_only_root. During custody
/// the effective root is intentionally shown by the workspace viewer.
fn picker_root_for_session(paths: &CodeDwellerPaths, state: &CodeModeState, session_id: Option<&str>) -> Option<PathBuf> {
    if let Some(session) = session_id.and_then(|id|
        crate::sessions::read_session_workspace_state(paths, id).ok().flatten()) {
        if session.active_takeover_run_id.is_none() {
            if session.workspace_selection == Some(crate::sessions::WorkspaceSelection::JustChatting) {
                return None;
            }
            return session.workspace_root.as_deref().and_then(crate::sessions::canonical_session_root);
        }
    }
    chosen_root_for_session(paths, state, session_id)
}

/// Host-controlled workspace override for one session (takeover custody).
///
/// When a parent chat takes over a run's isolated workspace, routing must be
/// unambiguous regardless of what the picker showed before: the host stamps
/// the override here and removes/restores it when custody returns. The model
/// never chooses this path; the host does.
pub(crate) fn set_session_root_override(
    state: &CodeModeState,
    session_id: &str,
    root: Option<PathBuf>,
) {
    state
        .workspace_roots
        .lock()
        .unwrap()
        .insert(session_id.to_string(), root);
}

/// Point the picker at a folder without going through the Tauri command layer.
/// Test seam for the boot context, which renders "the user has selected a
/// project root" from this and must not render it from anything else.
#[cfg(test)]
pub(crate) fn set_chosen_root_for_test(state: &CodeModeState, root: Option<PathBuf>) {
    *state.workspace_root.lock().unwrap() = root;
}

/// Return the picker to "select root" — a new session starts here.
///
/// The backend copy has to be cleared too. Clearing only the frontend store
/// left this holding the previous folder, so the picker read empty while every
/// backend consumer still answered with the old project.
#[tauri::command]
pub fn clear_workspace_root(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    session_id: Option<String>,
) -> CommandResult<WorkspaceRootState> {
    if let Some(session_id) = session_id.as_deref().filter(|id| !id.trim().is_empty()) {
        // F1 (plan §2.2): clearing a bound session's root is refused with
        // `workspace_already_bound` (a refusal leaves the assignment and the
        // picker cache untouched); an unbound session's picker reset stays
        // ordinary pre-bind routing.
        crate::sessions::apply_session_root_command(&paths, session_id, None)?;
        state.workspace_roots.lock().unwrap().insert(session_id.to_string(), None);
    } else {
        *state.workspace_root.lock().unwrap() = None;
    }
    // A session-scoped picker change must not erase another session's durable
    // Code Mode history. The unscoped command is retained for legacy callers
    // and is the only path allowed to clear the process-wide compatibility
    // projection.
    state
        .applied_diffs
        .lock()
        .unwrap()
        .remove(&applied_diff_state_key(session_id.as_deref()));
    Ok(WorkspaceRootState {
        root: None,
        persisted: true,
        dialog_available: false,
    })
}

/// Explicitly choose the historical no-project behavior. The picker stays
/// visually distinct from "select project", while the first Main turn binds
/// this session to Code Dweller's `the_cave` artifact workspace so relative
/// writes and shell commands cannot spill into the app/source root.
#[tauri::command]
pub fn select_just_chatting(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    session_id: String,
) -> CommandResult<WorkspaceRootState> {
    crate::sessions::select_session_just_chatting(&paths, &session_id)?;
    state
        .workspace_roots
        .lock()
        .unwrap()
        .insert(session_id.clone(), None);
    state
        .applied_diffs
        .lock()
        .unwrap()
        .remove(&applied_diff_state_key(Some(&session_id)));
    Ok(WorkspaceRootState {
        root: None,
        persisted: true,
        dialog_available: false,
    })
}

#[tauri::command(async)]
pub fn workspace_tree(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    session_id: Option<String>,
) -> CommandResult<WorkspaceTree> {
    let root = read_only_root(&paths, &state, session_id.as_deref())?;
    build_tree(&root, &state.pending_diffs.lock().unwrap())
}

#[tauri::command(async)]
pub fn acquire_workspace_watch(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    session_id: String,
    consumer_id: String,
) -> CommandResult<()> {
    let session_id = session_id.trim();
    let consumer_id = consumer_id.trim();
    if session_id.is_empty() || consumer_id.is_empty() {
        return Err(CommandError::InvalidInput(
            "workspace watch requires sessionId and consumerId".to_string(),
        ));
    }
    let root = read_only_root(&paths, &state, Some(session_id))?;
    ensure_watcher(&app, &state, &root, session_id, consumer_id)
}

#[tauri::command(async)]
pub fn workspace_directory(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    path: Option<String>,
    session_id: Option<String>,
) -> CommandResult<WorkspaceDirectoryListing> {
    let root = read_only_root(&paths, &state, session_id.as_deref())?;
    let relative = path.unwrap_or_default();
    build_directory_listing(&root, &relative)
}

#[tauri::command(async)]
pub fn workspace_file_search(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    query: String,
    session_id: Option<String>,
) -> CommandResult<WorkspaceFileSearchResult> {
    let root = read_only_root(&paths, &state, session_id.as_deref())?;
    search_workspace_files(&root, &query, &state.pending_diffs.lock().unwrap())
}

/// Absolute, workspace-contained path for a root-relative path. Used by the
/// frontend "Copy path" tree action.
#[tauri::command]
pub fn workspace_absolute_path(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    path: String,
    session_id: Option<String>,
) -> CommandResult<String> {
    let root = read_only_root(&paths, &state, session_id.as_deref())?;
    let target = path_inside_root(&root, &path)?;
    Ok(target.to_string_lossy().to_string())
}

/// Opens the platform file manager with `path` selected. Validates the
/// target resolves inside the workspace root before shelling out.
#[tauri::command]
pub fn reveal_workspace_path(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    path: String,
    session_id: Option<String>,
) -> CommandResult<()> {
    let root = read_only_root(&paths, &state, session_id.as_deref())?;
    let target = path_inside_root(&root, &path)?;
    #[cfg(target_os = "windows")]
    {
        Command::new("explorer")
            .arg("/select,")
            .arg(&target)
            .spawn()
            .map_err(|error| CommandError::ToolFailed(format!("reveal in explorer: {error}")))?;
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg("-R")
            .arg(&target)
            .spawn()
            .map_err(|error| CommandError::ToolFailed(format!("reveal in finder: {error}")))?;
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let dir = target.parent().unwrap_or(&target);
        Command::new("xdg-open").arg(dir).spawn().map_err(|error| {
            CommandError::ToolFailed(format!("reveal in file manager: {error}"))
        })?;
    }
    Ok(())
}

/// Open an existing workspace file in the OS default app. Unlike merely
/// revealing a path in Explorer, this follows the final file itself, so the
/// canonical target must remain inside the owning session's effective root.
fn authorized_external_workspace_file(root: &Path, path: &str) -> CommandResult<PathBuf> {
    let target = path_inside_root(root, path)?
        .canonicalize()
        .map_err(|error| CommandError::ToolFailed(format!("resolve workspace file: {error}")))?;
    let canonical_root = root.canonicalize()
        .map_err(|error| CommandError::ToolFailed(format!("resolve workspace root: {error}")))?;
    if !crate::path_safety::is_within(
        &crate::path_safety::normalize(&target.to_string_lossy()),
        &crate::path_safety::normalize(&canonical_root.to_string_lossy()),
    ) || !target.is_file() {
        return Err(CommandError::ToolFailed(
            "default app may only open a real file inside this session's authorized workspace".to_string(),
        ));
    }
    Ok(target)
}

#[tauri::command(async)]
pub fn open_workspace_file_default(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    path: String,
    session_id: Option<String>,
) -> CommandResult<()> {
    let root = read_only_root(&paths, &state, session_id.as_deref())?;
    let target = authorized_external_workspace_file(&root, &path)?;
    tauri_plugin_opener::open_path(target.to_string_lossy().as_ref(), None::<&str>)
        .map_err(|error| CommandError::ToolFailed(format!("open workspace file in default app: {error}")))
}

#[tauri::command]
pub fn get_edit_policy(
    state: State<'_, CodeModeState>,
    session_id: Option<String>,
) -> CommandResult<EditPolicy> {
    Ok(current_edit_policy_for_session(&state, session_id.as_deref()))
}

#[tauri::command]
pub fn set_edit_policy(
    state: State<'_, CodeModeState>,
    policy: EditPolicy,
    session_id: Option<String>,
) -> CommandResult<EditPolicy> {
    if let Some(session_id) = session_id.as_deref().filter(|id| !id.trim().is_empty()) {
        state.edit_policies.lock().unwrap().insert(session_id.to_string(), policy);
    } else {
        *state.edit_policy.lock().unwrap() = policy;
    }
    Ok(policy)
}

#[tauri::command(async)]
pub fn pending_diffs(
    _paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    _session_id: Option<String>,
) -> CommandResult<Vec<PendingDiff>> {
    Ok(state
        .pending_diffs
        .lock()
        .unwrap()
        .values()
        .cloned()
        .collect())
}

#[tauri::command(async)]
pub fn applied_diffs(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    session_id: Option<String>,
) -> CommandResult<Vec<AppliedDiff>> {
    let root = read_only_root(&paths, &state, session_id.as_deref())?;
    restore_applied_diffs(&paths, &state, &root, session_id.as_deref());
    let records = applied_diff_records_for_session(&state, session_id.as_deref());
    Ok(aggregate_applied_diffs(&root, &records))
}

/// Retire an applied-diff record without touching the workspace file.
///
/// "Keep" / "Dismiss" in Live Diff mean the user has acknowledged the
/// already-applied result. That decision is durable bookkeeping, not temporary
/// renderer state: remove every historical apply record for the path from the
/// workspace-scoped ledger, then clean up snapshots no longer referenced by
/// any workspace.
#[tauri::command]
pub fn acknowledge_applied_diff(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    path: String,
    session_id: Option<String>,
) -> CommandResult<Vec<AppliedDiff>> {
    let root = read_only_root(&paths, &state, session_id.as_deref())?;
    acknowledge_applied_diff_inner(&paths, &state, &root, &path, session_id.as_deref())
}

fn acknowledge_applied_diff_inner(
    paths: &CodeDwellerPaths,
    state: &CodeModeState,
    root: &Path,
    path: &str,
    session_id: Option<&str>,
) -> CommandResult<Vec<AppliedDiff>> {
    path_inside_root(&root, &path)?;
    restore_applied_diffs(paths, state, root, session_id);

    let key = applied_diff_state_key(session_id);
    let mut by_session = state.applied_diffs.lock().unwrap();
    let records = by_session.entry(key).or_default();
    if !records.iter().any(|record| record.path == path) {
        return Ok(aggregate_applied_diffs(root, &records));
    }
    let remaining = records
        .iter()
        .filter(|record| record.path != path)
        .cloned()
        .collect::<Vec<_>>();
    persist_applied_diff_ledger(paths, root, session_id, &remaining)?;
    *records = remaining;
    let visible = aggregate_applied_diffs(root, &records);
    drop(by_session);
    purge_orphaned_snapshots(paths);
    Ok(visible)
}

/// Collapse per-apply records into one entry per file. Line counts are the
/// real session delta — earliest snapshot vs the file's current bytes — not a
/// sum of every intermediate rewrite (which read as +13000/-12000 noise when a
/// task agent repeatedly rewrote the same file).
fn aggregate_applied_diffs(root: &Path, records: &[AppliedDiff]) -> Vec<AppliedDiff> {
    let mut order: Vec<String> = Vec::new();
    let mut first_by_path: HashMap<String, &AppliedDiff> = HashMap::new();
    let mut last_by_path: HashMap<String, &AppliedDiff> = HashMap::new();
    for record in records {
        if !first_by_path.contains_key(&record.path) {
            order.push(record.path.clone());
            first_by_path.insert(record.path.clone(), record);
        }
        last_by_path.insert(record.path.clone(), record);
    }
    order
        .into_iter()
        .filter_map(|path| {
            let first = first_by_path.get(&path)?;
            let last = last_by_path.get(&path)?;
            let original = fs::read(&first.snapshot_path).unwrap_or_default();
            let current = path_inside_root(root, &path)
                .ok()
                .and_then(|target| fs::read(target).ok())
                .unwrap_or_default();
            let (added, removed) = diff_counts(
                &String::from_utf8_lossy(&original),
                &String::from_utf8_lossy(&current),
            );
            Some(AppliedDiff {
                path: path.clone(),
                snapshot_path: first.snapshot_path.clone(),
                added,
                removed,
                turn_id: last.turn_id.clone(),
                evidence_id: last.evidence_id.clone(),
                request_id: last.request_id.clone(),
                session_id: last.session_id.clone(),
                applied_at: last.applied_at.clone(),
                existed: first.existed,
                before_hash: first.before_hash.clone(),
                after_hash: content_hash(&current),
            })
        })
        .collect()
}

#[tauri::command(async)]
pub fn read_workspace_file(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    path: String,
    session_id: Option<String>,
) -> CommandResult<WorkspaceFileContent> {
    let root = read_only_root(&paths, &state, session_id.as_deref())?;
    let target = path_inside_root(&root, &path)?;
    let relative = normalize_relative(&root, &target);
    let metadata = fs::metadata(&target).map_err(|error| {
        CommandError::ToolFailed(format!("read workspace file metadata: {error}"))
    })?;
    if metadata.is_dir() {
        return Err(CommandError::ToolFailed(format!(
            "workspace path is a directory: {relative}"
        )));
    }
    if metadata.len() > MAX_WORKSPACE_PREVIEW_BYTES {
        return Ok(WorkspaceFileContent {
            path: relative,
            content: String::new(),
            read_only: true,
            too_large: true,
            size_bytes: metadata.len(),
            limit_bytes: MAX_WORKSPACE_PREVIEW_BYTES,
            message: Some("File too large for full Code preview. Showing only content the agent actually reads.".to_string()),
        });
    }
    let content = fs::read_to_string(&target)
        .map_err(|error| CommandError::ToolFailed(format!("read workspace file: {error}")))?;
    Ok(WorkspaceFileContent {
        path: relative,
        content,
        read_only: true,
        too_large: false,
        size_bytes: metadata.len(),
        limit_bytes: MAX_WORKSPACE_PREVIEW_BYTES,
        message: None,
    })
}

/// Preview a produced artifact scoped to the session that owns its card.
/// A persisted session project may live outside the app's own output folders.
#[tauri::command(async)]
pub fn read_output_artifact(
    paths: State<'_, CodeDwellerPaths>,
    path: String,
    session_id: Option<String>,
) -> CommandResult<WorkspaceFileContent> {
    let target = artifact_within_output_roots(&paths, &path, session_id.as_deref())?;
    let metadata = fs::metadata(&target)
        .map_err(|error| CommandError::ToolFailed(format!("read artifact metadata: {error}")))?;
    let label = target.to_string_lossy().replace('\\', "/");
    if metadata.len() > MAX_WORKSPACE_PREVIEW_BYTES {
        return Ok(WorkspaceFileContent {
            path: label,
            content: String::new(),
            read_only: true,
            too_large: true,
            size_bytes: metadata.len(),
            limit_bytes: MAX_WORKSPACE_PREVIEW_BYTES,
            message: Some(
                "File too large for full preview. Use \u{201c}Reveal\u{201d} to open it."
                    .to_string(),
            ),
        });
    }
    let content = fs::read_to_string(&target)
        .map_err(|error| CommandError::ToolFailed(format!("read artifact: {error}")))?;
    Ok(WorkspaceFileContent {
        path: label,
        content,
        read_only: true,
        too_large: false,
        size_bytes: metadata.len(),
        limit_bytes: MAX_WORKSPACE_PREVIEW_BYTES,
        message: None,
    })
}

/// Require durable session ownership before previewing a file. The frontend's
/// workspace root and the transient code-mode picker are never authorization.
fn artifact_within_output_roots(
    paths: &CodeDwellerPaths,
    path: &str,
    session_id: Option<&str>,
) -> CommandResult<PathBuf> {
    let session_id = session_id.filter(|id| !id.trim().is_empty()).ok_or_else(|| {
        CommandError::ToolFailed("artifact preview requires an owning sessionId".to_string())
    })?;
    let session = crate::sessions::read_session_workspace_state(paths, session_id)?
        .ok_or_else(|| CommandError::ToolFailed("artifact preview session does not exist".to_string()))?;
    let candidate = PathBuf::from(path);
    if !candidate.is_absolute() {
        return Err(CommandError::ToolFailed(
            "artifact path must be absolute".to_string(),
        ));
    }
    // Canonicalize both sides: an artifact symlink or junction pointing beyond
    // an authorized root must fail the final containment test.
    let canonical = candidate
        .canonicalize()
        .map_err(|error| CommandError::ToolFailed(format!("resolve artifact: {error}")))?;
    let normalized_target = crate::path_safety::normalize(&canonical.to_string_lossy());
    let project_root = session
        .workspace_root
        .as_deref()
        .and_then(crate::sessions::canonical_session_root);
    for root in [Some(&paths.the_cave), Some(&paths.source_root), project_root.as_ref()]
        .into_iter()
        .flatten()
    {
        let Ok(canonical_root) = root.canonicalize() else {
            continue;
        };
        if crate::path_safety::is_within(
            &normalized_target,
            &crate::path_safety::normalize(&canonical_root.to_string_lossy()),
        ) {
            return Ok(canonical);
        }
    }
    Err(CommandError::ToolFailed(
        "artifact is outside this session's authorized project and app output roots".to_string(),
    ))
}

/// Read-only citation preview for a path in a folder explicitly granted as an
/// additional writable root to this Main session. This is not a general file
/// reader: it never searches by basename and cannot read a sibling session's
/// roots. Primary-workspace citations use read_workspace_file instead.
#[tauri::command(async)]
pub fn read_additional_citation_file(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
    path: String,
) -> CommandResult<WorkspaceFileContent> {
    // Reuse the durable Main-session gate; a worker/session string does not
    // confer another session's additional-root authority.
    crate::tracked_folders::list_for_main(&paths, &session_id)?;
    let roots = crate::path_authority::list_additional_roots(&session_id);
    let canonical_file = authorized_added_citation_target(&path, &roots)?;
    let metadata = fs::metadata(&canonical_file).map_err(|error| {
        CommandError::ToolFailed(format!("Citation file metadata: {error}"))
    })?;
    if !metadata.is_file() {
        return Err(CommandError::ToolFailed("Citation does not point to a file".to_string()));
    }
    if metadata.len() > MAX_WORKSPACE_PREVIEW_BYTES {
        return Ok(WorkspaceFileContent {
            path,
            content: String::new(),
            read_only: true,
            too_large: true,
            size_bytes: metadata.len(),
            limit_bytes: MAX_WORKSPACE_PREVIEW_BYTES,
            message: Some("File too large for the citation viewer".to_string()),
        });
    }
    let content = fs::read_to_string(&canonical_file).map_err(|error| {
        CommandError::ToolFailed(format!("Read cited file: {error}"))
    })?;
    Ok(WorkspaceFileContent {
        path,
        content,
        read_only: true,
        too_large: false,
        size_bytes: metadata.len(),
        limit_bytes: MAX_WORKSPACE_PREVIEW_BYTES,
        message: None,
    })
}

/// Host-only navigation for the human. Session identity determines relative
/// path resolution and panel ownership, never the user's filesystem authority.
/// These commands are not agent tools and do not issue or extend grants.
fn citation_ui_allowed(label: &str) -> bool {
    label == "main" || ["panel-files-", "panel-artifacts-", "panel-agent-runs-", "panel-live-diff-", "panel-project-root-"]
        .iter().any(|prefix| label.starts_with(prefix))
}

fn require_citation_ui(webview: &tauri::Webview) -> CommandResult<()> {
    if !citation_ui_allowed(webview.label()) {
        return Err(CommandError::PermissionFailed("Local citation navigation is restricted to Code Dweller UI webviews".into()));
    }
    Ok(())
}

#[tauri::command(async)]
pub fn read_user_citation_file(
    webview: tauri::Webview,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    source_session_id: String,
    path: String,
) -> CommandResult<WorkspaceFileContent> {
    require_citation_ui(&webview)?;
    let file = user_citation_target(&paths, &state, &source_session_id, &path)?;
    read_user_citation_preview(&file)
}

/// Only an explicit click calls this command. Directories open in the platform
/// file manager; files return a read-only preview and are never executed.
#[tauri::command(async)]
pub fn open_user_citation(
    webview: tauri::Webview,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    source_session_id: String,
    path: String,
) -> CommandResult<Option<WorkspaceFileContent>> {
    require_citation_ui(&webview)?;
    let target = user_citation_target(&paths, &state, &source_session_id, &path)?;
    open_user_citation_target(&target, open_user_citation_directory)
}

fn open_user_citation_target(
    target: &Path,
    open_directory: impl FnOnce(&Path) -> CommandResult<()>,
) -> CommandResult<Option<WorkspaceFileContent>> {
    if target.is_dir() {
        open_directory(target)?;
        return Ok(None);
    }
    read_user_citation_preview(target).map(Some)
}

/// Metadata-only resolution for explicit copy/reveal/default-app menu actions.
#[tauri::command(async)]
pub fn resolve_user_citation_path(
    webview: tauri::Webview,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    source_session_id: String,
    path: String,
) -> CommandResult<String> {
    require_citation_ui(&webview)?;
    let target = user_citation_target(&paths, &state, &source_session_id, &path)?;
    Ok(strip_extended_prefix(&target).to_string_lossy().to_string())
}

fn read_user_citation_preview(file: &Path) -> CommandResult<WorkspaceFileContent> {
    let path = strip_extended_prefix(file).to_string_lossy().replace('\\', "/");
    let metadata = fs::metadata(&file).map_err(|error| {
        CommandError::ToolFailed(format!("Read cited file metadata: {error}"))
    })?;
    if !metadata.is_file() {
        return Err(CommandError::ToolFailed("Citation does not point to a file".into()));
    }
    if metadata.len() > MAX_WORKSPACE_PREVIEW_BYTES {
        return Ok(WorkspaceFileContent {
            path, content: String::new(), read_only: true, too_large: true,
            size_bytes: metadata.len(), limit_bytes: MAX_WORKSPACE_PREVIEW_BYTES,
            message: Some("File too large for the read-only citation viewer".into()),
        });
    }
    let mut content = String::new();
    fs::File::open(file).and_then(|f| f.take(MAX_WORKSPACE_PREVIEW_BYTES + 1).read_to_string(&mut content))
        .map_err(|error| CommandError::ToolFailed(format!("Read cited file: {error}")))?;
    if content.len() as u64 > MAX_WORKSPACE_PREVIEW_BYTES {
        return Ok(WorkspaceFileContent {
            path, content: String::new(), read_only: true, too_large: true,
            size_bytes: content.len() as u64, limit_bytes: MAX_WORKSPACE_PREVIEW_BYTES,
            message: Some("File too large for the read-only citation viewer".into()),
        });
    }
    Ok(WorkspaceFileContent {
        path, content, read_only: true, too_large: false,
        size_bytes: metadata.len(), limit_bytes: MAX_WORKSPACE_PREVIEW_BYTES,
        message: None,
    })
}

/// Explicit human menu actions share the navigation resolver; agent tools
/// continue using their independent workspace and containment checks.
#[tauri::command(async)]
pub fn act_on_user_citation_file(
    webview: tauri::Webview,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    source_session_id: String,
    path: String,
    action: String,
) -> CommandResult<()> {
    require_citation_ui(&webview)?;
    let file = user_citation_target(&paths, &state, &source_session_id, &path)?;
    if !matches!(action.as_str(), "reveal" | "open-default") {
        return Err(CommandError::ToolFailed("Unsupported user citation action".into()));
    }
    if file.is_dir() { return open_user_citation_directory(&file); }
    let file = strip_extended_prefix(&file);
    match action.as_str() {
        "reveal" => {
            #[cfg(target_os = "windows")]
            Command::new("explorer").arg("/select,").arg(&file).spawn()
                .map_err(|error| CommandError::ToolFailed(format!("reveal cited file in Explorer: {error}")))?;
            #[cfg(target_os = "macos")]
            Command::new("open").arg("-R").arg(&file).spawn()
                .map_err(|error| CommandError::ToolFailed(format!("reveal cited file in Finder: {error}")))?;
            #[cfg(all(unix, not(target_os = "macos")))]
            Command::new("xdg-open").arg(file.parent().unwrap_or_else(|| Path::new("/"))).spawn()
                .map_err(|error| CommandError::ToolFailed(format!("reveal cited file: {error}")))?;
        }
        "open-default" => tauri_plugin_opener::open_path(file.to_string_lossy().as_ref(), None::<&str>)
            .map_err(|error| CommandError::ToolFailed(format!("open cited file in default app: {error}")))?,
        _ => return Err(CommandError::ToolFailed("Unsupported user citation action".into())),
    }
    Ok(())
}

fn open_user_citation_directory(path: &Path) -> CommandResult<()> {
    let path = strip_extended_prefix(path);
    #[cfg(target_os = "windows")]
    let result = Command::new("explorer.exe").arg(&path).spawn();
    #[cfg(target_os = "macos")]
    let result = Command::new("open").arg(&path).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let result = Command::new("xdg-open").arg(&path).spawn();
    result.map_err(|error| CommandError::ToolFailed(format!("Open cited directory: {error}")))?;
    Ok(())
}

fn validate_local_citation_path(path: &Path) -> CommandResult<()> {
    if !path.is_absolute() {
        return Err(CommandError::ToolFailed("Citation does not resolve to an absolute local path".into()));
    }
    #[cfg(windows)]
    if !matches!(path.components().next(), Some(std::path::Component::Prefix(prefix))
        if matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_))) {
        return Err(CommandError::ToolFailed("Citation requires a local filesystem path, not a device or network namespace".into()));
    }
    Ok(())
}

fn user_citation_target(
    paths: &CodeDwellerPaths,
    state: &CodeModeState,
    source_session_id: &str,
    raw_path: &str,
) -> CommandResult<PathBuf> {
    // Validate that the originating transcript exists. This is not a grant
    // lookup, and the workspace is used only to interpret relative references.
    crate::sessions::read_session_file(&crate::sessions::session_path(paths, source_session_id)?)?;
    #[cfg(windows)]
    let requested = PathBuf::from(raw_path.replace('/', "\\"));
    #[cfg(not(windows))]
    let requested = PathBuf::from(raw_path);
    let requested = if requested.is_absolute() {
        requested
    } else {
        if requested.as_os_str().is_empty() || requested.has_root()
            || matches!(requested.components().next(), Some(std::path::Component::Prefix(_))) {
            return Err(CommandError::ToolFailed("Citation requires an unambiguous local path".into()));
        }
        read_only_root(paths, state, Some(source_session_id))?.join(requested)
    };
    validate_local_citation_path(&requested)?;
    let canonical_file = requested.canonicalize()
        .map_err(|error| CommandError::ToolFailed(format!("Cited path is unavailable: {error}")))?;
    validate_local_citation_path(&canonical_file)?;
    let metadata = fs::metadata(&canonical_file)
        .map_err(|error| CommandError::ToolFailed(format!("Read cited path metadata: {error}")))?;
    if !metadata.is_file() && !metadata.is_dir() {
        return Err(CommandError::ToolFailed("Citation does not point to a regular file or directory".into()));
    }
    Ok(canonical_file)
}

/// OS actions on an explicit absolute citation must pass the same owning Main
/// session and canonical added-folder checks as read_additional_citation_file.
/// A short filename or an arbitrary absolute path cannot authorize an action.
#[tauri::command]
pub fn act_on_additional_citation_file(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
    path: String,
    action: String,
) -> CommandResult<()> {
    crate::tracked_folders::list_for_main(&paths, &session_id)?;
    let roots = crate::path_authority::list_additional_roots(&session_id);
    let file = authorized_added_citation_target(&path, &roots)?;
    if !file.is_file() {
        return Err(CommandError::ToolFailed("Citation does not point to a file".into()));
    }
    match action.as_str() {
        "reveal" => {
            #[cfg(target_os = "windows")]
            Command::new("explorer").arg("/select,").arg(&file).spawn()
                .map_err(|error| CommandError::ToolFailed(format!("reveal cited file in Explorer: {error}")))?;
            #[cfg(target_os = "macos")]
            Command::new("open").arg("-R").arg(&file).spawn()
                .map_err(|error| CommandError::ToolFailed(format!("reveal cited file in Finder: {error}")))?;
            #[cfg(all(unix, not(target_os = "macos")))]
            Command::new("xdg-open").arg(file.parent().unwrap_or_else(|| std::path::Path::new("/"))).spawn()
                .map_err(|error| CommandError::ToolFailed(format!("reveal cited file: {error}")))?;
        }
        "open-default" => tauri_plugin_opener::open_path(file.to_string_lossy().as_ref(), None::<&str>)
            .map_err(|error| CommandError::ToolFailed(format!("open cited file in default app: {error}")))?,
        _ => return Err(CommandError::ToolFailed("Unsupported citation file action".into())),
    }
    Ok(())
}

fn authorized_added_citation_target(
    path: &str,
    roots: &[crate::path_authority::AdditionalWritableRoot],
) -> CommandResult<PathBuf> {
    let requested = PathBuf::from(path);
    if !requested.is_absolute() {
        return Err(CommandError::ToolFailed("Citation needs an absolute path in an added folder".to_string()));
    }
    let requested_identity = crate::path_safety::resolve_for_containment(&requested);
    let mut authorized = roots.iter().filter(|root| {
        crate::path_safety::is_within(&requested_identity, &crate::path_safety::normalize(&root.path))
    }).collect::<Vec<_>>();
    authorized.sort_by(|a, b| b.path.len().cmp(&a.path.len()));
    if authorized.is_empty() ||
        (authorized.len() > 1 && authorized[0].path.len() == authorized[1].path.len()) {
        return Err(CommandError::ToolFailed("Citation does not identify a unique authorized added folder".to_string()));
    }
    let root = PathBuf::from(&authorized[0].path);
    let canonical_root = root.canonicalize().map_err(|error| {
        CommandError::ToolFailed(format!("Citation folder is unavailable: {error}"))
    })?;
    if crate::path_safety::normalize(&canonical_root.to_string_lossy())
        != crate::path_safety::normalize(&authorized[0].path) {
        return Err(CommandError::ToolFailed("Citation folder identity changed since approval".to_string()));
    }
    let canonical_file = requested.canonicalize().map_err(|error| {
        CommandError::ToolFailed(format!("Citation file is unavailable: {error}"))
    })?;
    if !crate::path_safety::is_within(
        &crate::path_safety::normalize(&canonical_file.to_string_lossy()),
        &crate::path_safety::normalize(&canonical_root.to_string_lossy()),
    ) {
        return Err(CommandError::ToolFailed("Citation points outside its authorized folder".to_string()));
    }
    Ok(canonical_file)
}

#[tauri::command]
pub fn register_pending_diff(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    input: RegisterPendingDiffInput,
    session_id: Option<String>,
) -> CommandResult<PendingDiff> {
    let root = require_root(&paths, &state, session_id.as_deref())?;
    let target = path_inside_root(&root, &input.path)?;
    // Manual (frontend-driven) registration carries no assistant turn context.
    register_pending_diff_for_target(
        &app,
        &paths,
        &state,
        &root,
        &target,
        input.new_content,
        None,
    )
}

pub(crate) fn register_pending_diff_for_target(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &CodeModeState,
    root: &Path,
    target: &Path,
    new_content: String,
    turn_id: Option<String>,
) -> CommandResult<PendingDiff> {
    register_pending_diff_for_target_with_evidence(
        app,
        paths,
        state,
        root,
        target,
        new_content,
        None,
        turn_id,
        "code_mode_staging",
    )
}

pub(crate) fn register_pending_diff_for_target_with_evidence(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &CodeModeState,
    root: &Path,
    target: &Path,
    new_content: String,
    evidence_context: Option<&crate::turn_edits::TurnEditContext>,
    legacy_turn_id: Option<String>,
    tool_name: &str,
) -> CommandResult<PendingDiff> {
    let old_bytes = match fs::read(&target) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => {
            return Err(CommandError::ToolFailed(format!(
                "read staged edit base: {error}"
            )))
        }
    };
    register_pending_diff_from_exact_base_with_evidence(
        app,
        paths,
        state,
        root,
        target,
        old_bytes,
        new_content,
        evidence_context,
        legacy_turn_id,
        tool_name,
    )
}

/// Stage a diff from bytes that were already validated by a higher-level
/// mutation planner (for example an atomic multi-file `apply_patch`). The
/// evidence preparation revalidates those exact bytes against the live target,
/// so a stale batch cannot silently stage content derived from an older base.
pub(crate) fn register_pending_diff_from_exact_base_with_evidence(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &CodeModeState,
    root: &Path,
    target: &Path,
    old_bytes: Vec<u8>,
    new_content: String,
    evidence_context: Option<&crate::turn_edits::TurnEditContext>,
    legacy_turn_id: Option<String>,
    tool_name: &str,
) -> CommandResult<PendingDiff> {
    let old_content = String::from_utf8_lossy(&old_bytes).to_string();
    let (added, removed) = diff_counts(&old_content, &new_content);
    let relative = normalize_relative(root, target);
    let prepared_evidence = evidence_context
        .map(|context| {
            crate::turn_edits::prepare_operation(
                paths,
                context,
                root,
                &relative,
                &old_bytes,
                new_content.as_bytes(),
                target.exists(),
                true,
                tool_name,
                added,
                removed,
            )
            .map_err(CommandError::ToolFailed)
        })
        .transpose()?;
    let previous = state.pending_diffs.lock().unwrap().remove(&relative);
    if let Some(previous_pending) = previous.as_ref() {
        if let Some(previous_evidence) = previous_pending.evidence.as_ref() {
            if let Err(error) = crate::turn_edits::abort_operation(
                paths,
                previous_evidence,
                "superseded staged diff",
            ) {
                state
                    .pending_diffs
                    .lock()
                    .unwrap()
                    .insert(relative.clone(), previous_pending.clone());
                return Err(CommandError::ToolFailed(error));
            }
        }
    }
    let canonical_turn_id = evidence_context
        .map(|context| context.assistant_message_id.clone())
        .or_else(|| legacy_turn_id.clone());
    let diff = PendingDiff {
        path: relative.clone(),
        old_content,
        new_content,
        added,
        removed,
        registered_at: Local::now().to_rfc3339(),
        turn_id: canonical_turn_id.clone(),
        evidence: prepared_evidence.clone(),
    };
    state
        .pending_diffs
        .lock()
        .unwrap()
        .insert(relative.clone(), diff.clone());
    emit_code_mode_event_with_provenance(
        &app,
        &paths,
        "codeModePendingDiff",
        json!({
            "path": relative.clone(),
            "added": added,
            "removed": removed,
            "turnId": canonical_turn_id.clone(),
            "hostMessageId": canonical_turn_id.clone(),
            "evidenceId": prepared_evidence.as_ref().map(|prepared| prepared.evidence_id.clone()),
            "coverage": prepared_evidence.as_ref().map(|_| "tracked"),
            "sessionId": evidence_context.map(|context| context.session_id.clone()),
            "requestId": evidence_context.and_then(|context| context.request_id.clone()),
        }),
        evidence_context.map(|context| context.session_id.as_str()),
        evidence_context.and_then(|context| context.request_id.as_deref()),
        evidence_context.map(|context| context.assistant_message_id.as_str()),
        prepared_evidence.as_ref().map(|prepared| prepared.evidence_id.as_str()),
    )?;
    Ok(diff)
}

pub(crate) fn assemble_staged_chunk(
    state: &CodeModeState,
    path: &str,
    old_content: &str,
    mode: &str,
    chunk: &str,
) -> CommandResult<String> {
    let mut buffers = state.chunked_write_buffers.lock().unwrap();
    match mode {
        "start" => {
            buffers.insert(path.to_string(), chunk.to_string());
            Ok(chunk.to_string())
        }
        "append" | "finish" => {
            let buffer = buffers
                .entry(path.to_string())
                .or_insert_with(|| old_content.to_string());
            buffer.push_str(chunk);
            let assembled = buffer.clone();
            if mode == "finish" {
                buffers.remove(path);
            }
            Ok(assembled)
        }
        other => Err(CommandError::ToolFailed(format!(
            "write_file_chunked: unsupported mode {other}"
        ))),
    }
}

pub(crate) fn pending_diff_for_target(
    state: &CodeModeState,
    root: &Path,
    target: &Path,
) -> Option<PendingDiff> {
    let relative = normalize_relative(root, target);
    state.pending_diffs.lock().unwrap().get(&relative).cloned()
}

pub(crate) fn code_mode_mutation_lease(
    paths: &CodeDwellerPaths,
    session_id: Option<&str>,
    root: &Path,
) -> CommandResult<crate::worker_workspace::WorkspaceMutationLease> {
    if let Some(session_id) = session_id.filter(|id| !id.trim().is_empty()) {
        match crate::worker_workspace::workspace_mutation_domain_for_session_without_fallback(
            paths,
            session_id,
        )
        .map_err(CommandError::ToolFailed)?
        {
            Some(domain) => {
                return Ok(
                    crate::worker_workspace::acquire_workspace_mutation_lease_for_domain(&domain),
                );
            }
            None => {}
        }
    }
    Ok(crate::worker_workspace::acquire_workspace_mutation_lease_for_checkout(
        &root.to_string_lossy(),
    ))
}

pub(crate) struct CodeModeSourceMutationEpoch {
    assigned: Option<crate::workspace_assignment::WorkspaceSourceMutationEpoch>,
    root: Option<crate::workspace_assignment::RootSourceMutationEpoch>,
}

impl CodeModeSourceMutationEpoch {
    pub(crate) fn close(&mut self) -> CommandResult<()> {
        if let Some(epoch) = self.assigned.as_mut() {
            epoch.close().map_err(|error| {
                CommandError::ToolFailed(format!(
                    "close Code Mode workspace mutation epoch: {error:?}"
                ))
            })?;
        }
        if let Some(epoch) = self.root.as_mut() {
            epoch.close().map_err(|error| {
                CommandError::ToolFailed(format!(
                    "close Code Mode workspace mutation epoch: {error:?}"
                ))
            })?;
        }
        Ok(())
    }
}

pub(crate) fn begin_code_mode_source_mutation(
    paths: &CodeDwellerPaths,
    session_id: Option<&str>,
    root: &Path,
) -> CommandResult<CodeModeSourceMutationEpoch> {
    if let Some(session_id) = session_id.filter(|id| !id.trim().is_empty()) {
        match crate::workspace_assignment::resolve_execution_assignment(paths, session_id) {
            Ok(_) => {
                let assigned = crate::workspace_assignment::begin_source_mutation_epoch_for_owner(
                    paths,
                    session_id,
                )
                .map_err(|error| CommandError::ToolFailed(format!(
                    "begin Code Mode workspace mutation epoch: {error:?}"
                )))?;
                return Ok(CodeModeSourceMutationEpoch {
                    assigned: Some(assigned),
                    root: None,
                });
            }
            Err(crate::workspace_assignment::WorkspaceAssignmentError::UnassignedOwner { .. }) => {}
            Err(error) => {
                return Err(CommandError::ToolFailed(format!(
                    "resolve Code Mode workspace mutation authority: {error:?}"
                )));
            }
        }
    }
    let root_epoch = crate::workspace_assignment::begin_source_mutation_epoch_for_root(
        paths,
        &root.to_string_lossy(),
    )
    .map_err(|error| CommandError::ToolFailed(format!(
        "begin Code Mode workspace mutation epoch: {error:?}"
    )))?;
    Ok(CodeModeSourceMutationEpoch {
        assigned: None,
        root: root_epoch,
    })
}

#[tauri::command]
pub fn accept_diff(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    path: String,
    session_id: Option<String>,
) -> CommandResult<ApplyDiffResult> {
    let root = require_root(&paths, &state, session_id.as_deref())?;
    let diff = state
        .pending_diffs
        .lock()
        .unwrap()
        .get(&path)
        .cloned()
        .ok_or_else(|| CommandError::ToolFailed(format!("pending diff not found: {path}")))?;
    let _mutation_lease = code_mode_mutation_lease(&paths, session_id.as_deref(), &root)?;
    let mut source_mutation_epoch =
        begin_code_mode_source_mutation(&paths, session_id.as_deref(), &root)?;
    let result = apply_diff(
        &app,
        &paths,
        &state,
        &root,
        diff,
        session_id.as_deref(),
    )?;
    source_mutation_epoch.close()?;
    state.pending_diffs.lock().unwrap().remove(&path);
    Ok(result)
}

#[tauri::command]
pub fn accept_all_diffs(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    session_id: Option<String>,
) -> CommandResult<AcceptAllDiffsResult> {
    let root = require_root(&paths, &state, session_id.as_deref())?;
    let diffs = {
        state
            .pending_diffs
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect::<Vec<_>>()
    };
    let (_mutation_lease, mut source_mutation_epoch) = if diffs.is_empty() {
        (None, None)
    } else {
        let lease = code_mode_mutation_lease(&paths, session_id.as_deref(), &root)?;
        let epoch = begin_code_mode_source_mutation(&paths, session_id.as_deref(), &root)?;
        (Some(lease), Some(epoch))
    };
    let mut applied = Vec::new();
    for diff in diffs {
        let path = diff.path.clone();
        applied.push(apply_diff(
            &app,
            &paths,
            &state,
            &root,
            diff,
            session_id.as_deref(),
        )?);
        state.pending_diffs.lock().unwrap().remove(&path);
    }
    if let Some(epoch) = source_mutation_epoch.as_mut() {
        epoch.close()?;
    }
    let tree = build_tree(&root, &state.pending_diffs.lock().unwrap())?;
    Ok(AcceptAllDiffsResult { applied, tree })
}

#[tauri::command]
pub fn reject_diff(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    path: String,
    session_id: Option<String>,
) -> CommandResult<WorkspaceTree> {
    let root = require_root(&paths, &state, session_id.as_deref())?;
    let _mutation_lease = code_mode_mutation_lease(&paths, session_id.as_deref(), &root)?;
    // Rejecting a pending diff only removes in-memory staging/evidence; it
    // never applies a source edit and must not invalidate queued permits.
    let removed = state.pending_diffs.lock().unwrap().remove(&path);
    let turn_id = removed.as_ref().and_then(|diff| diff.turn_id.clone());
    let request_id = removed
        .as_ref()
        .and_then(|diff| diff.evidence.as_ref())
        .and_then(|prepared| prepared.request_id.clone());
    let evidence_session_id = removed
        .as_ref()
        .and_then(|diff| diff.evidence.as_ref())
        .map(|prepared| prepared.session_id.clone());
    let evidence_id = removed
        .as_ref()
        .and_then(|diff| diff.evidence.as_ref())
        .map(|prepared| prepared.evidence_id.clone());
    if let Some(prepared) = removed.as_ref().and_then(|diff| diff.evidence.as_ref()) {
        if let Err(error) =
            crate::turn_edits::abort_operation(&paths, prepared, "staged diff rejected")
        {
            if let Some(pending) = removed.clone() {
                state.pending_diffs.lock().unwrap().insert(path.clone(), pending);
            }
            return Err(CommandError::ToolFailed(error));
        }
    }
    emit_code_mode_event_with_provenance(
        &app,
        &paths,
        "codeModeDiffRejected",
        json!({
            "path": path,
            "turnId": turn_id.clone(),
            "hostMessageId": turn_id.clone(),
            "evidenceId": evidence_id.clone(),
            "requestId": request_id.clone(),
        }),
        evidence_session_id.as_deref().or(session_id.as_deref()),
        request_id.as_deref(),
        turn_id.as_deref(),
        evidence_id.as_deref(),
    )?;
    build_tree(&root, &state.pending_diffs.lock().unwrap())
}

const MAX_APPLIED_PREVIEW_CHARS: usize = 40_000;

#[tauri::command(async)]
pub fn applied_diff_preview(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    path: String,
    session_id: Option<String>,
) -> CommandResult<AppliedDiffPreview> {
    let root = read_only_root(&paths, &state, session_id.as_deref())?;
    restore_applied_diffs(&paths, &state, &root, session_id.as_deref());
    // Earliest record for the path: the preview is the cumulative session
    // diff (session baseline → current file), not just the last rewrite.
    let applied = applied_diff_records_for_session(&state, session_id.as_deref())
        .iter()
        .find(|diff| diff.path == path)
        .cloned()
        .ok_or_else(|| CommandError::ToolFailed(format!("applied diff not found: {path}")))?;
    let target = path_inside_root(&root, &applied.path)?;
    if !target.exists() {
        return Ok(AppliedDiffPreview {
            path: applied.path,
            diff: String::new(),
            truncated: false,
            missing: true,
        });
    }
    let raw = git_no_index_diff(Path::new(&applied.snapshot_path), &target)
        .map_err(|error| CommandError::GitFailed(format!("diff preview: {error}")))?;
    let truncated = raw.chars().count() > MAX_APPLIED_PREVIEW_CHARS;
    let diff = if truncated {
        raw.chars()
            .take(MAX_APPLIED_PREVIEW_CHARS)
            .collect::<String>()
    } else {
        raw
    };
    Ok(AppliedDiffPreview {
        path: applied.path,
        diff,
        truncated,
        missing: false,
    })
}

/// `git diff --no-index` between two files. It exits non-zero when the files
/// differ (the normal case), so the status alone cannot distinguish success
/// from failure — but "exit non-zero with empty stdout and something on
/// stderr" can, and must: swallowing that into `String::new()` made a git that
/// could not open the file render in the UI as a file with no changes.
///
/// Both operands are stripped of the `\?\` prefix. `git` cannot open a
/// verbatim path, and every project-scoped root carries one.
fn git_no_index_diff(old: &Path, new: &Path) -> Result<String, String> {
    let old = strip_verbatim(old);
    let new = strip_verbatim(new);
    let mut command = crate::host_git::standalone_command()?;
    let output = command
        .args(["diff", "--no-ext-diff", "--no-textconv", "--no-index", "--"])
        .arg(&old)
        .arg(&new)
        .output()
        .map_err(|error| format!("failed to run git: {error}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    if !stdout.is_empty() || output.status.success() {
        return Ok(stdout);
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if stderr.is_empty() {
        return Ok(stdout);
    }
    Err(stderr)
}

/// Builds the legacy no-index addition diff from a project root for full-diff
/// regression oracles. Production Live Diff pages use the bounded spool path.
#[cfg(test)]
fn git_no_index_diff_in_root(root: &Path, relative: &str) -> Result<String, String> {
    let mut command = Command::new("git");
    crate::windows_spawn::mark_no_window(&mut command);
    let output = command
        .arg("-C")
        .arg(strip_verbatim(root))
        .args(["diff", "--no-index", "--no-color", "--", "/dev/null"])
        .arg(relative)
        .output()
        .map_err(|error| format!("failed to run git: {error}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    if !stdout.is_empty() || output.status.success() {
        return Ok(stdout);
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if stderr.is_empty() {
        return Ok(stdout);
    }
    Err(stderr)
}

/// Paths leaving for an external process shed the Windows verbatim prefix. See
/// [`crate::paths::strip_windows_verbatim_prefix`].
fn strip_verbatim(path: &Path) -> PathBuf {
    crate::paths::strip_windows_verbatim_prefix(path.to_path_buf())
}

#[tauri::command]
pub fn undo_applied_diff(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    path: String,
    session_id: Option<String>,
) -> CommandResult<WorkspaceTree> {
    let root = require_root(&paths, &state, session_id.as_deref())?;
    let _mutation_lease = code_mode_mutation_lease(&paths, session_id.as_deref(), &root)?;
    let mut source_mutation_epoch =
        begin_code_mode_source_mutation(&paths, session_id.as_deref(), &root)?;
    undo_applied_diff_inner(
        &app,
        &paths,
        &state,
        &root,
        &path,
        session_id.as_deref(),
    )?;
    source_mutation_epoch.close()?;
    build_tree(&root, &state.pending_diffs.lock().unwrap())
}

#[tauri::command]
pub fn undo_all_applied_diffs(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    session_id: Option<String>,
) -> CommandResult<WorkspaceTree> {
    let root = require_root(&paths, &state, session_id.as_deref())?;
    restore_applied_diffs(&paths, &state, &root, session_id.as_deref());
    let mut seen = std::collections::HashSet::new();
    let session_records = applied_diff_records_for_session(&state, session_id.as_deref());
    let paths_to_undo = session_records
        .iter()
        .rev()
        .map(|diff| diff.path.clone())
        .filter(|path| seen.insert(path.clone()))
        .collect::<Vec<_>>();
    let (_mutation_lease, mut source_mutation_epoch) = if paths_to_undo.is_empty() {
        (None, None)
    } else {
        let lease = code_mode_mutation_lease(&paths, session_id.as_deref(), &root)?;
        let epoch = begin_code_mode_source_mutation(&paths, session_id.as_deref(), &root)?;
        (Some(lease), Some(epoch))
    };
    if !paths_to_undo.is_empty() {
        ensure_paths_are_safe_to_undo(&session_records, &paths_to_undo)?;
    }
    for path in paths_to_undo {
        undo_applied_diff_inner(
            &app,
            &paths,
            &state,
            &root,
            &path,
            session_id.as_deref(),
        )?;
    }
    if let Some(epoch) = source_mutation_epoch.as_mut() {
        epoch.close()?;
    }
    build_tree(&root, &state.pending_diffs.lock().unwrap())
}

#[tauri::command(async)]
pub fn workspace_git_diff(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    scope: GitDiffScope,
    view: Option<GitDiffView>,
    commit_oid: Option<String>,
    max_bytes: Option<u64>,
    cursor: Option<String>,
    session_id: Option<String>,
) -> CommandResult<WorkspaceGitDiff> {
    let root = read_only_root(&paths, &state, session_id.as_deref())?;
    git_diff_page_for_scope_view(
        &root,
        &scope,
        max_bytes.map(|value| value as usize),
        cursor.as_deref(),
        &[],
        view.unwrap_or(GitDiffView::Uncommitted),
        commit_oid.as_deref(),
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitReviewedFile {
    pub path: String,
    pub revision: String,
    pub content_hash: String,
    pub review_receipt: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitFileReview {
    pub path: String,
    pub revision: String,
    pub content_hash: String,
    pub review_receipt: String,
    pub diff: String,
    pub include_unstaged: bool,
}

// The content hash is not an authorization token: a caller who can read a
// workspace file could calculate it. Bind each exact review preview to a
// process-secret receipt which the commit boundary can independently verify.
// The UI still requires an explicit Approve click, and commit remains subject
// to the existing Git permission broker.
fn git_review_receipt(session_id: &str, path: &str, revision: &str, content_hash: &str, include_unstaged: bool) -> String {
    let secret = GIT_REVIEW_RECEIPT_SECRET.get_or_init(|| uuid::Uuid::new_v4().into_bytes());
    let mut hash = Sha256::new();
    for value in [session_id, path, revision, content_hash] {
        hash.update((value.len() as u64).to_be_bytes());
        hash.update(value.as_bytes());
    }
    hash.update([u8::from(include_unstaged)]);
    // Secret is last, avoiding length-extension of a known prefix.
    hash.update(secret);
    format!("{:x}", hash.finalize())
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitRecentCommit {
    oid: String,
    subject: String,
}

#[tauri::command(async)]
pub fn workspace_git_recent_commits(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    session_id: Option<String>,
) -> CommandResult<Vec<GitRecentCommit>> {
    let root = read_only_root(&paths, &state, session_id.as_deref())?;
    let raw = run_git_checked(&root, &["log", "-n", "30", "--format=%H%x09%s"])
        .map_err(CommandError::GitFailed)?;
    Ok(raw.lines().filter_map(|line| {
        let (oid, subject) = line.split_once('\t')?;
        (oid.len() >= 40 && oid.chars().all(|c| c.is_ascii_hexdigit()))
            .then(|| GitRecentCommit { oid: oid.to_string(), subject: subject.to_string() })
    }).collect())
}

#[tauri::command(async)]
pub fn workspace_git_action_state(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    session_id: String,
) -> CommandResult<WorkspaceGitActionState> {
    if session_id.trim().is_empty() {
        return Err(CommandError::ToolFailed("session id is required".to_string()));
    }
    let root = read_only_root(&paths, &state, Some(&session_id))?;
    git_action_state_for_session(&paths, &session_id, &root)
}

fn git_review_content_hash(root: &Path, path: &str, include_unstaged: bool) -> CommandResult<String> {
    path_inside_root(root, path)?;
    if !include_unstaged {
        let status = run_git_checked(root, &["ls-files", "--stage", "--", &literal_git_pathspec(path)])
            .map_err(CommandError::GitFailed)?;
        if !status.is_empty() {
            let entries = status.lines().collect::<Vec<_>>();
            let mode = entries.first().and_then(|line| line.split_whitespace().next());
            if entries.len() != 1 || !matches!(mode, Some("100644" | "100755")) {
                return Err(CommandError::GitFailed(
                    "This staged file is a symlink, submodule, or unresolved entry. Review it in your Git client.".to_string()));
            }
        }
    }
    let bytes = if include_unstaged {
        match fs::symlink_metadata(root.join(path)) {
            Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() =>
                Some(fs::read(root.join(path)).map_err(|err| CommandError::GitFailed(err.to_string()))?),
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            _ => return Err(CommandError::GitFailed(
                "Only ordinary files and file deletions can be approved in this review.".to_string())),
        }
    } else {
        let mut git = crate::host_git::command(root).map_err(CommandError::GitFailed)?;
        let output = git.args(["show", &format!(":{path}")])
            .output().map_err(|err| CommandError::GitFailed(err.to_string()))?;
        output.status.success().then_some(output.stdout)
    };
    let mut hash = Sha256::new();
    hash.update(path.as_bytes());
    hash.update([0]);
    if let Some(bytes) = bytes {
        hash.update([1]);
        hash.update(bytes);
    } else {
        hash.update([0]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn git_patch_has_binary_record(diff: &str) -> bool {
    // These are Git-generated patch records, not arbitrary substrings of
    // source code. An added or unchanged source line is always prefixed by
    // '+' or ' ', so it must not be mistaken for binary patch metadata.
    diff.lines().any(|line| line.starts_with("Binary files ") && line.ends_with(" differ")
        || line == "GIT binary patch")
}

fn git_file_review_for_session(
    paths: &CodeDwellerPaths,
    session_id: &str,
    root: &Path,
    path: &str,
    include_unstaged: bool,
    expected_revision: &str,
) -> CommandResult<GitFileReview> {
    const MAX_REVIEW_DIFF_BYTES: u64 = 2 * 1024 * 1024;
    let state = match recent_git_review_state(root, session_id, expected_revision) {
        Some(state) => state,
        None => git_action_state_for_session(paths, session_id, root)?,
    };
    ensure_git_action_revision(&state, expected_revision)?;
    if !state.files.iter().chain(&state.review_required_files).chain(&state.excluded_files)
        .any(|file| file.path == path && (file.staged || include_unstaged && file.unstaged))
    {
        return Err(CommandError::GitFailed("That file is not in the selected Git change scope.".to_string()));
    }
    path_inside_root(root, path)?;
    if state.status.head_oid.is_some() && !git_tree_entry_is_regular_or_missing(root, "HEAD", path)? {
        return Err(CommandError::GitFailed("This change uses a special Git entry. Review it in your Git client.".to_string()));
    }
    let view = if include_unstaged { GitDiffView::Uncommitted } else { GitDiffView::Staged };
    let (_, candidates) = git_diff_file_descriptors_view(root, Some(path), &[], true, view, None)
        .map_err(CommandError::GitFailed)?;
    let candidate = candidates.iter().find(|candidate| candidate.path == path)
        .ok_or_else(|| CommandError::GitFailed("The selected file's Git diff is unavailable.".to_string()))?;
    let head = state.status.head_oid.as_deref().unwrap_or("(initial)");
    let materialized = materialize_git_diff_view(root, candidate, head, view)
        .map_err(CommandError::GitFailed)?;
    if materialized.total_bytes > MAX_REVIEW_DIFF_BYTES {
        return Err(CommandError::GitFailed(
            "This file's diff is too large for the built-in exact review. Use your Git client for this change.".to_string()));
    }
    let diff = fs::read_to_string(materialized.file.path())
        .map_err(|err| CommandError::GitFailed(format!("Cannot display this Git diff: {err}")))?;
    if diff.trim().is_empty() || git_patch_has_binary_record(&diff) {
        return Err(CommandError::GitFailed(
            "This file has no reviewable text diff. Review binary or special changes in your Git client.".to_string()));
    }
    // An exact preview does not mutate or authorize a Git commit. Recheck its
    // bytes after materializing the diff; the commit command independently
    // validates the full fresh Git revision and all provenance constraints.
    let content_hash = git_review_content_hash(root, path, include_unstaged)?;
    if candidate.identity.as_ref().is_some_and(|identity| include_unstaged
        && fs::read(root.join(path)).ok()
            .is_some_and(|bytes| format!("{:x}", Sha256::digest(bytes)) != identity.sha256)) {
        return Err(CommandError::GitFailed(
            "File changed while opening its exact Git diff. Refresh the dialog.".to_string()));
    }
    Ok(GitFileReview {
        path: path.to_string(), revision: expected_revision.to_string(),
        review_receipt: git_review_receipt(session_id, path, expected_revision, &content_hash, include_unstaged),
        content_hash, diff, include_unstaged,
    })
}

#[tauri::command(async)]
pub fn workspace_git_review_file(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    session_id: String,
    path: String,
    include_unstaged: bool,
    expected_revision: String,
) -> CommandResult<GitFileReview> {
    let root = read_only_root(&paths, &state, Some(&session_id))?;
    git_file_review_for_session(&paths, &session_id, &root, &path, include_unstaged, &expected_revision)
}

#[tauri::command]
pub async fn workspace_git_commit(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    session_id: String,
    message: String,
    include_unstaged: bool,
    expected_revision: String,
    reviewed_paths: Vec<String>,
    reviewed_files: Vec<GitReviewedFile>,
    selected_automatic: Option<Vec<String>>,
) -> CommandResult<WorkspaceGitStatus> {
    if session_id.trim().is_empty() {
        return Err(CommandError::ToolFailed("session id is required".to_string()));
    }
    let root = require_root(&paths, &state, Some(&session_id))?;
    crate::tools::authorize_workspace_git_action(&app, paths.inner(), &root, &session_id, "git commit", false).await?;
    if require_root(&paths, &state, Some(&session_id))? != root {
        return Err(CommandError::GitFailed("The session workspace changed during Git review. Reopen the dialog.".to_string()));
    }

    let _mutation_lease = code_mode_mutation_lease(&paths, Some(&session_id), &root)?;
    let mut source_mutation_epoch = begin_code_mode_source_mutation(&paths, Some(&session_id), &root)?;
    if !reviewed_paths.is_empty() {
        return Err(CommandError::GitFailed(
            "Open each review-required file's exact diff and approve it before committing.".to_string()));
    }
    let status = git_commit_for_session_with_review(
        &paths,
        &session_id,
        &root,
        &message,
        include_unstaged,
        &expected_revision,
        &reviewed_paths,
        &reviewed_files,
        selected_automatic.as_deref(),
    )?;
    source_mutation_epoch.close()?;
    if let Err(error) = crate::tool_loop::invalidate_validation_after_mutation(&paths, &root, "workspace_git_commit") {
        crate::tool_loop::mark_validation_stale_after_bookkeeping_failure(
            &paths, &root, "workspace_git_commit", &error,
        );
    }
    Ok(status)
}

#[tauri::command]
pub async fn workspace_git_push(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    session_id: String,
    expected_revision: String,
    remote: Option<String>,
) -> CommandResult<WorkspaceGitStatus> {
    if session_id.trim().is_empty() {
        return Err(CommandError::ToolFailed("session id is required".to_string()));
    }
    let root = require_root(&paths, &state, Some(&session_id))?;
    let before_permission = git_action_state_for_session(&paths, &session_id, &root)?;
    ensure_git_action_revision(&before_permission, &expected_revision)?;

    let requested_remote = remote
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let target = if let Some(remote) = requested_remote {
        git_push_target_for_remote(&root, &before_permission.status, remote)?
            .ok_or_else(|| {
                CommandError::GitFailed(format!(
                    "Hosted push remote '{remote}' is no longer available. Refresh the dialog."
                ))
            })?
    } else {
        let (target, reason) =
            direct_ui_push_target_for_root(&root, &before_permission.status)?;
        target.ok_or_else(|| {
            CommandError::GitFailed(
                reason
                    .or_else(|| before_permission.push_blocked_reason.clone())
                    .unwrap_or_else(|| "No hosted push destination is selected.".to_string()),
            )
        })?
    };
    if git_remote_transport(&target.url).is_none() {
        return Err(CommandError::GitFailed(
            "Commit/Push/PR excludes local/file remotes. Choose a hosted HTTP(S) or SSH remote."
                .to_string(),
        ));
    }
    let (can_push, _) = git_push_availability(&root, &target)?;
    if !can_push {
        return Err(CommandError::GitFailed(
            "The reviewed branch has nothing to push to the selected destination.".to_string(),
        ));
    }

    let source = target.source_oid.as_deref().ok_or_else(|| {
        CommandError::GitFailed("There is no commit to push.".to_string())
    })?;
    let command = format!(
        "git push --porcelain -- {} {}:refs/heads/{}",
        target.remote, source, target.branch
    );
    crate::tools::authorize_workspace_git_action(
        &app,
        paths.inner(),
        &root,
        &session_id,
        &command,
        true,
    )
    .await?;

    if require_root(&paths, &state, Some(&session_id))? != root {
        return Err(CommandError::GitFailed(
            "The session workspace changed during Git review. Reopen the dialog.".to_string(),
        ));
    }

    let _mutation_lease = code_mode_mutation_lease(&paths, Some(&session_id), &root)?;
    let mut source_mutation_epoch =
        begin_code_mode_source_mutation(&paths, Some(&session_id), &root)?;
    let current = git_action_state_for_session(&paths, &session_id, &root)?;
    ensure_git_action_revision(&current, &expected_revision)?;
    let current_target =
        git_push_target_for_remote(&root, &current.status, &target.remote)?.ok_or_else(|| {
            CommandError::GitFailed(
                "Git push target changed; refresh the repository state and retry".to_string(),
            )
        })?;
    if current_target != target || !git_push_availability(&root, &current_target)?.0 {
        return Err(CommandError::GitFailed(
            "Git push target changed; refresh the repository state and retry".to_string(),
        ));
    }

    git_push_for_target(&root, &target)?;
    let status = git_status_for_root(&root)?;
    source_mutation_epoch.close()?;
    if let Err(error) = crate::tool_loop::invalidate_validation_after_mutation(
        &paths,
        &root,
        "workspace_git_push",
    ) {
        crate::tool_loop::mark_validation_stale_after_bookkeeping_failure(
            &paths,
            &root,
            "workspace_git_push",
            &error,
        );
    }
    Ok(status)
}

#[tauri::command]
pub async fn workspace_git_create_pr(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    session_id: String,
    remote: String,
    base_branch: String,
    title: String,
    expected_revision: String,
    body: Option<String>,
) -> CommandResult<WorkspaceGitPrResult> {
    if session_id.trim().is_empty() {
        return Err(CommandError::ToolFailed("session id is required".to_string()));
    }
    let remote = remote.trim();
    if remote.is_empty() {
        return Err(CommandError::GitFailed(
            "A hosted GitHub remote is required to create a PR.".to_string(),
        ));
    }
    let base_branch = base_branch.trim();
    validate_branch_name(base_branch)?;
    let title = title.trim();
    if title.is_empty()
        || title.contains(char::from(0))
        || title.contains(char::from(13))
        || title.contains(char::from(10))
    {
        return Err(CommandError::GitFailed(
            "PR title must be one non-empty line.".to_string(),
        ));
    }
    let body = body.unwrap_or_default();
    validate_pr_publication_text(title, &body)?;

    let root = require_root(&paths, &state, Some(&session_id))?;
    let reviewed = git_action_state_for_session(&paths, &session_id, &root)?;
    ensure_git_action_revision(&reviewed, &expected_revision)?;
    let target = git_push_target_for_remote(&root, &reviewed.status, remote)?
        .ok_or_else(|| {
            CommandError::GitFailed(
                "The selected GitHub remote changed. Refresh the dialog.".to_string(),
            )
        })?;
    let repository = github_repository_from_url(&target.url).ok_or_else(|| {
        CommandError::GitFailed(
            "Create PR currently requires a github.com remote.".to_string(),
        )
    })?;
    if target.source_branch == base_branch {
        return Err(CommandError::GitFailed(format!(
            "Cannot create a PR from {base_branch} into itself. Create or select a feature branch first."
        )));
    }
    let source_oid = target.source_oid.as_deref().ok_or_else(|| {
        CommandError::GitFailed("There is no reviewed commit for the PR head.".to_string())
    })?;

    let reviewed_title = serde_json::to_string(title)
        .map_err(|error| CommandError::GitFailed(error.to_string()))?;
    // Do not place the potentially private PR body in the permission log.
    // The authorization classifier sees valid gh syntax containing only a
    // digest placeholder. Actual bytes are reviewed in the UI and independently
    // confirmed by the native publication dialog below.
    let body_sha256 = format!("{:x}", Sha256::digest(body.as_bytes()));
    let classified_body = serde_json::to_string(&format!("sha256:{body_sha256}"))
        .map_err(|error| CommandError::GitFailed(error.to_string()))?;
    let permission_command = format!(
        "gh pr create --repo {repository} --base {base_branch} --head {} --title {reviewed_title} --body {classified_body}",
        target.source_branch
    );
    crate::tools::authorize_workspace_git_action(
        &app,
        paths.inner(),
        &root,
        &session_id,
        &permission_command,
        true,
    )
    .await?;

    if require_root(&paths, &state, Some(&session_id))? != root {
        return Err(CommandError::GitFailed(
            "The session workspace changed during PR review. Reopen the dialog.".to_string(),
        ));
    }
    let current = git_action_state_for_session(&paths, &session_id, &root)?;
    ensure_git_action_revision(&current, &expected_revision)?;
    let current_target = git_push_target_for_remote(&root, &current.status, remote)?
        .ok_or_else(|| {
            CommandError::GitFailed(
                "The selected GitHub remote changed. Refresh the dialog.".to_string(),
            )
        })?;
    if current_target != target {
        return Err(CommandError::GitFailed(
            "The reviewed PR head or remote changed. Refresh the dialog.".to_string(),
        ));
    }
    let remote_oid = git_remote_branch_oid(&root, &current_target)?;
    if remote_oid.as_deref() != Some(source_oid) {
        return Err(CommandError::GitFailed(
            "The reviewed branch is not published at the selected remote commit. Push it before creating the PR."
                .to_string(),
        ));
    }
    if !github_cli_authenticated(&root) {
        return Err(CommandError::GitFailed(
            "GitHub CLI authentication changed during review. Sign in again and retry."
                .to_string(),
        ));
    }

    // UI approval reviews all outbound bytes. This independent native
    // confirmation cannot be silently skipped by session-wide grants.
    let confirmed = app.dialog()
        .message(format!(
            "Publish this pull request to {repository}?\n\nTitle: {title}\nBase: {base_branch}\nHead: {}\nSource commit: {source_oid}\nBody SHA-256: {body_sha256}\n\nReview the complete description and selected files in the Commit / Push / PR dialog before confirming.",
            target.source_branch
        ))
        .title("Confirm GitHub pull request publication")
        .buttons(MessageDialogButtons::OkCancel)
        .blocking_show();
    if !confirmed {
        return Err(CommandError::PermissionFailed(
            "Pull request publication cancelled by user.".into()
        ));
    }

    let mut body_file = tempfile::NamedTempFile::new()
        .map_err(|error| CommandError::GitFailed(format!("Prepare PR description: {error}")))?;
    body_file.write_all(body.as_bytes())
        .map_err(|error| CommandError::GitFailed(format!("Write PR description: {error}")))?;
    body_file.flush()
        .map_err(|error| CommandError::GitFailed(format!("Flush PR description: {error}")))?;
    let body_file_path = body_file.path().to_string_lossy().into_owned();
    let mut command = github_cli_command(&root)?;
    // PR creation is fully specified by explicit GitHub arguments and the
    // branch has already been proven published at the reviewed OID. Do not
    // let gh inspect repository-selected Git behavior while performing the
    // external commit.
    command.current_dir(std::env::temp_dir()).args([
        "pr",
        "create",
        "--repo",
        &repository,
        "--base",
        base_branch,
        "--head",
        &target.source_branch,
        "--title",
        title,
        "--body-file",
        &body_file_path,
    ]);
    let output = command
        .output()
        .map_err(|error| CommandError::GitFailed(error.to_string()))?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(CommandError::GitFailed(if detail.is_empty() {
            "GitHub CLI did not create the pull request.".to_string()
        } else {
            detail
        }));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let url = stdout
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("https://github.com/"))
        .ok_or_else(|| {
            CommandError::GitFailed(
                "GitHub CLI reported success but returned no pull-request URL.".to_string(),
            )
        })?
        .to_string();

    Ok(WorkspaceGitPrResult {
        url,
        repository,
        base_branch: base_branch.to_string(),
        head_branch: target.source_branch,
    })
}

fn validate_pr_publication_text(title: &str, body: &str) -> CommandResult<()> {
    if title.trim().is_empty() || title.contains('\n') || title.contains('\r') || title.contains('\0') {
        return Err(CommandError::GitFailed("PR title must be one non-empty line.".into()));
    }
    if body.len() > 64 * 1024 {
        return Err(CommandError::GitFailed(
            "PR description exceeds the 64 KiB publishing limit.".to_string(),
        ));
    }
    if title.contains("{{secret:") || body.contains("{{secret:")
        || crate::secret_sanitizer::detect(title).has_secret()
        || crate::secret_sanitizer::detect(body).has_secret()
    {
        return Err(CommandError::GitFailed(
            "The PR title or description contains secret-shaped content or an unresolved secret handle. Review and sanitize it before publishing.".to_string(),
        ));
    }
    Ok(())
}

/// A separate issue submission path: an issue doesn't require selecting a Git
/// project, staging files or creating a branch. The destination is explicit.
#[tauri::command]
pub async fn github_create_issue(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
    repository: String,
    title: String,
    body: String,
) -> CommandResult<WorkspaceGitPrResult> {
    if session_id.trim().is_empty() {
        return Err(CommandError::GitFailed("Issue submission requires an owning session.".into()));
    }
    let repository = repository.trim();
    if !valid_github_repository(repository) {
        return Err(CommandError::GitFailed(
            "Enter the exact GitHub owner/repository destination for the Code Dweller issue.".into()
        ));
    }
    validate_pr_publication_text(&title, &body)?;
    if title.trim().len() > 256 || body.trim().is_empty() {
        return Err(CommandError::GitFailed(
            "Issue title must be at most 256 characters and the issue description cannot be empty.".into()
        ));
    }
    let root = &paths.source_root;
    if !github_cli_authenticated(root) {
        return Err(CommandError::GitFailed(
            "GitHub CLI must be installed and authenticated before publishing an issue.".into()
        ));
    }
    let digest = format!("{:x}", Sha256::digest(format!("{repository}\0{title}\0{body}").as_bytes()));
    // Unlike ordinary session permissions, this native dialog cannot be
    // bypassed by standing Autonomous/FAFO grants. The UI shows full content.
    let accepted = app.dialog()
        .message(format!(
            "Publish this reviewed Code Dweller issue to {repository}?\n\nTitle: {title}\nPayload SHA-256: {digest}\n\nThe complete description must be reviewed in the submission window before continuing."
        ))
        .title("Confirm GitHub issue publication")
        .buttons(MessageDialogButtons::OkCancel)
        .blocking_show();
    if !accepted {
        return Err(CommandError::PermissionFailed("Issue publication cancelled by user.".into()));
    }
    let mut body_file = tempfile::NamedTempFile::new()
        .map_err(|error| CommandError::GitFailed(format!("Prepare issue description: {error}")))?;
    body_file.write_all(body.as_bytes())
        .map_err(|error| CommandError::GitFailed(format!("Write issue description: {error}")))?;
    body_file.flush()
        .map_err(|error| CommandError::GitFailed(format!("Flush issue description: {error}")))?;
    let path = body_file.path().to_string_lossy().into_owned();
    let output = github_cli_command(root)?
        .current_dir(std::env::temp_dir())
        .args(["issue", "create", "--repo", repository, "--title", &title, "--body-file", &path])
        .output()
        .map_err(|error| CommandError::GitFailed(format!("Create issue: {error}")))?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(CommandError::GitFailed(if detail.is_empty() {
            "GitHub CLI did not create the issue.".into()
        } else { detail }));
    }
    let url = String::from_utf8_lossy(&output.stdout).lines()
        .map(str::trim)
        .find(|line| valid_github_issue_url(repository, line))
        .ok_or_else(|| CommandError::GitFailed(
            "GitHub CLI reported success without a matching issue URL; check the repository before retrying.".into()
        ))?
        .to_owned();
    Ok(WorkspaceGitPrResult {
        url,
        repository: repository.into(),
        base_branch: String::new(),
        head_branch: String::new(),
    })
}

fn valid_github_repository(repository: &str) -> bool {
    let mut parts = repository.split('/');
    let (Some(owner), Some(name), None) = (parts.next(), parts.next(), parts.next()) else { return false };
    // No URLs, control characters, flags, additional path segments or shell
    // metacharacters. Validation is still worthwhile with argument-array exec.
    let valid = |component: &str| !component.is_empty() && component.len() <= 100
        && !component.starts_with('-') && !component.ends_with('.')
        && component.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.');
    valid(owner) && valid(name) && name != "." && name != ".."
}

fn valid_github_issue_url(repository: &str, url: &str) -> bool {
    // GitHub canonicalizes owner/repo casing. Exact-case URL checks could
    // report a *successfully created* issue as failed, causing duplicate
    // publication when a user retries.
    let prefix = format!("https://github.com/{repository}/issues/");
    url.get(..prefix.len()).is_some_and(|start| start.eq_ignore_ascii_case(&prefix))
        && url.get(prefix.len()..).is_some_and(|number| {
            !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
        })
}

#[cfg(test)]
mod github_issue_submission_tests {
    use super::{valid_github_repository, valid_github_issue_url, validate_pr_publication_text};
    #[test]
    fn requires_an_unambiguous_hosted_repository() {
        for invalid in ["", "repo", "../repo", "a/b/c", "a/../b", "--repo/x", "https://github.com/a/b", "a/b space"] {
            assert!(!valid_github_repository(invalid), "{invalid}");
        }
        assert!(valid_github_repository("owner/code-dweller"));
        assert!(validate_pr_publication_text("Bug report", "Reproduction unknown").is_ok());
        assert!(validate_pr_publication_text("Bug report", "{{secret:ref-123}}").is_err());
    }
    #[test]
    fn canonical_github_casing_does_not_turn_success_into_an_error() {
        assert!(valid_github_issue_url(
            "agentic-caveman/code-dweller",
            "https://github.com/Agentic-Caveman/Code-Dweller/issues/17"
        ));
        assert!(!valid_github_issue_url(
            "agentic-caveman/code-dweller",
            "https://github.com/Agentic-Caveman/other-repo/issues/17"
        ));
        assert!(!valid_github_issue_url(
            "agentic-caveman/code-dweller",
            "https://github.com/Agentic-Caveman/Code-Dweller/issues/not-a-number"
        ));
    }
}

#[cfg(test)]
mod pr_publication_text_tests {
    use super::validate_pr_publication_text;

    #[test]
    fn benign_structured_body_can_be_published() {
        assert!(validate_pr_publication_text(
            "Fix task state",
            "## Summary\nFixed state tracking.\n\n<!-- code-dweller-contribution:v1 -->\n```json\n{}\n```"
        ).is_ok());
    }

    #[test]
    fn refuses_unresolved_secrets_and_oversize_body() {
        assert!(validate_pr_publication_text("Fix task state", "token: {{secret:ref-1234}}").is_err());
        assert!(validate_pr_publication_text("Fix task state", "a".repeat(64 * 1024 + 1).as_str()).is_err());
        assert!(validate_pr_publication_text("Bad\ntitle", "").is_err());
    }
}

#[tauri::command(async)]
pub fn workspace_git_status(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    session_id: Option<String>,
) -> CommandResult<Option<WorkspaceGitStatus>> {
    let root = read_only_root(&paths, &state, session_id.as_deref())?;
    if !passive_git_available(&root)? {
        return Ok(None);
    }
    git_status_for_root(&root).map(Some)
}

#[tauri::command(async)]
pub fn workspace_git_branches(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    session_id: Option<String>,
) -> CommandResult<Option<WorkspaceGitBranches>> {
    let root = read_only_root(&paths, &state, session_id.as_deref())?;
    if !passive_git_available(&root)? {
        return Ok(None);
    }
    git_branches_for_root(&root).map(Some)
}

#[tauri::command]
pub fn workspace_git_checkout_branch(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    branch_name: String,
    session_id: Option<String>,
) -> CommandResult<WorkspaceGitStatus> {
    let root = require_root(&paths, &state, session_id.as_deref())?;
    let _mutation_lease = code_mode_mutation_lease(&paths, session_id.as_deref(), &root)?;
    let mut source_mutation_epoch =
        begin_code_mode_source_mutation(&paths, session_id.as_deref(), &root)?;
    let status = checkout_branch_at(&root, &branch_name)?;
    source_mutation_epoch.close()?;
    if let Err(error) = crate::tool_loop::invalidate_validation_after_mutation(&paths, &root, "workspace_git_checkout_branch") {
        // The mutation already committed: the command must not report
        // failure. Mark validation stale/unknown so no later pass can
        // claim the pre-mutation evidence is still current.
        crate::tool_loop::mark_validation_stale_after_bookkeeping_failure(
            &paths, &root, "workspace_git_checkout_branch",
            &error,
        );
    }
    Ok(status)
}

#[tauri::command]
pub fn workspace_git_create_and_checkout_branch(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    branch_name: String,
    session_id: Option<String>,
) -> CommandResult<WorkspaceGitStatus> {
    let root = require_root(&paths, &state, session_id.as_deref())?;
    let _mutation_lease = code_mode_mutation_lease(&paths, session_id.as_deref(), &root)?;
    let mut source_mutation_epoch =
        begin_code_mode_source_mutation(&paths, session_id.as_deref(), &root)?;
    let status = create_and_checkout_branch_at(&root, &branch_name)?;
    source_mutation_epoch.close()?;
    if let Err(error) = crate::tool_loop::invalidate_validation_after_mutation(&paths, &root, "workspace_git_create_and_checkout_branch") {
        // The mutation already committed: the command must not report
        // failure. Mark validation stale/unknown so no later pass can
        // claim the pre-mutation evidence is still current.
        crate::tool_loop::mark_validation_stale_after_bookkeeping_failure(
            &paths, &root, "workspace_git_create_and_checkout_branch",
            &error,
        );
    }
    Ok(status)
}

/// The folder the user picked, or `None` when the picker shows "select root".
///
/// Display truth. `None` is a real, expected state — it is what a brand-new
/// session shows — so this must never invent a value to fill it. The config
/// file is deliberately NOT consulted: it is written when a folder is picked
/// and never cleared, so reading it here resurrected the last folder into a
/// picker the user had just been shown as empty.
pub(crate) fn chosen_root(state: &CodeModeState) -> Option<PathBuf> {
    state.workspace_root.lock().unwrap().clone()
}

/// The selected root for one session. A session with no selected root is a
/// real `None` value; it must never fall back to another session's picker.
/// The per-process map is only a short-lived cache for a just-picked value;
/// persisted sessions remain the durable authority after a restart.
pub(crate) fn chosen_root_for_session(
    paths: &CodeDwellerPaths,
    state: &CodeModeState,
    session_id: Option<&str>,
) -> Option<PathBuf> {
    let Some(session_id) = session_id.filter(|id| !id.trim().is_empty()) else {
        return chosen_root(state);
    };
    // Display truth follows the authoritative assignment. Untrustworthy
    // assignment state still displays the recorded selection, while every
    // operating resolver below refuses it with the typed reason.
    resolve_session_root(paths, state, session_id)
        .unwrap_or_else(|_| legacy_chosen_root_for_session(paths, state, session_id))
}

/// Authoritative root precedence (plan §11, F1): owner → assignment →
/// workspace record → effective root. An assigned session routes through its
/// assignment ahead of the picker cache and persisted root; a session without
/// one keeps the legacy selection chain, including explicit rootless
/// behaviour. `Err` is untrustworthy assignment state and is never replaced by
/// the picker, the persisted root, or a fallback root.
fn resolve_session_root(
    paths: &CodeDwellerPaths,
    state: &CodeModeState,
    session_id: &str,
) -> CommandResult<Option<PathBuf>> {
    let legacy = legacy_chosen_root_for_session(paths, state, session_id);
    let legacy_text = legacy.as_ref().map(|root| root.to_string_lossy().to_string());
    match crate::workspace_assignment::resolve_effective_workspace(paths, session_id, legacy_text.as_deref())? {
        crate::workspace_assignment::EffectiveWorkspace::Assigned(resolved) => {
            Ok(Some(assigned_root_path(&resolved.effective_root)))
        }
        _ => Ok(legacy),
    }
}

/// Present an assigned root the way the legacy chain presents a selected
/// one: canonical when the directory exists, as recorded otherwise.
fn assigned_root_path(root: &str) -> PathBuf {
    let path = PathBuf::from(root);
    path.canonicalize().unwrap_or(path)
}

/// The pre-assignment selection chain for one session: its picker cache, the
/// unscoped picker for incognito chats, else the persisted session root.
fn legacy_chosen_root_for_session(
    paths: &CodeDwellerPaths,
    state: &CodeModeState,
    session_id: &str,
) -> Option<PathBuf> {
    if let Ok(Some(session)) = crate::sessions::read_session_workspace_state(paths, session_id) {
        return session.workspace_root.as_deref().and_then(crate::sessions::canonical_session_root);
    }
    if let Some(root) = state.workspace_roots.lock().unwrap().get(session_id) {
        return root.clone();
    }
    // An incognito chat is a live session — it owns its requests and can be
    // cancelled like any other — but it has no session file to hold a root, so
    // the lookup above and the persisted read below both come back empty. It
    // ran against the picker before it was given a runtime id, and it must keep
    // doing so: the id exists to fix ownership, not to move the workspace.
    //
    // This is deliberately not the general fallback. A newly created session
    // starts rootless on purpose and must never inherit another session's
    // picker; only ids minted for incognito behave like the unscoped caller.
    if is_incognito_session_id(session_id) {
        return chosen_root(state);
    }
    persisted_session_root(paths, session_id)
}

/// The persisted session root in legacy canonical form, read through the
/// cached, transcript-free workspace projection: root routing runs on every
/// Code Mode operation and must not decode a whole conversation each time.
fn persisted_session_root(paths: &CodeDwellerPaths, session_id: &str) -> Option<PathBuf> {
    crate::sessions::read_session_workspace_state(paths, session_id)
        .ok()
        .flatten()
        .and_then(|session| session.workspace_root)
        .and_then(|root| crate::sessions::canonical_session_root(&root))
}

/// Mirrors `src/lib/incognitoSession.ts`. Incognito runtime ids are minted
/// `incognito-N` and never correspond to a file on disk.
pub(crate) fn is_incognito_session_id(session_id: &str) -> bool {
    session_id
        .strip_prefix("incognito-")
        .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
}

/// The workspace to operate in for one session. Fallible since F1: an
/// untrustworthy assignment is a typed refusal, never the source-root
/// fallback, which remains only for genuinely rootless selection.
pub(crate) fn workspace_root_for_session(
    paths: &CodeDwellerPaths,
    state: &CodeModeState,
    session_id: Option<&str>,
) -> CommandResult<PathBuf> {
    let root = match session_id.filter(|id| !id.trim().is_empty()) {
        Some(session_id) => resolve_session_root(paths, state, session_id)?,
        None => chosen_root(state),
    };
    if let Some(root) = root {
        return Ok(root);
    }
    if let Some(session_id) = session_id.filter(|id| !id.trim().is_empty()) {
        if matches!(
            crate::sessions::session_workspace_selection(paths, session_id),
            Ok(crate::sessions::WorkspaceSelection::JustChatting)
        ) {
            return Ok(paths.the_cave.clone());
        }
    }
    Ok(paths.source_root.clone())
}

pub(crate) fn current_edit_policy_for_session(
    state: &CodeModeState,
    session_id: Option<&str>,
) -> EditPolicy {
    session_id
        .filter(|id| !id.trim().is_empty())
        .and_then(|id| state.edit_policies.lock().unwrap().get(id).copied())
        .unwrap_or_else(|| *state.edit_policy.lock().unwrap())
}

/// The workspace to actually operate in.
///
/// The rule, in one place: **the folder shown in the Project Root picker under
/// the composer IS the workspace. When the picker shows "select root", the
/// app's own source root is the workspace.** Always resolves, in every mode,
/// and never fails.
///
/// Keep this distinct from `chosen_root`: that one answers "what is displayed"
/// and may be `None`; this one answers "where does work happen" and may not.
/// Collapsing them is what produced the split behaviour — plan intake refused
/// to start over a missing value while the tools silently used the source root
/// for the same condition.
/// Is a folder actually shown in the picker for this session? Distinguishes
/// "the user chose this workspace" from "we fell back to the source root",
/// which callers need when the wording they show the user depends on it.
///
/// The session-blind variant is gone: its last caller was the Flint host, which
/// resolved a script's workspace globally and so recorded one session's edits
/// against whichever project another session had picked.
pub(crate) fn app_has_chosen_root_for_session(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    session_id: Option<&str>,
) -> bool {
    app.try_state::<CodeModeState>()
        .is_some_and(|state| chosen_root_for_session(paths, &state, session_id).is_some())
}

/// Whether this session has an explicit user-selected workspace whose
/// mutations belong in the transcript. A normal project has a picker root;
/// Just Chatting deliberately has no project root but explicitly selects the
/// app-owned `the_cave` workspace.
pub(crate) fn app_has_recording_workspace_for_session(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    session_id: Option<&str>,
) -> bool {
    if app_has_chosen_root_for_session(app, paths, session_id) {
        return true;
    }
    session_id
        .filter(|id| !id.trim().is_empty())
        .is_some_and(|session_id| {
            matches!(
                crate::sessions::session_workspace_selection(paths, session_id),
                Ok(crate::sessions::WorkspaceSelection::JustChatting)
            )
        })
}

pub(crate) fn active_workspace_root(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    session_id: Option<&str>,
) -> CommandResult<PathBuf> {
    if let Some(state) = app.try_state::<CodeModeState>() {
        return workspace_root_for_session(paths, &state, session_id);
    }
    let Some(session_id) = session_id.filter(|id| !id.trim().is_empty()) else {
        return Ok(paths.source_root.clone());
    };
    let legacy = persisted_session_root(paths, session_id);
    let legacy_text = legacy.as_ref().map(|root| root.to_string_lossy().to_string());
    match crate::workspace_assignment::resolve_effective_workspace(paths, session_id, legacy_text.as_deref())? {
        crate::workspace_assignment::EffectiveWorkspace::Assigned(resolved) => {
            Ok(assigned_root_path(&resolved.effective_root))
        }
        _ => {
            if matches!(
                crate::sessions::session_workspace_selection(paths, session_id),
                Ok(crate::sessions::WorkspaceSelection::JustChatting)
            ) {
                Ok(paths.the_cave.clone())
            } else {
                Ok(legacy.unwrap_or_else(|| paths.source_root.clone()))
            }
        }
    }
}

pub(crate) fn current_root(
    paths: &CodeDwellerPaths,
    state: &CodeModeState,
    session_id: Option<&str>,
) -> CommandResult<Option<PathBuf>> {
    Ok(Some(workspace_root_for_session(paths, state, session_id)?))
}

/// Resolve the workspace shown to the user without binding the session's
/// workspace epoch. Project Root browsing, file preview, and Git inspection
/// are presentation/read-only operations; opening the UI must never count as
/// "work started" and freeze the user's project/isolation choices.
fn read_only_root(
    paths: &CodeDwellerPaths,
    state: &CodeModeState,
    session_id: Option<&str>,
) -> CommandResult<PathBuf> {
    let Some(session_id) = session_id.filter(|id| !id.trim().is_empty()) else {
        return workspace_root_for_session(paths, state, None);
    };
    let legacy = legacy_chosen_root_for_session(paths, state, session_id);
    let legacy_text = legacy.as_ref().map(|root| root.to_string_lossy().to_string());
    // Just Chatting has no registered project, but its read-only browser must
    // still use the app-owned cave rather than falling back to source_root.
    // Preserve any authoritative isolated assignment when one exists.
    let unassigned_root = || {
        if matches!(
            crate::sessions::session_workspace_selection(paths, session_id),
            Ok(crate::sessions::WorkspaceSelection::JustChatting)
        ) {
            paths.the_cave.clone()
        } else {
            legacy.clone().unwrap_or_else(|| paths.source_root.clone())
        }
    };
    match crate::workspace_assignment::resolve_effective_workspace(
        paths,
        session_id,
        legacy_text.as_deref(),
    ) {
        Ok(crate::workspace_assignment::EffectiveWorkspace::Assigned(resolved)) => {
            Ok(assigned_root_path(&resolved.effective_root))
        }
        Ok(_) => Ok(unassigned_root()),
        Err(error @ crate::workspace_assignment::WorkspaceAssignmentError::MainIsolationUnavailable { .. }) => {
            let status = crate::workspace_assignment::workspace_status_for_session(paths, session_id)?;
            if status.policy.as_ref().is_some_and(|policy| !policy.bound) {
                Ok(unassigned_root())
            } else {
                Err(error.into())
            }
        }
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn ensure_main_workspace_bound_for_operation(
    paths: &CodeDwellerPaths,
    state: &CodeModeState,
    session_id: &str,
) -> CommandResult<()> {
    let Some(project_root) = legacy_chosen_root_for_session(paths, state, session_id) else {
        return Ok(());
    };
    match crate::workspace_assignment::resolve_effective_workspace(
        paths,
        session_id,
        Some(&project_root.to_string_lossy()),
    ) {
        Ok(crate::workspace_assignment::EffectiveWorkspace::Unassigned(
            crate::workspace_assignment::UnassignedReason::PreBind
            | crate::workspace_assignment::UnassignedReason::LegacyUnreconciled,
        ))
        | Err(crate::workspace_assignment::WorkspaceAssignmentError::MainIsolationUnavailable { .. }) => {
            crate::workspace_assignment::bind_session_for_project_operation(
                paths,
                session_id,
                Some(&project_root.to_string_lossy()),
                crate::workspace_assignment::ProjectOperation::MainTurn,
            )?;
            Ok(())
        }
        Ok(_) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn require_root(
    paths: &CodeDwellerPaths,
    state: &CodeModeState,
    session_id: Option<&str>,
) -> CommandResult<PathBuf> {
    if let Some(session_id) = session_id.filter(|id| !id.trim().is_empty()) {
        ensure_main_workspace_bound_for_operation(paths, state, session_id)?;
    }
    current_root(paths, state, session_id)?
        .ok_or_else(|| CommandError::ToolFailed("workspace root not selected".to_string()))
}

fn canonical_existing_dir(path: &str) -> CommandResult<PathBuf> {
    let root = PathBuf::from(path);
    let canonical = root
        .canonicalize()
        .map_err(|error| CommandError::ToolFailed(format!("workspace root: {error}")))?;
    if !canonical.is_dir() {
        return Err(CommandError::ToolFailed(
            "workspace root is not a directory".to_string(),
        ));
    }
    Ok(canonical)
}

pub(crate) fn path_inside_root(root: &Path, relative: &str) -> CommandResult<PathBuf> {
    let candidate = root.join(relative);
    // Prove the complete target against the existing physical root, including
    // the final component and any existing ancestor of a new target.
    if !crate::path_safety::contains(root, &candidate) {
        return Err(CommandError::ToolFailed("path outside workspace root".to_string()));
    }
    Ok(candidate)
}

/// Strip the Windows extended-length prefix (`\\?\` / `\\?\UNC\`) so paths
/// canonicalized by different callers compare equal. Callers mix plain and
/// `\\?\`-prefixed absolute paths for the same file; without this, applied-diff
/// records are keyed under `//?/E:/...` strings that no lookup ever matches.
fn strip_extended_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = raw.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    path.to_path_buf()
}

pub(crate) fn normalize_relative(root: &Path, path: &Path) -> String {
    let root = strip_extended_prefix(root);
    let path = strip_extended_prefix(path);
    // Preserve logical entry spelling for directory listings; only use the
    // physical identity fallback when the same root has another spelling.
    let relative = path.strip_prefix(&root).map(Path::to_path_buf).ok()
        .or_else(|| crate::path_safety::resolved_relative(&root, &path));
    relative.as_deref().unwrap_or(&path).to_string_lossy().replace('\\', "/")
}

fn write_workspace_config(paths: &CodeDwellerPaths, root: &Path) -> CommandResult<()> {
    fs::create_dir_all(&paths.config)
        .map_err(|error| CommandError::ToolFailed(format!("create config: {error}")))?;
    fs::write(
        paths.config.join(CONFIG_FILE),
        serde_json::to_vec_pretty(&json!({ "workspaceRoot": root.to_string_lossy() }))
            .map_err(|error| CommandError::ToolFailed(format!("serialize config: {error}")))?,
    )
    .map_err(|error| CommandError::ToolFailed(format!("write config: {error}")))
}

/// A folder without Git metadata is a valid workspace. Only passive Git UI
/// reads treat that absence as normal; explicit Git operations still report
/// that a repository is required. Malformed or unsafe metadata remains an error.
pub(crate) fn passive_git_available(root: &Path) -> CommandResult<bool> {
    match crate::host_git::repository_root(root) {
        Ok(_) => Ok(true),
        Err(error) if error.starts_with("not a Git worktree:") => Ok(false),
        Err(error) => Err(CommandError::GitFailed(error)),
    }
}

fn build_tree(
    root: &Path,
    pending: &BTreeMap<String, PendingDiff>,
) -> CommandResult<WorkspaceTree> {
    let has_git = passive_git_available(root)?;
    let git_stats = if has_git {
        git_diff_stats(root).map_err(CommandError::GitFailed)?
    } else {
        BTreeMap::new()
    };
    let untracked = if has_git {
        git_untracked_paths(root).map_err(CommandError::GitFailed)?
    } else {
        std::collections::HashSet::new()
    };
    let files = collect_status_files(pending, &git_stats, &untracked);
    let branch = if has_git {
        git_branch(root).map_err(CommandError::GitFailed)?
    } else {
        String::new()
    };
    let (aggregate_added, aggregate_removed) = aggregate_diff_counts(&git_stats, pending);
    let directory_stats = aggregate_directory_stats(&git_stats, pending);
    Ok(WorkspaceTree {
        root: root.to_string_lossy().to_string(),
        branch,
        files,
        aggregate_added,
        aggregate_removed,
        directory_stats,
    })
}

fn aggregate_directory_stats(
    git_stats: &BTreeMap<String, (u32, u32)>,
    pending: &BTreeMap<String, PendingDiff>,
) -> Vec<WorkspaceDirectoryStat> {
    let mut stats = BTreeMap::<String, (u32, u32, bool)>::new();
    let mut merge_path = |path: &str, added: u32, removed: u32, is_pending: bool| {
        let segments = path.split('/').filter(|segment| !segment.is_empty()).collect::<Vec<_>>();
        for depth in 1..segments.len() {
            let directory = segments[..depth].join("/");
            let entry = stats.entry(directory).or_insert((0, 0, false));
            entry.0 = entry.0.saturating_add(added);
            entry.1 = entry.1.saturating_add(removed);
            entry.2 |= is_pending;
        }
    };
    for (path, (added, removed)) in git_stats {
        merge_path(path, *added, *removed, pending.contains_key(path));
    }
    for (path, diff) in pending {
        if !git_stats.contains_key(path) {
            merge_path(path, diff.added, diff.removed, true);
        }
    }
    stats
        .into_iter()
        .map(|(path, (added, removed, pending))| WorkspaceDirectoryStat {
            path,
            added,
            removed,
            pending,
        })
        .collect()
}

fn aggregate_diff_counts(
    git_stats: &BTreeMap<String, (u32, u32)>,
    pending: &BTreeMap<String, PendingDiff>,
) -> (u32, u32) {
    let git_added = git_stats.values().map(|(added, _)| *added).sum::<u32>();
    let git_removed = git_stats.values().map(|(_, removed)| *removed).sum::<u32>();
    let pending_added = pending
        .iter()
        .filter(|(path, _)| !git_stats.contains_key(*path))
        .map(|(_, diff)| diff.added)
        .sum::<u32>();
    let pending_removed = pending
        .iter()
        .filter(|(path, _)| !git_stats.contains_key(*path))
        .map(|(_, diff)| diff.removed)
        .sum::<u32>();
    (git_added + pending_added, git_removed + pending_removed)
}

fn tree_directory_is_skipped(name: &std::ffi::OsStr) -> bool {
    let name = name.to_string_lossy();
    DEFAULT_TREE_SKIP
        .iter()
        .any(|skip| name.eq_ignore_ascii_case(skip))
}

fn workspace_file_entry(
    relative: String,
    pending: &BTreeMap<String, PendingDiff>,
    git_stats: &BTreeMap<String, (u32, u32)>,
    untracked: &std::collections::HashSet<String>,
) -> WorkspaceFileEntry {
    let pending_diff = pending.get(&relative);
    let git_diff = git_stats.get(&relative).copied().unwrap_or((0, 0));
    let has_git_diff = git_stats.contains_key(&relative);
    let is_untracked = untracked.contains(&relative);
    WorkspaceFileEntry {
        path: relative,
        added: if has_git_diff {
            git_diff.0
        } else {
            pending_diff.map(|diff| diff.added).unwrap_or(0)
        },
        removed: if has_git_diff {
            git_diff.1
        } else {
            pending_diff.map(|diff| diff.removed).unwrap_or(0)
        },
        pending: pending_diff.is_some(),
        untracked: is_untracked,
        modified: !is_untracked && (git_diff.0 > 0 || git_diff.1 > 0),
    }
}

pub(crate) fn build_directory_listing(
    root: &Path,
    relative: &str,
) -> CommandResult<WorkspaceDirectoryListing> {
    let relative = relative.trim().replace('\\', "/");
    let target = if relative.is_empty() {
        root.to_path_buf()
    } else {
        path_inside_root(root, &relative)?
    };
    let canonical_target = target
        .canonicalize()
        .map_err(|error| CommandError::ToolFailed(format!("resolve workspace directory: {error}")))?;
    if !crate::path_safety::contains(root, &canonical_target) {
        return Err(CommandError::ToolFailed(
            "workspace directory resolves outside workspace root".to_string(),
        ));
    }
    if !canonical_target.is_dir() {
        return Err(CommandError::ToolFailed(format!(
            "workspace path is not a directory: {relative}"
        )));
    }

    let mut entries = Vec::new();
    let read_dir = fs::read_dir(&canonical_target)
        .map_err(|error| CommandError::ToolFailed(format!("list workspace directory: {error}")))?;
    for entry in read_dir {
        let Ok(entry) = entry else { continue };
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(_) => continue,
        };
        let is_directory = if file_type.is_dir() {
            true
        } else if file_type.is_symlink() {
            entry.metadata().map(|metadata| metadata.is_dir()).unwrap_or(false)
        } else {
            false
        };
        // Project Root means the actual project root. Nothing is hidden here:
        // we do not know which directories a given project considers
        // important, and a browser that silently omits `node_modules`,
        // `target` or `dist` is lying about what is on disk. The listing is
        // lazy, so showing them costs a directory read the user asked for.
        if !is_directory && !file_type.is_file() && !file_type.is_symlink() {
            continue;
        }
        let entry_path = entry.path();
        let entry_relative = normalize_relative(root, &entry_path);
        if entry_relative.is_empty() {
            continue;
        }
        if is_directory {
            entries.push(WorkspaceDirectoryEntry {
                name: entry.file_name().to_string_lossy().to_string(),
                path: entry_relative,
                is_directory: true,
            });
        } else {
            entries.push(WorkspaceDirectoryEntry {
                name: entry.file_name().to_string_lossy().to_string(),
                path: entry_relative,
                is_directory: false,
            });
        }
    }
    entries.sort_by(|left, right| {
        right
            .is_directory
            .cmp(&left.is_directory)
            .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
            .then_with(|| left.name.cmp(&right.name))
    });
    Ok(WorkspaceDirectoryListing {
        path: relative,
        entries,
    })
}

fn search_workspace_files(
    root: &Path,
    query: &str,
    pending: &BTreeMap<String, PendingDiff>,
) -> CommandResult<WorkspaceFileSearchResult> {
    let query = query.trim().to_string();
    if query.is_empty() {
        return Ok(WorkspaceFileSearchResult {
            query,
            files: Vec::new(),
            directory_stats: Vec::new(),
        });
    }
    let needle = query.to_lowercase();
    let git_stats = git_diff_stats(root).map_err(CommandError::GitFailed)?;
    let untracked = git_untracked_paths(root).map_err(CommandError::GitFailed)?;
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .ignore(false)
        .git_ignore(false)
        .git_global(false)
        .git_exclude(false)
        .filter_entry(|entry| {
            entry.file_type().is_some_and(|ft| !ft.is_dir())
                || !tree_directory_is_skipped(entry.file_name())
        })
        .build();
    let mut files = Vec::new();
    for entry in walker {
        let Ok(entry) = entry else { continue };
        let Some(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let relative = normalize_relative(root, entry.path());
        if relative.is_empty() || !relative.to_lowercase().contains(&needle) {
            continue;
        }
        files.push(workspace_file_entry(relative, pending, &git_stats, &untracked));
    }
    files.sort_by(|left, right| left.path.cmp(&right.path));
    let mut matched_pending = BTreeMap::new();
    let mut matched_git = BTreeMap::new();
    for file in &files {
        if let Some(diff) = pending.get(&file.path) {
            matched_pending.insert(file.path.clone(), diff.clone());
        }
        if let Some(stat) = git_stats.get(&file.path) {
            matched_git.insert(file.path.clone(), *stat);
        }
    }
    let directory_stats = aggregate_directory_stats(&matched_git, &matched_pending);
    Ok(WorkspaceFileSearchResult {
        query,
        files,
        directory_stats,
    })
}

/// Code Mode state carries only files with source-control or staged-diff
/// significance. Filesystem browsing is served lazily by `workspace_directory`
/// instead of serializing an arbitrary flat slice of the repository on every
/// refresh.
fn collect_status_files(
    pending: &BTreeMap<String, PendingDiff>,
    git_stats: &BTreeMap<String, (u32, u32)>,
    untracked: &std::collections::HashSet<String>,
) -> Vec<WorkspaceFileEntry> {
    let mut paths = BTreeSet::new();
    paths.extend(pending.keys().cloned());
    paths.extend(git_stats.keys().cloned());
    paths.extend(untracked.iter().cloned());
    let mut files = paths
        .into_iter()
        .map(|path| workspace_file_entry(path, pending, git_stats, untracked))
        .collect::<Vec<_>>();
    files.sort_by(|left, right| {
        let left_changed = left.pending || left.added > 0 || left.removed > 0;
        let right_changed = right.pending || right.added > 0 || right.removed > 0;
        right_changed
            .cmp(&left_changed)
            .then_with(|| left.path.cmp(&right.path))
    });
    files
}

/// Untracked file paths (root-relative, `/`-separated) via
/// `git status --porcelain`. Never fabricates line counts for these — the
/// tree only surfaces the boolean `untracked` marker.
pub(crate) fn git_untracked_paths(root: &Path) -> Result<std::collections::HashSet<String>, String> {
    if !passive_git_available(root).map_err(|error| format!("{error:?}"))? {
        return Ok(std::collections::HashSet::new());
    }
    Ok(git_untracked_paths_for_scope(root, None)?.into_iter().collect())
}

pub(crate) fn git_branch(root: &Path) -> Result<String, String> {
    Ok(run_git(root, &["rev-parse", "--abbrev-ref", "HEAD"])?
        .map(|stdout| stdout.trim().to_string())
        .filter(|branch| !branch.is_empty())
        .unwrap_or_else(|| "no-git".to_string()))
}

fn git_diff_stats(root: &Path) -> Result<BTreeMap<String, (u32, u32)>, String> {
    let Some(stdout) = run_git(root, &["diff", "--relative", "--no-ext-diff", "--no-textconv", "HEAD", "--numstat", "-z", "--"])? else {
        return Ok(BTreeMap::new());
    };
    Ok(parse_git_numstat(&stdout).into_iter().map(|(path, (added, removed))| {
        (path, (added.min(u32::MAX as u64) as u32, removed.min(u32::MAX as u64) as u32))
    }).collect())
}

fn diff_counts(old_content: &str, new_content: &str) -> (u32, u32) {
    let old_lines = old_content.lines().collect::<Vec<_>>();
    let new_lines = new_content.lines().collect::<Vec<_>>();
    line_diff_counts(&old_lines, &new_lines)
}

fn apply_diff(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &CodeModeState,
    root: &Path,
    diff: PendingDiff,
    session_id: Option<&str>,
) -> CommandResult<ApplyDiffResult> {
    let target = path_inside_root(root, &diff.path)?;
    // Preserve the stored provenance from when the diff was staged, so a staged
    // edit accepted later still restores with its originating turn.
    let turn_id = diff.turn_id.clone();
    let prepared_evidence = diff.evidence.clone();
    let applied = if let Some(prepared) = prepared_evidence.as_ref() {
        apply_workspace_edit_with_prepared_evidence(
            app,
            paths,
            state,
            root,
            &target,
            diff.new_content.clone(),
            prepared,
            session_id,
        )?
    } else {
        apply_workspace_edit(
            app,
            paths,
            state,
            root,
            &target,
            diff.new_content.clone(),
            turn_id,
            session_id,
        )?
    };
    emit_code_mode_event_with_provenance(
        app,
        paths,
        "codeModeDiffAccepted",
        json!({
            "path": applied.path.clone(),
            "snapshotPath": applied.snapshot_path.clone(),
            "evidenceId": applied.evidence_id.clone(),
            "coverage": applied.evidence_id.as_ref().map(|_| "tracked"),
            "turnId": applied.turn_id.clone(),
            "hostMessageId": applied.turn_id.clone(),
            "sessionId": applied.session_id.clone(),
            "requestId": applied.request_id.clone(),
        }),
        applied.session_id.as_deref(),
        applied.request_id.as_deref(),
        applied.turn_id.as_deref(),
        applied.evidence_id.as_deref(),
    )?;
    Ok(ApplyDiffResult {
        path: applied.path,
        applied: true,
        snapshot_path: Some(applied.snapshot_path),
        tree: build_tree(root, &state.pending_diffs.lock().unwrap())?,
    })
}

pub(crate) fn apply_workspace_edit(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &CodeModeState,
    root: &Path,
    target: &Path,
    new_content: String,
    turn_id: Option<String>,
    session_id: Option<&str>,
) -> CommandResult<AppliedDiff> {
    apply_workspace_edit_with_evidence(
        app,
        paths,
        state,
        root,
        target,
        new_content,
        turn_id,
        None,
        "legacy_code_mode",
        session_id,
    )
}

/// Apply a Code Mode edit with a turn-evidence preparation barrier when the
/// caller has a real assistant-message identity.  The legacy wrapper above is
/// intentionally retained for path-ledger/maintenance callers; it never turns
/// a path-ledger record into turn undo evidence.
pub(crate) fn apply_workspace_edit_with_evidence(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &CodeModeState,
    root: &Path,
    target: &Path,
    new_content: String,
    turn_id: Option<String>,
    evidence_context: Option<&crate::turn_edits::TurnEditContext>,
    tool_name: &str,
    owner_session_id: Option<&str>,
) -> CommandResult<AppliedDiff> {
    apply_workspace_edit_internal(
        app,
        paths,
        state,
        root,
        target,
        new_content,
        turn_id,
        evidence_context,
        tool_name,
        None,
        owner_session_id,
    )
}

/// Record a workspace edit that was committed by an external atomic mutation
/// engine after exact turn evidence was prepared/finalized there. This keeps
/// the Code Mode applied-diff ledger and lifecycle events identical to the
/// single-file edit path without re-writing the file a second time.
pub(crate) fn record_committed_workspace_edit_with_evidence(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &CodeModeState,
    root: &Path,
    _target: &Path,
    before: &[u8],
    after: &[u8],
    _operation_added: u32,
    _operation_removed: u32,
    evidence_context: Option<&crate::turn_edits::TurnEditContext>,
    prepared: &crate::turn_edits::PreparedEvidenceOperation,
) -> CommandResult<AppliedDiff> {
    let request_id = evidence_context
        .and_then(|context| context.request_id.clone())
        .or_else(|| prepared.request_id.clone());
    let session_id = resolve_applied_diff_owner_session(
        None,
        evidence_context.map(|context| context.session_id.as_str()),
        Some(prepared.session_id.as_str()),
    )?;
    restore_applied_diffs(paths, state, root, session_id.as_deref());
    let display_path = prepared.path.clone();
    let snapshot_path = write_content_snapshot(paths, &display_path, before)?;
    let before_hash = content_hash(before);
    let after_hash = content_hash(after);
    let canonical_turn_id = evidence_context
        .map(|context| context.assistant_message_id.clone())
        .or_else(|| Some(prepared.assistant_message_id.clone()));
    // `added`/`removed` describe this one patch operation. Live Diff and the
    // transcript need the turn's surviving delta for the file instead: first
    // committed before -> latest committed after. The evidence record already
    // owns exactly that baseline, so publish its net counts after finalization.
    let (added, removed) = crate::turn_edits::turn_path_net_counts(
        paths,
        &prepared.evidence_id,
        &display_path,
    )
    .map_err(CommandError::ToolFailed)?;
    let applied = AppliedDiff {
        path: display_path.clone(),
        snapshot_path: snapshot_path.to_string_lossy().to_string(),
        added,
        removed,
        turn_id: canonical_turn_id.clone(),
        evidence_id: Some(prepared.evidence_id.clone()),
        request_id: request_id.clone(),
        session_id: session_id.clone(),
        applied_at: Local::now().to_rfc3339(),
        existed: prepared.before.existed,
        before_hash,
        after_hash,
    };
    // The workspace Live Diff ledger is rooted at the assigned project and
    // cannot safely make a secondary authorized folder look like that tree.
    // Exact-turn evidence still emits the transcript event and remains the
    // sole Undo authority for this file.
    if prepared.root.is_some() {
        emit_code_mode_event_with_provenance(
            app,
            paths,
            "codeModeDiffApplied",
            json!({
                "path": display_path,
                "snapshotPath": applied.snapshot_path.clone(),
                "added": added,
                "removed": removed,
                "turnId": applied.turn_id.clone(),
                "hostMessageId": applied.turn_id.clone(),
                "evidenceId": applied.evidence_id.clone(),
                "coverage": "tracked",
                "sessionId": applied.session_id.clone(),
                "requestId": applied.request_id.clone(),
                "externalRoot": true,
            }),
            applied.session_id.as_deref(),
            applied.request_id.as_deref(),
            applied.turn_id.as_deref(),
            applied.evidence_id.as_deref(),
        )?;
        return Ok(applied);
    }
    let key = applied_diff_state_key(session_id.as_deref());
    let mut by_session = state.applied_diffs.lock().unwrap();
    let records = by_session.entry(key).or_default();
    records.push(applied.clone());
    persist_applied_diff_ledger(paths, root, session_id.as_deref(), records)?;
    drop(by_session);
    emit_code_mode_event_with_provenance(
        app,
        paths,
        "codeModeDiffApplied",
        json!({
            "path": display_path,
            "snapshotPath": applied.snapshot_path.clone(),
            "added": added,
            "removed": removed,
            "turnId": applied.turn_id.clone(),
            "hostMessageId": applied.turn_id.clone(),
            "evidenceId": applied.evidence_id.clone(),
            "coverage": "tracked",
            "sessionId": applied.session_id.clone(),
            "requestId": applied.request_id.clone(),
            "appliedAt": applied.applied_at.clone(),
            "existed": applied.existed,
            "beforeHash": applied.before_hash.clone(),
            "afterHash": applied.after_hash.clone(),
        }),
        applied.session_id.as_deref(),
        applied.request_id.as_deref(),
        applied.turn_id.as_deref(),
        applied.evidence_id.as_deref(),
    )?;
    Ok(applied)
}

fn apply_workspace_edit_internal(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &CodeModeState,
    root: &Path,
    target: &Path,
    new_content: String,
    turn_id: Option<String>,
    evidence_context: Option<&crate::turn_edits::TurnEditContext>,
    tool_name: &str,
    prepared_override: Option<&crate::turn_edits::PreparedEvidenceOperation>,
    owner_session_id: Option<&str>,
) -> CommandResult<AppliedDiff> {
    let session_id = resolve_applied_diff_owner_session(
        owner_session_id,
        evidence_context.map(|context| context.session_id.as_str()),
        prepared_override.map(|prepared| prepared.session_id.as_str()),
    )?;
    // The first write after a restart must not append to an empty in-memory
    // list and replace the durable workspace history with only that record.
    restore_applied_diffs(paths, state, root, session_id.as_deref());
    let relative = normalize_relative(root, target);
    let existed = target.exists();
    let old_bytes = match fs::read(target) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => {
            return Err(CommandError::ToolFailed(format!(
                "read workspace edit base: {error}"
            )))
        }
    };
    let before_hash = content_hash(&old_bytes);
    let after_hash = content_hash(new_content.as_bytes());
    let old_content = String::from_utf8_lossy(&old_bytes);
    let (added, removed) = diff_counts(&old_content, &new_content);
    // Evidence preparation is a hard pre-mutation barrier.  If the private
    // blob/index cannot be written, the underlying Code Mode write is not run.
    if let Some(prepared) = prepared_override {
        let before_matches = prepared.before.existed == existed
            && (!existed || (prepared.before.sha256 == before_hash
                && prepared.before.byte_length == old_bytes.len() as u64));
        if !before_matches {
            crate::turn_edits::abort_operation(
                paths,
                prepared,
                "staged evidence base changed before acceptance",
            )
            .map_err(CommandError::ToolFailed)?;
            return Err(CommandError::ToolFailed(
                "staged edit base changed; refusing to overwrite newer bytes".to_string(),
            ));
        }
    }
    let prepared_evidence = if let Some(prepared) = prepared_override {
        Some(prepared.clone())
    } else {
        evidence_context
            .map(|context| {
                crate::turn_edits::prepare_operation(
                    paths,
                    context,
                    root,
                    &relative,
                    &old_bytes,
                    new_content.as_bytes(),
                    existed,
                    true,
                    tool_name,
                    added,
                    removed,
                )
                .map_err(CommandError::ToolFailed)
            })
            .transpose()?
    };
    let snapshot_path = write_content_snapshot(paths, &relative, &old_bytes)?;
    let expected = if existed {
        Some(crate::tool_loop::file_identity(target)
            .map_err(|error| CommandError::ToolFailed(error.to_string()))?)
    } else {
        None
    };
    let transaction_store = paths.cache.join("tool-loop").join("transactions");
    crate::tool_loop::commit_file_bytes(
        &transaction_store,
        target,
        new_content.as_bytes().to_vec(),
        expected.as_ref(),
    )
    .map_err(|error| CommandError::ToolFailed(error.to_string()))?;
    if let Some(prepared) = prepared_evidence.as_ref() {
        crate::turn_edits::finalize_operation(paths, prepared, new_content.as_bytes())
            .map_err(CommandError::ToolFailed)?;
    }
    if let Err(error) = crate::tool_loop::invalidate_validation_after_mutation(paths, root, "code_mode_apply_workspace_edit") {
        // The mutation already committed: the command must not report
        // failure. Mark validation stale/unknown so no later pass can
        // claim the pre-mutation evidence is still current.
        crate::tool_loop::mark_validation_stale_after_bookkeeping_failure(
            paths, root, "code_mode_apply_workspace_edit",
            &error,
        );
    }
    let evidence_id = prepared_evidence.as_ref().map(|prepared| prepared.evidence_id.clone());
    let request_id = evidence_context
        .and_then(|context| context.request_id.clone())
        .or_else(|| prepared_evidence.as_ref().and_then(|prepared| prepared.request_id.clone()));
    let canonical_turn_id = evidence_context
        .map(|context| context.assistant_message_id.clone())
        .or_else(|| prepared_evidence.as_ref().map(|prepared| prepared.assistant_message_id.clone()))
        .or(turn_id);
    let (added, removed) = if let Some(prepared) = prepared_evidence.as_ref() {
        crate::turn_edits::turn_path_net_counts(paths, &prepared.evidence_id, &relative)
            .map_err(CommandError::ToolFailed)?
    } else {
        (added, removed)
    };
    let applied = AppliedDiff {
        path: relative.clone(),
        snapshot_path: snapshot_path.to_string_lossy().to_string(),
        added,
        removed,
        turn_id: canonical_turn_id.clone(),
        evidence_id: evidence_id.clone(),
        request_id: request_id.clone(),
        session_id: session_id.clone(),
        applied_at: Local::now().to_rfc3339(),
        existed,
        before_hash,
        after_hash,
    };
    let key = applied_diff_state_key(session_id.as_deref());
    let mut by_session = state.applied_diffs.lock().unwrap();
    let records = by_session.entry(key).or_default();
    records.push(applied.clone());
    persist_applied_diff_ledger(paths, root, session_id.as_deref(), records)?;
    drop(by_session);
    emit_code_mode_event_with_provenance(
        app,
        paths,
        "codeModeDiffApplied",
        json!({
            "path": relative,
            "snapshotPath": applied.snapshot_path.clone(),
            "added": added,
            "removed": removed,
            "turnId": applied.turn_id.clone(),
            "hostMessageId": applied.turn_id.clone(),
            "evidenceId": applied.evidence_id.clone(),
            "coverage": applied.evidence_id.as_ref().map(|_| "tracked"),
            "sessionId": applied.session_id.clone(),
            "requestId": applied.request_id.clone(),
            "appliedAt": applied.applied_at.clone(),
            "existed": applied.existed,
            "beforeHash": applied.before_hash.clone(),
            "afterHash": applied.after_hash.clone(),
        }),
        applied.session_id.as_deref(),
        applied.request_id.as_deref(),
        applied.turn_id.as_deref(),
        applied.evidence_id.as_deref(),
    )?;
    Ok(applied)
}

/// Commit a staged edit using the operation that was already prepared when the
/// pending card was created.  No second operation is appended to the turn.
pub(crate) fn apply_workspace_edit_with_prepared_evidence(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &CodeModeState,
    root: &Path,
    target: &Path,
    new_content: String,
    prepared: &crate::turn_edits::PreparedEvidenceOperation,
    owner_session_id: Option<&str>,
) -> CommandResult<AppliedDiff> {
    apply_workspace_edit_internal(
        app,
        paths,
        state,
        root,
        target,
        new_content,
        Some(prepared.assistant_message_id.clone()),
        None,
        "code_mode_staging",
        Some(prepared),
        owner_session_id,
    )
}

/// Reconcile the path-ledger projection after an exact-turn Undo. The ledger
/// is not the undo authority, but leaving its rows behind would make the UI
/// claim that already-undone bytes are still pending/applied.
pub(crate) fn reconcile_applied_diff_ledger_after_turn_undo(
    paths: &CodeDwellerPaths,
    state: &CodeModeState,
    root: &Path,
    session_id: &str,
    evidence_id: &str,
    turn_paths: &[String],
) -> CommandResult<()> {
    if turn_paths.is_empty() {
        return Ok(());
    }
    restore_applied_diffs(paths, state, root, Some(session_id));
    let key = applied_diff_state_key(Some(session_id));
    let mut by_session = state.applied_diffs.lock().unwrap();
    let records = by_session.entry(key).or_default();
    records.retain(|record| record.evidence_id.as_deref() != Some(evidence_id));
    persist_applied_diff_ledger(paths, root, Some(session_id), records)
}

/// Outcome of a scoped revert: what went back, and what was deliberately left
/// alone. `skipped` is never silent — the caller surfaces it.
#[cfg(test)]
#[allow(dead_code)]
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScopedUndoResult {
    pub reverted: Vec<String>,
    /// Paths the scope edited whose ORIGINAL contents were established by an
    /// earlier writer. Undo restores a path's first snapshot, so taking one of
    /// these back also unwinds that earlier edit. Offered, not withheld: which
    /// of those edits still matters is the user's call, not this function's.
    pub shared_baseline: Vec<String>,
}

/// Undo the workspace edits made by a specific set of turns (task IDs), leaving
/// every other edit in the ledger untouched.
///
/// Undo restores a path's EARLIEST snapshot — its session baseline — not the
/// individual write being named. That is what makes a rerun clean when the run
/// touched the same file across several phases, and it is also why a path whose
/// first edit belongs to someone else is SKIPPED rather than reverted: taking it
/// back to baseline would destroy work this scope never did.
#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn undo_applied_diffs_for_turns(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &CodeModeState,
    root: &Path,
    turn_ids: &HashSet<String>,
    // Exactly the paths the caller chose. A path not in this list is left alone
    // even when the scope owns it — the choice is the user's, not this
    // function's.
    chosen: &HashSet<String>,
) -> CommandResult<ScopedUndoResult> {
    if turn_ids.is_empty() || chosen.is_empty() {
        return Ok(ScopedUndoResult::default());
    }
    let plan = applied_diff_selection_for_turns(paths, state, root, turn_ids);
    let mut result = ScopedUndoResult { reverted: Vec::new(), shared_baseline: plan.shared_baseline.clone() };
    // Anything the scope touched may be taken back when the caller asked for
    // it — including a shared baseline, whose consequence the dialog states.
    for path in plan.reverted.into_iter().chain(plan.shared_baseline) {
        if !chosen.contains(&path) {
            continue;
        }
        undo_applied_diff_inner(app, paths, state, root, &path, None)?;
        result.reverted.push(path);
    }
    Ok(result)
}

/// The same selection, computed without touching anything, so the choice can be
/// shown before it is made rather than reported after.
#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn applied_diff_selection_for_turns(
    paths: &CodeDwellerPaths,
    state: &CodeModeState,
    root: &Path,
    turn_ids: &HashSet<String>,
) -> ScopedUndoResult {
    if turn_ids.is_empty() {
        return ScopedUndoResult::default();
    }
    restore_applied_diffs(paths, state, root, None);
    let records = applied_diff_records_for_session(state, None);
    let plan = scoped_undo_selection(&records, turn_ids);
    ScopedUndoResult { reverted: plan.to_undo, shared_baseline: plan.shared_baseline }
}

#[cfg(test)]
struct ScopedUndoSelection {
    to_undo: Vec<String>,
    shared_baseline: Vec<String>,
}

/// Decide which paths a scoped revert may touch. Pure so the rule that keeps it
/// from destroying unrelated work is testable without a workspace.
#[cfg(test)]
fn scoped_undo_selection(
    records: &[AppliedDiff],
    turn_ids: &HashSet<String>,
) -> ScopedUndoSelection {
    let mut seen = HashSet::new();
    let mut selection = ScopedUndoSelection { to_undo: Vec::new(), shared_baseline: Vec::new() };
    for record in records {
        if !record
            .turn_id
            .as_deref()
            .is_some_and(|turn| turn_ids.contains(turn))
        {
            continue;
        }
        if !seen.insert(record.path.clone()) {
            continue;
        }
        // Undo restores a path's EARLIEST snapshot. When the scope owns that
        // baseline the revert is exactly this run's work. When an earlier
        // writer owns it, taking the path back unwinds that writer's edit too —
        // which is often precisely what a rerun wants (the earlier writer is
        // usually the previous run of this same plan) and occasionally not.
        // Both lists are returned so the caller can say which is which.
        let owns_baseline = records
            .iter()
            .find(|earliest| earliest.path == record.path)
            .and_then(|earliest| earliest.turn_id.as_deref())
            .is_some_and(|turn| turn_ids.contains(turn));
        if owns_baseline {
            selection.to_undo.push(record.path.clone());
        } else {
            selection.shared_baseline.push(record.path.clone());
        }
    }
    selection
}

fn safe_applied_diff_for_path_undo<'a>(
    records: &'a [AppliedDiff],
    path: &str,
) -> CommandResult<&'a AppliedDiff> {
    let mut matching = records.iter().filter(|diff| diff.path == path);
    let first = matching
        .next()
        .ok_or_else(|| CommandError::ToolFailed(format!("applied diff not found: {path}")))?;
    if matching.next().is_some() {
        return Err(CommandError::ToolFailed(format!(
            "refusing path-wide undo for {path}: multiple historical edits exist; exact-turn undo is required"
        )));
    }
    Ok(first)
}

fn ensure_paths_are_safe_to_undo(
    records: &[AppliedDiff],
    paths: &[String],
) -> CommandResult<()> {
    for path in paths {
        safe_applied_diff_for_path_undo(records, path)?;
    }
    Ok(())
}

fn undo_applied_diff_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &CodeModeState,
    root: &Path,
    path: &str,
    session_id: Option<&str>,
) -> CommandResult<AppliedDiff> {
    restore_applied_diffs(paths, state, root, session_id);
    let applied = {
        let records = applied_diff_records_for_session(state, session_id);
        safe_applied_diff_for_path_undo(&records, path)?.clone()
    };
    let target = path_inside_root(root, &applied.path)?;
    let current_bytes = fs::read(&target).unwrap_or_default();
    if applied_undo_conflicts(&applied, &current_bytes) {
        return Err(CommandError::ToolFailed(format!(
            "refusing to undo {} because it changed after the recorded write",
            applied.path
        )));
    }
    let snapshot_bytes = fs::read(&applied.snapshot_path)
        .map_err(|error| CommandError::ToolFailed(format!("read applied snapshot: {error}")))?;
    if applied.existed {
        let expected = crate::tool_loop::file_identity(&target)
            .map_err(|error| CommandError::ToolFailed(error.to_string()))?;
        let transaction_store = paths.cache.join("tool-loop").join("transactions");
        crate::tool_loop::commit_file_bytes(
            &transaction_store,
            &target,
            snapshot_bytes,
            Some(&expected),
        )
        .map_err(|error| CommandError::ToolFailed(error.to_string()))?;
    } else if target.exists() {
        fs::remove_file(&target).map_err(|error| {
            CommandError::ToolFailed(format!("remove new file on undo: {error}"))
        })?;
    }
    if let Err(error) = crate::tool_loop::invalidate_validation_after_mutation(paths, root, "code_mode_undo_workspace_edit") {
        // The mutation already committed: the command must not report
        // failure. Mark validation stale/unknown so no later pass can
        // claim the pre-mutation evidence is still current.
        crate::tool_loop::mark_validation_stale_after_bookkeeping_failure(
            paths, root, "code_mode_undo_workspace_edit",
            &error,
        );
    }
    // The file is back at its session baseline — every apply record for the
    // path is now history, not just the one whose snapshot was restored.
    let key = applied_diff_state_key(session_id);
    let mut by_session = state.applied_diffs.lock().unwrap();
    let records = by_session.entry(key).or_default();
    let remaining = records
        .iter()
        .filter(|record| record.path != applied.path)
        .cloned()
        .collect::<Vec<_>>();
    persist_applied_diff_ledger(paths, root, session_id, &remaining)?;
    *records = remaining;
    drop(by_session);
    purge_orphaned_snapshots(&paths);
    emit_code_mode_event(
        app,
        paths,
        "codeModeDiffUndone",
        json!({
            "path": applied.path,
            "snapshotPath": applied.snapshot_path,
            "existed": applied.existed,
            "turnId": applied.turn_id,
            "hostMessageId": applied.turn_id,
            "undoneAt": Local::now().to_rfc3339(),
        }),
    )?;
    Ok(applied)
}

fn content_hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn applied_undo_conflicts(applied: &AppliedDiff, current_bytes: &[u8]) -> bool {
    !applied.after_hash.is_empty() && content_hash(current_bytes) != applied.after_hash
}

fn applied_diff_ledger_path(paths: &CodeDwellerPaths) -> PathBuf {
    paths.cache.join("code-mode").join("applied-diffs.json")
}

fn workspace_identity(root: &Path) -> String {
    crate::path_safety::normalize(&strip_extended_prefix(root).to_string_lossy())
}

fn normalized_applied_diff_session_id(session_id: Option<&str>) -> Option<String> {
    session_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn resolve_applied_diff_owner_session(
    explicit_session_id: Option<&str>,
    evidence_session_id: Option<&str>,
    prepared_session_id: Option<&str>,
) -> CommandResult<Option<String>> {
    let candidates = [
        normalized_applied_diff_session_id(explicit_session_id),
        normalized_applied_diff_session_id(evidence_session_id),
        normalized_applied_diff_session_id(prepared_session_id),
    ];
    let owner = candidates.iter().flatten().next().cloned();
    if let Some(owner) = owner.as_deref() {
        if candidates
            .iter()
            .flatten()
            .any(|candidate| candidate != owner)
        {
            return Err(CommandError::ToolFailed(
                "applied diff session ownership mismatch".to_string(),
            ));
        }
    }
    Ok(owner)
}

fn applied_diff_state_key(session_id: Option<&str>) -> String {
    normalized_applied_diff_session_id(session_id)
        .unwrap_or_else(|| APPLIED_DIFF_UNSCOPED_STATE_KEY.to_string())
}

fn applied_diff_records_for_session(
    state: &CodeModeState,
    session_id: Option<&str>,
) -> Vec<AppliedDiff> {
    state
        .applied_diffs
        .lock()
        .unwrap()
        .get(&applied_diff_state_key(session_id))
        .cloned()
        .unwrap_or_default()
}

fn read_applied_diff_ledger(paths: &CodeDwellerPaths) -> Result<AppliedDiffLedger, String> {
    let path = applied_diff_ledger_path(paths);
    if !path.is_file() {
        return Ok(AppliedDiffLedger {
            version: APPLIED_DIFF_LEDGER_VERSION,
            records: Vec::new(),
        });
    }
    let bytes = fs::read(&path).map_err(|error| format!("read applied diff ledger: {error}"))?;
    let mut ledger = serde_json::from_slice::<AppliedDiffLedger>(&bytes)
        .map_err(|error| format!("parse applied diff ledger: {error}"))?;
    match ledger.version {
        APPLIED_DIFF_LEDGER_VERSION => {}
        1 => {
            // v1 keyed only by workspace path. Recover ownership only when the
            // historical AppliedDiff itself carried a real session id; truly
            // unscoped legacy records stay unscoped and are never attributed
            // to whichever new session happens to open that workspace next.
            for record in &mut ledger.records {
                if record.owner_session_id.is_none() {
                    record.owner_session_id =
                        normalized_applied_diff_session_id(record.diff.session_id.as_deref());
                }
            }
            ledger.version = APPLIED_DIFF_LEDGER_VERSION;
        }
        other => {
            return Err(format!("unsupported applied diff ledger version {other}"));
        }
    }
    Ok(ledger)
}

fn is_valid_persisted_applied_diff(
    paths: &CodeDwellerPaths,
    root: &Path,
    record: &AppliedDiff,
) -> bool {
    if path_inside_root(root, &record.path).is_err() {
        return false;
    }
    let snapshot_root = paths.snapshots.join("code-mode");
    let snapshot = strip_extended_prefix(Path::new(&record.snapshot_path));
    snapshot.is_file()
        && crate::path_safety::is_within(
            &crate::path_safety::normalize(&snapshot.to_string_lossy()),
            &crate::path_safety::normalize(&snapshot_root.to_string_lossy()),
        )
}

/// Load only records for the active workspace. Invalid records are ignored so
/// a damaged or manually edited ledger cannot make Code Mode unusable.
fn load_applied_diff_ledger(
    paths: &CodeDwellerPaths,
    root: &Path,
    session_id: Option<&str>,
) -> CommandResult<Vec<AppliedDiff>> {
    let ledger = read_applied_diff_ledger(paths)
        .map_err(|error| CommandError::ToolFailed(error.to_string()))?;
    let identity = workspace_identity(root);
    let owner_session_id = normalized_applied_diff_session_id(session_id);
    Ok(ledger
        .records
        .into_iter()
        .filter(|record| record.workspace_root == identity)
        .filter(|record| record.owner_session_id == owner_session_id)
        .filter(|record| is_valid_persisted_applied_diff(paths, root, &record.diff))
        .map(|record| record.diff)
        .collect())
}

/// Replace the active workspace's records while preserving history belonging
/// to every other workspace in the shared app-data ledger.
fn persist_applied_diff_ledger(
    paths: &CodeDwellerPaths,
    root: &Path,
    session_id: Option<&str>,
    records: &[AppliedDiff],
) -> CommandResult<()> {
    let mut ledger = read_applied_diff_ledger(paths)
        .map_err(|error| CommandError::ToolFailed(error.to_string()))?;
    let identity = workspace_identity(root);
    let owner_session_id = normalized_applied_diff_session_id(session_id);
    for record in records {
        let record_session_id = normalized_applied_diff_session_id(record.session_id.as_deref());
        if record_session_id.is_some() && record_session_id != owner_session_id {
            return Err(CommandError::ToolFailed(
                "refusing to persist applied diff under a different session owner".to_string(),
            ));
        }
    }
    ledger.records.retain(|record| {
        record.workspace_root != identity || record.owner_session_id != owner_session_id
    });
    ledger.records.extend(records.iter().cloned().map(|mut diff| {
        if diff.session_id.is_none() {
            diff.session_id = owner_session_id.clone();
        }
        PersistedAppliedDiff {
            owner_session_id: owner_session_id.clone(),
            workspace_root: identity.clone(),
            diff,
        }
    }));

    let path = applied_diff_ledger_path(paths);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| CommandError::ToolFailed(format!("create applied diff ledger: {error}")))?;
    }
    let bytes = serde_json::to_vec_pretty(&ledger)
        .map_err(|error| CommandError::ToolFailed(format!("serialize applied diff ledger: {error}")))?;
    let temp = path.with_extension(format!("json.tmp-{}", uuid::Uuid::new_v4()));
    {
        let mut file = fs::File::create(&temp)
            .map_err(|error| CommandError::ToolFailed(format!("write applied diff ledger: {error}")))?;
        file.write_all(&bytes)
            .and_then(|_| file.sync_all())
            .map_err(|error| CommandError::ToolFailed(format!("write applied diff ledger: {error}")))?;
    }
    replace_file_atomically(&temp, &path).map_err(|error| {
        let _ = fs::remove_file(&temp);
        CommandError::ToolFailed(format!("commit applied diff ledger: {error}"))
    })
}

fn restore_applied_diffs(
    paths: &CodeDwellerPaths,
    state: &CodeModeState,
    root: &Path,
    session_id: Option<&str>,
) {
    let Ok(records) = load_applied_diff_ledger(paths, root, session_id) else {
        return;
    };

    // A path whose first apply created the file started from an absent
    // baseline. If that path is absent again now, the workspace is already
    // back at that baseline and the applied-diff record has nothing left to
    // review or undo. Retire every record for that path durably so old
    // "created, later deleted" entries cannot resurrect on every restart.
    let mut first_seen = std::collections::HashSet::new();
    let mut already_at_baseline = std::collections::HashSet::new();
    for record in &records {
        if !first_seen.insert(record.path.clone()) || record.existed {
            continue;
        }
        if let Ok(target) = path_inside_root(root, &record.path) {
            if !target.exists() {
                already_at_baseline.insert(record.path.clone());
            }
        }
    }

    let records = if already_at_baseline.is_empty() {
        records
    } else {
        let reconciled = records
            .iter()
            .filter(|record| !already_at_baseline.contains(&record.path))
            .cloned()
            .collect::<Vec<_>>();
        if persist_applied_diff_ledger(paths, root, session_id, &reconciled).is_ok() {
            purge_orphaned_snapshots(paths);
            reconciled
        } else {
            records
        }
    };

    state
        .applied_diffs
        .lock()
        .unwrap()
        .insert(applied_diff_state_key(session_id), records);
}

/// Remove only Code Mode snapshot directories that are no longer referenced by
/// the durable ledger. A malformed ledger is left untouched for recovery.
pub fn purge_orphaned_snapshots(paths: &CodeDwellerPaths) {
    let dir = paths.snapshots.join("code-mode");
    // A missing ledger may represent a legacy session or an interrupted write.
    // Without a durable index we cannot prove a snapshot is orphaned, so keep
    // it for recovery instead of destroying the only undo source at startup.
    if !applied_diff_ledger_path(paths).is_file() {
        return;
    }
    let Ok(ledger) = read_applied_diff_ledger(paths) else {
        return;
    };
    let live = ledger
        .records
        .iter()
        .map(|record| strip_extended_prefix(Path::new(&record.diff.snapshot_path)))
        .filter_map(|path| {
            path.parent()
                .map(|parent| crate::path_safety::normalize(&parent.to_string_lossy()))
        })
        .collect::<std::collections::HashSet<_>>();
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let identity = crate::path_safety::normalize(&path.to_string_lossy());
        if path.is_dir() && !live.contains(&identity) {
            let _ = fs::remove_dir_all(path);
        }
    }
}

#[cfg(windows)]
fn replace_file_atomically(source: &Path, target: &Path) -> io::Result<()> {
    crate::worker_filesystem::publish_synced_metadata(source, target)
}

#[cfg(not(windows))]
fn replace_file_atomically(source: &Path, target: &Path) -> io::Result<()> {
    fs::rename(source, target)
}

fn write_content_snapshot(
    paths: &CodeDwellerPaths,
    relative: &str,
    old_bytes: &[u8],
) -> CommandResult<PathBuf> {
    let dir = paths.snapshots.join("code-mode").join(format!(
        "{}-{}",
        Local::now().format("%Y%m%d%H%M%S%3f"),
        uuid::Uuid::new_v4()
    ));
    fs::create_dir_all(&dir)
        .map_err(|error| CommandError::ToolFailed(format!("create code snapshot: {error}")))?;
    let target = dir.join("before");
    fs::write(&target, old_bytes)
        .map_err(|error| CommandError::ToolFailed(format!("write code snapshot: {error}")))?;
    fs::write(
        dir.join("metadata.json"),
        serde_json::to_vec_pretty(&json!({
            "path": relative,
            "contentPath": target.to_string_lossy(),
            "createdAt": Local::now().to_rfc3339(),
        }))
        .map_err(|error| CommandError::ToolFailed(format!("serialize snapshot: {error}")))?,
    )
    .map_err(|error| CommandError::ToolFailed(format!("write code snapshot metadata: {error}")))?;
    Ok(target)
}

pub(crate) fn emit_code_mode_event(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    event_type: &str,
    payload: serde_json::Value,
) -> CommandResult<()> {
    emit_code_mode_event_with_provenance(
        app,
        paths,
        event_type,
        payload,
        None,
        None,
        None,
        None,
    )
}

/// Code Mode lifecycle events carry the same correlation identities as the
/// tool event.  The nested payload is retained for the existing frontend
/// decoder, while the outer fields make the durable log self-describing and
/// prevent a request registry lookup from being the only source of ownership.
pub(crate) fn emit_code_mode_event_with_provenance(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    event_type: &str,
    mut payload: serde_json::Value,
    session_id: Option<&str>,
    request_id: Option<&str>,
    host_message_id: Option<&str>,
    evidence_id: Option<&str>,
) -> CommandResult<()> {
    // A later tracked file operation must not upgrade a turn that also
    // contains delegated/shell effects into a promise of complete Undo.
    if let Some(evidence_id) = evidence_id {
        if payload.get("coverage").is_some() {
            payload["coverage"] = json!(crate::turn_edits::evidence_coverage(paths, evidence_id));
        }
    }
    let mut envelope = json!({
        "codeModeEvent": event_type,
        "payload": payload,
        "timestamp": Local::now().to_rfc3339()
    });
    if let Some(object) = envelope.as_object_mut() {
        if let Some(value) = session_id {
            object.insert("sessionId".to_string(), serde_json::Value::String(value.to_string()));
        }
        if let Some(value) = request_id {
            object.insert("requestId".to_string(), serde_json::Value::String(value.to_string()));
        }
        if let Some(value) = host_message_id {
            object.insert("hostMessageId".to_string(), serde_json::Value::String(value.to_string()));
        }
        if let Some(value) = evidence_id {
            object.insert("evidenceId".to_string(), serde_json::Value::String(value.to_string()));
        }
    }
    emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::CodeWritten,
            payload: envelope,
        },
    )
}

fn run_git(root: &Path, args: &[&str]) -> Result<Option<String>, String> {
    let mut command = crate::host_git::command(root)?;
    command.env("GIT_OPTIONAL_LOCKS", "0");
    Ok(command
        .args(args)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).to_string()))
}

/// Like `run_git` but keeps git's stderr so failures (dirty checkout, bad
/// refs, ...) can be surfaced to the user instead of swallowed.
fn run_git_checked(root: &Path, args: &[&str]) -> Result<String, String> {
    let mut command = crate::host_git::command(root)?;
    command.env("GIT_OPTIONAL_LOCKS", "0");
    let output = command
        .args(args)
        .output()
        .map_err(|error| format!("failed to run git: {error}"))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).to_string());
    }
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if stderr.is_empty() {
        Err(format!(
            "git {} failed",
            args.first().copied().unwrap_or("command")
        ))
    } else {
        Err(stderr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_app_open_requires_real_contained_file_even_after_canonicalization() {
        let root = temp_dir("external-app-authorized");
        let outside = temp_dir("external-app-outside");
        write(&root, "docs/report.md", "# Report\n");
        write(&outside, "private.md", "private\n");
        let allowed = authorized_external_workspace_file(&root, "docs/report.md").unwrap();
        assert_eq!(allowed, root.join("docs/report.md").canonicalize().unwrap());
        let escape = format!("../{}/private.md", outside.file_name().unwrap().to_string_lossy());
        assert!(authorized_external_workspace_file(&root, &escape).is_err());
        assert!(authorized_external_workspace_file(&root, "missing.md").is_err());
        assert!(authorized_external_workspace_file(&root, "docs").is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.join("private.md"), root.join("linked.md")).unwrap();
            assert!(authorized_external_workspace_file(&root, "linked.md").is_err());
        }
        #[cfg(windows)]
        {
            if std::os::windows::fs::symlink_file(outside.join("private.md"), root.join("linked.md")).is_ok() {
                assert!(authorized_external_workspace_file(&root, "linked.md").is_err());
            }
        }
        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(outside);
    }

    #[test]
    fn cited_added_folder_file_requires_exact_in_root_path_and_rejects_escapes() {
        let root = temp_dir("citation-authorized");
        let outside = temp_dir("citation-unapproved");
        write(&root, "src/executor.rs", "fn execute() {}\n");
        write(&outside, "src/executor.rs", "secret\n");
        let roots = vec![crate::path_authority::AdditionalWritableRoot {
            path: root.to_string_lossy().to_string(),
            added_at: String::new(),
        }];
        let allowed = root.join("src/executor.rs");
        assert_eq!(
            authorized_added_citation_target(&allowed.to_string_lossy(), &roots).unwrap(),
            allowed.canonicalize().unwrap(),
        );
        // Nested approvals still address one exact file; prefer the narrowest
        // approved root instead of rejecting a legitimate citation.
        let mut nested_roots = roots.clone();
        nested_roots.push(crate::path_authority::AdditionalWritableRoot {
            path: root.join("src").canonicalize().unwrap().to_string_lossy().to_string(),
            added_at: String::new(),
        });
        assert_eq!(
            authorized_added_citation_target(&allowed.to_string_lossy(), &nested_roots).unwrap(),
            allowed.canonicalize().unwrap(),
        );
        assert!(authorized_added_citation_target("executor.rs", &roots).is_err());
        assert!(authorized_added_citation_target(
            &outside.join("src/executor.rs").to_string_lossy(), &roots,
        ).is_err());
        assert!(authorized_added_citation_target(
            &root.join("..").join(outside.file_name().unwrap()).join("src/executor.rs").to_string_lossy(), &roots,
        ).is_err());
        // A path in another folder with an identical basename never falls back
        // to the approved folder just because that basename exists there.
        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(outside);
    }

    #[test]
    fn user_clicked_citations_open_local_files_and_directories_without_agent_grants() {
        let _roots_guard = crate::path_authority::additional_roots_test_guard();
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        let approved = temp.path().join("approved");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&approved).unwrap();
        fs::create_dir_all(&outside).unwrap();
        write(&project, "src/local.rs", "local source");
        write(&approved, "src/App.css", "table { border-collapse: collapse; }");
        write(&outside, "src/App.css", "secret");
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"), "user-citation-view".to_string(), project.clone(),
        );
        paths.ensure_directories().unwrap();
        crate::sessions::ensure_session(&paths, "sess-user-parent", "Parent").unwrap();
        crate::sessions::set_session_workspace_root_raw(&paths, "sess-user-parent",
            Some(project.to_string_lossy().to_string())).unwrap();
        let worker = crate::sessions::create_legacy_run_session_fixture(
            &paths, "sess-user-parent", "CODING", "Inspect citation").unwrap();
        let worker_id = worker.session_id().to_string();
        crate::path_authority::reset_additional_roots_for_tests();
        crate::path_authority::load_additional_roots(&paths);
        crate::path_authority::add_additional_root_for_session(
            &paths, "sess-user-parent", &approved.to_string_lossy()).unwrap();
        let state = CodeModeState::default();
        let target = approved.join("src/App.css");
        assert_eq!(
            user_citation_target(&paths, &state, &worker_id, &target.to_string_lossy()).unwrap(),
            target.canonicalize().unwrap(),
        );
        assert!(crate::path_authority::list_additional_roots(&worker_id).is_empty(),
            "opening a user citation must not grant the worker Main's folders");
        let outside_file = outside.join("src/App.css");
        let resolved = user_citation_target(&paths, &state, &worker_id,
            &outside_file.to_string_lossy()).unwrap();
        assert_eq!(resolved, outside_file.canonicalize().unwrap());
        let preview = open_user_citation_target(&resolved, |_| panic!("file must not launch Explorer"))
            .unwrap().expect("regular file returns a preview");
        assert!(preview.read_only);
        assert_eq!(preview.content, "secret");
        let directory = user_citation_target(&paths, &state, &worker_id, &outside.to_string_lossy()).unwrap();
        assert!(open_user_citation_target(&directory, |path| {
            assert_eq!(path, outside.canonicalize().unwrap());
            Ok(())
        }).unwrap().is_none(), "directory must route to Explorer, not the file viewer");
        let relative = user_citation_target(&paths, &state, "sess-user-parent", "src/local.rs").unwrap();
        assert_eq!(relative, project.join("src/local.rs").canonicalize().unwrap());
        assert!(path_inside_root(&project.canonicalize().unwrap(), &outside_file.to_string_lossy()).is_err(),
            "workspace access still rejects a path outside the agent root");
        assert!(crate::path_authority::list_additional_roots(&worker_id).is_empty());
        assert_eq!(crate::path_authority::list_additional_roots("sess-user-parent").len(), 1);
        assert!(user_citation_target(&paths, &state, &worker_id, "App.css").is_err());
        assert!(user_citation_target(&paths, &state, "sess-unknown", &target.to_string_lossy()).is_err());
        assert!(citation_ui_allowed("main"));
        assert!(citation_ui_allowed("panel-files-test"));
        assert!(!citation_ui_allowed("panel-browser-test"));
        assert!(!citation_ui_allowed("agent-test"));
        crate::path_authority::reset_additional_roots_for_tests();
    }

    #[test]
    fn diff_counts_uses_shared_line_semantics_for_shifted_large_file() {
        let old: String = (0..1000).map(|i| format!("line {i}\n")).collect();
        let new = old.replacen("line 4\n", "inserted\nline 4\n", 1);
        assert_eq!(diff_counts(&old, &new), (1, 0));
    }

    #[test]
    fn live_diff_applied_row_reports_net_surviving_changes_not_operation_counts() {
        let root = temp_dir("live-diff-net-counts");
        let relative = "src/app.ts";
        let target = root.join(relative);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        let snapshot = root.join("turn-start.snapshot");
        let original = b"const a = 0;\nconst b = 0;\nconst c = 0;\n";
        let same_line_again = b"const a = 2;\nconst b = 0;\nconst c = 0;\n";
        let different_line_too = b"const a = 2;\nconst b = 1;\nconst c = 0;\n";
        fs::write(&snapshot, original).unwrap();
        fs::write(&target, same_line_again).unwrap();

        let record = |applied_at: &str, added: u32, removed: u32| AppliedDiff {
            path: relative.to_string(),
            snapshot_path: snapshot.to_string_lossy().to_string(),
            added,
            removed,
            turn_id: Some("assistant-turn".to_string()),
            evidence_id: Some("evidence-turn".to_string()),
            request_id: None,
            session_id: Some("session-a".to_string()),
            applied_at: applied_at.to_string(),
            existed: true,
            before_hash: content_hash(original),
            after_hash: content_hash(same_line_again),
        };
        // Deliberately nonsensical per-operation counts: the rendered board
        // must ignore them and diff the turn/session baseline against disk.
        let records = vec![record("1", 100, 100), record("2", 20, 20)];
        let visible = aggregate_applied_diffs(&root, &records);
        assert_eq!((visible[0].added, visible[0].removed), (1, 1));

        fs::write(&target, different_line_too).unwrap();
        let visible = aggregate_applied_diffs(&root, &records);
        assert_eq!((visible[0].added, visible[0].removed), (2, 2));
        let _ = fs::remove_dir_all(root);
    }

    /// Paths handed to another process shed the Windows verbatim prefix.
    /// `canonicalize` always produces it, every picked project root is
    /// canonicalized, and `git` cannot open such a path — as `-C <dir>`
    /// ("cannot change to") or as a positional operand ("Could not access").
    /// The applied-diff preview swallowed the resulting error into an empty
    /// string, so a 276-line new file rendered as "no line-level changes".
    #[test]
    #[cfg(windows)]
    fn paths_leaving_for_git_shed_the_verbatim_prefix() {
        let plain = r"E:\flint_standalone\the_cave\audit.md";
        let verbatim = format!(r"\\?\{plain}");
        assert_eq!(
            strip_verbatim(Path::new(&verbatim)),
            PathBuf::from(plain),
            "git receives a path it can open"
        );

        // A path with no prefix is already usable and must survive untouched.
        let root = PathBuf::from(r"E:\sample_project");
        assert_eq!(strip_verbatim(&root), root);
    }

    /// The applied-diff preview reconstructs its body with `git diff
    /// --no-index` between the session snapshot and the file on disk. Both are
    /// positional operands git has to open, and a picked project root makes the
    /// target `\\?\`-prefixed. This is the call that actually failed:
    /// git wrote "Could not access" to stderr and nothing to stdout, and the
    /// old code ignored both status and stderr, so a 276-line new file rendered
    /// as "No line-level changes to preview".
    #[test]
    fn no_index_preview_reads_a_verbatim_target_and_reports_real_failures() {
        let dir = temp_dir("no-index-preview");
        let before = dir.join("before");
        fs::write(&before, "").unwrap();
        let after = dir.join("after.md");
        fs::write(&after, "alpha
beta
").unwrap();

        // `temp_dir` canonicalizes, so these are already in the form a picked
        // root produces — the exact shape that broke the preview.
        let diff = git_no_index_diff(&before, &after).expect("git must reach both operands");
        assert!(diff.contains("+alpha"), "empty preview for a real change: {diff:?}");
        assert!(diff.contains("+beta"));

        // A genuinely absent operand is an error, never a silent empty diff:
        // "git could not read this" and "this file has no changes" must not
        // arrive at the UI as the same value.
        let missing = dir.join("does_not_exist.md");
        assert!(git_no_index_diff(&before, &missing).is_err());

        let _ = fs::remove_dir_all(dir);
    }

    /// End-to-end over a real repository: the "All changes" scope must return
    /// a tracked file's diff from a root in the canonical `\\?\` form that
    /// `canonicalize` produces and every picked project root carries. `git`
    /// cannot chdir to that form, so an un-stripped root turned every scope
    /// into a hard git error. There was no coverage over `run_git_checked`
    /// at all, so neither the break nor the repair was visible in the suite.
    #[test]
    fn all_changes_scope_reads_a_repo_through_a_canonicalized_root() {
        let root = temp_repo("git-diff-scope");
        write(&root, "src/app.ts", "line one
line two
line three
");

        let diff = git_diff_for_scope(&root, &GitDiffScope::All)
            .expect("canonicalized root must reach git");
        assert!(
            diff.diff.contains("+line three"),
            "tracked modification missing from the All scope: {:?}",
            diff.diff
        );

        // Untracked files must be represented as additions so a project whose
        // only change is a new file still has a reviewable All-scope diff.
        write(&root, "brand_new.md", "fresh
");
        let after = git_diff_for_scope(&root, &GitDiffScope::All).expect("still reachable");
        assert!(after.diff.contains("brand_new.md"));
        assert!(after.diff.contains("+fresh"));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn bounded_all_diff_indexes_large_untracked_files_without_body() {
        let root = temp_repo("git-diff-bounded-index");
        let source = "x".repeat(1_000_000);
        write(&root, "large.json", &source);

        let result = git_diff_page_for_scope(
            &root,
            &GitDiffScope::All,
            Some(16_384),
            None,
            &[],
        )
        .expect("bounded diff index");

        let entry = result
            .file_index
            .iter()
            .find(|entry| entry.path == "large.json")
            .expect("large file index entry");
        assert!(entry.body_omitted);
        assert_eq!(entry.status, "added");
        assert_eq!(entry.size_bytes, Some(1_000_000));
        assert_eq!(entry.added_lines, 1);
        assert!(entry.identity.as_ref().is_some_and(|identity| {
            identity.byte_length == 1_000_000 && !identity.sha256.is_empty()
        }));
        assert!(!entry.summary.is_empty());
        assert!(!result.diff.contains(&source));
        assert!(!result.complete);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn bounded_diff_reports_changed_head_with_unchanged_working_file() {
        let root = temp_repo("git-diff-head-identity");
        write(&root, "readme.md", "current\n");
        let before = git_diff_page_for_scope(&root, &GitDiffScope::All, None, None, &[]).unwrap();
        write(&root, "readme.md", "alternate\n");
        git(&root, &["add", "readme.md"]);
        git(&root, &["commit", "-m", "new baseline"]);
        write(&root, "readme.md", "current\n");
        let after = git_diff_page_for_scope(&root, &GitDiffScope::All, None, None, &[]).unwrap();
        let body = git_diff_page_for_scope(&root, &GitDiffScope::File { path: "readme.md".to_string() }, None, None, &[]).unwrap();
        assert_ne!(before.head_oid, after.head_oid);
        assert_eq!(after.head_oid, body.head_oid);
        assert_eq!(before.file_index[0].identity.as_ref().unwrap().sha256, after.file_index[0].identity.as_ref().unwrap().sha256);
        assert_eq!(before.file_index[0].added_lines, after.file_index[0].added_lines);
        assert_eq!(before.file_index[0].removed_lines, after.file_index[0].removed_lines);
        assert!(before.diff.contains("-hello"));
        assert!(body.diff.contains("-alternate"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn bounded_diff_reports_initial_baseline_without_a_commit() {
        let root = temp_dir("git-diff-initial-identity");
        git(&root, &["init", "--initial-branch=main"]);
        write(&root, "new.txt", "fresh\n");
        git(&root, &["add", "new.txt"]);
        let diff = git_diff_page_for_scope(&root, &GitDiffScope::All, None, None, &[]).unwrap();
        assert_eq!(diff.head_oid, "(initial)");
        assert!(diff.diff.contains("+fresh"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn bounded_diff_rejects_mutation_between_identity_capture_and_materialization() {
        let root = temp_repo("git-diff-identity-race");
        for scope_path in [None, Some("readme.md")] {
            write(&root, "readme.md", "captured version\n");
            let (head_oid, descriptors) = git_diff_file_descriptors(&root, scope_path, &[], true).unwrap();
            let descriptor = descriptors.iter().find(|file| file.path == "readme.md").unwrap();
            assert!(descriptor.identity.is_some());
            // Force the race deterministically, after indexing and before Git reads the body.
            write(&root, "readme.md", "changed version\n");
            match materialize_git_diff(&root, descriptor, &head_oid) {
                Err(error) => {
                    assert!(error.contains("file changed while reading diff"), "{error}");
                    assert!(error.contains("refresh/retry"), "{error}");
                    assert!(error.contains("readme.md"), "{error}");
                }
                Ok(_) => panic!("diff body was returned with a stale source identity"),
            }
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn bounded_diff_rejects_deleted_file_recreation_after_identity_capture() {
        let root = temp_repo("git-diff-deleted-identity-race");
        for scope_path in [None, Some("readme.md")] {
            fs::remove_file(root.join("readme.md")).unwrap();
            let (head_oid, descriptors) = git_diff_file_descriptors(&root, scope_path, &[], true).unwrap();
            let descriptor = descriptors.iter().find(|file| file.path == "readme.md").unwrap();
            assert_eq!(descriptor.status, "deleted");
            assert!(descriptor.identity.is_none());
            assert!(materialize_git_diff(&root, descriptor, &head_oid).is_ok());
            write(&root, "readme.md", "hello\n");
            let error = materialize_git_diff(&root, descriptor, &head_oid).err()
                .expect("a recreated file cannot return a body labelled as deleted");
            assert!(error.contains("file changed while reading diff"), "{error}");
        }
        let _ = fs::remove_dir_all(root);
    }

    /// The `+`/`-`/context lines of a diff, in order, with the structural
    /// scaffolding (file preamble, hunk headers, no-newline notes) removed.
    /// Two diffs of the same change agree on this sequence however they were
    /// paged, which is the property that matters: every source line is carried
    /// exactly once, in order.
    fn diff_source_lines(diff: &str) -> Vec<String> {
        diff.lines()
            .filter(|line| {
                !line.starts_with("diff --git ")
                    && !line.starts_with("index ")
                    && !line.starts_with("--- ")
                    && !line.starts_with("+++ ")
                    && !line.starts_with("@@")
                    && !line.starts_with('\\')
                    && !line.starts_with("new file")
                    && !line.starts_with("deleted file")
                    && !line.starts_with("old mode")
                    && !line.starts_with("new mode")
            })
            .map(|line| line.to_string())
            .collect()
    }

    /// Walks every page of one file's diff at the given page size.
    fn page_file_diff(root: &Path, path: &str, max_bytes: usize) -> Vec<String> {
        let mut cursor = None;
        let mut pages = Vec::new();
        loop {
            let page = git_diff_page_for_scope(
                root,
                &GitDiffScope::File {
                    path: path.to_string(),
                },
                Some(max_bytes),
                cursor.as_deref(),
                &[],
            )
            .expect("bounded diff page");
            assert_eq!(page.returned_bytes, page.diff.as_bytes().len() as u64);
            pages.push(page.diff.clone());
            cursor = page.next_cursor.clone();
            if cursor.is_none() {
                assert!(page.complete);
                break;
            }
            assert!(!page.complete);
            assert!(pages.len() < 10_000, "diff paging did not terminate");
        }
        pages
    }

    #[test]
    fn bounded_file_diff_pages_carry_every_source_line_exactly_once() {
        let root = temp_repo("git-diff-bounded-pages");
        let source = (0..2_000)
            .map(|index| format!("const line_{index} = '{}';", char::from_u32(0x1f980).unwrap()))
            .collect::<Vec<_>>()
            .join("\n");
        write(&root, "src/app.ts", &source);

        let pages = page_file_diff(&root, "src/app.ts", 257);
        assert!(pages.len() > 1, "a 2000-line diff must page");

        let full = git_diff_for_scope(
            &root,
            &GitDiffScope::File {
                path: "src/app.ts".to_string(),
            },
        )
        .expect("full diff for comparison");
        assert_eq!(
            pages.iter().flat_map(|page| diff_source_lines(page)).collect::<Vec<_>>(),
            diff_source_lines(&full.diff),
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn every_continuation_page_is_independently_renderable() {
        let root = temp_repo("git-diff-page-validity");
        let source = (0..400)
            .map(|index| format!("line {index}"))
            .collect::<Vec<_>>()
            .join("\n");
        write(&root, "src/app.ts", &source);
        git(&root, &["add", "."]);
        git(&root, &["commit", "-m", "base"]);
        // Small edits separated by context, so page boundaries have somewhere
        // legal to fall: one unbroken replacement is carried whole by design.
        let edited = (0..400)
            .map(|index| {
                if index % 4 == 0 {
                    format!("line {index} edited")
                } else {
                    format!("line {index}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        write(&root, "src/app.ts", &edited);

        let pages = page_file_diff(&root, "src/app.ts", 300);
        assert!(pages.len() > 2, "expected several pages, got {}", pages.len());

        for (index, page) in pages.iter().enumerate() {
            // Every page names its file and opens a hunk before any body line:
            // a fragment that began mid-hunk would render as content without a
            // position, which is what byte-offset paging used to hand over.
            assert!(
                page.contains("diff --git "),
                "page {index} does not name its file:\n{page}"
            );
            // `--- a/x` and `+++ b/x` also open with -/+, so a body line is
            // one that is not part of the file preamble.
            let first_body = page
                .lines()
                .position(|line| {
                    matches!(line.as_bytes().first(), Some(b'+' | b'-' | b' '))
                        && !line.starts_with("--- ")
                        && !line.starts_with("+++ ")
                })
                .expect("page has body lines");
            let header = page
                .lines()
                .position(|line| line.starts_with("@@"))
                .expect("page opens a hunk");
            assert!(
                header < first_body,
                "page {index} carries body lines before any hunk header:\n{page}"
            );
            // The hunk range must describe exactly the lines that follow it.
            let declared = page
                .lines()
                .filter(|line| line.starts_with("@@"))
                .count();
            assert!(declared >= 1, "page {index} declares no hunk");
        }

        let _ = fs::remove_dir_all(root);
    }

    /// A page boundary must not fall between a replacement's deletions and
    /// the additions that replace them.
    ///
    /// If it does, every source line is still carried exactly once — so
    /// reconstruction passes — but the continuation opens a fresh hunk, so the
    /// block model reads one replacement as a pure deletion followed by a pure
    /// insertion. Side-by-side alignment and word-level old↔new pairing are
    /// both computed per change block, and both then come out wrong.
    #[test]
    fn a_page_never_splits_a_replacement_block() {
        let root = temp_repo("git-diff-page-replacement");
        // Long lines so a small budget lands inside the replacement rather
        // than tidily between blocks.
        let filler = "y".repeat(120);
        let original = (0..60)
            .map(|index| format!("line {index} {filler}"))
            .collect::<Vec<_>>()
            .join("\n");
        write(&root, "src/app.ts", &original);
        git(&root, &["add", "."]);
        git(&root, &["commit", "-m", "base"]);
        // Rewrite every line: one enormous replacement run.
        let rewritten = (0..60)
            .map(|index| format!("LINE {index} {filler}"))
            .collect::<Vec<_>>()
            .join("\n");
        write(&root, "src/app.ts", &rewritten);

        for budget in [200usize, 512, 1024, 4096] {
            let pages = page_file_diff(&root, "src/app.ts", budget);
            for (index, page) in pages.iter().enumerate() {
                let body: Vec<&str> = page
                    .lines()
                    .filter(|line| {
                        !line.starts_with("diff --git ")
                            && !line.starts_with("index ")
                            && !line.starts_with("--- ")
                            && !line.starts_with("+++ ")
                            && !line.starts_with("@@")
                    })
                    .collect();
                let deletions = body.iter().filter(|line| line.starts_with('-')).count();
                let additions = body.iter().filter(|line| line.starts_with('+')).count();
                // A page that carries deletions but no additions (or the
                // reverse) has cut a replacement in half — unless it is the
                // only page, where the diff genuinely is one-sided.
                if pages.len() > 1 && deletions > 0 {
                    assert!(
                        additions > 0,
                        "budget {budget} page {index} carries deletions with no additions:\n{page}"
                    );
                }
                if pages.len() > 1 && additions > 0 {
                    assert!(
                        deletions > 0,
                        "budget {budget} page {index} carries additions with no deletions:\n{page}"
                    );
                }
            }

            // …and the lines are still all there, in order.
            let full = git_diff_for_scope(
                &root,
                &GitDiffScope::File {
                    path: "src/app.ts".to_string(),
                },
            )
            .expect("full diff");
            assert_eq!(
                pages.iter().flat_map(|page| diff_source_lines(page)).collect::<Vec<_>>(),
                diff_source_lines(&full.diff),
                "budget {budget} lost or duplicated a line",
            );
        }

        let _ = fs::remove_dir_all(root);
    }

    /// `max_bytes` is a target, not a hard bound: whole lines and whole
    /// replacements outrank it. This pins the overshoot to those two reasons
    /// rather than letting it drift.
    #[test]
    fn a_page_budget_is_a_target_that_only_structure_may_exceed() {
        assert_eq!(choose_page_cut("a\nb\nc\n", 4, true), Some(4));
        // One line longer than the budget still comes back whole.
        assert_eq!(choose_page_cut("aaaaaaaaaa\nb\n", 3, true), Some(11));
        // A cut that would land inside a replacement rewinds to its start.
        let block = " ctx\n-old a\n-old b\n+new a\n+new b\n ctx\n";
        let cut = choose_page_cut(block, 14, true).expect("a cut");
        assert_eq!(&block[..cut], " ctx\n", "the replacement moved to the next page");
        // When the replacement alone outgrows the budget it is carried whole.
        let whole = choose_page_cut("-old a\n-old b\n+new a\n+new b\n ctx\n", 8, true).expect("a cut");
        assert_eq!(whole, "-old a\n-old b\n+new a\n+new b\n".len());
    }

    #[test]
    fn a_page_never_splits_a_source_line() {
        let root = temp_repo("git-diff-page-long-line");
        let long = "x".repeat(4_000);
        write(&root, "src/app.ts", &format!("head\n{long}\ntail\n"));

        // A page budget far smaller than the line still returns whole lines.
        let pages = page_file_diff(&root, "src/app.ts", 256);
        let body: Vec<String> = pages.iter().flat_map(|page| diff_source_lines(page)).collect();
        assert!(
            body.iter().any(|line| line == &format!("+{long}")),
            "the long line came back split"
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn unicode_survives_a_page_boundary() {
        let root = temp_repo("git-diff-page-unicode");
        let source = (0..300)
            .map(|index| format!("const emoji_{index} = '🦀🌍é字';"))
            .collect::<Vec<_>>()
            .join("\n");
        write(&root, "src/app.ts", &source);

        let pages = page_file_diff(&root, "src/app.ts", 211);
        let body: Vec<String> = pages.iter().flat_map(|page| diff_source_lines(page)).collect();
        let added: Vec<&String> = body.iter().filter(|line| line.starts_with('+')).collect();
        assert_eq!(added.len(), 300);
        for line in added {
            assert!(line.contains("🦀🌍é字"), "a multi-byte line was truncated: {line}");
        }

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn the_no_newline_marker_stays_with_its_file() {
        let root = temp_repo("git-diff-page-no-newline");
        write(&root, "src/app.ts", "alpha\nbeta\nno trailing newline");

        let pages = page_file_diff(&root, "src/app.ts", 64 * 1024);
        let joined = pages.concat();
        assert!(
            joined.contains("\\ No newline at end of file"),
            "the no-newline note was dropped:\n{joined}"
        );
        // It is a note about the line above, never counted as a source line.
        assert!(diff_source_lines(&joined)
            .iter()
            .all(|line| !line.contains("No newline at end of file")));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_cursor_from_a_stale_worktree_is_refused() {
        let root = temp_repo("git-diff-page-stale-cursor");
        let source = (0..400)
            .map(|index| format!("line {index}"))
            .collect::<Vec<_>>()
            .join("\n");
        write(&root, "src/app.ts", &source);

        let first = git_diff_page_for_scope(
            &root,
            &GitDiffScope::File {
                path: "src/app.ts".to_string(),
            },
            Some(300),
            None,
            &[],
        )
        .expect("first page");
        let cursor = first.next_cursor.expect("a diff this size must continue");

        // The user keeps typing between page requests. Resuming at the old
        // byte offset would splice two different files together.
        write(&root, "src/app.ts", "totally different content\n");
        let error = git_diff_page_for_scope(
            &root,
            &GitDiffScope::File {
                path: "src/app.ts".to_string(),
            },
            Some(300),
            Some(&cursor),
            &[],
        )
        .expect_err("a stale cursor must be refused");
        assert!(
            format!("{error:?}").contains("changed since"),
            "unexpected error: {error:?}"
        );

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_forged_cursor_is_refused() {
        let root = temp_repo("git-diff-page-bad-cursor");
        write(&root, "src/app.ts", "alpha\nbeta\n");

        for forged in ["0", "1024", "v1:deadbeef:0:1:1", "garbage"] {
            let result = git_diff_page_for_scope(
                &root,
                &GitDiffScope::File {
                    path: "src/app.ts".to_string(),
                },
                Some(300),
                Some(forged),
                &[],
            );
            assert!(result.is_err(), "cursor {forged:?} was accepted");
        }

        let _ = fs::remove_dir_all(root);
    }

    use crate::paths::CodeDwellerPaths;
    use std::sync::Mutex;

    static CURRENT_ROOT_LOCK: Mutex<()> = Mutex::new(());

    // The watcher fires on every write under the root, but `DEFAULT_TREE_SKIP`
    // governed only the tree walk — so build output and git internals cost a
    // full tree + diff + status refresh for directories the workspace surfaces
    // never render. These pin which paths are worth waking the frontend for.
    #[test]
    fn watched_paths_inside_skipped_directories_are_not_visible() {
        let root = Path::new("E:\\project");
        for skipped in [
            "E:\\project\\target\\debug\\build.exe",
            "E:\\project\\src-tauri\\target\\debug\\deps\\x.rlib",
            "E:\\project\\.git\\refs\\heads\\main",
            "E:\\project\\node_modules\\pkg\\index.js",
            "E:\\project\\dist\\bundle.js",
        ] {
            assert!(
                !watched_path_is_visible(root, Path::new(skipped)),
                "{skipped} should not wake workspace surfaces"
            );
        }
    }

    #[test]
    fn creating_repository_metadata_wakes_workspace_without_watching_git_internals() {
        let root = Path::new("E:\\project");
        assert!(watched_path_is_visible(root, &root.join(".git")));
        assert!(!watched_path_is_visible(root, &root.join(".git").join("index")));
    }

    #[test]
    fn watched_source_paths_stay_visible() {
        let root = Path::new("E:\\project");
        for visible in [
            "E:\\project\\src\\App.tsx",
            "E:\\project\\src-tauri\\src\\code_mode.rs",
            "E:\\project\\Cargo.toml",
            // Matched on whole components, so a directory merely PREFIXED with
            // a skip name is still real source and must not be silenced.
            "E:\\project\\target-audience\\src\\main.rs",
            "E:\\project\\distribution\\notes.md",
        ] {
            assert!(
                watched_path_is_visible(root, Path::new(visible)),
                "{visible} should wake workspace surfaces"
            );
        }
    }

    #[test]
    fn a_skip_name_in_the_root_itself_does_not_mute_the_whole_watch() {
        // The root's own path is stripped before matching: choosing a
        // workspace that happens to live under a skip-named directory is
        // unusual, but it is the user's choice and must not silence every
        // event in it.
        let root = Path::new("E:\\stuff\\node_modules\\my-package");
        assert!(watched_path_is_visible(
            root,
            Path::new("E:\\stuff\\node_modules\\my-package\\src\\index.ts")
        ));
        assert!(!watched_path_is_visible(
            root,
            Path::new("E:\\stuff\\node_modules\\my-package\\target\\out.bin")
        ));
    }

    #[test]
    fn one_changed_root_wakes_every_subscribed_session_once() {
        let root = PathBuf::from("E:\\project");
        let subscriptions = HashMap::from([(
            root.clone(),
            HashMap::from([
                ("renderer-a:sess-main".to_string(), "sess-main".to_string()),
                ("renderer-b:sess-main".to_string(), "sess-main".to_string()),
                ("renderer-a:sess-worker".to_string(), "sess-worker".to_string()),
            ]),
        )]);

        let sessions = watch_sessions_for_changed_paths(
            &subscriptions,
            &[
                root.join("src").join("App.tsx"),
                root.join("src").join("App.tsx"),
                root.join("target").join("debug").join("ignored.obj"),
            ],
        );

        assert_eq!(
            sessions,
            HashSet::from(["sess-main".to_string(), "sess-worker".to_string()])
        );
    }

    #[test]
    fn unrelated_or_skipped_changes_do_not_wake_subscribers() {
        let root = PathBuf::from("E:\\project");
        let subscriptions = HashMap::from([(
            root.clone(),
            HashMap::from([(
                "renderer-a:sess-main".to_string(),
                "sess-main".to_string(),
            )]),
        )]);

        assert!(watch_sessions_for_changed_paths(
            &subscriptions,
            &[PathBuf::from("E:\\other\\src\\App.tsx")]
        )
        .is_empty());
        assert!(watch_sessions_for_changed_paths(
            &subscriptions,
            &[root.join("target").join("debug").join("ignored.obj")]
        )
        .is_empty());
    }

    #[test]
    fn releasing_one_renderer_consumer_keeps_another_renderer_for_the_same_session() {
        let root = PathBuf::from("E:\\project");
        let state = CodeModeState::default();
        state.watch_subscriptions.lock().unwrap().insert(
            root.clone(),
            HashMap::from([
                ("renderer-a:sess-main".to_string(), "sess-main".to_string()),
                ("renderer-b:sess-main".to_string(), "sess-main".to_string()),
            ]),
        );
        state.watch_consumer_roots.lock().unwrap().extend([
            ("renderer-a:sess-main".to_string(), root.clone()),
            ("renderer-b:sess-main".to_string(), root.clone()),
        ]);

        release_watch_consumer(&state, "renderer-a:sess-main").unwrap();

        let subscriptions = state.watch_subscriptions.lock().unwrap();
        let remaining = subscriptions.get(&root).expect("root stays subscribed");
        assert_eq!(remaining.len(), 1);
        assert_eq!(
            remaining.get("renderer-b:sess-main").map(String::as_str),
            Some("sess-main")
        );
        drop(subscriptions);
        assert!(!state
            .watch_consumer_roots
            .lock()
            .unwrap()
            .contains_key("renderer-a:sess-main"));
        assert!(state
            .watch_consumer_roots
            .lock()
            .unwrap()
            .contains_key("renderer-b:sess-main"));
    }

    fn normalized(path: &Path) -> String {
        path.canonicalize()
            .unwrap_or_else(|_| path.to_path_buf())
            .to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_ascii_lowercase()
    }

    fn command_error_text(error: CommandError) -> String {
        match error {
            CommandError::GitFailed(message) => message,
            other => format!("{other:?}"),
        }
    }

    fn git(root: &Path, args: &[&str]) {
        let mut command = Command::new("git");
        crate::windows_spawn::mark_no_window(&mut command);
        let output = command
            .arg("-c")
            .arg("maintenance.auto=0")
            .arg("-c")
            .arg("gc.auto=0")
            .arg("-C")
            .arg(strip_verbatim(root))
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed in test setup: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn write(root: &Path, relative: &str, content: &str) {
        let target = root.join(relative);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(target, content).unwrap();
    }

    fn temp_dir(label: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("cd-code-mode-{label}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    /// A repo on branch `main` with one committed file in `src/` and one at
    /// the root, both modified in the working tree.
    fn temp_repo(label: &str) -> PathBuf {
        let root = temp_dir(label);
        git(&root, &["init", "--initial-branch=main"]);
        crate::git_test_fixture::configure_fresh_repo(
            &root, &[("user.email", "test@example.com"), ("user.name", "Code Dweller Test"), ("commit.gpgsign", "false")],
            |key, value| { git(&root, &["config", key, value]); },
        );
        write(&root, "src/app.ts", "line one\nline two\n");
        write(&root, "src/util.ts", "util one\n");
        write(&root, "readme.md", "hello\n");
        git(&root, &["add", "."]);
        git(&root, &["commit", "-m", "initial"]);
        root
    }

    #[test]
    fn nested_workspace_git_diff_uses_the_same_relative_scope_for_index_and_body() {
        let root = temp_repo("nested-git-diff");
        let selected = root.join("src");
        write(&root, "src/app.ts", "line one\nline two\nthird\n");
        write(&root, "readme.md", "outside change\n");
        write(&root, "src/new [literal].txt", "new scoped file\n");
        write(&root, "outside.txt", "outside untracked\n");
        let all = git_diff_page_for_scope(&selected, &GitDiffScope::All, Some(64 * 1024), None, &[]).unwrap();
        assert_eq!(all.file_index.len(), 2, "{:?}", all.file_index);
        assert!(all.file_index.iter().any(|f| f.path == "app.ts" && f.added_lines == 1));
        assert!(all.file_index.iter().any(|f| f.path == "new [literal].txt"));
        assert!(all.diff.contains("diff --git a/app.ts b/app.ts") && all.diff.contains("+third"));
        assert!(!all.diff.contains("readme.md") && !all.diff.contains("outside.txt"));
        for file in &all.file_index {
            let page = git_diff_page_for_scope(&selected, &GitDiffScope::File { path: file.path.clone() }, None, None, &[]).unwrap();
            assert_eq!(page.file_index.len(), 1);
            assert_eq!(page.file_index[0].path, file.path);
            assert_eq!(page.file_index[0].added_lines, file.added_lines);
            assert_eq!(page.file_index[0].removed_lines, file.removed_lines);
            assert!(!page.diff.is_empty());
        }
        let tree = build_tree(&selected, &BTreeMap::new()).unwrap();
        assert!(tree.files.iter().all(|f| f.path == "app.ts" || f.path == "new [literal].txt"));
        assert_eq!(tree.aggregate_added, 1);
        let status = git_status_for_root(&selected).unwrap();
        assert_eq!((status.unstaged_count, status.untracked_count), (1, 1));
        assert_eq!(status.added_lines, Some(2));
        let action = git_action_state_for_scope(&selected, None, None, true).unwrap();
        assert!(!action.can_commit && !action.can_push);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn nested_workspace_diff_views_and_cross_boundary_renames_stay_scoped() {
        let root = temp_repo("nested-git-views");
        let selected = root.join("src");
        git(&root, &["mv", "readme.md", "src/moved.md"]);
        write(&root, "src/app.ts", "line one\nline two\nthird\n");
        git(&root, &["add", "src/app.ts"]);
        write(&root, "src/util.ts", "util one\nsecond\n");
        write(&root, "outside.txt", "untracked outside\n");
        for (view, expected) in [(GitDiffView::Uncommitted, 3), (GitDiffView::Staged, 2), (GitDiffView::Unstaged, 1)] {
            let all = git_diff_page_for_scope_view(&selected, &GitDiffScope::All, None, None, &[], view, None).unwrap();
            assert_eq!(all.file_index.len(), expected);
            assert!(all.file_index.iter().all(|f| !f.path.starts_with("src/") && f.path != "readme.md" && f.path != "outside.txt"));
            assert!(!all.diff.contains("readme.md") && !all.diff.contains("outside.txt"));
            for file in &all.file_index {
                let body = git_diff_page_for_scope_view(&selected, &GitDiffScope::File {path: file.path.clone()}, None, None, &[], view, None).unwrap();
                assert_eq!(body.file_index.len(), 1);
                assert_eq!(body.file_index[0].added_lines, file.added_lines);
                assert_eq!(body.file_index[0].removed_lines, file.removed_lines);
                assert!(!body.diff.is_empty());
            }
        }
        git(&root, &["commit", "-m", "scoped change"]);
        let committed = git_diff_page_for_scope_view(&selected, &GitDiffScope::All, None, None, &[], GitDiffView::Committed, None).unwrap();
        assert_eq!(committed.file_index.len(), 2);
        assert!(!committed.diff.contains("readme.md") && !committed.diff.contains("outside.txt"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn ordinary_folder_has_a_tree_and_becomes_a_git_workspace_after_init() {
        let root = temp_dir("ordinary-folder-git-transition");
        write(&root, "notes.txt", "unversioned work is valid\n");
        assert!(!passive_git_available(&root).unwrap());
        let tree = build_tree(&root, &BTreeMap::new()).unwrap();
        assert_eq!(tree.root, root.to_string_lossy());
        assert!(tree.branch.is_empty(), "no Git branch must be shown");
        assert_eq!((tree.aggregate_added, tree.aggregate_removed), (0, 0));

        git(&root, &["init", "--initial-branch=main"]);
        crate::git_test_fixture::configure_fresh_repo(
            &root, &[("user.email", "test@example.com"), ("user.name", "Code Dweller Test"), ("commit.gpgsign", "false")],
            |key, value| { git(&root, &["config", key, value]); },
        );
        git(&root, &["add", "notes.txt"]);
        git(&root, &["commit", "-m", "initial"]);
        assert!(passive_git_available(&root).unwrap());
        assert_eq!(build_tree(&root, &BTreeMap::new()).unwrap().branch, "main");
        assert_eq!(git_status_for_root(&root).unwrap().current_branch, "main");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn malformed_git_metadata_is_not_treated_as_an_ordinary_folder() {
        let root = temp_dir("malformed-git-metadata");
        fs::write(root.join(".git"), "invalid gitdir pointer\n").unwrap();
        assert!(build_tree(&root, &BTreeMap::new()).is_err());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn workspace_git_inspection_does_not_run_repository_fsmonitor() {
        let root = temp_repo("host-git-fsmonitor");
        let marker = root.join("fsmonitor-fired.txt");
        let script = root.join("fsmonitor");
        let marker_for_shell = strip_verbatim(&marker).to_string_lossy().replace('\\', "/");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nif [ \"$GCM_INTERACTIVE\" = \"Never\" ] && [ \"$GIT_CONFIG_NOSYSTEM\" = \"1\" ]; then printf fired > \"{marker_for_shell}\"; fi\nprintf /\n"
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let script_for_git = strip_verbatim(&script).to_string_lossy().replace('\\', "/");
        let mut config = fs::OpenOptions::new().append(true).open(root.join(".git/config")).unwrap();
        std::io::Write::write_all(&mut config, format!("\n[core]\nfsmonitor = {script_for_git}\n").as_bytes()).unwrap();
        drop(config);

        let selected = root.join("src");
        assert!(!marker.exists(), "fixture setup executed repository fsmonitor");
        let mut command = crate::host_git::command(&selected)
            .expect("host Git forces repository fsmonitor off");
        command.args(["config", "--get", "core.fsmonitor"]);
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "forced fsmonitor lookup failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "false");
        assert!(!marker.exists(), "host Git preflight executed repository fsmonitor");

        ensure_git_repo(&selected).unwrap();
        run_git_checked(&selected, &["status", "--porcelain=v2", "--branch"]).unwrap();
        git_status_for_root(&selected).unwrap();
        git_diff_stats(&selected).unwrap();
        git_untracked_paths(&selected).unwrap();
        git_branch(&selected).unwrap();
        build_tree(&selected, &BTreeMap::new()).unwrap();
        assert!(!marker.exists(), "checked Git status executed repository fsmonitor");
        assert!(!marker.exists(), "Code tree refresh executed repository fsmonitor");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn host_git_keeps_repository_fsmonitor_false_for_true_and_false_values() {
        for (index, value) in ["true", "false"].into_iter().enumerate() {
            let root = temp_repo(&format!("host-git-fsmonitor-value-{index}"));
            git(&root, &["config", "core.fsmonitor", value]);
            let mut command = crate::host_git::command(&root).unwrap();
            command.args(["config", "--get", "core.fsmonitor"]);
            let output = command.output().unwrap();
            assert!(output.status.success());
            assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "false");
            git_status_for_root(&root).unwrap();
            let _ = fs::remove_dir_all(root);
        }
    }

    #[test]
    fn host_git_accepts_linked_worktree_when_worktree_config_is_enabled_but_file_is_absent() {
        // Git for Windows still cannot discover some linked-worktree admin
        // directories beyond MAX_PATH, even with core.longpaths. Keep the
        // setup names compact; this test is about optional config authority.
        let root = temp_repo("wt-no-cfg");
        git(&root, &["config", "extensions.worktreeConfig", "true"]);

        let linked = temp_dir("wt-nc");
        fs::remove_dir_all(&linked).unwrap();
        let linked_arg = strip_verbatim(&linked).to_string_lossy().into_owned();
        git(&root, &["worktree", "add", "-b", "linked-test", &linked_arg]);

        let gitdir_pointer = fs::read_to_string(linked.join(".git")).unwrap();
        let gitdir = gitdir_pointer
            .strip_prefix("gitdir:")
            .expect("linked worktree .git must be a gitdir pointer")
            .trim();
        let gitdir = PathBuf::from(gitdir);
        assert!(
            !gitdir.join("config.worktree").exists(),
            "fixture must prove the valid Git state where worktreeConfig is enabled but this worktree has no config.worktree"
        );

        let mut command = crate::host_git::command(&linked)
            .expect("missing optional config.worktree must not make a valid linked worktree unsafe");
        command.args(["status", "--porcelain=v2", "--branch"]);
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "guarded Git status failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        drop(command);
        git_status_for_root(&linked).unwrap();

        git(&root, &["worktree", "remove", "--force", &linked_arg]);
        let _ = fs::remove_dir_all(root);
    }

    // Use an actual hook that fails if executed, not just an empty directory.
    fn write_host_git_hook_probe(root: &Path, name: &str) {
        write(root, &format!(".husky/_/{name}"), "#!/bin/sh\nprintf fired > hook-fired.txt\nexit 1\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(root.join(".husky/_").join(name), fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn host_git_accepts_worktree_hooks_path_but_still_rejects_unsafe_config() {
        let root = temp_repo("wt-cfg");
        git(&root, &["config", "extensions.worktreeConfig", "true"]);
        let linked = temp_dir("wt-c");
        fs::remove_dir_all(&linked).unwrap();
        let linked_arg = strip_verbatim(&linked).to_string_lossy().into_owned();
        git(&root, &["worktree", "add", "-b", "linked-config-test", &linked_arg]);
        write_host_git_hook_probe(&linked, "pre-commit");
        git(&linked, &["config", "--worktree", "core.hooksPath", ".husky/_"]);
        let mut command = crate::host_git::command(&linked).unwrap();
        let output = command.args(["commit", "--allow-empty", "-m", "guarded commit"]).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        drop(command);
        assert!(!linked.join("hook-fired.txt").exists());
        git_status_for_root(&linked).unwrap();
        // Worktree configuration validation must still reject executable filters.
        git(&linked, &["config", "--worktree", "filter.probe.clean", "echo unsafe"]);
        let error = match crate::host_git::command(&linked) {
            Ok(_) => panic!("unsafe worktree config must remain refused"),
            Err(error) => error,
        };
        assert!(error.contains("filter.probe.clean") && error.contains("unsafe"), "{error}");
        git(&linked, &["config", "--worktree", "--unset", "filter.probe.clean"]);
        git(&root, &["worktree", "remove", "--force", &linked_arg]);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn host_git_accepts_repository_hooks_path_without_running_hooks() {
        let root = temp_repo("host-git-hooks-path");
        write_host_git_hook_probe(&root, "pre-commit");
        git(&root, &["config", "core.hooksPath", ".husky/_"]);
        let config_before = fs::read(root.join(".git/config")).unwrap();
        git_status_for_root(&root).unwrap();
        build_tree(&root, &BTreeMap::new()).unwrap();
        let mut command = crate::host_git::command(&root).unwrap();
        let output = command.args(["commit", "--allow-empty", "-m", "guarded commit"]).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        drop(command);
        assert!(!root.join("hook-fired.txt").exists());
        assert_eq!(fs::read(root.join(".git/config")).unwrap(), config_before);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn workspace_git_inspection_still_works_for_safe_repository() {
        let root = temp_repo("host-git-safe");
        let selected = root.join("src");
        ensure_git_repo(&selected).unwrap();
        git_status_for_root(&selected).unwrap();
        git_diff_stats(&selected).unwrap();
        git_untracked_paths(&selected).unwrap();
        git_branch(&selected).unwrap();
        build_tree(&selected, &BTreeMap::new()).unwrap();
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn lazy_project_browser_shows_every_directory_in_the_project_root() {
        let root = temp_repo("lazy-project-browser");
        write(&root, ".gitignore", "the_cave/\n");
        write(&root, "the_cave/report.md", "model output\n");
        write(&root, "node_modules/pkg/index.js", "generated\n");
        let pending = BTreeMap::new();

        let root_listing = build_directory_listing(&root, "").unwrap();
        assert!(
            root_listing
                .entries
                .iter()
                .any(|entry| entry.is_directory && entry.path == "the_cave"),
            "gitignore must not hide a real project directory from Project Root"
        );
        // Project Root shows the project root. We do not know which
        // directories a given project considers important, and a browser that
        // quietly omits some of them misrepresents the filesystem.
        assert!(
            root_listing
                .entries
                .iter()
                .any(|entry| entry.is_directory && entry.path == "node_modules"),
            "Project Root must not hide directories from the user"
        );

        let cave_listing = build_directory_listing(&root, "the_cave").unwrap();
        assert!(
            cave_listing
                .entries
                .iter()
                .any(|entry| !entry.is_directory && entry.path == "the_cave/report.md")
        );

        let search = search_workspace_files(&root, "the_cave", &pending).unwrap();
        assert!(search.files.iter().any(|file| file.path == "the_cave/report.md"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn lazy_project_browser_has_no_global_600_file_cutoff() {
        let root = temp_dir("lazy-project-browser-no-cap");
        for index in 0..650 {
            write(&root, &format!("file-{index:03}.txt"), "x\n");
        }
        let listing = build_directory_listing(&root, "").unwrap();
        assert_eq!(listing.entries.len(), 650);
        assert_eq!(listing.entries.first().unwrap().path, "file-000.txt");
        assert_eq!(listing.entries.last().unwrap().path, "file-649.txt");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn all_scope_diff_excludes_generated_artifact_paths() {
        let root = temp_repo("artifact-diff-filter");
        write(&root, "metadata-offline.json", &"x".repeat(1_000_000));

        let unfiltered = git_diff_for_scope(&root, &GitDiffScope::All).unwrap();
        assert!(unfiltered.diff.contains("metadata-offline.json"));

        let filtered = git_diff_for_scope_excluding_paths(
            &root,
            &GitDiffScope::All,
            &["metadata-offline.json".to_string()],
        )
        .unwrap();
        assert!(!filtered.diff.contains("metadata-offline.json"));

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn current_root_defaults_to_paths_source_root_when_no_config_exists() {
        let _guard = CURRENT_ROOT_LOCK.lock().unwrap();
        let data_root = temp_dir("workspace-config-data");
        let source_root = temp_dir("workspace-config-source");
        let paths = CodeDwellerPaths::from_roots(
            data_root.clone(),
            "test".to_string(),
            source_root.clone(),
        );
        let state = CodeModeState::default();

        let resolved = current_root(&paths, &state, None)
            .unwrap()
            .expect("source root fallback");

        assert_eq!(normalized(&resolved), normalized(&source_root));

        let _ = fs::remove_dir_all(data_root);
        let _ = fs::remove_dir_all(source_root);
    }

    #[test]
    fn read_only_project_root_resolution_does_not_bind_session() {
        let data_root = temp_dir("workspace-read-only-data");
        let source_root = temp_dir("workspace-read-only-source");
        let project_root = temp_dir("workspace-read-only-project");
        let paths = CodeDwellerPaths::from_roots(
            data_root.clone(),
            "test".to_string(),
            source_root.clone(),
        );
        paths.ensure_directories().unwrap();
        let session_id = "sess-read-only-project-root";
        crate::sessions::ensure_session(&paths, session_id, "Main").unwrap();
        crate::sessions::set_session_workspace_root_raw(
            &paths,
            session_id,
            Some(project_root.to_string_lossy().to_string()),
        )
        .unwrap();
        let policy = crate::workspace_assignment::workspace_status_for_session(&paths, session_id)
            .unwrap()
            .policy
            .unwrap();
        crate::workspace_assignment::update_session_workspace_policy(
            &paths,
            session_id,
            policy.revision,
            true,
            policy.isolate_mutating_subagents,
        )
        .unwrap();
        let state = CodeModeState::default();
        state
            .workspace_roots
            .lock()
            .unwrap()
            .insert(session_id.to_string(), Some(project_root.clone()));

        let before = crate::workspace_assignment::workspace_status_for_session(&paths, session_id)
            .unwrap();
        assert!(!before.policy.as_ref().unwrap().bound);
        assert!(before.assignment.is_none());

        let resolved = read_only_root(&paths, &state, Some(session_id)).unwrap();
        assert_eq!(normalized(&resolved), normalized(&project_root));

        let after = crate::workspace_assignment::workspace_status_for_session(&paths, session_id)
            .unwrap();
        assert!(!after.policy.as_ref().unwrap().bound);
        assert!(after.assignment.is_none());

        let _ = fs::remove_dir_all(data_root);
        let _ = fs::remove_dir_all(source_root);
        let _ = fs::remove_dir_all(project_root);
    }

    #[test]
    fn just_chatting_read_only_tree_uses_only_the_cave_before_first_turn() {
        let data_root = temp_dir("just-chatting-project-panel-data");
        let source_root = temp_dir("just-chatting-project-panel-source");
        let paths = CodeDwellerPaths::from_roots(
            data_root.clone(), "test".to_string(), source_root.clone(),
        );
        paths.ensure_directories().unwrap();
        write(&source_root, "source-only.txt", "not part of Just Chatting");
        write(&paths.the_cave, "cave-only.md", "just chatting file");
        let session_id = "sess-just-chatting-project-panel";
        crate::sessions::ensure_session(&paths, session_id, "Main").unwrap();
        crate::sessions::select_session_just_chatting(&paths, session_id).unwrap();
        let state = CodeModeState::default();

        assert!(picker_root_for_session(&paths, &state, Some(session_id)).is_none());
        let resolved = read_only_root(&paths, &state, Some(session_id)).unwrap();
        assert_eq!(normalized(&resolved), normalized(&paths.the_cave));
        let listing = build_directory_listing(&resolved, "").unwrap();
        assert!(listing.entries.iter().any(|entry| entry.path == "cave-only.md"));
        assert!(!listing.entries.iter().any(|entry| entry.path == "source-only.txt"));
        let status = crate::workspace_assignment::workspace_status_for_session(&paths, session_id).unwrap();
        assert!(status.assignment.is_none(), "browsing must not bind a Main workspace");
        assert!(!status.policy.unwrap().bound);

        crate::workspace_assignment::bind_session_for_project_operation(
            &paths, session_id, Some(&paths.the_cave.to_string_lossy()),
            crate::workspace_assignment::ProjectOperation::MainTurn,
        ).unwrap();
        assert!(picker_root_for_session(&paths, &state, Some(session_id)).is_none());
        assert_eq!(normalized(&read_only_root(&paths, &state, Some(session_id)).unwrap()), normalized(&paths.the_cave));

        let _ = fs::remove_dir_all(data_root);
        let _ = fs::remove_dir_all(source_root);
    }

    #[test]
    fn session_root_lookup_does_not_inherit_another_sessions_picker() {
        let data_root = temp_dir("workspace-session-root-data");
        let source_root = temp_dir("workspace-session-root-source");
        let root_a = temp_dir("workspace-session-root-a");
        let paths = CodeDwellerPaths::from_roots(
            data_root.clone(),
            "test".to_string(),
            source_root.clone(),
        );
        let state = CodeModeState::default();
        state
            .workspace_roots
            .lock()
            .unwrap()
            .insert("session-a".to_string(), Some(root_a.clone()));
        state
            .workspace_roots
            .lock()
            .unwrap()
            .insert("session-b".to_string(), None);

        assert_eq!(chosen_root_for_session(&paths, &state, Some("session-a")), Some(root_a.clone()));
        assert_eq!(chosen_root_for_session(&paths, &state, Some("session-b")), None);
        assert_eq!(
            workspace_root_for_session(&paths, &state, Some("session-b")).unwrap(),
            source_root
        );

        let _ = fs::remove_dir_all(data_root);
        let _ = fs::remove_dir_all(source_root);
        let _ = fs::remove_dir_all(root_a);
    }

    #[test]
    fn artifact_preview_allows_only_its_persisted_session_project_or_app_roots() {
        let data_root = temp_dir("artifact-preview-data");
        let source_root = temp_dir("artifact-preview-source");
        let project_a = temp_dir("artifact-preview-project-a");
        let project_b = temp_dir("artifact-preview-project-b");
        let paths = CodeDwellerPaths::from_roots(
            data_root.clone(),
            "test".to_string(),
            source_root.clone(),
        );
        paths.ensure_directories().unwrap();
        let owner = "sess-artifact-owner-a";
        let other = "sess-artifact-owner-b";
        for (session_id, root) in [(owner, &project_a), (other, &project_b)] {
            crate::sessions::ensure_session(&paths, session_id, "Main").unwrap();
            crate::sessions::set_session_workspace_root_raw(
                &paths,
                session_id,
                Some(root.to_string_lossy().to_string()),
            )
            .unwrap();
        }
        write(&project_a, "handoff/report.md", "authorized report");
        write(&project_b, "handoff/report.md", "other session report");
        write(&paths.the_cave, "generated.md", "app output");
        let own_report = project_a.join("handoff/report.md");
        let other_report = project_b.join("handoff/report.md");
        let own_text = own_report.to_string_lossy();
        let other_text = other_report.to_string_lossy();

        assert_eq!(
            artifact_within_output_roots(&paths, &own_text, Some(owner)).unwrap(),
            own_report.canonicalize().unwrap(),
        );
        assert_eq!(
            artifact_within_output_roots(&paths, &paths.the_cave.join("generated.md").to_string_lossy(), Some(other)).unwrap(),
            paths.the_cave.join("generated.md").canonicalize().unwrap(),
        );
        assert!(artifact_within_output_roots(&paths, &own_text, Some(other)).is_err());
        assert!(artifact_within_output_roots(&paths, &other_text, Some(owner)).is_err());
        assert!(artifact_within_output_roots(&paths, &own_text, None).is_err());
        assert!(artifact_within_output_roots(&paths, &own_text, Some("sess-not-found")).is_err());
        assert!(artifact_within_output_roots(&paths, "handoff/report.md", Some(owner)).is_err());
        assert!(artifact_within_output_roots(
            &paths,
            &project_a.join("..")
                .join(project_b.file_name().unwrap())
                .join("handoff/report.md").to_string_lossy(),
            Some(owner),
        ).is_err());

        let _ = fs::remove_dir_all(data_root);
        let _ = fs::remove_dir_all(source_root);
        let _ = fs::remove_dir_all(project_a);
        let _ = fs::remove_dir_all(project_b);
    }

    #[test]
    fn artifact_preview_rejects_a_symlink_outside_the_sessions_project() {
        let data_root = temp_dir("artifact-symlink-data");
        let source_root = temp_dir("artifact-symlink-source");
        let project_root = temp_dir("artifact-symlink-project");
        let outside = temp_dir("artifact-symlink-outside");
        let paths = CodeDwellerPaths::from_roots(
            data_root.clone(),
            "test".to_string(),
            source_root.clone(),
        );
        paths.ensure_directories().unwrap();
        let owner = "sess-artifact-symlink-owner";
        crate::sessions::ensure_session(&paths, owner, "Main").unwrap();
        crate::sessions::set_session_workspace_root_raw(
            &paths, owner, Some(project_root.to_string_lossy().to_string()),
        ).unwrap();
        write(&outside, "private.md", "outside project");
        let link = project_root.join("linked.md");
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(outside.join("private.md"), &link);
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(outside.join("private.md"), &link);
        if linked.is_ok() {
            assert!(artifact_within_output_roots(&paths, &link.to_string_lossy(), Some(owner)).is_err());
        } // Windows may deny symlink creation without Developer Mode.

        let _ = fs::remove_dir_all(data_root);
        let _ = fs::remove_dir_all(source_root);
        let _ = fs::remove_dir_all(project_root);
        let _ = fs::remove_dir_all(outside);
    }

    /// An incognito chat is a live session with a runtime id, but it has no
    /// session file to hold a root. It worked against the picker before it was
    /// given that id and must keep doing so — the id exists to fix ownership,
    /// not to move the workspace out from under the user.
    #[test]
    fn an_incognito_session_keeps_the_picker_root() {
        let data_root = temp_dir("workspace-incognito-data");
        let source_root = temp_dir("workspace-incognito-source");
        let picked = temp_dir("workspace-incognito-picked");
        let paths = CodeDwellerPaths::from_roots(
            data_root.clone(),
            "test".to_string(),
            source_root.clone(),
        );
        let state = CodeModeState::default();
        *state.workspace_root.lock().unwrap() = Some(picked.clone());

        // Unscoped and incognito agree, because they are the same user at the
        // same picker.
        assert_eq!(chosen_root_for_session(&paths, &state, None), Some(picked.clone()));
        assert_eq!(
            chosen_root_for_session(&paths, &state, Some("incognito-1")),
            Some(picked.clone())
        );
        assert_eq!(
            chosen_root_for_session(&paths, &state, Some("incognito-12")),
            Some(picked.clone())
        );

        // A named session with no root of its own still does NOT inherit it.
        assert_eq!(chosen_root_for_session(&paths, &state, Some("sess-new")), None);

        // An explicit incognito root still wins over the picker.
        state
            .workspace_roots
            .lock()
            .unwrap()
            .insert("incognito-1".to_string(), None);
        assert_eq!(chosen_root_for_session(&paths, &state, Some("incognito-1")), None);

        let _ = fs::remove_dir_all(data_root);
        let _ = fs::remove_dir_all(source_root);
        let _ = fs::remove_dir_all(picked);
    }

    #[test]
    fn only_generated_incognito_ids_are_treated_as_incognito() {
        assert!(is_incognito_session_id("incognito-1"));
        assert!(is_incognito_session_id("incognito-4096"));
        // Near-misses must not borrow the picker: a real session id that merely
        // starts with the word is still a real session.
        assert!(!is_incognito_session_id("incognito-"));
        assert!(!is_incognito_session_id("incognito-a"));
        assert!(!is_incognito_session_id("incognito-1a"));
        assert!(!is_incognito_session_id("sess-incognito-1"));
        assert!(!is_incognito_session_id("sess-1786240458008440100"));
    }

    #[test]
    fn scoped_revert_touches_only_paths_whose_baseline_the_scope_owns() {
        let record = |path: &str, turn: &str| AppliedDiff {
            path: path.to_string(),
            snapshot_path: format!("snapshot-{path}-{turn}"),
            added: 1,
            removed: 0,
            turn_id: Some(turn.to_string()),
            evidence_id: None,
            request_id: None,
            session_id: None,
            applied_at: "2026-08-03T00:00:00Z".to_string(),
            existed: true,
            before_hash: String::new(),
            after_hash: String::new(),
        };
        // run.ts: created by the run and edited twice more by it — revertable
        //         outright, and listed once, not once per write.
        // shared.ts: an earlier turn established the baseline, so taking it back
        //         unwinds that turn's edit too. Reported separately so the
        //         caller can say so, not withheld.
        // other.ts: outside the scope entirely — not considered at all.
        let records = vec![
            record("shared.ts", "task-earlier"),
            record("run.ts", "task-a"),
            record("run.ts", "task-b"),
            record("shared.ts", "task-b"),
            record("other.ts", "task-elsewhere"),
            record("run.ts", "task-a"),
        ];
        let scope = HashSet::from(["task-a".to_string(), "task-b".to_string()]);
        let selection = scoped_undo_selection(&records, &scope);
        assert_eq!(selection.to_undo, vec!["run.ts".to_string()]);
        assert_eq!(selection.shared_baseline, vec!["shared.ts".to_string()]);
    }

    #[test]
    fn scoped_revert_with_an_empty_scope_selects_nothing() {
        let records = vec![AppliedDiff {
            path: "run.ts".to_string(),
            snapshot_path: "snapshot".to_string(),
            added: 1,
            removed: 0,
            turn_id: Some("task-a".to_string()),
            evidence_id: None,
            request_id: None,
            session_id: None,
            applied_at: "2026-08-03T00:00:00Z".to_string(),
            existed: false,
            before_hash: String::new(),
            after_hash: String::new(),
        }];
        let selection = scoped_undo_selection(&records, &HashSet::new());
        assert!(selection.to_undo.is_empty() && selection.shared_baseline.is_empty());
    }

    #[test]
    fn undo_guard_allows_the_recorded_result_but_rejects_later_edits() {
        let expected = b"agent result\n";
        let applied = AppliedDiff {
            path: "src/app.ts".to_string(),
            snapshot_path: "snapshot".to_string(),
            added: 1,
            removed: 1,
            turn_id: Some("task-1".to_string()),
            evidence_id: None,
            request_id: None,
            session_id: None,
            applied_at: "2026-07-13T00:00:00Z".to_string(),
            existed: true,
            before_hash: content_hash(b"before\n"),
            after_hash: content_hash(expected),
        };

        assert!(!applied_undo_conflicts(&applied, expected));
        assert!(applied_undo_conflicts(&applied, b"user changed this later\n"));
    }

    #[test]
    fn path_wide_undo_refuses_later_edits_to_the_same_file() {
        let record = |turn: &str, before: &[u8], after: &[u8]| AppliedDiff {
            path: "file.ts".to_string(),
            snapshot_path: format!("snapshot-{turn}"),
            added: 1,
            removed: 1,
            turn_id: Some(turn.to_string()),
            evidence_id: None,
            request_id: None,
            session_id: None,
            applied_at: "2026-09-25T00:00:00Z".to_string(),
            existed: true,
            before_hash: content_hash(before),
            after_hash: content_hash(after),
        };
        let records = vec![
            record("turn-a", b"v1", b"v2"),
            record("turn-b", b"v2", b"v3"),
        ];

        assert!(!applied_undo_conflicts(&records[1], b"v3"));
        let error = safe_applied_diff_for_path_undo(&records, "file.ts")
            .expect_err("path-wide Undo must not choose one record from ambiguous history");
        assert!(format!("{error:?}").contains("exact-turn undo is required"));
        let mut records_with_other = records;
        let other = AppliedDiff {
            path: "other.ts".to_string(),
            ..records_with_other[0].clone()
        };
        records_with_other.push(other);
        assert!(ensure_paths_are_safe_to_undo(
            &records_with_other,
            &["other.ts".to_string(), "file.ts".to_string()]
        )
        .is_err());
    }

    #[test]
    fn applied_diff_ledger_survives_restart_and_is_workspace_scoped() {
        let data_root = temp_dir("applied-ledger-data");
        let workspace_root = temp_dir("applied-ledger-workspace");
        let other_workspace_root = temp_dir("applied-ledger-other-workspace");
        let paths = CodeDwellerPaths::from_roots(
            data_root.clone(),
            "test".to_string(),
            workspace_root.clone(),
        );
        let snapshot = paths
            .snapshots
            .join("code-mode")
            .join("record-1")
            .join("before");
        fs::create_dir_all(snapshot.parent().unwrap()).unwrap();
        fs::write(&snapshot, b"before\n").unwrap();
        let record = AppliedDiff {
            path: "new.md".to_string(),
            snapshot_path: snapshot.to_string_lossy().to_string(),
            added: 1,
            removed: 0,
            turn_id: Some("task-persisted".to_string()),
            evidence_id: None,
            request_id: None,
            session_id: None,
            applied_at: "2026-07-31T11:31:11Z".to_string(),
            existed: false,
            before_hash: content_hash(b""),
            after_hash: content_hash(b"created\n"),
        };

        persist_applied_diff_ledger(&paths, &workspace_root, None, &[record.clone()]).unwrap();

        let reloaded = load_applied_diff_ledger(&paths, &workspace_root, None).unwrap();
        assert_eq!(reloaded, vec![record]);
        assert!(!applied_undo_conflicts(&reloaded[0], b"created\n"));
        assert!(applied_undo_conflicts(&reloaded[0], b"edited after restart\n"));
        assert_eq!(
            crate::turn_edits::undo_evidence(&paths, "session-a", "legacy-path-record")
                .unwrap()
                .status,
            crate::turn_edits::TurnUndoStatus::NotFound,
            "legacy path-ledger records are not turn evidence"
        );
        assert!(load_applied_diff_ledger(&paths, &other_workspace_root, None)
            .unwrap()
            .is_empty());

        let _ = fs::remove_dir_all(data_root);
        let _ = fs::remove_dir_all(workspace_root);
        let _ = fs::remove_dir_all(other_workspace_root);
    }

    #[test]
    fn applied_diff_ledger_isolated_by_session_even_in_same_workspace() {
        let data_root = temp_dir("applied-ledger-session-data");
        let workspace_root = temp_dir("applied-ledger-session-workspace");
        let paths = CodeDwellerPaths::from_roots(
            data_root.clone(),
            "test".to_string(),
            workspace_root.clone(),
        );
        let snapshot_a = paths
            .snapshots
            .join("code-mode")
            .join("session-a")
            .join("before");
        let snapshot_b = paths
            .snapshots
            .join("code-mode")
            .join("session-b")
            .join("before");
        for snapshot in [&snapshot_a, &snapshot_b] {
            fs::create_dir_all(snapshot.parent().unwrap()).unwrap();
            fs::write(snapshot, b"before\n").unwrap();
        }
        let record = |path: &str, snapshot: &Path, session: &str| AppliedDiff {
            path: path.to_string(),
            snapshot_path: snapshot.to_string_lossy().to_string(),
            added: 1,
            removed: 0,
            turn_id: None,
            evidence_id: None,
            request_id: None,
            session_id: Some(session.to_string()),
            applied_at: "2026-10-03T00:00:00Z".to_string(),
            existed: true,
            before_hash: content_hash(b"before\n"),
            after_hash: content_hash(b"after\n"),
        };
        let record_a = record("a.md", &snapshot_a, "session-a");
        let record_b = record("b.md", &snapshot_b, "session-b");

        persist_applied_diff_ledger(
            &paths,
            &workspace_root,
            Some("session-a"),
            &[record_a.clone()],
        )
        .unwrap();
        persist_applied_diff_ledger(
            &paths,
            &workspace_root,
            Some("session-b"),
            &[record_b.clone()],
        )
        .unwrap();

        assert_eq!(
            load_applied_diff_ledger(&paths, &workspace_root, Some("session-a")).unwrap(),
            vec![record_a.clone()]
        );
        assert_eq!(
            load_applied_diff_ledger(&paths, &workspace_root, Some("session-b")).unwrap(),
            vec![record_b.clone()]
        );
        assert!(load_applied_diff_ledger(&paths, &workspace_root, Some("session-new"))
            .unwrap()
            .is_empty());

        let state = CodeModeState::default();
        restore_applied_diffs(&paths, &state, &workspace_root, Some("session-a"));
        restore_applied_diffs(&paths, &state, &workspace_root, Some("session-b"));
        assert_eq!(applied_diff_records_for_session(&state, Some("session-a")), vec![record_a]);
        assert_eq!(
            applied_diff_records_for_session(&state, Some("session-b")),
            vec![record_b.clone()]
        );
        assert!(applied_diff_records_for_session(&state, Some("session-new")).is_empty());

        let acknowledged = acknowledge_applied_diff_inner(
            &paths,
            &state,
            &workspace_root,
            "a.md",
            Some("session-a"),
        )
        .unwrap();
        assert!(acknowledged.is_empty());
        assert!(load_applied_diff_ledger(&paths, &workspace_root, Some("session-a"))
            .unwrap()
            .is_empty());
        assert_eq!(
            load_applied_diff_ledger(&paths, &workspace_root, Some("session-b")).unwrap(),
            vec![record_b]
        );
        assert!(!snapshot_a.parent().unwrap().exists());
        assert!(snapshot_b.is_file());

        let _ = fs::remove_dir_all(data_root);
        let _ = fs::remove_dir_all(workspace_root);
    }

    #[test]
    fn legacy_workspace_only_ledger_never_rehydrates_into_a_new_session() {
        let data_root = temp_dir("applied-ledger-v1-data");
        let workspace_root = temp_dir("applied-ledger-v1-workspace");
        let paths = CodeDwellerPaths::from_roots(
            data_root.clone(),
            "test".to_string(),
            workspace_root.clone(),
        );
        let owned_snapshot = paths
            .snapshots
            .join("code-mode")
            .join("legacy-owned")
            .join("before");
        let unscoped_snapshot = paths
            .snapshots
            .join("code-mode")
            .join("legacy-unscoped")
            .join("before");
        for snapshot in [&owned_snapshot, &unscoped_snapshot] {
            fs::create_dir_all(snapshot.parent().unwrap()).unwrap();
            fs::write(snapshot, b"before\n").unwrap();
        }
        let owned = AppliedDiff {
            path: "owned.md".to_string(),
            snapshot_path: owned_snapshot.to_string_lossy().to_string(),
            added: 1,
            removed: 0,
            turn_id: None,
            evidence_id: None,
            request_id: None,
            session_id: Some("session-old".to_string()),
            applied_at: "2026-10-02T00:00:00Z".to_string(),
            existed: true,
            before_hash: content_hash(b"before\n"),
            after_hash: content_hash(b"after\n"),
        };
        let unscoped = AppliedDiff {
            path: "legacy.md".to_string(),
            snapshot_path: unscoped_snapshot.to_string_lossy().to_string(),
            session_id: None,
            ..owned.clone()
        };
        let ledger_path = applied_diff_ledger_path(&paths);
        fs::create_dir_all(ledger_path.parent().unwrap()).unwrap();
        let legacy = AppliedDiffLedger {
            version: 1,
            records: vec![
                PersistedAppliedDiff {
                    owner_session_id: None,
                    workspace_root: workspace_identity(&workspace_root),
                    diff: owned.clone(),
                },
                PersistedAppliedDiff {
                    owner_session_id: None,
                    workspace_root: workspace_identity(&workspace_root),
                    diff: unscoped.clone(),
                },
            ],
        };
        fs::write(&ledger_path, serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();

        assert_eq!(
            load_applied_diff_ledger(&paths, &workspace_root, Some("session-old")).unwrap(),
            vec![owned]
        );
        assert!(load_applied_diff_ledger(&paths, &workspace_root, Some("session-new"))
            .unwrap()
            .is_empty());
        assert_eq!(
            load_applied_diff_ledger(&paths, &workspace_root, None).unwrap(),
            vec![unscoped]
        );

        let migrated = read_applied_diff_ledger(&paths).unwrap();
        assert_eq!(migrated.version, APPLIED_DIFF_LEDGER_VERSION);
        assert_eq!(migrated.records[0].owner_session_id.as_deref(), Some("session-old"));
        assert!(migrated.records[1].owner_session_id.is_none());

        let _ = fs::remove_dir_all(data_root);
        let _ = fs::remove_dir_all(workspace_root);
    }

    #[test]
    fn staged_applied_diff_cannot_cross_session_ownership() {
        assert!(resolve_applied_diff_owner_session(
            Some("session-new"),
            None,
            Some("session-old"),
        )
        .is_err());
        assert_eq!(
            resolve_applied_diff_owner_session(
                Some("session-a"),
                Some("session-a"),
                Some("session-a"),
            )
            .unwrap()
            .as_deref(),
            Some("session-a")
        );
    }

    #[test]
    fn acknowledging_applied_diff_is_durable_and_does_not_touch_the_workspace_file() {
        let data_root = temp_dir("applied-ledger-ack-data");
        let workspace_root = temp_dir("applied-ledger-ack-workspace");
        let paths = CodeDwellerPaths::from_roots(
            data_root.clone(),
            "test".to_string(),
            workspace_root.clone(),
        );
        let snapshot = paths
            .snapshots
            .join("code-mode")
            .join("ack-record")
            .join("before");
        fs::create_dir_all(snapshot.parent().unwrap()).unwrap();
        fs::write(&snapshot, b"before\n").unwrap();
        fs::write(workspace_root.join("kept.html"), b"after\n").unwrap();
        let record = AppliedDiff {
            path: "kept.html".to_string(),
            snapshot_path: snapshot.to_string_lossy().to_string(),
            added: 10,
            removed: 0,
            turn_id: Some("turn-ack".to_string()),
            evidence_id: None,
            request_id: None,
            session_id: None,
            applied_at: "2026-10-02T00:00:00Z".to_string(),
            existed: true,
            before_hash: content_hash(b"before\n"),
            after_hash: content_hash(b"after\n"),
        };
        persist_applied_diff_ledger(&paths, &workspace_root, None, &[record]).unwrap();

        let state = CodeModeState::default();
        let acknowledged = acknowledge_applied_diff_inner(
            &paths,
            &state,
            &workspace_root,
            "kept.html",
            None,
        )
        .unwrap();

        assert!(acknowledged.is_empty());
        assert!(load_applied_diff_ledger(&paths, &workspace_root, None).unwrap().is_empty());
        assert_eq!(fs::read(workspace_root.join("kept.html")).unwrap(), b"after\n");
        assert!(!snapshot.parent().unwrap().exists(), "orphaned undo snapshot should be purged");

        let _ = fs::remove_dir_all(data_root);
        let _ = fs::remove_dir_all(workspace_root);
    }

    #[test]
    fn restart_reconciliation_retires_created_file_that_is_already_absent() {
        let data_root = temp_dir("applied-ledger-missing-created-data");
        let workspace_root = temp_dir("applied-ledger-missing-created-workspace");
        let paths = CodeDwellerPaths::from_roots(
            data_root.clone(),
            "test".to_string(),
            workspace_root.clone(),
        );
        let snapshot = paths
            .snapshots
            .join("code-mode")
            .join("missing-created")
            .join("before");
        fs::create_dir_all(snapshot.parent().unwrap()).unwrap();
        fs::write(&snapshot, b"").unwrap();
        let record = AppliedDiff {
            path: "stillness-engine.html".to_string(),
            snapshot_path: snapshot.to_string_lossy().to_string(),
            added: 159,
            removed: 0,
            turn_id: Some("turn-created".to_string()),
            evidence_id: None,
            request_id: None,
            session_id: None,
            applied_at: "2026-09-24T12:41:08Z".to_string(),
            existed: false,
            before_hash: content_hash(b""),
            after_hash: content_hash(b"created\n"),
        };
        persist_applied_diff_ledger(&paths, &workspace_root, None, &[record]).unwrap();

        let state = CodeModeState::default();
        restore_applied_diffs(&paths, &state, &workspace_root, None);

        assert!(applied_diff_records_for_session(&state, None).is_empty());
        assert!(load_applied_diff_ledger(&paths, &workspace_root, None).unwrap().is_empty());
        assert!(!snapshot.parent().unwrap().exists());

        let _ = fs::remove_dir_all(data_root);
        let _ = fs::remove_dir_all(workspace_root);
    }

    #[test]
    fn applied_diff_ledger_keeps_records_for_other_workspaces_when_updated() {
        let data_root = temp_dir("applied-ledger-multi-data");
        let first_workspace = temp_dir("applied-ledger-first-workspace");
        let second_workspace = temp_dir("applied-ledger-second-workspace");
        let paths = CodeDwellerPaths::from_roots(
            data_root.clone(),
            "test".to_string(),
            first_workspace.clone(),
        );
        let first_snapshot = paths
            .snapshots
            .join("code-mode")
            .join("first")
            .join("before");
        let second_snapshot = paths
            .snapshots
            .join("code-mode")
            .join("second")
            .join("before");
        fs::create_dir_all(first_snapshot.parent().unwrap()).unwrap();
        fs::create_dir_all(second_snapshot.parent().unwrap()).unwrap();
        fs::write(&first_snapshot, b"first\n").unwrap();
        fs::write(&second_snapshot, b"second\n").unwrap();
        let record = |path: &str, snapshot: &Path| AppliedDiff {
            path: path.to_string(),
            snapshot_path: snapshot.to_string_lossy().to_string(),
            added: 1,
            removed: 0,
            turn_id: None,
            evidence_id: None,
            request_id: None,
            session_id: None,
            applied_at: "2026-07-31T11:31:11Z".to_string(),
            existed: true,
            before_hash: content_hash(b"before\n"),
            after_hash: content_hash(b"after\n"),
        };
        let first_record = record("first.md", &first_snapshot);
        let second_record = record("second.md", &second_snapshot);

        persist_applied_diff_ledger(&paths, &first_workspace, None, &[first_record.clone()]).unwrap();
        persist_applied_diff_ledger(&paths, &second_workspace, None, &[second_record.clone()]).unwrap();

        assert_eq!(
            load_applied_diff_ledger(&paths, &first_workspace, None).unwrap(),
            vec![first_record]
        );
        assert_eq!(
            load_applied_diff_ledger(&paths, &second_workspace, None).unwrap(),
            vec![second_record]
        );

        let _ = fs::remove_dir_all(data_root);
        let _ = fs::remove_dir_all(first_workspace);
        let _ = fs::remove_dir_all(second_workspace);
    }

    #[test]
    fn snapshot_cleanup_preserves_referenced_records_and_removes_orphans() {
        let data_root = temp_dir("applied-ledger-cleanup-data");
        let workspace_root = temp_dir("applied-ledger-cleanup-workspace");
        let paths = CodeDwellerPaths::from_roots(
            data_root.clone(),
            "test".to_string(),
            workspace_root.clone(),
        );
        let live_snapshot = paths
            .snapshots
            .join("code-mode")
            .join("live")
            .join("before");
        let orphan_snapshot = paths
            .snapshots
            .join("code-mode")
            .join("orphan")
            .join("before");
        for snapshot in [&live_snapshot, &orphan_snapshot] {
            fs::create_dir_all(snapshot.parent().unwrap()).unwrap();
            fs::write(snapshot, b"before\n").unwrap();
        }
        let record = AppliedDiff {
            path: "file.md".to_string(),
            snapshot_path: live_snapshot.to_string_lossy().to_string(),
            added: 1,
            removed: 0,
            turn_id: None,
            evidence_id: None,
            request_id: None,
            session_id: None,
            applied_at: "2026-07-31T11:31:11Z".to_string(),
            existed: true,
            before_hash: content_hash(b"before\n"),
            after_hash: content_hash(b"after\n"),
        };
        persist_applied_diff_ledger(&paths, &workspace_root, None, &[record]).unwrap();

        purge_orphaned_snapshots(&paths);

        assert!(live_snapshot.is_file());
        assert!(!orphan_snapshot.parent().unwrap().exists());

        let _ = fs::remove_dir_all(data_root);
        let _ = fs::remove_dir_all(workspace_root);
    }

    #[test]
    fn snapshot_cleanup_preserves_snapshots_when_the_ledger_is_missing() {
        let data_root = temp_dir("applied-ledger-missing-data");
        let workspace_root = temp_dir("applied-ledger-missing-workspace");
        let paths = CodeDwellerPaths::from_roots(
            data_root.clone(),
            "test".to_string(),
            workspace_root.clone(),
        );
        let snapshot = paths
            .snapshots
            .join("code-mode")
            .join("legacy")
            .join("before");
        fs::create_dir_all(snapshot.parent().unwrap()).unwrap();
        fs::write(&snapshot, b"legacy before\n").unwrap();

        purge_orphaned_snapshots(&paths);

        assert!(snapshot.is_file());
        let _ = fs::remove_dir_all(data_root);
        let _ = fs::remove_dir_all(workspace_root);
    }

    #[test]
    fn directory_stats_cover_changes_outside_the_visible_tree_slice() {
        let git_stats = BTreeMap::from([
            ("src/visible.ts".to_string(), (2, 1)),
            ("src/deep/hidden.ts".to_string(), (100, 50)),
            ("tests/hidden.test.ts".to_string(), (20, 0)),
        ]);
        let pending = BTreeMap::from([(
            "tests/proposed.test.ts".to_string(),
            PendingDiff {
                path: "tests/proposed.test.ts".to_string(),
                old_content: String::new(),
                new_content: "test".to_string(),
                added: 1,
                removed: 0,
                registered_at: "2026-07-13T00:00:00Z".to_string(),
                turn_id: None,
                evidence: None,
            },
        )]);

        let stats = aggregate_directory_stats(&git_stats, &pending);
        let src = stats.iter().find(|stat| stat.path == "src").unwrap();
        let deep = stats.iter().find(|stat| stat.path == "src/deep").unwrap();
        let tests = stats.iter().find(|stat| stat.path == "tests").unwrap();
        assert_eq!((src.added, src.removed), (102, 51));
        assert_eq!((deep.added, deep.removed), (100, 50));
        assert_eq!((tests.added, tests.removed, tests.pending), (21, 0, true));
    }

    #[test]
    fn file_scope_returns_that_files_diff_body() {
        let root = temp_repo("file-diff");
        write(&root, "src/app.ts", "line one\nline two changed\n");
        write(&root, "readme.md", "hello changed\n");

        let result = git_diff_for_scope(
            &root,
            &GitDiffScope::File {
                path: "src/app.ts".into(),
            },
        )
        .unwrap();

        assert_eq!(result.scope_kind, "file");
        assert_eq!(result.path.as_deref(), Some("src/app.ts"));
        assert!(result.diff.contains("diff --git a/src/app.ts b/src/app.ts"));
        assert!(result.diff.contains("+line two changed"));
        assert!(!result.diff.contains("readme.md"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn folder_scope_returns_combined_diff_for_files_under_folder() {
        let root = temp_repo("folder-diff");
        write(&root, "src/app.ts", "line one\nline two changed\n");
        write(&root, "src/util.ts", "util one changed\n");
        write(&root, "readme.md", "hello changed\n");

        let result =
            git_diff_for_scope(&root, &GitDiffScope::Folder { path: "src".into() }).unwrap();

        assert_eq!(result.scope_kind, "folder");
        assert!(result.diff.contains("a/src/app.ts"));
        assert!(result.diff.contains("a/src/util.ts"));
        assert!(!result.diff.contains("readme.md"));
        let _ = fs::remove_dir_all(&root);
    }

    // --- SEC-PATHSAFE-001: containment comparison routed through path_safety ---

    #[test]
    fn path_inside_root_accepts_relative_under_canonical_root() {
        let root = temp_dir("inside-ok");
        fs::create_dir_all(root.join("sub")).unwrap();
        let resolved = path_inside_root(&root, "sub/file.txt").expect("inside root");
        assert_eq!(resolved, root.join("sub/file.txt"));
        let _ = fs::remove_dir_all(&root);
    }

    // A root spelled with a Windows verbatim `\\?\` prefix and different case
    // still contains a relative path under it (the old raw `starts_with` relied on
    // both sides being identically canonicalized). The relative uses backslashes
    // because verbatim `\\?\` paths reject `/` as a separator at the OS level.
    #[cfg(windows)]
    #[test]
    fn path_inside_root_handles_case_and_verbatim_spelling() {
        let root = temp_dir("inside-spelling");
        fs::create_dir_all(root.join("sub")).unwrap();
        // `temp_dir` already returns a canonical `\\?\` verbatim path; uppercasing
        // it exercises both the verbatim prefix and case-folding in one spelling.
        let weird_root = PathBuf::from(root.to_string_lossy().to_uppercase());
        let resolved = path_inside_root(&weird_root, "sub\\file.txt")
            .expect("inside root via verbatim/uppercase spelling");
        assert!(resolved.to_string_lossy().to_lowercase().contains("sub"));
        let _ = fs::remove_dir_all(&root);
    }

    // A `..` hop whose parent resolves outside the workspace root is rejected.
    #[test]
    fn path_inside_root_rejects_parent_traversal_escape() {
        let root = temp_dir("inside-escape");
        let sibling = temp_dir("inside-escape-out");
        let rel = format!(
            "../{}/file.txt",
            sibling.file_name().unwrap().to_string_lossy()
        );
        let err = path_inside_root(&root, &rel).unwrap_err();
        assert!(format!("{err:?}").contains("outside workspace root"));
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&sibling);
    }

    // validate_scope_path: an existing relative file under the root passes the
    // (now path_safety-routed) containment check and is separator-normalized.
    #[test]
    fn validate_scope_path_accepts_existing_relative_file() {
        let root = temp_dir("scope-ok");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/app.ts"), "x").unwrap();
        let out = validate_scope_path(&root, "src\\app.ts").expect("valid scope");
        assert_eq!(out, "src/app.ts");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn validate_scope_path_rejects_parent_traversal() {
        let root = temp_dir("scope-escape");
        let err = validate_scope_path(&root, "../secret.txt").unwrap_err();
        assert!(format!("{err:?}").contains("escapes the project root"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn all_scope_returns_full_working_tree_diff() {
        let root = temp_repo("all-diff");
        write(&root, "src/app.ts", "line one\nline two changed\n");
        write(&root, "readme.md", "hello changed\n");

        let result = git_diff_for_scope(&root, &GitDiffScope::All).unwrap();

        assert_eq!(result.scope_kind, "all");
        assert_eq!(result.path, None);
        assert!(result.diff.contains("a/src/app.ts"));
        assert!(result.diff.contains("a/readme.md"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn unchanged_scope_returns_empty_diff_not_an_error() {
        let root = temp_repo("empty-diff");
        let result = git_diff_for_scope(
            &root,
            &GitDiffScope::File {
                path: "src/app.ts".into(),
            },
        )
        .unwrap();
        assert_eq!(result.diff, "");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn diff_rejects_path_traversal_and_absolute_paths() {
        let root = temp_repo("traversal");
        for path in [
            "../outside.txt",
            "src/../../outside.txt",
            "C:/Windows/system.ini",
            "/etc/passwd",
        ] {
            let error = git_diff_for_scope(&root, &GitDiffScope::File { path: path.into() })
                .expect_err("traversal path must be rejected");
            let text = command_error_text(error);
            assert!(
                text.contains("project root"),
                "expected user-facing path error for {path}, got: {text}"
            );
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn diff_rejects_non_git_root_with_user_facing_error() {
        let root = temp_dir("non-git");
        let error =
            git_diff_for_scope(&root, &GitDiffScope::All).expect_err("non-git root must fail");
        assert_eq!(
            command_error_text(error),
            "The selected project root is not a git repository."
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn status_reports_current_branch_and_change_counts() {
        let root = temp_repo("status");
        let clean = git_status_for_root(&root).unwrap();
        assert_eq!(clean.current_branch, "main");
        assert!(!clean.detached);
        assert!(!clean.has_changes);

        write(&root, "src/app.ts", "line one\nline two changed\n");
        write(&root, "brand-new.txt", "untracked\n");
        let dirty = git_status_for_root(&root).unwrap();
        assert!(dirty.has_changes);
        assert_eq!(dirty.unstaged_count, 1);
        assert_eq!(dirty.untracked_count, 1);
        assert_eq!(dirty.staged_count, 0);

        git(&root, &["add", "src/app.ts"]);
        let staged = git_status_for_root(&root).unwrap();
        assert_eq!(staged.staged_count, 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn branches_lists_local_branches_and_marks_current() {
        let root = temp_repo("branches");
        git(&root, &["branch", "feature/one"]);
        git(&root, &["branch", "feature/two"]);

        let branches = git_branches_for_root(&root).unwrap();
        assert_eq!(branches.current.as_deref(), Some("main"));
        assert!(branches.local.contains(&"main".to_string()));
        assert!(branches.local.contains(&"feature/one".to_string()));
        assert!(branches.local.contains(&"feature/two".to_string()));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn checkout_switches_branches_on_a_clean_tree() {
        let root = temp_repo("checkout");
        git(&root, &["branch", "feature/clean"]);

        let status = checkout_branch_at(&root, "feature/clean").unwrap();
        assert_eq!(status.current_branch, "feature/clean");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn dirty_conflicting_checkout_fails_without_forcing_or_discarding() {
        let root = temp_repo("dirty-checkout");
        // `other` commits a conflicting version of src/app.ts, then the
        // working tree on main is modified so checkout would overwrite it.
        git(&root, &["checkout", "-b", "other"]);
        write(&root, "src/app.ts", "branch version\n");
        git(&root, &["add", "src/app.ts"]);
        git(&root, &["commit", "-m", "branch version"]);
        git(&root, &["checkout", "main"]);
        write(&root, "src/app.ts", "local uncommitted work\n");

        let error = checkout_branch_at(&root, "other").expect_err("conflicting checkout must fail");
        let text = command_error_text(error);
        assert!(
            text.to_lowercase().contains("local changes")
                || text.to_lowercase().contains("overwritten"),
            "expected git's overwrite refusal, got: {text}"
        );
        // No force, no stash, no discard: the local edit and branch survive.
        assert_eq!(
            fs::read_to_string(root.join("src/app.ts")).unwrap(),
            "local uncommitted work\n"
        );
        assert_eq!(git_status_for_root(&root).unwrap().current_branch, "main");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn create_and_checkout_creates_new_branch() {
        let root = temp_repo("create-branch");
        let status = create_and_checkout_branch_at(&root, "feature/created").unwrap();
        assert_eq!(status.current_branch, "feature/created");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn create_rejects_existing_branch() {
        let root = temp_repo("create-existing");
        let error = create_and_checkout_branch_at(&root, "main")
            .expect_err("existing branch must be rejected");
        assert!(command_error_text(error).contains("already exists"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn branch_name_validation_blocks_injection_and_invalid_refs() {
        for name in [
            "feature/one",
            "fix-123",
            "release/2026.06",
            "user/nested/branch",
        ] {
            assert!(
                validate_branch_name(name).is_ok(),
                "expected '{name}' to be valid"
            );
        }
        for name in [
            "",
            " ",
            "-rf",
            "--force",
            "/leading",
            "trailing/",
            "a..b",
            "a//b",
            "has space",
            "has~tilde",
            "has^caret",
            "has:colon",
            "has?mark",
            "has*star",
            "has[bracket",
            "back\\slash",
            "@",
            "a@{b",
            "dot/.hidden",
            "ends.lock",
            "ends.",
        ] {
            assert!(
                validate_branch_name(name).is_err(),
                "expected '{name}' to be rejected"
            );
        }
    }

    #[test]
    fn git_action_state_is_read_only_and_separates_index_from_worktree() {
        let root = temp_repo("git-action-state");
        write(&root, "src/app.ts", "staged one\n");
        git(&root, &["add", "src/app.ts"]);
        write(&root, "src/app.ts", "working one\nworking two\n");
        write(&root, "readme.md", "hello changed\n");
        write(&root, "brand-new.txt", "untracked\n");
        let head_before = git_output(&root, &["rev-parse", "HEAD"]);
        let index_before = git_output(&root, &["ls-files", "--stage"]);
        let cached_before = git_output(&root, &["diff", "--cached", "--binary"]);
        let worktree_before = git_output(&root, &["diff", "--binary"]);

        let state = git_action_state_for_root(&root).unwrap();

        let app = state.files.iter().find(|file| file.path == "src/app.ts").unwrap();
        assert!(app.staged && app.unstaged);
        assert_eq!((app.staged_added_lines, app.staged_removed_lines), (1, 2));
        let untracked = state.files.iter().find(|file| file.path == "brand-new.txt").unwrap();
        assert!(!untracked.staged && untracked.unstaged);
        assert_eq!(state.status.added_lines, Some(4));
        assert_eq!(state.status.removed_lines, Some(3));
        assert_eq!(git_output(&root, &["rev-parse", "HEAD"]), head_before);
        assert_eq!(git_output(&root, &["ls-files", "--stage"]), index_before);
        assert_eq!(git_output(&root, &["diff", "--cached", "--binary"]), cached_before);
        assert_eq!(git_output(&root, &["diff", "--binary"]), worktree_before);
    }

    #[test]
    fn git_action_state_supports_the_first_commit_without_writing_on_read() {
        let root = temp_dir("git-first-commit");
        git(&root, &["init", "--initial-branch=main"]);
        crate::git_test_fixture::configure_fresh_repo(
            &root, &[("user.name", "Test"), ("user.email", "test@example.com"), ("commit.gpgsign", "false")],
            |key, value| { git(&root, &["config", key, value]); },
        );
        write(&root, "first.txt", "one\ntwo\n");
        let state = git_action_state_for_root(&root).unwrap();
        assert_eq!(state.status.current_branch, "main");
        assert_eq!(state.status.added_lines, Some(2));
        assert!(state.can_commit && !state.can_push);
        assert!(!root.join(".git/index").exists());
        git_commit_for_root(&root, "first commit", true, &state.revision).unwrap();
        assert_eq!(git_output(&root, &["show", "HEAD:first.txt"]), "one\ntwo\n");
        assert!(git_action_state_for_root(&root).unwrap().files.is_empty());
    }

    #[test]
    fn git_commit_respects_an_existing_index_lock_without_modifying_it() {
        let root = temp_repo("git-foreign-lock");
        write(&root, "readme.md", "change\n");
        let state = git_action_state_for_root(&root).unwrap();
        let index = fs::read(root.join(".git/index")).unwrap();
        let head = git_output(&root, &["rev-parse", "HEAD"]);
        fs::write(root.join(".git/index.lock"), "other Git operation").unwrap();
        assert!(git_commit_for_root(&root, "do not interrupt Git", true, &state.revision).is_err());
        assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
        assert_eq!(fs::read_to_string(root.join(".git/index.lock")).unwrap(), "other Git operation");
        assert_eq!(git_output(&root, &["rev-parse", "HEAD"]), head);
    }

    #[test]
    fn direct_git_push_refuses_local_filesystem_remotes() {
        let root = temp_repo("git-local-push");
        let remote = temp_dir("git-local-remote");
        git(&remote, &["init", "--bare"]);
        git(&root, &["remote", "add", "origin", strip_verbatim(&remote).to_str().unwrap()]);
        let state = git_action_state_for_root(&root).unwrap();
        assert!(state.can_push);
        let target = git_push_target_for_root(&root, &state.status).unwrap().unwrap();
        assert!(git_push_for_target(&root, &target).is_err());
        assert!(
            !git_result(&remote, &["rev-parse", "refs/heads/main"])
                .status
                .success(),
            "direct UI must not turn a local filesystem remote into an unmediated write"
        );
    }

    #[test]
    fn commit_push_pr_filters_local_remotes_and_auto_selects_one_hosted_remote() {
        let root = temp_repo("git-hosted-target");
        let local = temp_dir("git-hosted-target-local");
        git(&local, &["init", "--bare"]);
        git(
            &root,
            &[
                "remote",
                "add",
                "controller",
                strip_verbatim(&local).to_str().unwrap(),
            ],
        );
        git(
            &root,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/example/code-dweller.git",
            ],
        );

        let status = git_status_core_for_root(&root).unwrap();
        let targets = git_network_push_targets_for_root(&root, &status).unwrap();
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].remote, "origin");
        assert_eq!(
            github_repository_from_url(&targets[0].url).as_deref(),
            Some("example/code-dweller")
        );

        let (selected, reason) = direct_ui_push_target_for_root(&root, &status).unwrap();
        assert_eq!(selected.as_ref().map(|target| target.remote.as_str()), Some("origin"));
        assert!(reason.is_none());

        let state = git_action_state_for_scope(&root, None, None, true).unwrap();
        assert_eq!(state.push_targets.len(), 1);
        assert_eq!(state.push_remote.as_deref(), Some("origin"));
        assert_eq!(state.github_repository.as_deref(), Some("example/code-dweller"));
    }

    #[test]
    fn commit_push_pr_requires_choice_when_multiple_hosted_remotes_exist() {
        let root = temp_repo("git-multiple-hosted-targets");
        for (remote, url) in [
            ("origin", "https://github.com/example/upstream.git"),
            ("fork", "git@github.com:example/fork.git"),
        ] {
            git(&root, &["remote", "add", remote, url]);
        }

        let status = git_status_core_for_root(&root).unwrap();
        let (selected, reason) = direct_ui_push_target_for_root(&root, &status).unwrap();
        assert!(selected.is_none());
        assert!(reason.unwrap().contains("Multiple hosted push remotes"));

        let state = git_action_state_for_scope(&root, None, None, true).unwrap();
        assert_eq!(state.push_targets.len(), 2);
        assert!(state.push_remote.is_none());
        assert!(state.push_blocked_reason.unwrap().contains("Multiple hosted push remotes"));
    }

    #[test]
    fn hosted_remote_detection_accepts_github_https_and_ssh_but_not_local_paths() {
        assert_eq!(git_remote_transport("https://github.com/o/r.git"), Some("https"));
        assert_eq!(git_remote_transport("ssh://git@github.com/o/r.git"), Some("ssh"));
        assert_eq!(git_remote_transport("git@github.com:o/r.git"), Some("ssh"));
        assert_eq!(git_remote_transport(r"E:\controller"), None);
        assert_eq!(git_remote_transport("file:///E:/controller"), None);
        assert_eq!(
            github_repository_from_url("git@github.com:OpenAI/example.git").as_deref(),
            Some("OpenAI/example")
        );
        assert_eq!(
            github_repository_from_url("https://github.com/OpenAI/example/").as_deref(),
            Some("OpenAI/example")
        );
    }

    #[test]
    fn git_push_refuses_unsafe_or_changed_remote_configuration() {
        let root = temp_repo("git-push-target-change");
        let remote = temp_dir("git-push-target-remote");
        git(&remote, &["init", "--bare"]);
        git(&root, &["remote", "add", "origin", strip_verbatim(&remote).to_str().unwrap()]);
        let before = git_action_state_for_root(&root).unwrap();
        let target = git_push_target_for_root(&root, &before.status).unwrap().unwrap();
        git(&root, &["remote", "set-url", "origin", "unknown-helper::remote"]);
        let after = git_action_state_for_root(&root).unwrap();
        assert!(!after.can_push);
        assert!(after.push_remote.is_none());
        assert!(ensure_git_action_revision(&after, &before.revision).is_err());
        assert!(git_push_for_target(&root, &target).is_err());
        assert!(!git_result(&remote, &["rev-parse", "refs/heads/main"]).status.success());
    }

    #[test]
    fn git_push_honors_publishing_remote_overrides_without_changing_upstream_config() {
        let root = temp_repo("git-publishing-remote");
        let upstream = temp_dir("git-publishing-upstream");
        let fork = temp_dir("git-publishing-fork");
        git(&upstream, &["init", "--bare"]);
        git(&fork, &["init", "--bare"]);
        git(&root, &["remote", "add", "origin", strip_verbatim(&upstream).to_str().unwrap()]);
        git(&root, &["remote", "add", "fork", strip_verbatim(&fork).to_str().unwrap()]);
        git(&root, &["push", "--set-upstream", "origin", "main"]);
        git(&root, &["config", "remote.pushDefault", "fork"]);
        let state = git_action_state_for_root(&root).unwrap();
        assert_eq!(state.push_target.as_deref(), Some("fork/main"));
        assert!(state.can_push);
        let config = fs::read(root.join(".git/config")).unwrap();
        let target = git_push_target_for_root(&root, &state.status).unwrap().unwrap();
        assert!(git_push_for_target(&root, &target).is_err());
        assert_eq!(fs::read(root.join(".git/config")).unwrap(), config);
        git(&root, &["config", "branch.main.pushRemote", "origin"]);
        let state = git_action_state_for_root(&root).unwrap();
        assert_eq!(state.push_target.as_deref(), Some("origin/main"));
        assert!(!state.can_push);
        assert!(state.can_push_after_commit);
    }

    #[test]
    fn git_push_rejects_a_commit_that_changed_after_review_and_remote_helpers() {
        let root = temp_repo("git-push-review");
        let remote = temp_dir("git-push-review-remote");
        git(&remote, &["init", "--bare"]);
        git(&root, &["remote", "add", "origin", strip_verbatim(&remote).to_str().unwrap()]);
        let before = git_action_state_for_root(&root).unwrap();
        let target = git_push_target_for_root(&root, &before.status).unwrap().unwrap();
        git(&root, &["commit", "--allow-empty", "-m", "later commit"]);
        assert!(git_push_for_target(&root, &target).is_err());
        assert!(!git_result(&remote, &["rev-parse", "refs/heads/main"]).status.success());
        git(&root, &["config", "remote.origin.vcs", "ssh"]);
        assert!(git_action_state_for_root(&root).is_err());
    }

    #[test]
    fn git_commit_defaults_to_index_then_can_include_worktree_and_untracked_files() {
        let root = temp_repo("git-action-commit");
        write(&root, "src/app.ts", "staged one\nstaged two\n");
        git(&root, &["add", "src/app.ts"]);
        write(&root, "src/app.ts", "working one\nworking two\nworking three\n");
        write(&root, "readme.md", "working readme\n");
        write(&root, "brand-new.txt", "new content\n");

        let staged_state = git_action_state_for_root(&root).unwrap();
        git_commit_for_root(&root, "staged only", false, &staged_state.revision).unwrap();
        assert_eq!(git_output(&root, &["show", "HEAD:src/app.ts"]), "staged one\nstaged two\n");
        assert_eq!(git_output(&root, &["status", "--porcelain"]), " M readme.md\n M src/app.ts\n?? brand-new.txt\n");

        let all_state = git_action_state_for_root(&root).unwrap();
        git_commit_for_root(&root, "include worktree", true, &all_state.revision).unwrap();
        assert_eq!(git_output(&root, &["show", "HEAD:src/app.ts"]), "working one\nworking two\nworking three\n");
        assert_eq!(git_output(&root, &["show", "HEAD:readme.md"]), "working readme\n");
        assert_eq!(git_output(&root, &["show", "HEAD:brand-new.txt"]), "new content\n");
        assert!(git_action_state_for_root(&root).unwrap().files.is_empty());
    }

    #[test]
    fn git_commit_preserves_signing_and_clean_filter_requirements() {
        let root = temp_repo("git-commit-requirements");
        write(&root, "readme.md", "changed\n");
        git(&root, &["config", "commit.gpgsign", "true"]);
        let signed = git_action_state_for_root(&root).unwrap();
        assert!(!signed.can_commit);
        assert!(git_commit_for_root(&root, "must remain signed", true, &signed.revision).is_err());
        git(&root, &["config", "commit.gpgsign", "false"]);
        write(&root, ".gitattributes", "readme.md filter=custom\n");
        let state = git_action_state_for_root(&root).unwrap();
        let head = git_output(&root, &["rev-parse", "HEAD"]);
        let index = fs::read(root.join(".git/index")).unwrap();
        assert!(git_commit_for_root(&root, "do not bypass a clean filter", true, &state.revision).is_err());
        assert_eq!(git_output(&root, &["rev-parse", "HEAD"]), head);
        assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
        assert!(!root.join(".git/index.lock").exists());
    }

    #[test]
    fn git_commit_respects_worktree_signing_override() {
        let root = temp_repo("git-worktree-signing");
        write(&root, "readme.md", "changed\n");
        git(&root, &["config", "extensions.worktreeConfig", "true"]);
        git(&root, &["config", "--worktree", "commit.gpgsign", "true"]);
        let signed = git_action_state_for_root(&root).unwrap();
        assert!(!signed.can_commit);
        assert!(signed.commit_blocked_reason.unwrap().contains("Signing is enabled"));
        git(&root, &["config", "--worktree", "commit.gpgsign", "false"]);
        assert!(git_action_state_for_root(&root).unwrap().can_commit);
    }

    #[test]
    fn git_live_totals_count_a_staged_rename_as_a_rename() {
        let root = temp_repo("git-rename-totals");
        git(&root, &["mv", "src/app.ts", "src/renamed.ts"]);
        let state = git_action_state_for_root(&root).unwrap();
        assert_eq!((state.status.added_lines, state.status.removed_lines), (Some(0), Some(0)));
        // Commit selection deliberately presents both halves of the rename,
        // but the net change is still zero added/removed content lines.
        assert_eq!(state.files.len(), 2);
        for path in ["src/app.ts", "src/renamed.ts"] {
            let file = state.files.iter().find(|file| file.path == path).unwrap();
            assert!(file.staged);
            assert_eq!((file.staged_added_lines, file.staged_removed_lines), (0, 0));
        }
    }

    #[test]
    fn git_live_totals_do_not_count_binary_newlines_as_added_text() {
        let root = temp_repo("git-binary-totals");
        fs::write(root.join("new.bin"), [0, 10, 10, 10]).unwrap();
        let state = git_action_state_for_root(&root).unwrap();
        assert_eq!(state.status.added_lines, Some(0));
        assert!(state.files.iter().any(|file| file.path == "new.bin"));
    }

    #[test]
    fn git_commit_rejects_empty_message_stale_revision_and_conflicts() {
        let root = temp_repo("git-action-reject");
        write(&root, "readme.md", "changed\n");
        let state = git_action_state_for_root(&root).unwrap();
        let head = git_output(&root, &["rev-parse", "HEAD"]);
        assert!(git_commit_for_root(&root, " \n", true, &state.revision).is_err());
        write(&root, "readme.md", "changed again\n");
        assert!(git_commit_for_root(&root, "stale", true, &state.revision).is_err());
        assert_eq!(git_output(&root, &["rev-parse", "HEAD"]), head);

        git(&root, &["branch", "other"]);
        write(&root, "readme.md", "main version\n");
        git(&root, &["add", "readme.md"]);
        git(&root, &["commit", "-m", "main change"]);
        git(&root, &["checkout", "other"]);
        write(&root, "readme.md", "other version\n");
        git(&root, &["add", "readme.md"]);
        git(&root, &["commit", "-m", "other change"]);
        git(&root, &["checkout", "main"]);
        assert!(!git_result(&root, &["merge", "other"]).status.success());

        let conflicted = git_action_state_for_root(&root).unwrap();
        assert!(!conflicted.can_commit);
        assert!(conflicted.blocked_reason.is_some());
        assert!(git_commit_for_root(&root, "conflict", true, &conflicted.revision).is_err());
    }

    #[test]
    fn git_action_state_blocks_repository_subdirectories_and_resolves_push_upstream() {
        let root = temp_repo("git-action-push");
        let subdir_state = git_action_state_for_root(&root.join("src")).unwrap();
        assert!(!subdir_state.can_commit && !subdir_state.can_push);
        assert!(subdir_state.blocked_reason.is_some());

        let remote = temp_dir("git-action-bare-remote");
        git(&remote, &["init", "--bare"]);
        let remote_text = strip_verbatim(&remote).to_string_lossy().to_string();
        git(&root, &["remote", "add", "origin", &remote_text]);
        git(&root, &["push", "--set-upstream", "origin", "main"]);
        write(&root, "readme.md", "ahead\n");
        git(&root, &["add", "readme.md"]);
        git(&root, &["commit", "-m", "ahead"]);

        let state = git_action_state_for_root(&root).unwrap();
        assert!(state.can_push);
        assert_eq!(state.push_remote.as_deref(), Some("origin"));
        assert_eq!(state.tracking_branch.as_deref(), Some("origin/main"));
        assert_eq!(state.status.ahead, Some(1));
    }

    fn session_git_paths(root: &Path, label: &str, session_id: &str) -> CodeDwellerPaths {
        let data_root = temp_dir(&format!("{label}-data"));
        let paths = CodeDwellerPaths::from_roots(
            data_root,
            "test".to_string(),
            root.to_path_buf(),
        );
        paths.ensure_directories().unwrap();
        crate::sessions::ensure_session(&paths, session_id, "Main").unwrap();
        paths
    }

    fn record_session_code_write(paths: &CodeDwellerPaths, session_id: &str, path: &str) {
        let event = serde_json::json!({
            "type": "codeWritten",
            "sessionId": session_id,
            "codeModeEvent": "codeModeDiffApplied",
            "payload": { "path": path }
        });
        fs::write(
            paths.logs.join("execution-session-scope.log"),
            format!("{}\n", event),
        )
        .unwrap();
    }

    fn record_native_edit(
        paths: &CodeDwellerPaths,
        session_id: &str,
        root: &Path,
        path: &str,
        before: Option<&[u8]>,
        after: &[u8],
    ) {
        use sha2::Digest;
        let file = root.join(path);
        fs::write(&file, after).unwrap();
        let before = before.map(|bytes| format!("{:x}", Sha256::digest(bytes)));
        let after = format!("{:x}", Sha256::digest(after));
        let event = serde_json::json!({
            "type": "toolExecuted", "toolName": "edit_file", "ok": true, "status": "success",
            "sessionId": session_id,
            "semanticsView": {"kind": "fileEdit", "path": file.to_string_lossy()},
            "output": { "before": before.map(|sha256| serde_json::json!({"sha256": sha256})),
                        "after": {"sha256": after} }
        });
        let mut output = fs::OpenOptions::new().create(true).append(true)
            .open(paths.logs.join("execution-session-source-attribution.log")).unwrap();
        use std::io::Write;
        writeln!(output, "{}", event).unwrap();
    }

    #[test]
    fn git_diff_view_uses_distinct_git_baselines_and_bounded_file_pages() {
        let root = temp_repo("git-diff-view-baselines");
        // A second commit provides a real history patch for Committed.
        write(&root, "readme.md", "hello\ncommitted line\n");
        git(&root, &["add", "readme.md"]);
        git(&root, &["commit", "-m", "second"]);
        let previous_commit = git_output(&root, &["rev-parse", "HEAD"]).trim().to_string();
        write(&root, "readme.md", "hello\ncommitted line\nthird commit line\n");
        git(&root, &["add", "readme.md"]);
        git(&root, &["commit", "-m", "third"]);

        let scope = GitDiffScope::All;
        let view = |kind, commit| git_diff_page_for_scope_view(
            &root, &scope, None, None, &[], kind, commit,
        ).unwrap();
        let latest = view(GitDiffView::Committed, None);
        assert_eq!(latest.view, "committed");
        assert_eq!(latest.file_index.len(), 1);
        assert!(latest.diff.contains("+third commit line"));
        let previous = view(GitDiffView::Committed, Some(&previous_commit));
        assert_eq!(previous.commit_oid.as_deref(), Some(previous_commit.as_str()));
        assert!(previous.diff.contains("+committed line"));
        assert!(!previous.diff.contains("+third commit line"));
        assert!(view(GitDiffView::Branch, None).file_index.is_empty(),
            "main compared with itself should have no branch changes");

        write(&root, "readme.md", "hello\ncommitted line\nthird commit line\nstaged line\n");
        git(&root, &["add", "readme.md"]);
        write(&root, "readme.md", "hello\ncommitted line\nthird commit line\nstaged line\nworking line\n");
        write(&root, "untracked.md", "untracked line\n");
        let staged = view(GitDiffView::Staged, None);
        assert!(staged.diff.contains("+staged line"));
        assert!(!staged.diff.contains("+working line"));
        assert_eq!(staged.file_index.len(), 1);
        let unstaged = view(GitDiffView::Unstaged, None);
        assert!(unstaged.diff.contains("+working line"));
        assert!(!unstaged.diff.contains("+staged line"));
        assert_eq!(unstaged.file_index.len(), 2);
        assert!(unstaged.diff.contains("+untracked line"),
            "untracked files have not been staged and must appear in Unstaged");
        let uncommitted = view(GitDiffView::Uncommitted, None);
        assert!(uncommitted.diff.contains("+working line"));
        assert!(uncommitted.diff.contains("+staged line"));
        assert_eq!(uncommitted.file_index.len(), 2);
        let file = git_diff_page_for_scope_view(
            &root, &GitDiffScope::File { path: "readme.md".to_string() },
            Some(512), None, &[], GitDiffView::Staged, None,
        ).unwrap();
        assert!(file.diff.contains("+staged line"), "file-scoped Git diff follows the same selected view");
        assert!(!file.diff.contains("+working line"));
        let _ = fs::remove_dir_all(root);
    }

    fn record_turn_checkpoint(
        paths: &CodeDwellerPaths,
        session_id: &str,
        root: &Path,
        path: &str,
        after: &str,
        ordinal: usize,
    ) {
        let file = root.join(path);
        let existed = file.exists();
        let before = fs::read(&file).unwrap_or_default();
        let context = crate::turn_edits::context_for_test(
            session_id, format!("assistant-{session_id}-{ordinal}"), root,
        );
        let operation = crate::turn_edits::prepare_operation(
            paths, &context, root, path, &before, after.as_bytes(),
            existed, true, "edit_file", 1, 1,
        ).unwrap();
        fs::write(&file, after.as_bytes()).unwrap();
        crate::turn_edits::finalize_operation(paths, &operation, after.as_bytes()).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn git_scope_matches_a_lowercased_checkpoint_to_the_tracked_file() {
        let root = temp_repo("git-checkpoint-windows-casing");
        let session = "sess-checkpoint-windows";
        let paths = session_git_paths(&root, "git-checkpoint-windows-casing", session);
        write(&root, "ModelControlCenter.tsx", "first\nx\ny\nlast\n");
        git(&root, &["add", "ModelControlCenter.tsx"]);
        git(&root, &["commit", "-m", "add implementation"]);
        let updated = "updated\ny\nx\nlast\n";
        record_turn_checkpoint(&paths, session, &root, "modelcontrolcenter.tsx", updated, 1);
        record_turn_checkpoint(&paths, session, &root, "newTest.ts", "new test\n", 2);

        let state = git_action_state_for_session(&paths, session, &root).unwrap();
        assert_eq!(state.files.iter().map(|file| file.path.as_str()).collect::<Vec<_>>(),
            ["ModelControlCenter.tsx", "newTest.ts"]);
        assert!(state.review_required_files.is_empty());
        assert!(state.excluded_files.is_empty());

        write(&root, "ModelControlCenter.tsx", &format!("{updated}foreign edit\n"));
        let state = git_action_state_for_session(&paths, session, &root).unwrap();
        assert_eq!(state.files.len(), 1);
        assert_eq!(state.review_required_files[0].path, "ModelControlCenter.tsx");
    }

    #[test]
    fn git_scope_checkpoints_prove_disjoint_accepted_writes_without_path_only_trust() {
        let root = temp_repo("git-checkpoint-accepted-writers");
        let paths = session_git_paths(&root, "git-checkpoint-accepted-writers", "sess-checkpoint-main");
        let base = git_output(&root, &["show", "HEAD:readme.md"]);
        let parent = "sess-checkpoint-main";
        let worker = "sess-checkpoint-accepted-worker";
        let first = format!("{base}main line\n");
        record_turn_checkpoint(&paths, parent, &root, "readme.md", &first, 1);
        let second = format!("{base}main line\nworker line\n");
        record_turn_checkpoint(&paths, worker, &root, "readme.md", &second, 2);
        let both = BTreeSet::from([parent.to_string(), worker.to_string()]);
        let attribution = crate::turn_edits::git_attributed_files_for_sessions(&paths, &root, &both).unwrap();
        assert!(attribution.automatic.contains("readme.md"),
            "two accepted writers can prove the entire current diff using immutable checkpoints");
        let only_parent = BTreeSet::from([parent.to_string()]);
        let attribution = crate::turn_edits::git_attributed_files_for_sessions(
            &paths, &root, &only_parent,
        ).unwrap();
        assert!(!attribution.automatic.contains("readme.md"),
            "an unaccepted worker's lines are not silently owned by Main");
        assert!(attribution.review_required.contains("readme.md"));

        // A third, unrelated contributor changes the same file. Review is
        // required even though the two accepted changes are still present.
        let third = format!("{second}other session line\n");
        record_turn_checkpoint(&paths, "sess-checkpoint-other", &root, "readme.md", &third, 3);
        assert!(!crate::turn_edits::git_attributed_files_for_sessions(&paths, &root, &both)
            .unwrap().automatic.contains("readme.md"));
        // An unrelated edit to an unrelated file is not an ownership veto.
        let other_base = git_output(&root, &["show", "HEAD:src/util.ts"]);
        record_turn_checkpoint(&paths, "sess-checkpoint-other", &root, "src/util.ts",
            &format!("{other_base}unrelated\n"), 4);
        assert!(!crate::turn_edits::git_attributed_files_for_sessions(&paths, &root, &both)
            .unwrap().automatic.contains("src/util.ts"));
    }

    #[test]
    fn git_scope_checkpoint_acceptance_gates_real_commit_of_shared_file() {
        use crate::worker_results::{
            WorkerObservedSourceRevision, WorkerResultDispositionUpdate, WorkerResultDraft,
            WorkerResultFalloutDisposition, WorkerResultPortionDisposition,
            WorkerResultReviewDisposition, WorkerResultSourceDisposition,
            WorkerResultStore, WorkerResultTargetIdentity,
        };
        let root = temp_repo("git-checkpoint-acceptance-commit");
        let parent = "sess-checkpoint-main";
        let paths = session_git_paths(&root, "git-checkpoint-acceptance-commit", parent);
        let run = crate::sessions::create_legacy_run_session_fixture(
            &paths, parent, "CODING", "shared line edit",
        ).unwrap();
        let worker = run.session_id().to_string();
        crate::sessions::set_run_status(&paths, &worker, crate::sessions::RunStatus::TakenOver).unwrap();
        WorkerResultStore::publish(&paths, &worker, 1, WorkerResultDraft {
            capability_lease_revision: 1,
            target: WorkerResultTargetIdentity {
                effective_workspace_root: root.to_string_lossy().to_string(),
                repository_root: Some(root.to_string_lossy().to_string()),
                selected_relative_scope: None,
                project_id: None, integration_target: None,
            },
            source_disposition: WorkerResultSourceDisposition::AlreadyInEffectiveWorkspace,
            observed_source_revision: Some(WorkerObservedSourceRevision {
                workspace: crate::workspace_assignment::WorkspaceRef {
                    workspace_id: "fixture".to_string(), incarnation: "1".to_string(),
                },
                assignment_revision: 1, source_mutation_revision: 1,
            }),
            git_source_delta: None,
            evidence_references: vec!["request:accepted-worker".to_string()],
            fallout_disposition: WorkerResultFalloutDisposition::None,
        }, &[]).unwrap();
        crate::sessions::bind_takeover_result_revision(&paths, &worker, 1).unwrap();

        let baseline = git_output(&root, &["show", "HEAD:readme.md"]);
        let main = format!("{baseline}main change\n");
        let accepted = format!("{main}worker change\n");
        record_turn_checkpoint(&paths, parent, &root, "readme.md", &main, 1);
        record_turn_checkpoint(&paths, &worker, &root, "readme.md", &accepted, 1);

        let pending = git_action_state_for_session(&paths, parent, &root).unwrap();
        assert!(pending.review_required_files.iter().any(|file| file.path == "readme.md"));
        assert!(!pending.files.iter().any(|file| file.path == "readme.md"));
        let disposition = WorkerResultStore::load_disposition(&paths, &worker, 1).unwrap();
        WorkerResultStore::update_disposition(&paths, &worker, 1,
            disposition.disposition_revision, WorkerResultDispositionUpdate {
                review: WorkerResultReviewDisposition::Accepted,
                git: WorkerResultPortionDisposition::NotApplicable,
                retained: WorkerResultPortionDisposition::NotApplicable,
                fallout: WorkerResultFalloutDisposition::None,
            }).unwrap();
        let ready = git_action_state_for_session(&paths, parent, &root).unwrap();
        assert!(ready.files.iter().any(|file| file.path == "readme.md"));
        assert!(ready.review_required_files.is_empty());

        // No whole-workspace stage: the unrelated file must remain unstaged
        // and absent from the committed tree.
        fs::write(root.join("src/util.ts"), "unrelated local change\n").unwrap();
        let ready = git_action_state_for_session(&paths, parent, &root).unwrap();
        assert_eq!(ready.excluded_count, 1);
        git_commit_for_session(&paths, parent, &root, "accepted checkpoint scope",
            true, &ready.revision, &[]).unwrap();
        assert_eq!(git_output(&root, &["show", "HEAD:readme.md"]), accepted);
        assert_ne!(git_output(&root, &["show", "HEAD:src/util.ts"]), "unrelated local change\n");
        assert_eq!(fs::read_to_string(root.join("src/util.ts")).unwrap(),
            "unrelated local change\n");
    }

    #[test]
    fn git_scope_checkpoint_refuses_unlogged_or_preexisting_changes() {
        let root = temp_repo("git-checkpoint-unknown-gaps");
        let paths = session_git_paths(&root, "git-checkpoint-unknown-gaps", "sess-checkpoint-main");
        let parent = "sess-checkpoint-main";
        let allowed = BTreeSet::from([parent.to_string()]);
        let base = git_output(&root, &["show", "HEAD:readme.md"]);

        // If a user/other process changed the file before the first
        // checkpoint, those bytes must never be attributed to the agent.
        write(&root, "readme.md", &format!("{base}unlogged preimage\n"));
        record_turn_checkpoint(&paths, parent, &root, "readme.md",
            &format!("{base}unlogged preimage\nagent line\n"), 1);
        assert!(!crate::turn_edits::git_attributed_files_for_sessions(&paths, &root, &allowed)
            .unwrap().automatic.contains("readme.md"));

        // A tracked first write from HEAD is legitimate, but a subsequent
        // unobserved same-file mutation cannot inherit its attribution.
        let other = "src/util.ts";
        let util = git_output(&root, &["show", &format!("HEAD:{other}")]);
        record_turn_checkpoint(&paths, parent, &root, other, &format!("{util}owned line\n"), 2);
        assert!(crate::turn_edits::git_attributed_files_for_sessions(&paths, &root, &allowed)
            .unwrap().automatic.contains(other));
        let auto_state = git_action_state_for_session(&paths, parent, &root).unwrap();
        assert!(auto_state.files.iter().any(|file| file.path == other));
        fs::write(root.join(other), format!("{util}owned line\nother process\n")).unwrap();
        assert!(!crate::turn_edits::git_attributed_files_for_sessions(&paths, &root, &allowed)
            .unwrap().automatic.contains(other));
        let reviewed = git_action_state_for_session(&paths, parent, &root).unwrap();
        assert!(reviewed.review_required_files.iter().any(|file| file.path == other));
        assert!(git_commit_for_session(&paths, parent, &root,
            "unreviewed concurrent change", true, &reviewed.revision, &[]).is_err());
    }

    #[test]
    fn git_scope_checkpoint_does_not_launder_unrelated_same_line_content() {
        let root = temp_repo("git-checkpoint-no-foreign-line-laundering");
        let parent = "sess-checkpoint-main";
        let paths = session_git_paths(&root, "git-checkpoint-no-foreign-line-laundering", parent);
        let path = "readme.md";
        let baseline = git_output(&root, &["show", "HEAD:readme.md"]);
        let other = format!("{baseline}unrelated helper content\n");
        record_turn_checkpoint(&paths, "sess-foreign", &root, path, &other, 1);
        // Main edits a line it did NOT introduce, leaving some unrelated
        // content in the resulting line. Same-line replacement isn't a
        // license to take ownership of its foreign preimage.
        let rewritten = format!("{baseline}unrelated helper content with Main edit\n");
        record_turn_checkpoint(&paths, parent, &root, path, &rewritten, 2);
        let family = BTreeSet::from([parent.to_string()]);
        let scope = crate::turn_edits::git_attributed_files_for_sessions(&paths, &root, &family).unwrap();
        assert!(!scope.automatic.contains(path));
        assert!(scope.review_required.contains(path));
        let status = git_action_state_for_session(&paths, parent, &root).unwrap();
        assert!(status.files.is_empty());
        assert!(status.review_required_files.iter().any(|file| file.path == path));
    }

    #[test]
    fn git_scope_code_written_path_requires_proof_and_staged_content_match() {
        let root = temp_repo("git-path-evidence-must-not-own-file");
        let parent = "sess-git-codewritten-only";
        let paths = session_git_paths(&root, "git-path-evidence", parent);
        let baseline = git_output(&root, &["show", "HEAD:readme.md"]);
        let edited = format!("{baseline}session edit\n");
        write(&root, "readme.md", &edited);
        record_session_code_write(&paths, parent, "readme.md");
        let path_only = git_action_state_for_session(&paths, parent, &root).unwrap();
        assert!(path_only.files.is_empty(), "CodeWritten alone is not exclusive whole-file provenance");
        assert_eq!(path_only.review_required_files.len(), 1);
        assert!(git_commit_for_session(&paths, parent, &root, "unsafe path", true,
            &path_only.revision, &[]).is_err());

        // Native before/after fingerprints prove the same bytes and promote
        // the path, without relying on CodeWritten's bare filename.
        record_native_edit(&paths, parent, &root, "readme.md",
            Some(baseline.as_bytes()), edited.as_bytes());
        let verified = git_action_state_for_session(&paths, parent, &root).unwrap();
        assert_eq!(verified.files.len(), 1);
        assert!(verified.review_required_files.is_empty());

        // Index content is independently editable. An automatic disk-proven
        // file may not silently commit different staged bytes.
        git(&root, &["add", "readme.md"]);
        let updated = format!("{edited}further session edit\n");
        record_native_edit(&paths, parent, &root, "readme.md",
            Some(edited.as_bytes()), updated.as_bytes());
        let index_diverged = git_action_state_for_session(&paths, parent, &root).unwrap();
        assert!(index_diverged.files.is_empty());
        assert_eq!(index_diverged.review_required_files.len(), 1);
        assert_eq!(index_diverged.review_required_files[0].path, "readme.md");
        assert!(git_commit_for_session(&paths, parent, &root, "unsafe staged", false,
            &index_diverged.revision, &[]).is_err());
    }

    #[test]
    fn git_scope_recognizes_accepted_taken_over_worker_and_requires_review_for_mixed_edits() {
        use crate::worker_results::{
            WorkerObservedSourceRevision, WorkerResultDispositionUpdate,
            WorkerResultDraft, WorkerResultFalloutDisposition, WorkerResultPortionDisposition,
            WorkerResultReviewDisposition, WorkerResultSourceDisposition,
            WorkerResultStore, WorkerResultTargetIdentity,
        };
        let root = temp_repo("git-accepted-takeover-scope");
        let parent = "sess-git-accepted-parent";
        let paths = session_git_paths(&root, "git-accepted-takeover-scope", parent);
        let run = crate::sessions::create_legacy_run_session_fixture(
            &paths, parent, "CODING", "edit shared workspace",
        ).unwrap();
        let worker = run.session_id().to_string();
        crate::sessions::set_run_status(&paths, &worker, crate::sessions::RunStatus::TakenOver).unwrap();
        WorkerResultStore::publish(&paths, &worker, 1, WorkerResultDraft {
            capability_lease_revision: 1,
            target: WorkerResultTargetIdentity {
                effective_workspace_root: root.to_string_lossy().to_string(),
                repository_root: Some(root.to_string_lossy().to_string()),
                selected_relative_scope: None,
                project_id: None,
                integration_target: None,
            },
            source_disposition: WorkerResultSourceDisposition::AlreadyInEffectiveWorkspace,
            observed_source_revision: Some(WorkerObservedSourceRevision {
                workspace: crate::workspace_assignment::WorkspaceRef {
                    workspace_id: "fixture".to_string(), incarnation: "1".to_string(),
                },
                assignment_revision: 1, source_mutation_revision: 1,
            }),
            git_source_delta: None,
            evidence_references: vec!["request:worker".to_string()],
            fallout_disposition: WorkerResultFalloutDisposition::None,
        }, &[]).unwrap();
        crate::sessions::bind_takeover_result_revision(&paths, &worker, 1).unwrap();

        let baseline = git_output(&root, &["show", "HEAD:readme.md"]);
        let changed = format!("{baseline}accepted worker edit\n");
        record_native_edit(&paths, &worker, &root, "readme.md",
            Some(baseline.as_bytes()), changed.as_bytes());
        let pending = git_action_state_for_session(&paths, parent, &root).unwrap();
        assert!(pending.files.iter().all(|file| file.path != "readme.md"),
            "pending review cannot expand Main's Git authority");
        assert!(pending.review_required_files.is_empty());

        let disposition = WorkerResultStore::load_disposition(&paths, &worker, 1).unwrap();
        WorkerResultStore::update_disposition(&paths, &worker, 1,
            disposition.disposition_revision, WorkerResultDispositionUpdate {
                review: WorkerResultReviewDisposition::Accepted,
                git: WorkerResultPortionDisposition::NotApplicable,
                retained: WorkerResultPortionDisposition::NotApplicable,
                fallout: WorkerResultFalloutDisposition::None,
            }).unwrap();
        let accepted = git_action_state_for_session(&paths, parent, &root).unwrap();
        assert!(accepted.files.iter().any(|file| file.path == "readme.md"),
            "accepted taken-over run must contribute its complete verified native edit");
        assert_eq!(accepted.excluded_count, 0);

        let unrelated_base = git_output(&root, &["show", "HEAD:src/util.ts"]);
        let unrelated_change = format!("{unrelated_base}unrelated session edit\n");
        record_native_edit(&paths, "sess-unrelated", &root, "src/util.ts",
            Some(unrelated_base.as_bytes()), unrelated_change.as_bytes());

        // A different session overwrote the file after worker acceptance.
        // Even though the worker contributed, the whole-file Git diff is now
        // mixed and must not silently enter the parent's automatic commit.
        let mixed = format!("{changed}other session edit\n");
        record_native_edit(&paths, "sess-unrelated", &root, "readme.md",
            Some(changed.as_bytes()), mixed.as_bytes());
        let state = git_action_state_for_session(&paths, parent, &root).unwrap();
        assert!(state.files.is_empty());
        assert_eq!(state.review_required_files.len(), 1);
        assert_eq!(state.review_required_files[0].path, "readme.md");
        assert_eq!(state.excluded_count, 1);
        assert_eq!(state.excluded_files[0].path, "src/util.ts");
        assert!(git_commit_for_session(&paths, parent, &root, "without review", true,
            &state.revision, &[]).is_err());
        assert!(git_commit_for_session(&paths, parent, &root, "wrong review", true,
            &state.revision, &["src/util.ts".to_string()]).is_err());
        git_commit_for_session(&paths, parent, &root, "explicitly reviewed mixed file", true,
            &state.revision, &["readme.md".to_string()]).unwrap();
        assert_eq!(git_output(&root, &["show", "HEAD:readme.md"]), mixed);
        assert_eq!(git_output(&root, &["show", "HEAD:src/util.ts"]), unrelated_base,
            "explicitly reviewing the mixed worker file must not commit an unrelated session's separate file");
    }

    #[test]
    fn session_git_commit_keeps_unrelated_staged_changes_out_and_staged() {
        let root = temp_repo("git-session-staged-scope");
        let session_id = "sess-git-staged-scope";
        let paths = session_git_paths(&root, "git-session-staged-scope", session_id);
        write(&root, "readme.md", "owned change\n");
        write(&root, "src/util.ts", "unrelated staged\n");
        git(&root, &["add", "readme.md", "src/util.ts"]);
        record_session_code_write(&paths, session_id, "readme.md");
        let baseline = git_output(&root, &["show", "HEAD:readme.md"]);
        record_native_edit(&paths, session_id, &root, "readme.md",
            Some(baseline.as_bytes()), b"owned change\n");

        let state = git_action_state_for_session(&paths, session_id, &root).unwrap();
        assert_eq!(
            state.files.iter().map(|file| file.path.as_str()).collect::<Vec<_>>(),
            vec!["readme.md"]
        );
        assert_eq!(state.excluded_count, 1);
        assert!(state.can_commit);

        git_commit_for_session(
            &paths,
            session_id,
            &root,
            "commit owned staged change",
            false,
            &state.revision,
            &[],
        )
        .unwrap();

        assert_eq!(
            git_output(&root, &["show", "HEAD:readme.md"]),
            "owned change\n"
        );
        assert_eq!(
            git_output(&root, &["show", "HEAD:src/util.ts"]),
            "util one\n"
        );
        assert_eq!(
            git_output(&root, &["diff", "--cached", "--name-only"]),
            "src/util.ts\n"
        );
    }

    #[test]
    fn session_git_commit_including_unstaged_never_adds_unrelated_worktree_changes() {
        let root = temp_repo("git-session-worktree-scope");
        let session_id = "sess-git-worktree-scope";
        let paths = session_git_paths(&root, "git-session-worktree-scope", session_id);
        write(&root, "readme.md", "owned unstaged\n");
        write(&root, "src/util.ts", "unrelated unstaged\n");
        record_session_code_write(&paths, session_id, "readme.md");
        let baseline = git_output(&root, &["show", "HEAD:readme.md"]);
        record_native_edit(&paths, session_id, &root, "readme.md",
            Some(baseline.as_bytes()), b"owned unstaged\n");

        let state = git_action_state_for_session(&paths, session_id, &root).unwrap();
        assert_eq!(state.files.len(), 1);
        assert_eq!(state.excluded_count, 1);
        git_commit_for_session(
            &paths,
            session_id,
            &root,
            "commit owned worktree change",
            true,
            &state.revision,
            &[],
        )
        .unwrap();

        assert_eq!(
            git_output(&root, &["show", "HEAD:readme.md"]),
            "owned unstaged\n"
        );
        assert_eq!(
            git_output(&root, &["show", "HEAD:src/util.ts"]),
            "util one\n"
        );
        assert_eq!(
            git_output(&root, &["diff", "--name-only"]),
            "src/util.ts\n"
        );
    }

    #[test]
    fn direct_ui_push_excludes_local_remotes_but_accepts_hosted_ssh() {
        let root = temp_repo("git-session-push-transport");
        let session_id = "sess-git-push-transport";
        let paths = session_git_paths(&root, "git-session-push-transport", session_id);
        let remote = temp_dir("git-session-push-local");
        git(&remote, &["init", "--bare"]);
        git(
            &root,
            &["remote", "add", "origin", strip_verbatim(&remote).to_str().unwrap()],
        );

        let local = git_action_state_for_session(&paths, session_id, &root).unwrap();
        assert!(!local.can_push);
        assert!(local
            .push_blocked_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("Local/file remotes are excluded")));

        git(&root, &["remote", "set-url", "origin", "ssh://example.invalid/repo.git"]);
        let ssh = git_action_state_for_session(&paths, session_id, &root).unwrap();
        assert!(ssh.can_push);
        assert_eq!(ssh.push_remote.as_deref(), Some("origin"));
        assert_eq!(ssh.push_target.as_deref(), Some("origin/main"));
    }

    #[test]
    fn direct_user_ui_git_push_obeys_protected_policy_denial() {
        let root = temp_repo("git-action-policy");
        let data_root = temp_dir("git-action-policy-data");
        let paths = CodeDwellerPaths::from_roots(data_root.clone(), "test".to_string(), root.clone());
        let mut config = crate::protected_policy::ProtectedPolicyConfig::default();
        config.builtins.insert(
            crate::permission_registry::EXTERNAL_IRREVERSIBLE.to_string(),
            crate::protected_policy::ProtectedPolicy::AlwaysDeny,
        );

        let (classified, routing) = crate::tools::workspace_git_push_action_route(
            &paths,
            &root,
            "origin",
            "main",
            &config,
            crate::autonomous::AutonomousMode::Manual,
            crate::protected_policy::PolicyDecision::Prompt,
        );

        assert_eq!(classified.action_class, crate::permission_registry::EXTERNAL_IRREVERSIBLE);
        assert!(classified.required_permissions.contains(&crate::permission_registry::RUN.to_string()));
        assert!(classified.required_permissions.contains(&crate::permission_registry::NETWORK_ACCESS.to_string()));
        assert_eq!(routing.origin, "user-ui");
        assert!(matches!(routing.policy_decision, crate::protected_policy::PolicyDecision::Deny));
    }

    fn git_result(root: &Path, args: &[&str]) -> std::process::Output {
        let mut command = Command::new("git");
        crate::windows_spawn::mark_no_window(&mut command);
        command.arg("-C").arg(strip_verbatim(root)).args(args).output().unwrap()
    }

    fn git_output(root: &Path, args: &[&str]) -> String {
        let output = git_result(root, args);
        assert!(output.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&output.stderr));
        String::from_utf8_lossy(&output.stdout).to_string()
    }
    #[test]
    fn git_human_review_can_commit_unattributed_work_without_scooping_other_dirty_files() {
        let root = temp_repo("git-human-unattributed-review");
        let session_id = "sess-human-review";
        let paths = session_git_paths(&root, "git-human-unattributed-review", session_id);
        write(&root, "readme.md", "human reviewed content\n");
        write(&root, "src/util.ts", "unrelated staged content\n");
        git(&root, &["add", "src/util.ts"]);
        let state = git_action_state_for_session(&paths, session_id, &root).unwrap();
        assert!(state.files.is_empty());
        assert_eq!(state.excluded_count, 2);
        assert!(state.can_commit, "a user must not be stranded merely because ownership evidence is missing");
        assert!(git_commit_for_session_with_review(
            &paths, session_id, &root, "unapproved work", true,
            &state.revision, &[], &[], Some(&[]),
        ).is_err());
        let guessed_hash = git_review_content_hash(&root, "readme.md", true).unwrap();
        assert!(git_commit_for_session_with_review(
            &paths, session_id, &root, "synthetic proof", true, &state.revision,
            &[], &[GitReviewedFile {
                path: "readme.md".to_string(), revision: state.revision.clone(),
                content_hash: guessed_hash, review_receipt: "fabricated".to_string(),
            }], Some(&[]),
        ).is_err(), "a caller must not mint Git approval by hashing workspace bytes");

        let review = git_file_review_for_session(
            &paths, session_id, &root, "readme.md", true, &state.revision,
        ).unwrap();
        assert!(review.diff.contains("+human reviewed content"));
        let approval = GitReviewedFile {
            path: review.path.clone(),
            revision: review.revision.clone(),
            content_hash: review.content_hash.clone(),
            review_receipt: review.review_receipt.clone(),
        };
        write(&root, "readme.md", "changed after approval\n");
        assert!(git_commit_for_session_with_review(
            &paths, session_id, &root, "stale approval", true,
            &state.revision, &[], &[approval.clone()], Some(&[]),
        ).is_err(), "a stale human review must never commit changed bytes");
        write(&root, "readme.md", "human reviewed content\n");

        git_commit_for_session_with_review(
            &paths, session_id, &root, "explicitly approved file", true,
            &state.revision, &[], &[approval], Some(&[]),
        ).unwrap();
        assert_eq!(git_output(&root, &["show", "HEAD:readme.md"]), "human reviewed content\n");
        assert_eq!(git_output(&root, &["show", "HEAD:src/util.ts"]), "util one\n");
        assert_eq!(git_output(&root, &["diff", "--cached", "--name-only"]), "src/util.ts\n");
    }

    #[test]
    fn git_human_review_rejects_wrong_scope_and_special_file_entries() {
        let root = temp_repo("git-human-review-scope");
        let session_id = "sess-human-scope";
        let paths = session_git_paths(&root, "git-human-review-scope", session_id);
        write(&root, "readme.md", "changed line\n");
        let state = git_action_state_for_session(&paths, session_id, &root).unwrap();
        let preview = git_file_review_for_session(
            &paths, session_id, &root, "readme.md", true, &state.revision,
        ).unwrap();
        assert!(git_commit_for_session_with_review(
            &paths, session_id, &root, "wrong scope", false, &state.revision,
            &[], &[GitReviewedFile {
                path: preview.path, revision: preview.revision, content_hash: preview.content_hash,
                review_receipt: preview.review_receipt,
            }], Some(&[]),
        ).is_err());
        assert!(git_file_review_for_session(
            &paths, session_id, &root, "../outside.rs", true, &state.revision,
        ).is_err());
    }

    #[test]
    fn git_human_review_of_staged_content_preserves_unstaged_work() {
        let root = temp_repo("git-human-staged-review");
        let session_id = "sess-human-staged";
        let paths = session_git_paths(&root, "git-human-staged-review", session_id);
        write(&root, "readme.md", "hello\nstaged line\n");
        git(&root, &["add", "readme.md"]);
        write(&root, "readme.md", "hello\nstaged line\nunstaged line\n");
        let state = git_action_state_for_session(&paths, session_id, &root).unwrap();
        let preview = git_file_review_for_session(
            &paths, session_id, &root, "readme.md", false, &state.revision,
        ).unwrap();
        assert!(preview.diff.contains("+staged line"));
        assert!(!preview.diff.contains("+unstaged line"));
        git_commit_for_session_with_review(
            &paths, session_id, &root, "approve only staged content", false,
            &state.revision, &[], &[GitReviewedFile {
                path: preview.path, revision: preview.revision, content_hash: preview.content_hash,
                review_receipt: preview.review_receipt,
            }], Some(&[]),
        ).unwrap();
        assert_eq!(git_output(&root, &["show", "HEAD:readme.md"]), "hello\nstaged line\n");
        assert!(git_output(&root, &["diff", "--", "readme.md"]).contains("+unstaged line"));
    }

    #[test]
    fn git_human_review_accepts_source_containing_binary_patch_marker_strings() {
        let root = temp_repo("git-human-review-marker-text");
        let session_id = "sess-human-marker-text";
        let paths = session_git_paths(&root, "git-human-review-marker-text", session_id);
        write(&root, "src/app.ts",
            "line one\nline two\nconst marker = \"Binary files a and b differ\";\nconst label = \"GIT binary patch\";\n");
        let state = git_action_state_for_session(&paths, session_id, &root).unwrap();
        let review = git_file_review_for_session(
            &paths, session_id, &root, "src/app.ts", true, &state.revision,
        ).expect("Git patch containing marker strings in source must still be reviewable");
        assert!(review.diff.contains("Binary files a and b differ"));
        assert!(review.diff.contains("GIT binary patch"));
        assert!(!git_patch_has_binary_record(&review.diff));
    }

    #[test]
    fn git_human_review_still_rejects_actual_binary_git_patch() {
        let root = temp_repo("git-human-review-real-binary");
        let session_id = "sess-human-real-binary";
        let paths = session_git_paths(&root, "git-human-review-real-binary", session_id);
        fs::write(root.join("readme.md"), b"hello\0binary bytes\0").unwrap();
        let state = git_action_state_for_session(&paths, session_id, &root).unwrap();
        let error = git_file_review_for_session(
            &paths, session_id, &root, "readme.md", true, &state.revision,
        ).expect_err("a real binary patch must not be approved through text review");
        assert!(format!("{error:?}").contains("no reviewable text diff"));
    }
    #[test]
    fn git_human_review_exposes_both_sides_of_a_rename_without_scooping_other_index_changes() {
        let root = temp_repo("git-human-review-rename");
        let session_id = "sess-human-rename";
        let paths = session_git_paths(&root, "git-human-rename", session_id);
        git(&root, &["mv", "src/util.ts", "src/renamed.ts"]);
        write(&root, "readme.md", "unrelated staged change\n");
        git(&root, &["add", "readme.md"]);
        let state = git_action_state_for_session(&paths, session_id, &root).unwrap();
        let names = state.excluded_files.iter().map(|file| file.path.as_str())
            .collect::<BTreeSet<_>>();
        assert!(names.contains("src/util.ts"), "rename source deletion must be selectable");
        assert!(names.contains("src/renamed.ts"), "rename destination must be selectable");
        let approvals = ["src/util.ts", "src/renamed.ts"].iter().map(|path| {
            let preview = git_file_review_for_session(
                &paths, session_id, &root, path, false, &state.revision,
            ).expect("both sides of a staged rename must have an exact text review");
            assert!(!preview.diff.is_empty());
            GitReviewedFile { path: preview.path, revision: preview.revision,
                content_hash: preview.content_hash, review_receipt: preview.review_receipt }
        }).collect::<Vec<_>>();
        git_commit_for_session_with_review(
            &paths, session_id, &root, "rename both reviewed paths", false,
            &state.revision, &[], &approvals, Some(&[]),
        ).unwrap();
        assert!(!git_result(&root, &["show", "HEAD:src/util.ts"]).status.success());
        assert_eq!(git_output(&root, &["show", "HEAD:src/renamed.ts"]), "util one\n");
        assert_eq!(git_output(&root, &["diff", "--cached", "--name-only"]), "readme.md\n");
    }

    #[test]
    fn git_human_review_commits_crlf_worktree_with_normalized_index_blob() {
        let root = temp_repo("git-human-review-crlf");
        let session_id = "sess-human-crlf";
        let paths = session_git_paths(&root, "git-human-crlf", session_id);
        write(&root, ".gitattributes", "*.txt text eol=crlf\n");
        git(&root, &["add", ".gitattributes"]);
        git(&root, &["commit", "-m", "configure line endings"]);
        fs::write(root.join("notes.txt"), b"one\r\ntwo\r\n").unwrap();
        let state = git_action_state_for_session(&paths, session_id, &root).unwrap();
        let preview = git_file_review_for_session(
            &paths, session_id, &root, "notes.txt", true, &state.revision,
        ).unwrap();
        git_commit_for_session_with_review(
            &paths, session_id, &root, "commit reviewed normalized text", true,
            &state.revision, &[], &[GitReviewedFile {
                path: preview.path, revision: preview.revision, content_hash: preview.content_hash,
                review_receipt: preview.review_receipt,
            }], Some(&[]),
        ).unwrap();
        assert_eq!(git_output(&root, &["show", "HEAD:notes.txt"]), "one\ntwo\n");
        assert_eq!(fs::read(root.join("notes.txt")).unwrap(), b"one\r\ntwo\r\n");
    }

    #[test]
    fn git_human_review_supports_staged_first_commit_with_unstaged_work_preserved() {
        let root = temp_dir("git-human-review-first-commit");
        git(&root, &["init", "--initial-branch=main"]);
        crate::git_test_fixture::configure_fresh_repo(
            &root, &[("user.email", "test@example.com"), ("user.name", "Code Dweller Test"), ("commit.gpgsign", "false")],
            |key, value| { git(&root, &["config", key, value]); },
        );
        let session_id = "sess-human-first-commit";
        let paths = session_git_paths(&root, "git-human-first-commit", session_id);
        write(&root, "notes.txt", "staged first line\n");
        git(&root, &["add", "notes.txt"]);
        write(&root, "notes.txt", "staged first line\nunstaged second line\n");
        let state = git_action_state_for_session(&paths, session_id, &root).unwrap();
        let preview = git_file_review_for_session(
            &paths, session_id, &root, "notes.txt", false, &state.revision,
        ).expect("first commit staged patch must be reviewable without a HEAD tree");
        assert!(preview.diff.contains("+staged first line"));
        assert!(!preview.diff.contains("+unstaged second line"));
        git_commit_for_session_with_review(
            &paths, session_id, &root, "first reviewed commit", false,
            &state.revision, &[], &[GitReviewedFile {
                path: preview.path, revision: preview.revision, content_hash: preview.content_hash,
                review_receipt: preview.review_receipt,
            }], Some(&[]),
        ).unwrap();
        assert_eq!(git_output(&root, &["show", "HEAD:notes.txt"]), "staged first line\n");
        assert!(git_output(&root, &["diff", "--", "notes.txt"]).contains("+unstaged second line"));
    }
}

fn ensure_git_repo(root: &Path) -> CommandResult<()> {
    match run_git_checked(root, &["rev-parse", "--is-inside-work-tree"]) {
        Ok(output) if output.trim() == "true" => Ok(()),
        Ok(_) => Err(CommandError::GitFailed(
            "The selected project root is not a git repository.".to_string(),
        )),
        Err(error) if error.starts_with("not a Git worktree:") => Err(CommandError::GitFailed(
            "The selected project root is not a git repository.".to_string(),
        )),
        Err(error) => Err(CommandError::GitFailed(error)),
    }
}

/// Validates a frontend-supplied diff scope path: it must stay a relative
/// path under the project root. The target itself may no longer exist (a
/// deleted file still has a diff), so existence is only checked to harden
/// against symlinks that resolve outside the root.
fn validate_scope_path(root: &Path, raw: &str) -> CommandResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CommandError::GitFailed(
            "diff scope path is empty".to_string(),
        ));
    }
    let normalized = trimmed.replace('\\', "/");
    let candidate = Path::new(&normalized);
    if candidate.is_absolute() || normalized.contains(':') {
        return Err(CommandError::GitFailed(
            "diff scope path must be relative to the project root".to_string(),
        ));
    }
    for component in candidate.components() {
        match component {
            std::path::Component::Normal(_) | std::path::Component::CurDir => {}
            _ => {
                return Err(CommandError::GitFailed(
                    "diff scope path escapes the project root".to_string(),
                ))
            }
        }
    }
    // Only checked when the path exists (a deleted file still has a diff); the
    // canonicalize hardens against symlinks resolving out of the root. The
    // containment comparison is routed through the shared path-safety primitive.
    if let Ok(canonical) = root.join(&normalized).canonicalize() {
        if !crate::path_safety::contains(root, &canonical) {
            return Err(CommandError::GitFailed(
                "diff scope path escapes the project root".to_string(),
            ));
        }
    }
    Ok(normalized)
}

#[derive(Debug, Clone)]
struct GitDiffFileDescriptor {
    path: String,
    old_path: Option<String>,
    new_path: Option<String>,
    status: String,
    added_lines: u64,
    removed_lines: u64,
    size_bytes: Option<u64>,
    identity: Option<crate::tool_evidence::EvidenceSourceIdentity>,
    untracked: bool,
}

struct MaterializedGitDiff {
    file: tempfile::NamedTempFile,
    total_bytes: u64,
}

struct GitDiffPage {
    content: String,
    returned_bytes: u64,
    total_bytes: u64,
    complete: bool,
    next_cursor: Option<String>,
}

pub(crate) fn git_diff_page_for_scope(
    root: &Path,
    scope: &GitDiffScope,
    max_bytes: Option<usize>,
    cursor: Option<&str>,
    excluded_paths: &[String],
) -> CommandResult<WorkspaceGitDiff> {
    git_diff_page_for_scope_view(root, scope, max_bytes, cursor, excluded_paths, GitDiffView::Uncommitted, None)
}

pub(crate) fn git_diff_page_for_scope_view(
    root: &Path,
    scope: &GitDiffScope,
    max_bytes: Option<usize>,
    cursor: Option<&str>,
    excluded_paths: &[String],
    view: GitDiffView,
    commit_oid: Option<&str>,
) -> CommandResult<WorkspaceGitDiff> {
    ensure_git_repo(root)?;
    let max_bytes = max_bytes
        .unwrap_or(DEFAULT_GIT_DIFF_PAGE_BYTES)
        .min(MAX_GIT_DIFF_PAGE_BYTES);
    if max_bytes == 0 {
        return Err(CommandError::ToolFailed(
            "git_diff maxBytes must be greater than zero".to_string(),
        ));
    }
    if cursor.is_some() && !matches!(scope, GitDiffScope::File { .. }) {
        return Err(CommandError::ToolFailed(
            "git_diff cursor continuation requires scopeKind=file".to_string(),
        ));
    }

    let (scope_kind, path) = match scope {
        GitDiffScope::File { path } => ("file", Some(validate_scope_path(root, path)?)),
        GitDiffScope::Folder { path } => ("folder", Some(validate_scope_path(root, path)?)),
        GitDiffScope::All => ("all", None),
    };
    let (head_oid, descriptors) = git_diff_file_descriptors_view(root, path.as_deref(), excluded_paths, true, view, commit_oid)
        .map_err(CommandError::GitFailed)?;

    if matches!(scope, GitDiffScope::File { .. }) {
        let Some(descriptor) = descriptors.iter().find(|descriptor| Some(descriptor.path.as_str()) == path.as_deref()) else {
            return Ok(WorkspaceGitDiff {
                scope_kind: scope_kind.to_string(),
                view: view.name().to_owned(),
                commit_oid: commit_oid.map(str::to_owned),
                head_oid,
                path,
                diff: String::new(),
                file_index: Vec::new(),
                total_bytes: Some(0),
                returned_bytes: 0,
                next_cursor: None,
                complete: true,
            });
        };
        let materialized = materialize_git_diff_view(root, descriptor, &head_oid, view)
            .map_err(|error| CommandError::GitFailed(format!("diff page: {error}")))?;
        let page = read_git_diff_page(materialized, cursor, max_bytes)
            .map_err(|error| CommandError::GitFailed(format!("diff page: {error}")))?;
        let entry = workspace_git_diff_file(
            descriptor,
            Some(page.total_bytes),
            false,
            true,
            page.complete,
        );
        return Ok(WorkspaceGitDiff {
            scope_kind: scope_kind.to_string(),
            view: view.name().to_owned(),
            commit_oid: commit_oid.map(str::to_owned),
            head_oid,
            path,
            diff: page.content,
            file_index: vec![entry],
            total_bytes: Some(page.total_bytes),
            returned_bytes: page.returned_bytes,
            next_cursor: page.next_cursor,
            complete: page.complete,
        });
    }

    // The all/folder view is an index plus complete bodies for files small
    // enough to fit in this response. A large file is never sent through the
    // full aggregate diff path; the UI can request it by file and page it.
    let mut aggregate = String::new();
    let mut remaining = max_bytes;
    let mut file_index = Vec::with_capacity(descriptors.len());
    let mut total_known = true;
    let mut complete = true;

    for descriptor in descriptors {
        let too_large_to_inline = descriptor
            .size_bytes
            .is_some_and(|size| size > max_bytes as u64);
        if too_large_to_inline || remaining == 0 {
            file_index.push(workspace_git_diff_file(
                &descriptor,
                None,
                true,
                false,
                false,
            ));
            complete = false;
            total_known = false;
            continue;
        }

        let materialized = materialize_git_diff_view(root, &descriptor, &head_oid, view)
            .map_err(|error| CommandError::GitFailed(format!("diff index: {error}")))?;
        let total_file_bytes = materialized.total_bytes;
        if total_file_bytes as usize > remaining {
            file_index.push(workspace_git_diff_file(
                &descriptor,
                Some(total_file_bytes),
                true,
                false,
                false,
            ));
            complete = false;
            total_known = false;
            continue;
        }
        let page = read_git_diff_page(materialized, None, remaining)
            .map_err(|error| CommandError::GitFailed(format!("diff index: {error}")))?;
        if !aggregate.is_empty() && !aggregate.ends_with('\n') {
            aggregate.push('\n');
        }
        aggregate.push_str(&page.content);
        remaining = remaining.saturating_sub(page.content.as_bytes().len());
        file_index.push(workspace_git_diff_file(
            &descriptor,
            Some(page.total_bytes),
            false,
            true,
            true,
        ));
    }

    let aggregate_bytes = aggregate.as_bytes().len() as u64;
    Ok(WorkspaceGitDiff {
        scope_kind: scope_kind.to_string(),
        view: view.name().to_owned(),
        commit_oid: commit_oid.map(str::to_owned),
        head_oid,
        path,
        returned_bytes: aggregate_bytes,
        diff: aggregate,
        file_index,
        total_bytes: total_known.then_some(aggregate_bytes),
        next_cursor: None,
        complete,
    })
}

fn git_diff_file_descriptors(
    root: &Path,
    path: Option<&str>,
    excluded_paths: &[String],
    include_identity: bool,
) -> Result<(String, Vec<GitDiffFileDescriptor>), String> {
    git_diff_file_descriptors_view(root, path, excluded_paths, include_identity, GitDiffView::Uncommitted, None)
}

fn git_diff_view_args(root: &Path, view: GitDiffView, head: &str) -> Result<Vec<String>, String> {
    match view {
        GitDiffView::Uncommitted => Ok(vec![head.to_string()]),
        GitDiffView::Unstaged => Ok(vec![]),
        GitDiffView::Staged => Ok(if head == "(initial)" {
            vec!["--cached".to_string()]
        } else {
            vec!["--cached".to_string(), head.to_string()]
        }),
        GitDiffView::Committed => {
            let parent_ref = format!("{head}^");
            let parent = run_git_checked(root, &["rev-parse", "--verify", &parent_ref])?;
            Ok(vec![parent.trim().to_string(), head.to_string()])
        }
        GitDiffView::Branch => {
            let base = run_git_checked(root, &["symbolic-ref", "-q", "refs/remotes/origin/HEAD"])
                .ok().map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
                .or_else(|| ["refs/heads/main", "refs/heads/master"].into_iter().find(|reference|
                    run_git_checked(root, &["rev-parse", "--verify", reference]).is_ok()
                ).map(str::to_owned))
                .ok_or_else(|| "Branch comparison needs an existing default/base branch.".to_string())?;
            let merge_base = run_git_checked(root, &["merge-base", "HEAD", &base])?;
            Ok(vec![merge_base.trim().to_string(), head.to_string()])
        }
    }


}

fn git_diff_file_descriptors_view(
    root: &Path,
    path: Option<&str>,
    excluded_paths: &[String],
    include_identity: bool,
    view: GitDiffView,
    commit_oid: Option<&str>,
) -> Result<(String, Vec<GitDiffFileDescriptor>), String> {
    let status = run_git_checked(root, &["status", "--porcelain=v2", "--branch"])?;
    let mut head_oid = status.lines()
        .find_map(|line| line.strip_prefix("# branch.oid "))
        .ok_or_else(|| "Git did not report the diff baseline revision".to_string())?
        .to_string();
    let initial = head_oid == "(initial)";
    if matches!(view, GitDiffView::Committed) {
        if let Some(oid) = commit_oid {
            if !(oid.len() == 40 || oid.len() == 64)
                || !oid.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err("Invalid commit identifier.".to_string());
            }
            if run_git_checked(root, &["cat-file", "-t", oid])?.trim() != "commit" {
                return Err("Selected Git object is not a commit.".to_string());
            }
            head_oid = oid.to_string();
        }
    }
    if initial && matches!(view, GitDiffView::Committed | GitDiffView::Branch) {
        return Err("This diff view requires a repository with a HEAD commit.".to_string());
    }
    let compare = if initial && matches!(view, GitDiffView::Uncommitted) {
        Vec::new()
    } else {
        git_diff_view_args(root, view, &head_oid)?
    };
    let mut name_status_args = vec!["diff".to_string(), "--relative".to_string(), "--no-ext-diff".to_string(), "--no-textconv".to_string()];
    if matches!(view, GitDiffView::Unstaged | GitDiffView::Staged) {
        name_status_args.push("--no-renames".to_string());
    } else if matches!(view, GitDiffView::Uncommitted) {
        // Net line totals describe actual content changes. A pure staged
        // rename contributes zero lines, even though the commit-review list
        // intentionally exposes its source and destination separately.
        name_status_args.push("--find-renames".to_string());
    }
    name_status_args.extend(compare.iter().cloned());
    name_status_args.extend(["--name-status", "-z", "--"].iter().map(|value| value.to_string()));
    if let Some(path) = path {
        name_status_args.push(literal_git_pathspec(path));
    }
    let name_status = if initial && matches!(view, GitDiffView::Uncommitted) {
        let mut args = vec!["ls-files", "--cached", "-z", "--"];
        let literal = path.map(literal_git_pathspec);
        if let Some(path) = literal.as_deref() { args.push(path); }
        run_git_checked(root, &args)?.split('\0').filter(|path| !path.is_empty() && root.join(path).is_file())
            .map(|path| format!("A\0{path}\0")).collect::<String>()
    } else { run_git_checked(root, &name_status_args.iter().map(String::as_str).collect::<Vec<_>>())? };
    let mut descriptors = parse_git_name_status(&name_status);

    let mut numstat_args = vec!["diff".to_string(), "--relative".to_string(), "--no-ext-diff".to_string(), "--no-textconv".to_string()];
    if matches!(view, GitDiffView::Unstaged | GitDiffView::Staged) {
        numstat_args.push("--no-renames".to_string());
    } else if matches!(view, GitDiffView::Uncommitted) {
        numstat_args.push("--find-renames".to_string());
    }
    numstat_args.extend(compare.iter().cloned());
    numstat_args.extend(["--numstat", "-z", "--"].iter().map(|value| value.to_string()));
    if let Some(path) = path {
        numstat_args.push(literal_git_pathspec(path));
    }
    let stats = if initial && matches!(view, GitDiffView::Uncommitted) {
        HashMap::new()
    } else {
        parse_git_numstat(&run_git_checked(root, &numstat_args.iter().map(String::as_str).collect::<Vec<_>>())?)
    };
    for descriptor in &mut descriptors {
        if let Some((added, removed)) = stats.get(&descriptor.path) {
            descriptor.added_lines = *added;
            descriptor.removed_lines = *removed;
        }
        let existing_path = descriptor
            .new_path
            .iter()
            .chain(descriptor.old_path.iter())
            .map(|candidate| root.join(candidate))
            .find(|candidate| candidate.is_file());
        descriptor.size_bytes = existing_path
            .as_ref()
            .and_then(|candidate| fs::metadata(candidate).ok())
            .map(|metadata| metadata.len());
        // Only a diff body/cache needs a content fingerprint. Status totals
        // must not hash every changed file again just to display +/- counts.
        if include_identity {
            descriptor.identity = existing_path.as_deref().and_then(identity_for_diff_path);
        }
        if initial && matches!(view, GitDiffView::Uncommitted) {
            // The initial working tree has the empty tree as its baseline.
            descriptor.untracked = true;
            descriptor.added_lines = count_file_lines(&root.join(&descriptor.path))
                .ok_or_else(|| format!("Cannot read diff line counts for {}", descriptor.path))?;
        }
    }

    let untracked = if matches!(view, GitDiffView::Uncommitted | GitDiffView::Unstaged) {
        git_untracked_paths_for_scope(root, path)?
    } else { Vec::new() };
    for untracked_path in untracked {
        if excluded_paths
            .iter()
            .any(|excluded| excluded.replace('\\', "/") == untracked_path)
            || descriptors.iter().any(|entry| entry.path == untracked_path)
        {
            continue;
        }
        let absolute = root.join(&untracked_path);
        let size_bytes = fs::metadata(&absolute).ok().map(|metadata| metadata.len());
        let added_lines = count_file_lines(&absolute).unwrap_or(0);
        let identity = if include_identity { identity_for_diff_path(&absolute) } else { None };
        descriptors.push(GitDiffFileDescriptor {
            path: untracked_path.clone(),
            old_path: None,
            new_path: Some(untracked_path),
            status: "added".to_string(),
            added_lines,
            removed_lines: 0,
            size_bytes: identity
                .as_ref()
                .map(|value| value.byte_length)
                .or(size_bytes),
            identity,
            untracked: true,
        });
    }
    descriptors.retain(|entry| {
        !excluded_paths
            .iter()
            .any(|excluded| excluded.replace('\\', "/") == entry.path)
    });
    // Non-working-tree views must not use disk fingerprints as cache keys:
    // index and historical content can differ from the current disk bytes.
    if matches!(view, GitDiffView::Staged | GitDiffView::Committed | GitDiffView::Branch) {
        for descriptor in &mut descriptors { descriptor.identity = None; }
    }
    Ok((head_oid, descriptors))
}

fn parse_git_name_status(raw: &str) -> Vec<GitDiffFileDescriptor> {
    let mut records = raw.split('\0').filter(|record| !record.is_empty());
    let mut descriptors = Vec::new();
    while let Some(record) = records.next() {
        // `git diff --name-status -z` terminates the status and path with
        // NULs, while the non-NUL form keeps them on one tab-delimited line.
        let (status_code, first_path) = if let Some((status, path)) = record.split_once('\t') {
            (status, path.replace('\\', "/"))
        } else {
            (
                record,
                records.next().unwrap_or_default().replace('\\', "/"),
            )
        };
        if first_path.is_empty() {
            continue;
        }
        let is_rename_or_copy = status_code.starts_with('R') || status_code.starts_with('C');
        let second_path = is_rename_or_copy
            .then(|| records.next().unwrap_or_default().replace('\\', "/"));
        let path = second_path.as_deref().unwrap_or(&first_path).to_string();
        descriptors.push(GitDiffFileDescriptor {
            path,
            old_path: is_rename_or_copy.then_some(first_path.clone()),
            new_path: Some(second_path.unwrap_or(first_path)),
            status: match status_code.chars().next().unwrap_or('M') {
                'A' => "added",
                'D' => "deleted",
                'R' => "renamed",
                'C' => "copied",
                _ => "modified",
            }
            .to_string(),
            added_lines: 0,
            removed_lines: 0,
            size_bytes: None,
            identity: None,
            untracked: false,
        });
    }
    descriptors
}

fn parse_git_numstat(raw: &str) -> HashMap<String, (u64, u64)> {
    let mut records = raw.split('\0').filter(|record| !record.is_empty());
    let mut stats = HashMap::new();
    while let Some(record) = records.next() {
        let fields = record.splitn(3, '\t').collect::<Vec<_>>();
        if fields.len() != 3 { continue; }
        let path = if fields[2].is_empty() {
            // With -z, renamed files carry the old and new paths after the counts.
            records.next();
            let Some(path) = records.next() else { continue; };
            path
        } else { fields[2] };
        let added = fields[0].parse::<u64>().unwrap_or(0);
        let removed = fields[1].parse::<u64>().unwrap_or(0);
        stats.insert(path.replace('\\', "/"), (added, removed));
    }
    stats
}

fn count_file_lines(path: &Path) -> Option<u64> {
    let mut file = fs::File::open(path).ok()?;
    let mut buffer = [0u8; 16 * 1024];
    let mut lines = 0u64;
    let mut bytes = 0u64;
    let mut last_byte = None;
    loop {
        let read = file.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        if bytes == 0 && buffer[..read.min(8000)].contains(&0) {
            return Some(0);
        }
        lines = lines.saturating_add(buffer[..read].iter().filter(|byte| **byte == b'\n').count() as u64);
        bytes = bytes.saturating_add(read as u64);
        last_byte = Some(buffer[read - 1]);
    }
    if bytes > 0 && last_byte != Some(b'\n') {
        lines = lines.saturating_add(1);
    }
    Some(lines)
}

fn identity_for_diff_path(path: &Path) -> Option<crate::tool_evidence::EvidenceSourceIdentity> {
    let metadata = fs::metadata(path).ok()?;
    let mut file = fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 16 * 1024];
    let mut byte_length = 0u64;
    loop {
        let read = file.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        byte_length = byte_length.saturating_add(read as u64);
    }
    Some(crate::tool_evidence::EvidenceSourceIdentity {
        sha256: format!("{:x}", hasher.finalize()),
        byte_length,
        modified_at: metadata
            .modified()
            .ok()
            .map(|value| chrono::DateTime::<chrono::Utc>::from(value).to_rfc3339()),
    })
}

fn workspace_git_diff_file(
    descriptor: &GitDiffFileDescriptor,
    diff_bytes: Option<u64>,
    body_omitted: bool,
    content_available: bool,
    content_complete: bool,
) -> WorkspaceGitDiffFile {
    let size = descriptor
        .size_bytes
        .map(|value| format!("{value} bytes"))
        .unwrap_or_else(|| "size unavailable".to_string());
    WorkspaceGitDiffFile {
        path: descriptor.path.clone(),
        old_path: descriptor.old_path.clone(),
        new_path: descriptor.new_path.clone(),
        status: descriptor.status.clone(),
        added_lines: descriptor.added_lines,
        removed_lines: descriptor.removed_lines,
        size_bytes: descriptor.size_bytes,
        diff_bytes,
        identity: descriptor.identity.clone(),
        summary: format!(
            "{} file: {size}; +{} -{} lines. Exact diff text is available through file-scoped bounded pages.",
            descriptor.status, descriptor.added_lines, descriptor.removed_lines
        ),
        body_omitted,
        content_available,
        content_complete,
    }
}

#[cfg(test)]
fn materialize_git_diff(root: &Path, descriptor: &GitDiffFileDescriptor, head_oid: &str) -> Result<MaterializedGitDiff, String> {
    materialize_git_diff_view(root, descriptor, head_oid, GitDiffView::Uncommitted)
}

fn materialize_git_diff_view(root: &Path, descriptor: &GitDiffFileDescriptor, head_oid: &str, view: GitDiffView) -> Result<MaterializedGitDiff, String> {
    // Live views are verified against disk; staged content is verified
    // against the index, not against potentially different working bytes.
    let staged_before = if matches!(view, GitDiffView::Staged) {
        Some(run_git_checked(root, &["ls-files", "--stage", "--", &descriptor.path])?)
    } else { None };
    let mut command = crate::host_git::command(root)?;
    command.args(["diff", "--no-ext-diff", "--no-textconv"]);
    if descriptor.untracked {
        command.args(["--no-index", "--no-color", "--", "/dev/null"]);
        command.arg(&descriptor.path);
    } else {
        command.arg("--relative");
        if matches!(view, GitDiffView::Unstaged | GitDiffView::Staged) {
            command.arg("--no-renames");
        } else if matches!(view, GitDiffView::Uncommitted) {
            command.arg("--find-renames");
        }
        command.args(git_diff_view_args(root, view, head_oid)?);
        command.args(["--no-color", "--"]);
        command.arg(literal_git_pathspec(&descriptor.path));
    }
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("failed to run git: {error}"))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| "git diff did not expose stdout".to_string())?;
    let mut output = tempfile::NamedTempFile::new().map_err(|error| format!("create diff page: {error}"))?;
    let mut buffer = [0u8; 16 * 1024];
    let mut total_bytes = 0u64;
    loop {
        let read = stdout
            .read(&mut buffer)
            .map_err(|error| format!("read git diff: {error}"))?;
        if read == 0 {
            break;
        }
        output
            .write_all(&buffer[..read])
            .map_err(|error| format!("write diff page: {error}"))?;
        total_bytes = total_bytes.saturating_add(read as u64);
    }
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| "git diff did not expose stderr".to_string())?;
    let mut stderr_text = String::new();
    stderr
        .read_to_string(&mut stderr_text)
        .map_err(|error| format!("read git diff error: {error}"))?;
    let status = child
        .wait()
        .map_err(|error| format!("wait for git diff: {error}"))?;
    let changed = match view {
        GitDiffView::Uncommitted | GitDiffView::Unstaged =>
            identity_for_diff_path(&root.join(&descriptor.path)) != descriptor.identity,
        GitDiffView::Staged => Some(run_git_checked(
            root, &["ls-files", "--stage", "--", &descriptor.path],
        )?) != staged_before,
        GitDiffView::Committed | GitDiffView::Branch => false,
    };
    if changed {
        return Err(format!(
            "file changed while reading diff for {}; refresh/retry",
            descriptor.path,
        ));
    }
    let allowed_nonzero = descriptor.untracked && status.code() == Some(1);
    if !status.success() && !allowed_nonzero {
        return Err(if stderr_text.trim().is_empty() {
            format!("git diff failed with status {}", status)
        } else {
            stderr_text.trim().to_string()
        });
    }
    output
        .as_file_mut()
        .flush()
        .map_err(|error| format!("flush diff page: {error}"))?;
    Ok(MaterializedGitDiff {
        file: output,
        total_bytes,
    })
}

/// Where a continuation resumes, and against which worktree state.
///
/// Opaque to the frontend: it is produced and consumed here only. It carries
/// the line numbers at the resume point so a continuation can state its own
/// `@@` range without rescanning the diff from the start, and a snapshot id so
/// a page taken against one worktree state cannot be stitched onto a page
/// taken against another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GitDiffPageCursor {
    snapshot: String,
    offset: u64,
    old_line: u64,
    new_line: u64,
}

impl GitDiffPageCursor {
    fn encode(&self) -> String {
        format!(
            "v1:{}:{}:{}:{}",
            self.snapshot, self.offset, self.old_line, self.new_line
        )
    }

    fn decode(raw: &str) -> Result<Self, String> {
        let mut parts = raw.split(':');
        let version = parts.next().unwrap_or_default();
        if version != "v1" {
            return Err("git_diff cursor is not a continuation token from this tool".to_string());
        }
        let snapshot = parts
            .next()
            .filter(|value| !value.is_empty())
            .ok_or_else(|| "git_diff cursor is missing its snapshot".to_string())?
            .to_string();
        let mut number = |field: &str| -> Result<u64, String> {
            parts
                .next()
                .and_then(|value| value.parse::<u64>().ok())
                .ok_or_else(|| format!("git_diff cursor is missing {field}"))
        };
        let offset = number("its offset")?;
        let old_line = number("its old line")?;
        let new_line = number("its new line")?;
        Ok(Self {
            snapshot,
            offset,
            old_line,
            new_line,
        })
    }
}

/// How many old-file and new-file lines a body fragment consumes. Context
/// counts on both sides, `-` only on the old side, `+` only on the new side,
/// and git's `\ No newline…` note is a remark about the line above rather than
/// a line of either file.
fn git_diff_body_line_counts(body: &str) -> (u64, u64) {
    let mut old_lines = 0u64;
    let mut new_lines = 0u64;
    for line in body.lines() {
        match line.as_bytes().first() {
            Some(b'+') => new_lines += 1,
            Some(b'-') => old_lines += 1,
            Some(b'\\') => {}
            _ => {
                old_lines += 1;
                new_lines += 1;
            }
        }
    }
    (old_lines, new_lines)
}

/// Advances old/new line counters across a body fragment, and reports the
/// numbers a `@@` header establishes so a resume point stays anchored to the
/// file's real line numbers rather than to a byte offset.
fn git_diff_advance_line_numbers(body: &str, old_line: &mut u64, new_line: &mut u64) {
    for line in body.lines() {
        if let Some(range) = parse_hunk_header_starts(line) {
            *old_line = range.0;
            *new_line = range.1;
            continue;
        }
        match line.as_bytes().first() {
            Some(b'+') => *new_line += 1,
            Some(b'-') => *old_line += 1,
            Some(b'\\') => {}
            _ => {
                *old_line += 1;
                *new_line += 1;
            }
        }
    }
}

/// `@@ -a,b +c,d @@` → the two starts.
fn parse_hunk_header_starts(line: &str) -> Option<(u64, u64)> {
    let rest = line.strip_prefix("@@ -")?;
    let (old, rest) = rest.split_once(" +")?;
    let (new, _) = rest.split_once(" @@")?;
    let start = |value: &str| value.split(',').next()?.parse::<u64>().ok();
    Some((start(old)?, start(new)?))
}

/// Is this body line part of a replacement run?
fn is_change_line(line: &str) -> bool {
    matches!(line.as_bytes().first(), Some(b'+' | b'-'))
        && !line.starts_with("+++ ")
        && !line.starts_with("--- ")
}

/// Does this line leave a replacement run open?
///
/// `\ No newline at end of file` sits between the deletions and the additions
/// whenever both sides lack a trailing newline — a whole-file rewrite, which
/// is the commonest large replacement there is. It is a note about the line
/// above, not a boundary, so treating it as one cut exactly where a
/// replacement must not be cut.
fn continues_change_run(line: &str) -> bool {
    is_change_line(line) || line.starts_with('\\')
}

/// Byte offset of every line start in `text`, ending with `text.len()`.
fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (index, byte) in text.bytes().enumerate() {
        if byte == b'\n' {
            starts.push(index + 1);
        }
    }
    if starts.last().copied() != Some(text.len()) {
        starts.push(text.len());
    }
    starts
}

/// Where a page should end, or `None` when the decision needs more bytes.
///
/// Three rules, in order of authority:
///
/// 1. Never split a line: half a line is not renderable.
/// 2. Never split a replacement. A page that ends between a run of `-` lines
///    and the `+` lines replacing them turns one replacement into a pure
///    deletion followed by a pure insertion, because the continuation opens a
///    fresh hunk. Every source line still appears exactly once, so a
///    reconstruction test cannot see it — but side-by-side alignment and
///    word-level old↔new pairing are both computed per change block, and both
///    come out wrong. The change block, not the line, is the atomic unit.
/// 3. Otherwise fit `max_bytes`.
///
/// Rules 1 and 2 outrank rule 3, so `max_bytes` is a target rather than a hard
/// bound: a page always carries at least one whole line, and never less than a
/// whole replacement, however large either is.
fn choose_page_cut(text: &str, max_bytes: usize, at_eof: bool) -> Option<usize> {
    if text.is_empty() {
        // Nothing buffered yet is not the same as nothing left to read.
        return at_eof.then_some(0);
    }
    let starts = line_starts(text);
    let line_at = |index: usize| -> &str {
        match starts.iter().position(|start| *start == index).and_then(|slot| starts.get(slot + 1)) {
            Some(end) => &text[index..*end],
            None => &text[index..],
        }
    };

    // Rules 1 and 3: the most whole lines that fit, or one whole line when
    // even that overruns the budget.
    let mut cut = 0usize;
    for start in starts.iter().skip(1) {
        if cut > 0 && *start > max_bytes {
            break;
        }
        cut = *start;
        if *start >= max_bytes {
            break;
        }
    }
    if cut == 0 {
        return at_eof.then_some(text.len());
    }
    if cut == text.len() {
        // Cutting at the buffer's end leaves nothing to test rule 2 against.
        return at_eof.then_some(cut);
    }

    // Rule 2: does a replacement straddle this cut?
    if !is_change_line(line_at(cut)) {
        return Some(cut);
    }
    let preceding: Vec<usize> = starts.iter().copied().take_while(|start| *start < cut).collect();
    let block_start = preceding
        .into_iter()
        .rev()
        .take_while(|start| continues_change_run(line_at(*start)))
        .last();
    match block_start {
        // The run starts before this cut: hand the whole replacement over.
        Some(start) if start > 0 => Some(start),
        // The run starts exactly here, so the cut is already outside it.
        None => Some(cut),
        // The run starts at the page's first line and outgrows the budget.
        // Carry it whole rather than break the pairing: the renderer needs all
        // of a replacement to pair any of it.
        Some(_) => {
            for start in starts.iter().copied().filter(|start| *start >= cut) {
                if start == text.len() {
                    return at_eof.then_some(text.len());
                }
                if !continues_change_run(line_at(start)) {
                    return Some(start);
                }
            }
            at_eof.then_some(text.len())
        }
    }
}

/// Hashes the diff without holding it in memory.
fn hash_diff_stream(file: &mut std::fs::File) -> Result<String, String> {
    file.seek(SeekFrom::Start(0))
        .map_err(|error| format!("seek diff page: {error}"))?;
    let mut hasher = Sha256::new();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut chunk)
            .map_err(|error| format!("read diff page: {error}"))?;
        if read == 0 {
            break;
        }
        hasher.update(&chunk[..read]);
    }
    Ok(format!("{:x}", hasher.finalize())[..16].to_string())
}

/// Reads the `diff --git`/`index`/`---`/`+++` preamble from a bounded prefix.
fn read_diff_preamble(file: &mut std::fs::File) -> Result<String, String> {
    file.seek(SeekFrom::Start(0))
        .map_err(|error| format!("seek diff preamble: {error}"))?;
    // A file header is a handful of short lines; past this is body.
    let mut prefix = vec![0u8; 8 * 1024];
    let read = file
        .read(&mut prefix)
        .map_err(|error| format!("read diff preamble: {error}"))?;
    prefix.truncate(read);
    let text = String::from_utf8_lossy(&prefix);
    let mut preamble = String::new();
    for line in text.split_inclusive('\n') {
        // A line without its newline means the prefix cut mid-header; stop
        // rather than emit half of one.
        if line.starts_with("@@") || !line.ends_with('\n') {
            break;
        }
        preamble.push_str(line);
    }
    Ok(preamble)
}

/// Reads one structurally valid page of a single file's diff.
///
/// Byte-offset paging that only avoided splitting UTF-8 characters was not a
/// rendering contract: it could split a patch line, a hunk, or a file header
/// away from its body, and the frontend then parsed the fragment as though it
/// were a diff. Every page this returns is independently renderable — it ends
/// on a line boundary and outside any replacement, and a continuation
/// re-states the file preamble and opens a hunk whose ranges describe exactly
/// the lines it carries.
///
/// Memory is bounded by the page rather than the diff: the snapshot is hashed
/// as a stream and only the page's own bytes are held. Time is still linear in
/// the diff per page — both this hash and the `git diff` the caller re-runs
/// for every page. Bounding that needs a materialization cache keyed by
/// snapshot, which this does not have.
fn read_git_diff_page(
    mut materialized: MaterializedGitDiff,
    cursor: Option<&str>,
    max_bytes: usize,
) -> Result<GitDiffPage, String> {
    let total_bytes = materialized.total_bytes;
    let snapshot = hash_diff_stream(materialized.file.as_file_mut())?;
    let preamble = read_diff_preamble(materialized.file.as_file_mut())?;

    let resume = match cursor {
        None => None,
        Some(raw) => {
            let decoded = GitDiffPageCursor::decode(raw)?;
            if decoded.snapshot != snapshot {
                return Err(
                    "the file changed since this diff page was requested; reload the diff"
                        .to_string(),
                );
            }
            if decoded.offset > total_bytes {
                return Err(format!(
                    "git_diff cursor {} is past the diff size {total_bytes}",
                    decoded.offset
                ));
            }
            Some(decoded)
        }
    };

    let start_byte = resume.as_ref().map(|value| value.offset).unwrap_or(0);
    materialized
        .file
        .as_file_mut()
        .seek(SeekFrom::Start(start_byte))
        .map_err(|error| format!("seek diff page: {error}"))?;

    // Read forward only until the cut is decidable, so a page holds its own
    // bytes plus at most one oversized line or replacement — never the diff.
    let mut buffer: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; 32 * 1024];
    let mut at_eof = false;
    let body = loop {
        // A chunk boundary can land inside a multi-byte character. The cut is
        // always at a newline, so trimming the partial tail is safe; the next
        // pass re-reads it.
        let text = match std::str::from_utf8(&buffer) {
            Ok(text) => text,
            Err(error) => std::str::from_utf8(&buffer[..error.valid_up_to()])
                .map_err(|_| "git diff page contained invalid UTF-8".to_string())?,
        };
        if let Some(cut) = choose_page_cut(text, max_bytes, at_eof) {
            break text[..cut].to_string();
        }
        let read = materialized
            .file
            .as_file_mut()
            .read(&mut chunk)
            .map_err(|error| format!("read diff page: {error}"))?;
        if read == 0 {
            at_eof = true;
        } else {
            buffer.extend_from_slice(&chunk[..read]);
        }
    };

    if body.is_empty() && start_byte < total_bytes {
        return Err("git_diff could not advance past the next diff line".to_string());
    }

    let mut content = String::new();
    if let Some(resume) = resume.as_ref() {
        // Rebuild enough structure for the fragment to stand alone: the file
        // preamble, then a hunk header for the lines this page actually holds
        // — unless the page happens to begin on a header already.
        content.push_str(&preamble);
        let opens_with_header = body.starts_with("@@") || body.starts_with("diff --git ");
        if !opens_with_header {
            let (old_count, new_count) = git_diff_body_line_counts(&body);
            content.push_str(&format!(
                "@@ -{},{} +{},{} @@\n",
                resume.old_line, old_count, resume.new_line, new_count
            ));
        }
    }
    content.push_str(&body);

    let end_byte = start_byte.saturating_add(body.as_bytes().len() as u64);
    let has_more = end_byte < total_bytes;
    let next_cursor = has_more.then(|| {
        let mut old_line = resume.as_ref().map(|value| value.old_line).unwrap_or(1);
        let mut new_line = resume.as_ref().map(|value| value.new_line).unwrap_or(1);
        git_diff_advance_line_numbers(&body, &mut old_line, &mut new_line);
        GitDiffPageCursor {
            snapshot: snapshot.clone(),
            offset: end_byte,
            old_line,
            new_line,
        }
        .encode()
    });

    Ok(GitDiffPage {
        returned_bytes: content.as_bytes().len() as u64,
        content,
        total_bytes,
        complete: !has_more,
        next_cursor,
    })
}

/// Full-diff oracle retained for regression comparisons. Production callers
/// use `git_diff_page_for_scope` so a large repository diff is never assembled
/// into an in-memory model/UI response.
#[cfg(test)]
pub(crate) fn git_diff_for_scope(
    root: &Path,
    scope: &GitDiffScope,
) -> CommandResult<WorkspaceGitDiff> {
    git_diff_for_scope_excluding_paths(root, scope, &[])
}

#[cfg(test)]
pub(crate) fn git_diff_for_scope_excluding_paths(
    root: &Path,
    scope: &GitDiffScope,
    excluded_paths: &[String],
) -> CommandResult<WorkspaceGitDiff> {
    ensure_git_repo(root)?;
    let (scope_kind, path) = match scope {
        GitDiffScope::File { path } => ("file", Some(validate_scope_path(root, path)?)),
        GitDiffScope::Folder { path } => ("folder", Some(validate_scope_path(root, path)?)),
        GitDiffScope::All => ("all", None),
    };
    let head_oid = run_git_checked(root, &["rev-parse", "HEAD"]).map_err(CommandError::GitFailed)?.trim().to_string();
    let mut args = vec!["diff", "--relative", head_oid.as_str(), "--no-color", "--"];
    let literal = path.as_deref().map(literal_git_pathspec);
    if let Some(path) = literal.as_deref() { args.push(path); }
    let mut diff = run_git_checked(root, &args).map_err(CommandError::GitFailed)?;
    for untracked_path in git_untracked_paths_for_scope(root, path.as_deref())
        .map_err(CommandError::GitFailed)?
    {
        if excluded_paths
            .iter()
            .any(|excluded| excluded.replace('\\', "/") == untracked_path)
        {
            continue;
        }
        let untracked_diff = git_no_index_diff_in_root(root, &untracked_path)
            .map_err(|error| CommandError::GitFailed(format!("untracked diff: {error}")))?;
        if untracked_diff.is_empty() {
            continue;
        }
        if !diff.is_empty() && !diff.ends_with('\n') {
            diff.push('\n');
        }
        diff.push_str(&untracked_diff);
    }
    let diff_bytes = diff.as_bytes().len() as u64;
    Ok(WorkspaceGitDiff {
        scope_kind: scope_kind.to_string(),
        view: "uncommitted".to_string(),
        commit_oid: None,
        head_oid,
        path,
        diff,
        file_index: Vec::new(),
        total_bytes: Some(diff_bytes),
        returned_bytes: diff_bytes,
        next_cursor: None,
        complete: true,
    })
}

/// Returns root-relative, non-ignored files that Git has not begun tracking,
/// optionally limited to one file or folder scope. NUL delimiters keep spaces
/// and other valid path characters intact.
fn git_untracked_paths_for_scope(root: &Path, path: Option<&str>) -> Result<Vec<String>, String> {
    let mut args = vec!["ls-files", "--others", "--exclude-standard", "-z", "--"];
    let literal = path.map(literal_git_pathspec);
    if let Some(path) = literal.as_deref() { args.push(path); }
    let stdout = run_git_checked(root, &args)?;
    Ok(stdout
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(|path| path.replace('\\', "/"))
        .collect())
}

fn git_status_core_for_root(root: &Path) -> CommandResult<WorkspaceGitStatus> {
    git_status_core(root, false)
}

fn git_status_core(root: &Path, scoped: bool) -> CommandResult<WorkspaceGitStatus> {
    ensure_git_repo(root)?;
    let mut args = vec!["status", "--porcelain=v2", "--branch"];
    if scoped { args.extend(["--", "."]); }
    let raw = run_git_checked(root, &args)
        .map_err(CommandError::GitFailed)?;
    let mut current_branch = String::new();
    let mut detached = false;
    let mut staged_count = 0u32;
    let mut unstaged_count = 0u32;
    let mut untracked_count = 0u32;
    let mut ahead = None;
    let mut behind = None;
    let mut head_oid = None;
    for line in raw.lines() {
        if let Some(oid) = line.strip_prefix("# branch.oid ") {
            if oid != "(initial)" { head_oid = Some(oid.to_string()); }
        } else if let Some(head) = line.strip_prefix("# branch.head ") {
            if head == "(detached)" {
                detached = true;
                current_branch = run_git(root, &["rev-parse", "--short", "HEAD"])
                    .map_err(CommandError::GitFailed)?
                    .map(|stdout| format!("detached @ {}", stdout.trim()))
                    .unwrap_or_else(|| "detached".to_string());
            } else {
                current_branch = head.to_string();
            }
        } else if let Some(ab) = line.strip_prefix("# branch.ab ") {
            let mut parts = ab.split_whitespace();
            ahead = parts
                .next()
                .and_then(|part| part.trim_start_matches('+').parse::<i64>().ok());
            behind = parts
                .next()
                .and_then(|part| part.trim_start_matches('-').parse::<i64>().ok());
        } else if line.starts_with("1 ") || line.starts_with("2 ") {
            let xy = line.split_whitespace().nth(1).unwrap_or("..");
            let mut states = xy.chars();
            if states.next().unwrap_or('.') != '.' {
                staged_count += 1;
            }
            if states.next().unwrap_or('.') != '.' {
                unstaged_count += 1;
            }
        } else if line.starts_with("? ") {
            untracked_count += 1;
        } else if line.starts_with("u ") {
            // Unmerged conflict entries need user attention like unstaged ones.
            unstaged_count += 1;
        }
    }
    Ok(WorkspaceGitStatus {
        has_changes: staged_count + unstaged_count + untracked_count > 0,
        current_branch,
        detached,
        staged_count,
        unstaged_count,
        untracked_count,
        ahead,
        behind,
        added_lines: None,
        removed_lines: None,
        head_oid,
    })
}

pub(crate) fn git_status_for_root(root: &Path) -> CommandResult<WorkspaceGitStatus> {
    let mut status = git_status_core(root, true)?;
    let (_, files) = git_diff_file_descriptors(root, None, &[], false).map_err(CommandError::GitFailed)?;
    status.added_lines = Some(files.iter().map(|file| file.added_lines).sum());
    status.removed_lines = Some(files.iter().map(|file| file.removed_lines).sum());
    Ok(status)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct GitPushTarget {
    remote: String,
    source_branch: String,
    source_oid: Option<String>,
    branch: String,
    tracking_branch: Option<String>,
    url: String,
}

fn git_remote_transport(url: &str) -> Option<&'static str> {
    if url.starts_with("https://") {
        return Some("https");
    }
    if url.starts_with("http://") {
        return Some("http");
    }
    if url.starts_with("ssh://") {
        return Some("ssh");
    }
    // Git's SCP-like SSH spelling: git@host:owner/repo.git. Reject anything
    // path-like before the colon so Windows drive paths never masquerade as
    // network remotes.
    if let Some((host, path)) = url.split_once(':') {
        if !host.is_empty()
            && !path.is_empty()
            && !host.contains('/')
            && !host.contains(char::from(92))
            && host.contains('@')
            && !url.contains("::")
        {
            return Some("ssh");
        }
    }
    None
}

fn github_repository_from_url(url: &str) -> Option<String> {
    let path = if let Some(rest) = url.strip_prefix("https://github.com/") {
        rest
    } else if let Some(rest) = url.strip_prefix("http://github.com/") {
        rest
    } else if let Some(rest) = url.strip_prefix("ssh://git@github.com/") {
        rest
    } else if let Some(rest) = url.strip_prefix("git@github.com:") {
        rest
    } else {
        return None;
    };
    let path = path.trim_end_matches('/').trim_end_matches(".git");
    let mut parts = path.split('/');
    let owner = parts.next()?.trim();
    let repo = parts.next()?.trim();
    if owner.is_empty() || repo.is_empty() || parts.next().is_some() {
        return None;
    }
    Some(format!("{owner}/{repo}"))
}

fn github_cli_binary(root: &Path) -> Option<PathBuf> {
    let search_path = crate::mcp::effective_path();
    crate::mcp::find_binary_matching("gh", &search_path, |path| {
        let Ok(canonical) = path.canonicalize() else {
            return false;
        };
        canonical.is_file() && !crate::path_safety::contains(root, &canonical)
    })
    .and_then(|path| path.canonicalize().ok())
}

fn github_cli_command(root: &Path) -> CommandResult<Command> {
    let binary = github_cli_binary(root).ok_or_else(|| {
        CommandError::GitFailed(
            "GitHub CLI (gh) is not installed or is not available on PATH.".to_string(),
        )
    })?;
    let mut command = Command::new(binary);
    command.env_clear();
    for key in [
        "PATH",
        "SystemRoot",
        "WINDIR",
        "TEMP",
        "TMP",
        "TMPDIR",
        "USERPROFILE",
        "HOME",
        "APPDATA",
        "LOCALAPPDATA",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "NO_PROXY",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    command
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_PAGER", "cat")
        .env("NO_COLOR", "1");
    crate::windows_spawn::mark_no_window(&mut command);
    Ok(command)
}

fn github_cli_authenticated(root: &Path) -> bool {
    let Ok(mut command) = github_cli_command(root) else {
        return false;
    };
    command
        .args(["auth", "status", "--hostname", "github.com"])
        .output()
        .is_ok_and(|output| output.status.success())
}

fn git_remote_names(root: &Path) -> CommandResult<Vec<String>> {
    let remotes = run_git_checked(root, &["remote"]).map_err(CommandError::GitFailed)?;
    Ok(remotes
        .lines()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect())
}

fn git_push_target_for_remote(
    root: &Path,
    status: &WorkspaceGitStatus,
    remote: &str,
) -> CommandResult<Option<GitPushTarget>> {
    if status.detached || status.current_branch.is_empty() {
        return Ok(None);
    }
    let names = git_remote_names(root)?;
    if !names.iter().any(|name| name == remote) {
        return Ok(None);
    }
    let urls = run_git_checked(root, &["remote", "get-url", "--push", "--all", remote])
        .map_err(CommandError::GitFailed)?;
    let urls = urls
        .lines()
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .collect::<Vec<_>>();
    if urls.len() != 1 {
        return Ok(None);
    }
    let url = urls[0];
    let safe_url = !(url.contains("::") && !url.contains("://"))
        && !url.contains(char::from(10))
        && !url.contains(char::from(13))
        && !url.starts_with('-')
        && (!url.contains("://")
            || ["https://", "http://", "ssh://", "git://", "file://"]
                .iter()
                .any(|prefix| url.starts_with(prefix)));
    if !safe_url {
        return Ok(None);
    }

    let upstream = git_config_value(root, &format!("branch.{}.remote", status.current_branch))?;
    let merge_ref = git_config_value(root, &format!("branch.{}.merge", status.current_branch))?;
    let branch = if upstream.as_deref() == Some(remote) {
        merge_ref
            .as_deref()
            .and_then(|reference| reference.strip_prefix("refs/heads/"))
            .unwrap_or(&status.current_branch)
            .to_string()
    } else {
        status.current_branch.clone()
    };
    validate_branch_name(&branch)?;
    let tracking_branch = if upstream.as_deref() == Some(remote) {
        merge_ref
            .as_deref()
            .and_then(|reference| reference.strip_prefix("refs/heads/"))
            .map(|branch| format!("{remote}/{branch}"))
    } else {
        None
    };
    Ok(Some(GitPushTarget {
        remote: remote.to_string(),
        source_branch: status.current_branch.clone(),
        source_oid: status.head_oid.clone(),
        branch,
        tracking_branch,
        url: url.to_string(),
    }))
}

fn git_network_push_targets_for_root(
    root: &Path,
    status: &WorkspaceGitStatus,
) -> CommandResult<Vec<GitPushTarget>> {
    let mut targets = Vec::new();
    for remote in git_remote_names(root)? {
        let Some(target) = git_push_target_for_remote(root, status, &remote)? else {
            continue;
        };
        if git_remote_transport(&target.url).is_some() {
            targets.push(target);
        }
    }
    Ok(targets)
}

fn git_default_branch_for_remote(root: &Path, remote: &str) -> CommandResult<Option<String>> {
    if let Ok(symbolic) = run_git_checked(
        root,
        &[
            "symbolic-ref",
            "--quiet",
            "--short",
            &format!("refs/remotes/{remote}/HEAD"),
        ],
    ) {
        let symbolic = symbolic.trim();
        if let Some(branch) = symbolic.strip_prefix(&format!("{remote}/")) {
            if validate_branch_name(branch).is_ok() {
                return Ok(Some(branch.to_string()));
            }
        }
    }
    for branch in ["main", "master"] {
        let remote_ref = format!("refs/remotes/{remote}/{branch}");
        let remote_exists =
            run_git_checked(root, &["show-ref", "--verify", "--quiet", &remote_ref]).is_ok();
        if remote_exists {
            return Ok(Some(branch.to_string()));
        }
    }
    Ok(None)
}

fn git_config_value(root: &Path, key: &str) -> CommandResult<Option<String>> {
    git_config_value_in_scope(root, key, None)
}

fn git_config_value_in_scope(root: &Path, key: &str, scope: Option<&str>) -> CommandResult<Option<String>> {
    let mut command = crate::host_git::command(root).map_err(CommandError::GitFailed)?;
    command.arg("config");
    if let Some(scope) = scope { command.arg(scope); }
    let output = command.args(["--get", key])
        .output().map_err(|error| CommandError::GitFailed(error.to_string()))?;
    match output.status.code() {
        Some(0) => Ok(Some(String::from_utf8_lossy(&output.stdout).trim().to_string())),
        Some(1) => Ok(None),
        _ => Err(CommandError::GitFailed(String::from_utf8_lossy(&output.stderr).trim().to_string())),
    }
}

fn git_identity_value(root: &Path, key: &str) -> CommandResult<Option<String>> {
    // Git's normal merged lookup already honors config.worktree over the
    // common repository config when extensions.worktreeConfig is enabled.
    // Forcing --worktree on an ordinary linked checkout is a fatal Git error
    // unless that optional extension is enabled.
    let local = git_config_value(root, key)?;
    if let Some(value) = local { return Ok(Some(value)); }
    git_global_scalar_value(key)
}

fn git_global_scalar_value(key: &str) -> CommandResult<Option<String>> {
    // Read scalar policy/identity values only. This does not enable global
    // hooks, helpers or includes for any host Git execution.
    let mut command = crate::host_git::standalone_command().map_err(CommandError::GitFailed)?;
    command.env_remove("GIT_CONFIG_GLOBAL");
    let output = command.args(["config", "--global", "--no-includes", "--get", key]).output()
        .map_err(|error| CommandError::GitFailed(error.to_string()))?;
    match output.status.code() {
        Some(0) => Ok(Some(String::from_utf8_lossy(&output.stdout).trim().to_string())),
        Some(1) => Ok(None),
        _ => Err(CommandError::GitFailed(String::from_utf8_lossy(&output.stderr).trim().to_string())),
    }
}

fn git_config_bool(value: &str) -> CommandResult<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" | "" => Ok(true),
        "false" | "no" | "off" | "0" => Ok(false),
        _ => Err(CommandError::GitFailed(
            "Unrecognized Git boolean configuration; refusing an unsigned commit.".to_string(),
        )),
    }
}

fn git_commit_signing_required(root: &Path) -> CommandResult<bool> {
    // Guarded host Git always passes `-c commit.gpgsign=false` to prevent
    // executing signing programs. An ordinary merged `config --get` sees that
    // forced value, hiding a real repository signing requirement. Explicit
    // scopes read the configuration without overriding the execution guard.
    let worktree_enabled = git_config_value_in_scope(root, "extensions.worktreeConfig", Some("--local"))?
        .map(|value| git_config_bool(&value))
        .transpose()?
        .unwrap_or(false);
    if worktree_enabled {
        if let Some(value) = git_config_value_in_scope(root, "commit.gpgsign", Some("--worktree"))? {
            return git_config_bool(&value);
        }
    }
    if let Some(value) = git_config_value_in_scope(root, "commit.gpgsign", Some("--local"))? {
        return git_config_bool(&value);
    }
    match git_global_scalar_value("commit.gpgsign")? {
        Some(value) => git_config_bool(&value),
        None => Ok(false),
    }
}

fn git_commit_identity(root: &Path) -> CommandResult<Option<(String, String)>> {
    match (git_identity_value(root, "user.name")?, git_identity_value(root, "user.email")?) {
        (Some(name), Some(email)) if !name.is_empty() && !email.is_empty()
            && !name.contains(['\0', '\r', '\n']) && !email.contains(['\0', '\r', '\n']) => Ok(Some((name, email))),
        _ => Ok(None),
    }
}

fn git_push_target_for_root(root: &Path, status: &WorkspaceGitStatus) -> CommandResult<Option<GitPushTarget>> {
    if status.detached || status.current_branch.is_empty() { return Ok(None); }
    let upstream = git_config_value(root, &format!("branch.{}.remote", status.current_branch))?;
    let configured = git_config_value(root, &format!("branch.{}.pushRemote", status.current_branch))?
        .or(git_config_value(root, "remote.pushDefault")?).or(upstream.clone());
    let merge_ref = git_config_value(root, &format!("branch.{}.merge", status.current_branch))?;
    let remotes = run_git_checked(root, &["remote"]).map_err(CommandError::GitFailed)?;
    let names = remotes.lines().filter(|name| !name.is_empty()).collect::<Vec<_>>();
    let remote = match configured {
        Some(remote) if names.contains(&remote.as_str()) => remote,
        Some(_) => return Ok(None),
        None if names.len() == 1 => names[0].to_string(),
        None => return Ok(None),
    };
    let urls = run_git_checked(root, &["remote", "get-url", "--push", "--all", &remote]).map_err(CommandError::GitFailed)?;
    let urls = urls.lines().collect::<Vec<_>>();
    if urls.len() != 1 { return Ok(None); }
    let url = urls[0];
    // A repository may name a transport helper. Direct Git UI never executes one.
    let safe_url = !(url.contains("::") && !url.contains("://")) && !url.contains(['\n', '\r']) && !url.starts_with('-')
        && (!url.contains("://") || ["https://", "http://", "ssh://", "git://", "file://"].iter().any(|prefix| url.starts_with(prefix)));
    if !safe_url { return Ok(None); }
    let branch = match merge_ref.as_deref().filter(|_| upstream.as_deref() == Some(remote.as_str())) {
        Some(reference) => match reference.strip_prefix("refs/heads/") {
            Some(branch) => branch.to_string(),
            None => return Ok(None),
        },
        None => status.current_branch.clone(),
    };
    validate_branch_name(&branch)?;
    let tracking_branch = match (upstream, merge_ref) {
        (Some(remote), Some(reference)) => reference.strip_prefix("refs/heads/").map(|branch| format!("{remote}/{branch}")),
        _ => None,
    };
    Ok(Some(GitPushTarget { remote, source_branch: status.current_branch.clone(), source_oid: status.head_oid.clone(), branch, tracking_branch, url: url.to_string() }))
}

fn git_push_availability(root: &Path, target: &GitPushTarget) -> CommandResult<(bool, bool)> {
    let remote_ref = format!("refs/remotes/{}/{}", target.remote, target.branch);
    let raw = run_git_checked(root, &["for-each-ref", "--format=%(objectname)", &remote_ref]).map_err(CommandError::GitFailed)?;
    let cached = raw.trim();
    if cached.is_empty() { return Ok((target.source_oid.is_some(), true)); }
    let Some(head) = target.source_oid.as_deref() else { return Ok((false, false)); };
    if cached == head { return Ok((false, true)); }
    let output = crate::host_git::command(root).map_err(CommandError::GitFailed)?
        .args(["merge-base", "--is-ancestor", cached, head]).output()
        .map_err(|error| CommandError::GitFailed(error.to_string()))?;
    match output.status.code() {
        Some(0) => Ok((true, true)),
        Some(1) => Ok((false, false)),
        _ => Err(CommandError::GitFailed(String::from_utf8_lossy(&output.stderr).trim().to_string())),
    }
}

fn git_remote_branch_oid(root: &Path, target: &GitPushTarget) -> CommandResult<Option<String>> {
    let Some(transport) = git_remote_transport(&target.url) else {
        return Ok(None);
    };
    let allowed_protocol = match transport {
        "http" => "http",
        "https" => "https",
        "ssh" => "ssh",
        _ => return Ok(None),
    };
    let mut command = crate::host_git::command(root).map_err(CommandError::GitFailed)?;
    command.env("GIT_ALLOW_PROTOCOL", allowed_protocol);
    let reference = format!("refs/heads/{}", target.branch);
    let output = command
        .args(["ls-remote", "--heads", "--", &target.remote, &reference])
        .output()
        .map_err(|error| CommandError::GitFailed(error.to_string()))?;
    if !output.status.success() {
        return Err(CommandError::GitFailed(
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        ));
    }
    let line = String::from_utf8_lossy(&output.stdout);
    let oid = line
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .find(|value| !value.is_empty())
        .map(str::to_string);
    Ok(oid)
}

#[derive(Default)]
pub(crate) struct SessionCommitScope {
    pub(crate) automatic: BTreeSet<String>,
    pub(crate) review_required: BTreeSet<String>,
}

fn verified_native_edit_paths(
    root: &Path,
    allowed: &BTreeSet<String>,
    scope: &mut SessionCommitScope,
    edit_paths: &BTreeMap<String, Vec<crate::execution_stream::SourceFileEditEvidence>>,
) -> CommandResult<()> {
    use sha2::Digest;
    for (path, events) in edit_paths {
        if !events.iter().any(|event| allowed.contains(&event.session_id)) {
            continue;
        }
        let current_file = root.join(&path);
        let current = match fs::symlink_metadata(&current_file) {
            Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() =>
                fs::read(&current_file).ok().map(|bytes| format!("{:x}", Sha256::digest(bytes))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            _ => {
                scope.automatic.remove(path.as_str());
                scope.review_required.insert(path.clone());
                continue;
            }
        };
        if !git_tree_entry_is_regular_or_missing(root, "HEAD", &path)? {
            scope.automatic.remove(path.as_str());
            scope.review_required.insert(path.clone());
            continue;
        }
        let mut baseline_command = crate::host_git::command(root).map_err(CommandError::GitFailed)?;
        let baseline_output = baseline_command.args(["show", &format!("HEAD:{path}")])
            .output().map_err(|error| CommandError::GitFailed(error.to_string()))?;
        let baseline = baseline_output.status.success()
            .then(|| format!("{:x}", Sha256::digest(&baseline_output.stdout)));

        // Find a complete, contiguous digest chain from the current Git HEAD
        // (or creation of an untracked file) to the on-disk bytes. A match to
        // the last worker write alone is not enough: it could include earlier
        // changes by an unrelated session. Missing/non-file tool evidence,
        // later external edits, or mixed owners require explicit human review.
        let verified = events.iter().enumerate().any(|(start, first)| {
            if first.before_sha256 != baseline { return false; }
            let mut cursor = baseline.clone();
            for event in &events[start..] {
                if !allowed.contains(&event.session_id)
                    || event.before_sha256 != cursor
                    || event.after_sha256.is_none()
                {
                    return false;
                }
                cursor = event.after_sha256.clone();
            }
            cursor == current
        });
        if verified {
            scope.automatic.insert(path.clone());
        } else {
            scope.automatic.remove(path.as_str());
            scope.review_required.insert(path.clone());
        }
    }
    Ok(())
}

// The immutable private Worker Result describes what W accepted, not what
// another session may subsequently have written to M. Compare actual blob
// content, not merely the changed path. When the worker was forked from a
// dirty parent snapshot, the path is deliberately left for review unless
// normal native edit evidence separately proves the complete HEAD -> disk
// chain.
pub(crate) fn git_tree_entry_is_regular_or_missing(
    root: &Path,
    tree: &str,
    path: &str,
) -> CommandResult<bool> {
    let raw = run_git_checked(root, &["ls-tree", "-z", tree, "--", path])
        .map_err(CommandError::GitFailed)?;
    let mut entries = raw.split('\0').filter(|part| !part.is_empty());
    let Some(entry) = entries.next() else { return Ok(true); };
    if entries.next().is_some() { return Ok(false); }
    let Some((header, found)) = entry.split_once('\t') else { return Ok(false); };
    if found != path { return Ok(false); }
    let mut parts = header.split_whitespace();
    let mode = parts.next();
    let entry_type = parts.next();
    Ok(matches!(mode, Some("100644" | "100755")) && entry_type == Some("blob"))
}

fn git_blob_sha256(root: &Path, tree: &str, path: &str) -> CommandResult<Option<String>> {
    use sha2::Digest;
    let mut command = crate::host_git::command(root).map_err(CommandError::GitFailed)?;
    let output = command.args(["show", &format!("{tree}:{path}")])
        .output().map_err(|error| CommandError::GitFailed(error.to_string()))?;
    Ok(output.status.success().then(|| format!("{:x}", Sha256::digest(&output.stdout))))
}

fn verified_private_delta_path(
    root: &Path,
    path: &str,
    baseline_tree: &str,
    candidate_tree: &str,
    allowed: &BTreeSet<String>,
    events: Option<&Vec<crate::execution_stream::SourceFileEditEvidence>>,
) -> CommandResult<bool> {
    use sha2::Digest;
    path_inside_root(root, path)?;
    if !git_tree_entry_is_regular_or_missing(root, baseline_tree, path)?
        || !git_tree_entry_is_regular_or_missing(root, candidate_tree, path)?
        || !git_tree_entry_is_regular_or_missing(root, "HEAD", path)?
    {
        return Ok(false);
    }
    let baseline = git_blob_sha256(root, baseline_tree, path)?;
    let head = git_blob_sha256(root, "HEAD", path)?;
    if baseline != head {
        return Ok(false);
    }
    let candidate = git_blob_sha256(root, candidate_tree, path)?;
    // Only ordinary files or deletions qualify. Gitlinks and symlinks need
    // entry-kind/mode-aware identity proof, not a followed filesystem read.
    let disk_path = root.join(path);
    let current = match fs::symlink_metadata(&disk_path) {
        Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() =>
            Some(format!("{:x}", Sha256::digest(
                fs::read(&disk_path).map_err(|error| CommandError::GitFailed(error.to_string()))?
            ))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        _ => return Ok(false),
    };
    if candidate == current {
        return Ok(true);
    }
    // Integration materialized the frozen candidate. A subsequent chain is
    // valid only when every write from that content to the present is by the
    // accepted session family. Missing or competing writes require review.
    Ok(events.is_some_and(|events| events.iter().enumerate().any(|(start, first)| {
        if first.before_sha256 != candidate { return false; }
        let mut cursor = candidate.clone();
        for event in &events[start..] {
            if !allowed.contains(&event.session_id)
                || event.before_sha256 != cursor || event.after_sha256.is_none()
            {
                return false;
            }
            cursor = event.after_sha256.clone();
        }
        cursor == current
    })))
}

pub(crate) fn session_commit_scope(
    paths: &CodeDwellerPaths,
    session_id: &str,
    root: &Path,
) -> CommandResult<SessionCommitScope> {
    let mut session_ids = BTreeSet::from([session_id.to_string()]);
    let mut accepted_private_runs = Vec::new();
    let mut queue = vec![session_id.to_string()];
    let root_identity = crate::path_safety::resolve_for_containment(root);
    let matches_root = |recorded: &str| {
        let path = crate::path_safety::native_path_spelling(Path::new(recorded));
        path.is_absolute()
            && crate::flint::host::check_reparse_safe(&path).is_ok()
            && path.canonicalize().ok().is_some_and(|resolved| {
                crate::path_safety::normalize(&resolved.to_string_lossy()) == root_identity
            })
    };

    while let Some(parent) = queue.pop() {
        for (run_id, run) in crate::sessions::agent_runs_for_parent(paths, &parent)? {
            // A taken-over worker can have an explicitly accepted result. The
            // historical status is not the acceptance decision. Conversely,
            // merely completing a run does not authorize its pending result.
            if !matches!(run.status, crate::sessions::RunStatus::Completed
                | crate::sessions::RunStatus::TakenOver)
            {
                continue;
            }
            // An accepted pre-takeover review is not authority for the later
            // taken-over workspace. Its separately frozen takeover revision
            // must be accepted; never fall back to the older review result.
            let revision = match run.status {
                crate::sessions::RunStatus::TakenOver => run.takeover_result_revision,
                crate::sessions::RunStatus::Completed => run.review_result_revision,
                _ => None,
            };
            let Some(revision) = revision else { continue };
            let Ok(result) = crate::worker_results::WorkerResultStore::load(paths, &run_id, revision)
                else { continue };
            let Ok(disposition) = crate::worker_results::WorkerResultStore::load_disposition(
                paths, &run_id, revision) else { continue };
            if disposition.review != crate::worker_results::WorkerResultReviewDisposition::Accepted {
                continue;
            }
            let Ok(source) = crate::worker_results::WorkerResultStore::source_disposition_checked(&result)
                else { continue };
            let in_shared_root = source == crate::worker_results::WorkerResultSourceDisposition::AlreadyInEffectiveWorkspace
                && matches_root(&result.target.effective_workspace_root);
            let in_integrated_root = source == crate::worker_results::WorkerResultSourceDisposition::PendingPrivateIntegration
                && disposition.git == crate::worker_results::WorkerResultPortionDisposition::Accepted
                && result.target.integration_target.as_ref().is_some_and(|target|
                    matches_root(&target.effective_root));
            if !in_shared_root && !in_integrated_root { continue; }
            if session_ids.insert(run_id.clone()) {
                queue.push(run_id.clone());
                if in_integrated_root { accepted_private_runs.push((run_id, revision)); }
            }
        }
    }

    // CodeWritten supplies path-level participation evidence, not exclusive
    // ownership of today's whole-file diff. Require review until stronger
    // before/after or frozen-source evidence proves the content.
    let mut scope = SessionCommitScope {
        automatic: BTreeSet::new(),
        review_required: crate::execution_stream::code_written_paths_for_sessions(paths, &session_ids)
            .map_err(CommandError::ToolFailed)?,
    };
    // Native ownership and accepted private-worker evidence consume the same
    // durable edits. Do not scan all historical execution logs a second time.
    let root_edits = crate::execution_stream::source_file_edits_for_workspace(paths, root)
        .map_err(CommandError::ToolFailed)?;
    verified_native_edit_paths(root, &session_ids, &mut scope, &root_edits)?;
    // Exact turn snapshots permit content-based attribution when independent
    // accepted workers edit disjoint lines in one file. Unlike path-only
    // participation they also preserve unknown/foreign ranges, so a mixed
    // file still requires whole-file review under today's Commit UI.
    let attributed = crate::turn_edits::git_attributed_files_for_sessions(
        paths, root, &session_ids,
    ).map_err(CommandError::ToolFailed)?;
    for path in attributed.review_required {
        if !scope.automatic.contains(&path) {
            scope.review_required.insert(path);
        }
    }
    for path in attributed.automatic {
        scope.review_required.remove(&path);
        scope.automatic.insert(path);
    }
    let native_verified = scope.automatic.clone();

    // A private W has no native write events under M. Its accepted frozen
    // delta can confer automatic authority only when integration is recorded
    // and the exact source blobs can be reconciled with M's current content.
    // The changed-name list alone is NEVER exclusive edit provenance.
    for (run_id, revision) in accepted_private_runs {
        let Ok(result) = crate::worker_results::WorkerResultStore::load(paths, &run_id, revision) else {
            continue;
        };
        let Some(delta) = result.git_source_delta.as_ref() else {
            continue;
        };
        let integrated = crate::worker_workspace::load_meta(paths, &run_id)
            .map_err(CommandError::ToolFailed)?
            .is_some_and(|meta| {
                matches!(meta.state, crate::worker_workspace::WorkspaceState::Integrated
                    | crate::worker_workspace::WorkspaceState::Released)
                    && matches_root(&meta.repo_root)
                    && meta.run_session_id == run_id
            });
        let raw = match run_git_checked(
            root,
            &[
                "diff",
                "--name-status",
                "-z",
                &delta.baseline_tree_oid,
                &delta.candidate_tree_oid,
                "--",
            ],
        ) {
            Ok(raw) => raw,
            Err(_) => continue,
        };
        for file in parse_git_name_status(&raw) {
            let mut paths_to_check = BTreeSet::from([file.path.replace('\\', "/")]);
            if let Some(old_path) = file.old_path { paths_to_check.insert(old_path.replace('\\', "/")); }
            if let Some(new_path) = file.new_path { paths_to_check.insert(new_path.replace('\\', "/")); }
            for path in paths_to_check {
                let verified = integrated && verified_private_delta_path(
                    root, &path, &delta.baseline_tree_oid, &delta.candidate_tree_oid,
                    &session_ids, root_edits.get(&path),
                )?;
                if verified || native_verified.contains(&path) {
                    scope.review_required.remove(&path);
                    scope.automatic.insert(path);
                } else {
                    scope.automatic.remove(&path);
                    scope.review_required.insert(path);
                }
            }
        }
    }
    // The staging area is a separate editable source. A path whose index
    // content differs from the verified working file must not become an
    // automatic staged-only commit (or bypass review in a full commit).
    let staged = run_git_checked(root, &["diff", "--cached", "--name-only", "-z", "--"])
        .map_err(CommandError::GitFailed)?;
    for path in staged.split('\0').filter(|path| !path.is_empty()) {
        if !scope.automatic.contains(path) { continue; }
        let mut index_command = crate::host_git::command(root).map_err(CommandError::GitFailed)?;
        use sha2::Digest;
        let output = index_command.args(["show", &format!(":{path}")])
            .output().map_err(|error| CommandError::GitFailed(error.to_string()))?;
        let index_hash = output.status.success()
            .then(|| format!("{:x}", Sha256::digest(&output.stdout)));
        let disk_hash = fs::read(root.join(path)).ok()
            .map(|bytes| format!("{:x}", Sha256::digest(bytes)));
        if index_hash != disk_hash {
            scope.automatic.remove(path);
            scope.review_required.insert(path.to_string());
        }
    }
    // Native verified paths may have been in CodeWritten's provisional review set.
    for path in &scope.automatic { scope.review_required.remove(path); }
    Ok(scope)
}

fn direct_ui_push_target_for_root(
    root: &Path,
    status: &WorkspaceGitStatus,
) -> CommandResult<(Option<GitPushTarget>, Option<String>)> {
    if let Some(configured) = git_push_target_for_root(root, status)? {
        if git_remote_transport(&configured.url).is_some() {
            return Ok((Some(configured), None));
        }
    }

    let targets = git_network_push_targets_for_root(root, status)?;
    match targets.as_slice() {
        [target] => Ok((Some(target.clone()), None)),
        [] => {
            let remotes = git_remote_names(root)?;
            let reason = if remotes.is_empty() {
                "No hosted push remote is configured for this repository."
            } else {
                "No hosted push remote is configured. Local/file remotes are excluded from Commit/Push/PR; use Propagate for Code Dweller build propagation or add a hosted Git remote."
            };
            Ok((None, Some(reason.to_string())))
        }
        _ => Ok((
            None,
            Some(
                "Multiple hosted push remotes are available. Choose the destination for this push."
                    .to_string(),
            ),
        )),
    }
}

fn git_action_state_for_scope(
    root: &Path,
    scope: Option<&BTreeSet<String>>,
    review_required: Option<&BTreeSet<String>>,
    direct_ui: bool,
) -> CommandResult<WorkspaceGitActionState> {
    let status = git_status_for_root(root)?;
    let (_, descriptors) =
        git_diff_file_descriptors(root, None, &[], true).map_err(CommandError::GitFailed)?;
    let cached = parse_git_numstat(
        &run_git_checked(root, &["diff", "--relative", "--no-ext-diff", "--no-textconv", "--cached", "--numstat", "-z", "--"])
            .map_err(CommandError::GitFailed)?,
    );
    // A porcelain rename record carries two paths, but committing only its
    // destination silently leaves the source deletion behind. Expose both
    // sides as independently reviewable changes so selection is exact.
    let prefix = run_git_checked(root, &["rev-parse", "--show-prefix"]).map_err(CommandError::GitFailed)?;
    let prefix = prefix.trim_end_matches(['\r', '\n']);
    let raw = run_git_checked(root, &["status", "--porcelain=v1", "-z", "--no-renames", "--untracked-files=all"])
        .map_err(CommandError::GitFailed)?;
    let mut parts = raw.split('\0').filter(|part| !part.is_empty());
    let mut flags = BTreeMap::<String, (bool, bool)>::new();
    let mut conflicts = false;
    while let Some(record) = parts.next() {
        let bytes = record.as_bytes();
        if bytes.len() < 4 {
            return Err(CommandError::GitFailed(
                "unrecognized Git status record".to_string(),
            ));
        }
        let x = bytes[0];
        let y = bytes[1];
        conflicts |= x == b'U'
            || y == b'U'
            || (x == b'A' && y == b'A')
            || (x == b'D' && y == b'D');
        let repo_path = record[3..].replace('\\', "/");
        let Some(path) = repo_path.strip_prefix(prefix) else { continue; };
        if path.is_empty() { continue; }
        flags.insert(path.to_string(), (x != b' ' && x != b'?', y != b' ' || x == b'?'));
        if x == b'R' || x == b'C' || y == b'R' || y == b'C' {
            parts.next();
        }
    }
    let totals = descriptors
        .iter()
        .map(|file| {
            (
                file.path.replace('\\', "/"),
                (file.added_lines, file.removed_lines),
            )
        })
        .collect::<HashMap<_, _>>();
    let all_files = flags
        .into_iter()
        .map(|(path, (staged, unstaged))| {
            let (added_lines, removed_lines) =
                totals.get(&path).copied().unwrap_or((0, 0));
            let (staged_added_lines, staged_removed_lines) =
                cached.get(&path).copied().unwrap_or((0, 0));
            WorkspaceGitActionFile {
                path,
                staged,
                unstaged,
                added_lines,
                removed_lines,
                staged_added_lines,
                staged_removed_lines,
            }
        })
        .collect::<Vec<_>>();
    let files = match scope {
        Some(scope) => all_files
            .iter()
            .filter(|file| scope.contains(&file.path))
            .cloned()
            .collect::<Vec<_>>(),
        None => all_files.clone(),
    };
    let review_required_files = match review_required {
        Some(review_required) => all_files.iter()
            .filter(|file| review_required.contains(&file.path))
            .cloned().collect::<Vec<_>>(),
        None => Vec::new(),
    };
    let excluded_files = match scope {
        Some(scope) => all_files
            .iter()
            .filter(|file| !scope.contains(&file.path)
                && !review_required.is_some_and(|review| review.contains(&file.path)))
            .cloned()
            .collect::<Vec<_>>(),
        None => Vec::new(),
    };
    let excluded_count = excluded_files.len() as u32;

    let repo_root = crate::host_git::repository_root(root).map_err(CommandError::GitFailed)?;
    let scope_valid = root
        .canonicalize()
        .map_err(|error| CommandError::GitFailed(error.to_string()))?
        == repo_root;
    let identity = git_commit_identity(root)?.is_some();
    let signing = git_commit_signing_required(root)?;
    let operation = [
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "rebase-merge",
        "rebase-apply",
    ]
    .iter()
    .map(|name| {
        run_git_checked(root, &["rev-parse", "--git-path", name])
            .map(|value| root.join(value.trim()).exists())
    })
    .collect::<Result<Vec<_>, _>>()
    .map_err(CommandError::GitFailed)?
    .into_iter()
    .any(|exists| exists);

    let raw_target = if scope_valid && !conflicts && !operation {
        git_push_target_for_root(root, &status)?
    } else {
        None
    };
    let network_targets = if direct_ui && scope_valid && !conflicts && !operation {
        git_network_push_targets_for_root(root, &status)?
    } else {
        Vec::new()
    };
    let target = if direct_ui {
        raw_target
            .clone()
            .filter(|target| git_remote_transport(&target.url).is_some())
            .or_else(|| (network_targets.len() == 1).then(|| network_targets[0].clone()))
    } else {
        raw_target.clone()
    };
    let transport_reason = if direct_ui && target.is_none() {
        if network_targets.len() > 1 {
            Some("Multiple hosted push remotes are available. Choose the destination for this push.".to_string())
        } else if network_targets.is_empty() {
            let remote_count = git_remote_names(root)?.len();
            if remote_count > 0 {
                Some(
                    "No hosted push remote is configured. Local/file remotes are excluded from Commit/Push/PR; use Propagate for Code Dweller build propagation or add a hosted Git remote."
                        .to_string(),
                )
            } else {
                Some("No hosted push remote is configured for this repository.".to_string())
            }
        } else {
            None
        }
    } else {
        None
    };
    let push_target_candidates = if direct_ui {
        network_targets.clone()
    } else {
        raw_target.clone().into_iter().collect()
    };
    let mut push_targets = Vec::new();
    for candidate in &push_target_candidates {
        let (candidate_can_push, candidate_can_push_after_commit) =
            git_push_availability(root, candidate)?;
        push_targets.push(WorkspaceGitPushTargetView {
            remote: candidate.remote.clone(),
            branch: candidate.branch.clone(),
            url: candidate.url.clone(),
            tracking_branch: candidate.tracking_branch.clone(),
            github_repository: github_repository_from_url(&candidate.url),
            default_branch: git_default_branch_for_remote(root, &candidate.remote)?,
            can_push: candidate_can_push,
            can_push_after_commit: candidate_can_push_after_commit,
        });
    }
    let (can_push, can_push_after_commit) = match &target {
        Some(target) => git_push_availability(root, target)?,
        None => (false, false),
    };
    let github_cli_available = github_cli_binary(root).is_some();
    let github_repository = target
        .as_ref()
        .and_then(|target| github_repository_from_url(&target.url));
    let pr_base_branch = match target.as_ref() {
        Some(target) if github_repository.is_some() => {
            git_default_branch_for_remote(root, &target.remote)?
        }
        _ => None,
    };

    let repository_reason = if !scope_valid {
        Some("Select the repository root to commit or push its full change scope.".to_string())
    } else if conflicts || operation {
        Some(
            "Finish the merge, rebase, or conflict resolution before committing or pushing."
                .to_string(),
        )
    } else {
        None
    };
    let commit_blocked_reason = repository_reason.clone().or_else(|| {
        if !identity {
            Some("Configure your Git name and email before committing.".to_string())
        } else if signing {
            Some(
                "Signing is enabled. Use your Git client for signed commits.".to_string(),
            )
        } else if all_files.is_empty() {
            Some("There are no Git changes to commit.".to_string())
        } else {
            None
        }
    });
    let push_blocked_reason = repository_reason
        .clone()
        .or(transport_reason)
        .or_else(|| {
            if target.is_none() {
                Some("Choose a hosted push destination.".to_string())
            } else if !can_push_after_commit {
                Some("Update this branch from its push destination before pushing.".to_string())
            } else if !can_push {
                Some("The current branch has nothing to push.".to_string())
            } else {
                None
            }
        });
    let pr_blocked_reason = repository_reason.clone().or_else(|| {
        if target.is_none() {
            Some("Choose a hosted GitHub push destination before creating a PR.".to_string())
        } else if github_repository.is_none() {
            Some("Create PR currently requires a GitHub remote.".to_string())
        } else if !github_cli_available {
            Some("Install GitHub CLI (gh) and sign in with gh auth login to create PRs from Code Dweller.".to_string())
        } else if pr_base_branch.is_none() {
            Some("Code Dweller could not determine the GitHub base branch. Fetch the remote default branch or configure its remote HEAD.".to_string())
        } else {
            None
        }
    });

    let can_commit = scope_valid
        && identity
        && !signing
        && !conflicts
        && !operation
        && all_files.iter().any(|file| file.staged || file.unstaged);
    let raw_status =
        run_git_checked(root, &["status", "--porcelain=v2", "--branch", "-z"])
            .map_err(CommandError::GitFailed)?;
    let mut revision = Sha256::new();
    revision.update(root.to_string_lossy().as_bytes());
    revision.update(raw_status.as_bytes());
    for args in [
        vec!["rev-parse", "--git-dir"],
        vec!["ls-files", "--stage", "-z"],
    ] {
        revision.update(run_git_checked(root, &args).map_err(CommandError::GitFailed)?.as_bytes());
    }
    for descriptor in &descriptors {
        revision.update(descriptor.path.as_bytes());
        if let Some(identity) = &descriptor.identity {
            revision.update(identity.sha256.as_bytes());
        }
    }
    if let Some(scope) = scope {
        for path in scope {
            revision.update(path.as_bytes());
            revision.update([0]);
        }
    }
    if let Some(review_required) = review_required {
        for path in review_required {
            revision.update(path.as_bytes());
            revision.update([1]);
        }
    }
    revision.update(format!("{target:?}").as_bytes());
    revision.update(format!("{raw_target:?}").as_bytes());
    revision.update(format!("{push_target_candidates:?}").as_bytes());

    Ok(WorkspaceGitActionState {
        status,
        files,
        review_required_files,
        excluded_count,
        excluded_files,
        can_commit,
        can_push,
        can_push_after_commit,
        push_targets,
        push_remote: target.as_ref().map(|target| target.remote.clone()),
        push_target: target
            .as_ref()
            .map(|target| format!("{}/{}", target.remote, target.branch)),
        tracking_branch: target
            .as_ref()
            .and_then(|target| target.tracking_branch.clone()),
        github_cli_available,
        github_repository,
        pr_base_branch,
        pr_blocked_reason,
        blocked_reason: commit_blocked_reason
            .clone()
            .or_else(|| push_blocked_reason.clone()),
        commit_blocked_reason,
        push_blocked_reason,
        revision: format!("{:x}", revision.finalize()),
    })
}

#[cfg(test)]
fn git_action_state_for_root(root: &Path) -> CommandResult<WorkspaceGitActionState> {
    git_action_state_for_scope(root, None, None, false)
}

fn git_action_state_for_session(
    paths: &CodeDwellerPaths,
    session_id: &str,
    root: &Path,
) -> CommandResult<WorkspaceGitActionState> {
    let scope = session_commit_scope(paths, session_id, root)?;
    let state = git_action_state_for_scope(root, Some(&scope.automatic), Some(&scope.review_required), true)?;
    remember_git_review_state(root, session_id, &state);
    Ok(state)
}

#[cfg(test)]
pub(crate) fn commit_verified_session_scope_for_test(
    paths: &CodeDwellerPaths,
    session_id: &str,
    root: &Path,
) -> CommandResult<WorkspaceGitStatus> {
    let state = git_action_state_for_session(paths, session_id, root)?;
    git_commit_for_session(paths, session_id, root,
        "commit verified accepted-worker changes", true, &state.revision, &[])
}

fn ensure_git_action_revision(state: &WorkspaceGitActionState, expected: &str) -> CommandResult<()> {
    if expected.is_empty() || expected != state.revision {
        return Err(CommandError::GitFailed("Git state changed since review. Refresh the dialog and review the changes again.".to_string()));
    }
    Ok(())
}

fn run_git_with_env_input(
    root: &Path,
    args: &[&str],
    env: &[(&str, std::ffi::OsString)],
    input: &[u8],
) -> Result<String, String> {
    let mut command = crate::host_git::command(root)?;
    command.args(args);
    crate::host_git::apply_extra_env(&mut command, env)?;
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| format!("failed to run git: {error}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(input)
            .map_err(|error| format!("write git stdin: {error}"))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|error| format!("wait for git: {error}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
    }
}

fn literal_git_pathspec(path: &str) -> String {
    format!(":(literal){path}")
}

#[cfg(test)]
fn git_commit_for_session(
    paths: &CodeDwellerPaths,
    session_id: &str,
    root: &Path,
    message: &str,
    include_unstaged: bool,
    expected: &str,
    reviewed_paths: &[String],
) -> CommandResult<WorkspaceGitStatus> {
    git_commit_for_session_with_review(paths, session_id, root, message,
        include_unstaged, expected, reviewed_paths, &[], None)
}

fn git_commit_for_session_with_review(
    paths: &CodeDwellerPaths,
    session_id: &str,
    root: &Path,
    message: &str,
    include_unstaged: bool,
    expected: &str,
    reviewed_paths: &[String],
    reviewed_files: &[GitReviewedFile],
    selected_automatic: Option<&[String]>,
) -> CommandResult<WorkspaceGitStatus> {
    const MAX_COMMIT_SCOPE_PATHS: usize = 256;

    if message.trim().is_empty() || message.contains('\0') {
        return Err(CommandError::GitFailed(
            "A commit message is required.".to_string(),
        ));
    }

    let state = git_action_state_for_session(paths, session_id, root)?;
    ensure_git_action_revision(&state, expected)?;
    if !state.can_commit {
        return Err(CommandError::GitFailed(
            state
                .commit_blocked_reason
                .unwrap_or_else(|| "No session-owned changes are available to commit.".to_string()),
        ));
    }

    let raw_scope = session_commit_scope(paths, session_id, root)?;
    let proofs = reviewed_files.iter().map(|proof| (proof.path.clone(), proof))
        .collect::<BTreeMap<_, _>>();
    let legacy = reviewed_paths.iter().cloned().collect::<BTreeSet<_>>();
    let mut reviewed = legacy.clone();
    reviewed.extend(proofs.keys().cloned());
    let eligible_review = raw_scope.review_required.iter().cloned()
        .chain(state.excluded_files.iter().map(|file| file.path.clone()))
        .collect::<BTreeSet<_>>();
    if reviewed.len() != reviewed_paths.len() + reviewed_files.len()
        || !legacy.is_subset(&raw_scope.review_required)
        || !reviewed.is_subset(&eligible_review)
    {
        return Err(CommandError::GitFailed(
            "Selected review files are no longer in this workspace's review scope. Refresh the dialog."
                .to_string(),
        ));
    }
    for proof in reviewed_files {
        if proof.revision != expected
            || proof.review_receipt != git_review_receipt(session_id, &proof.path, &proof.revision, &proof.content_hash, include_unstaged)
            || git_review_content_hash(root, &proof.path, include_unstaged)? != proof.content_hash
        {
            return Err(CommandError::GitFailed(
                "An approved file changed after its exact diff was reviewed. Review it again.".to_string()));
        }
    }
    let selected_auto = selected_automatic.map(|paths| paths.iter().cloned().collect::<BTreeSet<_>>());
    if selected_automatic.is_some_and(|paths|
        paths.len() != selected_auto.as_ref().map_or(0, BTreeSet::len)
    ) || selected_auto.as_ref().is_some_and(|set|
        !set.is_subset(&state.files.iter().map(|file| file.path.clone()).collect())
    ) {
        return Err(CommandError::GitFailed("Commit proposal contains a file outside verified session ownership.".to_string()));
    }
    let eligible_files = state.files.iter().filter(|file|
        selected_auto.as_ref().is_none_or(|selected| selected.contains(&file.path))
    ).chain(
        state.review_required_files.iter().chain(&state.excluded_files)
            .filter(|file| reviewed.contains(&file.path)),
    ).filter(|file| file.staged || include_unstaged && file.unstaged)
        .map(|file| file.path.clone()).collect::<BTreeSet<_>>();
    if eligible_files.is_empty() {
        return Err(CommandError::GitFailed(
                "Select a verified file or approve an exact Git diff before committing.".to_string(),
        ));
    }
    if eligible_files.len() > MAX_COMMIT_SCOPE_PATHS {
        return Err(CommandError::GitFailed(format!(
            "This session changed more than {MAX_COMMIT_SCOPE_PATHS} paths. Use your Git client to review and commit that unusually large scope."
        )));
    }
    for path in &eligible_files {
        path_inside_root(root, path)?;
    }
    let pathspecs = eligible_files
        .iter()
        .map(|path| literal_git_pathspec(path))
        .collect::<Vec<_>>();

    let index_text =
        run_git_checked(root, &["rev-parse", "--git-path", "index"]).map_err(CommandError::GitFailed)?;
    let index = root.join(index_text.trim());
    let lock = index.with_file_name("index.lock");
    let mut lock_file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock)
        .map_err(|error| CommandError::GitFailed(format!("Cannot lock the Git index: {error}")))?;

    let result = (|| {
        let current = git_action_state_for_session(paths, session_id, root)?;
        ensure_git_action_revision(&current, expected)?;

        let index_parent = index
            .parent()
            .ok_or_else(|| CommandError::GitFailed("Git index has no directory".to_string()))?;
        let temporary =
            tempfile::tempdir_in(index_parent).map_err(|error| CommandError::GitFailed(error.to_string()))?;
        let commit_index = temporary.path().join("commit-index");
        let publish_index = temporary.path().join("publish-index");
        let commit_env = crate::worker_workspace::temp_index_env(&commit_index);
        let publish_env = crate::worker_workspace::temp_index_env(&publish_index);

        let head_exists = current.status.head_oid.is_some();
        if head_exists {
            crate::worker_workspace::git_with_env(root, &["read-tree", "HEAD"], &commit_env)
                .map_err(CommandError::GitFailed)?;
        } else {
            crate::worker_workspace::git_with_env(root, &["read-tree", "--empty"], &commit_env)
                .map_err(CommandError::GitFailed)?;
        }

        if include_unstaged {
            let mut attr_args = vec![
                "check-attr".to_string(),
                "-z".to_string(),
                "filter".to_string(),
                "--".to_string(),
            ];
            attr_args.extend(eligible_files.iter().cloned());
            let refs = attr_args.iter().map(String::as_str).collect::<Vec<_>>();
            let attributes = run_git_checked(root, &refs).map_err(CommandError::GitFailed)?;
            let fields = attributes
                .split('\0')
                .filter(|field| !field.is_empty())
                .collect::<Vec<_>>();
            if fields
                .chunks_exact(3)
                .any(|record| record[2] != "unspecified" && record[2] != "unset")
            {
                return Err(CommandError::GitFailed(
                    "Git clean filters require your Git client. Stage those files there, then commit staged changes here."
                        .to_string(),
                ));
            }
            let mut args = vec!["add".to_string(), "-A".to_string(), "--".to_string()];
            args.extend(pathspecs.iter().cloned());
            let refs = args.iter().map(String::as_str).collect::<Vec<_>>();
            crate::worker_workspace::git_with_env(root, &refs, &commit_env)
                .map_err(CommandError::GitFailed)?;
        } else {
            let mut ls_args =
                vec!["ls-files".to_string(), "--stage".to_string(), "-z".to_string(), "--".to_string()];
            ls_args.extend(pathspecs.iter().cloned());
            let refs = ls_args.iter().map(String::as_str).collect::<Vec<_>>();
            let staged_entries = run_git_checked(root, &refs).map_err(CommandError::GitFailed)?;
            if !staged_entries.is_empty() {
                run_git_with_env_input(
                    root,
                    &["update-index", "-z", "--index-info"],
                    &commit_env,
                    staged_entries.as_bytes(),
                )
                .map_err(CommandError::GitFailed)?;
            }

            let mut deleted_args = vec![
                "diff".to_string(),
                "--cached".to_string(),
                "--no-renames".to_string(),
                "--name-only".to_string(),
                "-z".to_string(),
                "--diff-filter=D".to_string(),
                "--".to_string(),
            ];
            deleted_args.extend(pathspecs.iter().cloned());
            let refs = deleted_args.iter().map(String::as_str).collect::<Vec<_>>();
            let deleted = run_git_checked(root, &refs).map_err(CommandError::GitFailed)?;
            let deleted_paths = deleted
                .split('\0')
                .filter(|path| !path.is_empty())
                // update-index takes literal filenames, not Git pathspec
                // magic; passing :(literal)foo silently misses the entry.
                .map(str::to_owned)
                .collect::<Vec<_>>();
            if !deleted_paths.is_empty() {
                let mut args = vec![
                    "update-index".to_string(),
                    "--force-remove".to_string(),
                    "--".to_string(),
                ];
                args.extend(deleted_paths);
                let refs = args.iter().map(String::as_str).collect::<Vec<_>>();
                crate::worker_workspace::git_with_env(root, &refs, &commit_env)
                    .map_err(CommandError::GitFailed)?;
            }
        }

        let staged_check = crate::worker_workspace::git_with_env(
            root,
            &["diff", "--cached", "--name-only"],
            &commit_env,
        )
        .map_err(CommandError::GitFailed)?;
        if staged_check.trim().is_empty() {
            return Err(CommandError::GitFailed(
                "No session-owned changes are selected for this commit.".to_string(),
            ));
        }

        // The temp index is now the exact object set Git will commit. Verify
        // ownership again AFTER materializing it: a concurrent writer must
        // not be able to race between the earlier UI refresh and 'git add'
        // and smuggle changed bytes into an automatic commit.
        let final_scope = session_commit_scope(paths, session_id, root)?;
        if eligible_files.iter().any(|path| {
            !reviewed.contains(path) && !final_scope.automatic.contains(path)
        }) {
            return Err(CommandError::GitFailed(
                "A selected file changed while preparing the commit. Refresh the review before committing."
                    .to_string(),
            ));
        }
        if include_unstaged {
            for path in &eligible_files {
                let mut inspect = crate::host_git::command(root).map_err(CommandError::GitFailed)?;
                let output = inspect.envs(commit_env.iter().cloned())
                    .args(["show", &format!(":{path}")])
                    .output().map_err(|error| CommandError::GitFailed(error.to_string()))?;
                let index_bytes = output.status.success().then_some(output.stdout);
                let disk_bytes = match fs::symlink_metadata(root.join(path)) {
                    Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() =>
                        Some(fs::read(root.join(path))
                            .map_err(|error| CommandError::GitFailed(error.to_string()))?),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                    _ => return Err(CommandError::GitFailed(
                        "A selected file is not an ordinary file. Refresh the review.".to_string(),
                    )),
                };
                // Git can normalize worktree bytes (e.g. CRLF -> LF). Verify
                // that its canonical blob matches the one in our temp index,
                // rather than demanding byte equality with the disk file.
                let matches_index = match (index_bytes.as_deref(), disk_bytes.as_deref()) {
                    (None, None) => true,
                    (Some(staged), Some(disk)) => {
                        let path_arg = format!("--path={path}");
                        let expected = run_git_with_env_input(
                            root, &["hash-object", &path_arg, "--stdin"], &[], disk,
                        ).map_err(CommandError::GitFailed)?;
                        let actual = run_git_with_env_input(
                            root, &["hash-object", "--stdin"], &[], staged,
                        ).map_err(CommandError::GitFailed)?;
                        expected.trim() == actual.trim()
                    }
                    _ => false,
                };
                if !matches_index {
                    return Err(CommandError::GitFailed(
                        "A selected file changed during Git staging. No commit was created; refresh the review."
                            .to_string(),
                    ));
                }
            }
        }
        // The exact staged file content is the object that Git commits. It
        // must still match the preview the human approved, including when a
        // different session's changes were explicitly selected.
        for proof in reviewed_files {
            if include_unstaged {
                // The review binds the actual worktree bytes, while Git's
                // canonical index blob has already been checked above.
                if git_review_content_hash(root, &proof.path, true)? != proof.content_hash {
                    return Err(CommandError::GitFailed(
                        "An approved file changed while Git staged it. Review the file again.".to_string()));
                }
                continue;
            }
            let mut inspect = crate::host_git::command(root).map_err(CommandError::GitFailed)?;
            let bytes = inspect.envs(commit_env.iter().cloned())
                .args(["show", &format!(":{}", proof.path)])
                .output().map_err(|err| CommandError::GitFailed(err.to_string()))?;
            let mut hash = Sha256::new();
            hash.update(proof.path.as_bytes());
            hash.update([0]);
            if bytes.status.success() {
                hash.update([1]);
                hash.update(bytes.stdout);
            } else {
                hash.update([0]);
            }
            if format!("{:x}", hash.finalize()) != proof.content_hash {
                return Err(CommandError::GitFailed(
                    "The staged file no longer matches the exact diff approved for this commit.".to_string()));
            }
        }

        let (name, email) = git_commit_identity(root)?
            .ok_or_else(|| CommandError::GitFailed("Git commit identity is unavailable.".to_string()))?;
        let mut commit_identity_env = commit_env.clone();
        commit_identity_env.extend([
            ("GIT_AUTHOR_NAME", name.clone().into()),
            ("GIT_COMMITTER_NAME", name.into()),
            ("GIT_AUTHOR_EMAIL", email.clone().into()),
            ("GIT_COMMITTER_EMAIL", email.into()),
        ]);
        crate::worker_workspace::git_with_env(
            root,
            &["commit", "-m", message.trim()],
            &commit_identity_env,
        )
        .map_err(CommandError::GitFailed)?;

        // Rebuild the real index from its pre-commit bytes, then reset only the
        // paths included in this commit to the new HEAD. Unrelated staged work
        // remains byte-for-byte represented in the published index.
        match fs::copy(&index, &publish_index) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                crate::worker_workspace::git_with_env(root, &["read-tree", "--empty"], &publish_env)
                    .map_err(CommandError::GitFailed)?;
            }
            Err(error) => {
                return Err(CommandError::GitFailed(format!(
                    "Commit succeeded, but the Git index could not be snapshotted: {error}"
                )))
            }
        }
        let mut reset_args = vec![
            "reset".to_string(),
            "-q".to_string(),
            "HEAD".to_string(),
            "--".to_string(),
        ];
        reset_args.extend(pathspecs.iter().cloned());
        let refs = reset_args.iter().map(String::as_str).collect::<Vec<_>>();
        crate::worker_workspace::git_with_env(root, &refs, &publish_env)
            .map_err(|error| {
                CommandError::GitFailed(format!(
                    "Commit succeeded, but its paths could not be reconciled in the Git index: {error}"
                ))
            })?;

        let bytes = fs::read(&publish_index).map_err(|error| {
            CommandError::GitFailed(format!(
                "Commit succeeded, but its reconciled Git index could not be read: {error}"
            ))
        })?;
        lock_file
            .write_all(&bytes)
            .and_then(|_| lock_file.sync_all())
            .map_err(|error| {
                CommandError::GitFailed(format!(
                    "Commit succeeded, but its Git index could not be saved: {error}"
                ))
            })?;
        Ok(())
    })();

    drop(lock_file);
    let result = match result {
        Ok(()) => replace_file_atomically(&lock, &index).map_err(|error| {
            CommandError::GitFailed(format!(
                "Commit succeeded, but updating the Git index failed: {error}"
            ))
        }),
        Err(error) => {
            let _ = fs::remove_file(&lock);
            Err(error)
        }
    };
    result.and_then(|_| git_status_for_root(root))
}

#[cfg(test)]
fn git_commit_for_root(root: &Path, message: &str, include_unstaged: bool, expected: &str) -> CommandResult<WorkspaceGitStatus> {
    if message.trim().is_empty() || message.contains('\0') { return Err(CommandError::GitFailed("A commit message is required.".to_string())); }
    let state = git_action_state_for_root(root)?;
    ensure_git_action_revision(&state, expected)?;
    if !state.can_commit || !state.files.iter().any(|file| file.staged || include_unstaged && file.unstaged) {
        return Err(CommandError::GitFailed(state.blocked_reason.unwrap_or_else(|| "No selected changes to commit.".to_string())));
    }
    let index_text = run_git_checked(root, &["rev-parse", "--git-path", "index"]).map_err(CommandError::GitFailed)?;
    let index = root.join(index_text.trim());
    let lock = index.with_file_name("index.lock");
    let mut lock_file = fs::OpenOptions::new().write(true).create_new(true).open(&lock)
        .map_err(|error| CommandError::GitFailed(format!("Cannot lock the Git index: {error}")))?;
    let mut published = false;
    let result = (|| {
        let current = git_action_state_for_root(root)?;
        ensure_git_action_revision(&current, expected)?;
        let temporary = tempfile::tempdir_in(index.parent().ok_or_else(|| CommandError::GitFailed("Git index has no directory".to_string()))?)
            .map_err(|error| CommandError::GitFailed(error.to_string()))?;
        let staged_index = temporary.path().join("index");
        let mut env = crate::worker_workspace::temp_index_env(&staged_index);
        let (name, email) = git_commit_identity(root)?.ok_or_else(|| CommandError::GitFailed("Git commit identity is unavailable.".to_string()))?;
        env.extend([
            ("GIT_AUTHOR_NAME", name.clone().into()), ("GIT_COMMITTER_NAME", name.into()),
            ("GIT_AUTHOR_EMAIL", email.clone().into()), ("GIT_COMMITTER_EMAIL", email.into()),
        ]);
        match fs::copy(&index, &staged_index) {
            Ok(_) => {},
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                crate::worker_workspace::git_with_env(root, &["read-tree", "--empty"], &env).map_err(CommandError::GitFailed)?;
            },
            Err(error) => return Err(CommandError::GitFailed(format!("Cannot snapshot the Git index: {error}"))),
        }
        if include_unstaged {
            let mut args = vec!["check-attr", "-z", "filter", "--"];
            args.extend(current.files.iter().map(|file| file.path.as_str()));
            let attributes = run_git_checked(root, &args).map_err(CommandError::GitFailed)?;
            let fields = attributes.split('\0').filter(|field| !field.is_empty()).collect::<Vec<_>>();
            if fields.chunks_exact(3).any(|record| record[2] != "unspecified" && record[2] != "unset") {
                return Err(CommandError::GitFailed("Git clean filters require your Git client. Stage those files there, then commit staged changes here.".to_string()));
            }
            crate::worker_workspace::git_with_env(root, &["add", "-A", "--", "."], &env).map_err(CommandError::GitFailed)?;
        }
        ensure_git_action_revision(&git_action_state_for_root(root)?, expected)?;
        crate::worker_workspace::git_with_env(root, &["commit", "-m", message.trim()], &env).map_err(CommandError::GitFailed)?;
        if include_unstaged {
            let bytes = fs::read(&staged_index).map_err(|error| CommandError::GitFailed(format!("Commit succeeded, but its index could not be read: {error}")))?;
            lock_file.write_all(&bytes).and_then(|_| lock_file.sync_all())
                .map_err(|error| CommandError::GitFailed(format!("Commit succeeded, but its index could not be saved: {error}")))?;
        }
        Ok(())
    })();
    drop(lock_file);
    let result = match result {
        Ok(()) if include_unstaged => {
            let publish = replace_file_atomically(&lock, &index)
                .map_err(|error| CommandError::GitFailed(format!("Commit succeeded, but updating the index failed: {error}")));
            published = publish.is_ok();
            publish
        },
        Ok(()) => Ok(()),
        Err(error) => Err(error),
    };
    if !published { let _ = fs::remove_file(&lock); }
    result.and_then(|_| git_status_for_root(root))
}

fn git_push_for_target(root: &Path, target: &GitPushTarget) -> CommandResult<()> {
    let mut command = crate::host_git::command(root).map_err(CommandError::GitFailed)?;
    // Keep the guarded repository configuration handles alive while proving
    // that the exact reviewed remote URL/branch still resolves identically.
    if git_push_target_for_remote(root, &git_status_core_for_root(root)?, &target.remote)?
        .as_ref()
        != Some(target)
    {
        return Err(CommandError::GitFailed(
            "The reviewed push target changed.".to_string(),
        ));
    }
    let Some(transport) = git_remote_transport(&target.url) else {
        return Err(CommandError::GitFailed(
            "Commit/Push/PR only pushes to hosted HTTP(S) or SSH remotes. Local/file remotes belong to Propagate or another explicit local Git workflow."
                .to_string(),
        ));
    };
    let allowed_protocols = match transport {
        "http" => "http",
        "https" => "https",
        "ssh" => "ssh",
        _ => {
            return Err(CommandError::GitFailed(
                "Unsupported hosted Git transport.".to_string(),
            ));
        }
    };
    command.env("GIT_ALLOW_PROTOCOL", allowed_protocols);
    command.arg("push");
    let source = target.source_oid.as_deref().ok_or_else(|| {
        CommandError::GitFailed("There is no reviewed commit to push.".to_string())
    })?;
    command.args([
        "--porcelain",
        "--",
        &target.remote,
        &format!("{source}:refs/heads/{}", target.branch),
    ]);
    let output = command
        .output()
        .map_err(|error| CommandError::GitFailed(error.to_string()))?;
    if !output.status.success() {
        return Err(CommandError::GitFailed(
            String::from_utf8_lossy(&output.stderr).trim().to_string(),
        ));
    }
    Ok(())
}

pub(crate) fn git_branches_for_root(root: &Path) -> CommandResult<WorkspaceGitBranches> {
    ensure_git_repo(root)?;
    let local = run_git_checked(
        root,
        &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
    )
    .map_err(CommandError::GitFailed)?
    .lines()
    .map(str::trim)
    .filter(|line| !line.is_empty())
    .map(String::from)
    .collect::<Vec<_>>();
    // Remote refs come from the local ref store only; listing them never
    // touches the network.
    let remote = run_git_checked(
        root,
        &["for-each-ref", "--format=%(refname:short)", "refs/remotes"],
    )
    .map_err(CommandError::GitFailed)?
    .lines()
    .map(str::trim)
    .filter(|line| !line.is_empty() && !line.ends_with("/HEAD"))
    .map(String::from)
    .collect::<Vec<_>>();
    let current = run_git(root, &["rev-parse", "--abbrev-ref", "HEAD"])
        .map_err(CommandError::GitFailed)?
        .map(|stdout| stdout.trim().to_string())
        .filter(|branch| !branch.is_empty() && branch != "HEAD");
    Ok(WorkspaceGitBranches {
        current,
        local,
        remote,
    })
}

/// Conservative subset of `git check-ref-format --branch`: rejects anything
/// git would reject plus anything that could be parsed as a command flag, so
/// a branch name can never smuggle arguments into the git invocation.
fn validate_branch_name(name: &str) -> CommandResult<String> {
    let name = name.trim();
    let invalid = |reason: &str| {
        Err(CommandError::GitFailed(format!(
            "invalid branch name: {reason}"
        )))
    };
    if name.is_empty() {
        return invalid("name is empty");
    }
    if name.len() > 200 {
        return invalid("name is too long");
    }
    if name == "@" {
        return invalid("'@' is reserved");
    }
    if name.starts_with('-') || name.starts_with('/') {
        return invalid("name cannot start with '-' or '/'");
    }
    if name.ends_with('/') {
        return invalid("name cannot end with '/'");
    }
    if name.contains("..") || name.contains("//") || name.contains("@{") {
        return invalid("name contains a forbidden sequence");
    }
    const FORBIDDEN: [char; 9] = ['~', '^', ':', '?', '*', '[', '\\', ' ', '\t'];
    if name
        .chars()
        .any(|ch| ch.is_control() || FORBIDDEN.contains(&ch))
    {
        return invalid("name contains forbidden characters");
    }
    if name.split('/').any(|segment| {
        segment.is_empty()
            || segment.starts_with('.')
            || segment.ends_with('.')
            || segment.ends_with(".lock")
    }) {
        return invalid("name has an invalid path segment");
    }
    Ok(name.to_string())
}

fn checkout_branch_at(root: &Path, branch_name: &str) -> CommandResult<WorkspaceGitStatus> {
    ensure_git_repo(root)?;
    let branch = validate_branch_name(branch_name)?;
    // Plain checkout only — no --force, no stash, no merge. When local
    // changes would be overwritten git refuses, and that refusal is returned
    // to the user verbatim.
    run_git_checked(root, &["checkout", &branch]).map_err(CommandError::GitFailed)?;
    git_status_for_root(root)
}

fn create_and_checkout_branch_at(
    root: &Path,
    branch_name: &str,
) -> CommandResult<WorkspaceGitStatus> {
    ensure_git_repo(root)?;
    let branch = validate_branch_name(branch_name)?;
    if run_git_checked(
        root,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ],
    )
    .is_ok()
    {
        return Err(CommandError::GitFailed(format!(
            "branch '{branch}' already exists; pick it from the branch list instead"
        )));
    }
    run_git_checked(root, &["checkout", "-b", &branch]).map_err(CommandError::GitFailed)?;
    git_status_for_root(root)
}
