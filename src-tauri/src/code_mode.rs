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
    collections::{BTreeMap, HashMap},
    fs,
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
};
use tauri::{AppHandle, Emitter, Manager, State};
#[cfg(test)]
use std::collections::HashSet;

const CONFIG_FILE: &str = "code-mode.json";
const MAX_TREE_FILES: usize = 600;
const MAX_WORKSPACE_PREVIEW_BYTES: u64 = 1_000_000;
const TREE_CHANGED_EVENT: &str = "codeModeTreeChanged";
const WATCH_DEBOUNCE_MS: u64 = 300;
const DEFAULT_TREE_SKIP: &[&str] = &[".git", "node_modules", "target", "dist"];
const APPLIED_DIFF_LEDGER_VERSION: u32 = 1;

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
    applied_diffs: Mutex<Vec<AppliedDiff>>,
    chunked_write_buffers: Mutex<BTreeMap<String, String>>,
    // The active filesystem watcher, and the root it is currently watching.
    // Re-armed only when the watched root changes so a repeated
    // `workspace_tree` call from the same root never spawns a second watcher.
    watcher: Mutex<
        Option<notify_debouncer_mini::Debouncer<notify_debouncer_mini::notify::RecommendedWatcher>>,
    >,
    watched_root: Mutex<Option<PathBuf>>,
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
    truncated: bool,
    limit: usize,
    total_files: usize,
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
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AppliedDiff {
    pub path: String,
    pub snapshot_path: String,
    pub added: u32,
    pub removed: u32,
    pub turn_id: Option<String>,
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
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceGitBranches {
    current: Option<String>,
    local: Vec<String>,
    remote: Vec<String>,
}

#[tauri::command]
pub fn set_workspace_root(
    app: AppHandle,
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
    restore_applied_diffs(&paths, &state, &root);
    ensure_watcher(&app, &state, &root, session_id.as_deref());
    Ok(WorkspaceRootState {
        root: Some(root.to_string_lossy().to_string()),
        persisted: true,
        dialog_available: false,
    })
}

/// (Re)arms the workspace filesystem watcher for `root`. A no-op when a
/// watcher is already running for the same root; restarts (drops the old
/// debouncer, which stops its watch thread) when the root differs. Debounced
/// ~300ms so a burst of writes collapses into one `codeModeTreeChanged`.
/// Whether a changed path is one the viewport could ever render, i.e. whether
/// it lies outside every `DEFAULT_TREE_SKIP` directory.
///
/// Matched on path *components* relative to the watched root, not on substrings:
/// a project legitimately named `.../target-audience/src` must not be silenced
/// because its name starts with a skip entry, and the root's own path may
/// contain a skip name (a workspace under `.../node_modules/pkg` is unusual but
/// is the user's choice) without muting the entire watch.
fn watched_path_is_visible(root: &Path, path: &Path) -> bool {
    let relative = path.strip_prefix(root).unwrap_or(path);
    !relative.components().any(|component| {
        matches!(component, std::path::Component::Normal(name)
            if DEFAULT_TREE_SKIP.iter().any(|skip| name.eq_ignore_ascii_case(skip)))
    })
}

fn ensure_watcher(
    app: &AppHandle,
    state: &CodeModeState,
    root: &Path,
    session_id: Option<&str>,
) {
    {
        let watched = state.watched_root.lock().unwrap();
        if watched.as_deref() == Some(root) {
            return;
        }
    }
    use notify_debouncer_mini::{new_debouncer, notify::RecursiveMode};
    let app_for_watcher = app.clone();
    let watch_root = root.to_path_buf();
    let watch_session_id = session_id.map(str::to_string);
    let result = new_debouncer(
        std::time::Duration::from_millis(WATCH_DEBOUNCE_MS),
        move |events: notify_debouncer_mini::DebounceEventResult| {
            let Ok(events) = events else {
                return;
            };
            // `DEFAULT_TREE_SKIP` governed only the tree WALK, so the watcher
            // still fired on everything underneath it. A build writing into
            // `target/`, an npm install, or any git operation touching `.git/`
            // therefore produced a continuous stream of `codeModeTreeChanged`,
            // each one costing the frontend a full tree + diff + status
            // refresh for directories it will never display. Skipping them
            // here — the notification is only worth sending for paths the
            // viewport can actually show.
            if !events
                .iter()
                .any(|event| watched_path_is_visible(&watch_root, &event.path))
            {
                return;
            }
            let _ = app_for_watcher.emit(
                TREE_CHANGED_EVENT,
                json!({
                    "timestamp": Local::now().to_rfc3339(),
                    "sessionId": watch_session_id,
                }),
            );
        },
    );
    let mut debouncer = match result {
        Ok(debouncer) => debouncer,
        Err(_) => return,
    };
    if debouncer
        .watcher()
        .watch(root, RecursiveMode::Recursive)
        .is_err()
    {
        return;
    }
    *state.watcher.lock().unwrap() = Some(debouncer);
    *state.watched_root.lock().unwrap() = Some(root.to_path_buf());
}

#[tauri::command]
pub fn get_workspace_root(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    session_id: Option<String>,
) -> CommandResult<WorkspaceRootState> {
    // Display truth, not operating truth: a picker showing "select root" has to
    // be able to report nothing. Answering with the operating fallback here is
    // what would put the source root in the picker as though the user had
    // chosen it.
    Ok(WorkspaceRootState {
        root: chosen_root_for_session(paths.inner(), &state, session_id.as_deref())
            .map(|path| path.to_string_lossy().to_string()),
        persisted: true,
        dialog_available: false,
    })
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
    if session_id.is_none() {
        state.applied_diffs.lock().unwrap().clear();
    }
    Ok(WorkspaceRootState {
        root: None,
        persisted: true,
        dialog_available: false,
    })
}

#[tauri::command]
pub fn workspace_tree(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    session_id: Option<String>,
) -> CommandResult<WorkspaceTree> {
    let root = require_root(&paths, &state, session_id.as_deref())?;
    ensure_watcher(&app, &state, &root, session_id.as_deref());
    build_tree(&root, &state.pending_diffs.lock().unwrap())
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
    let root = require_root(&paths, &state, session_id.as_deref())?;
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
    let root = require_root(&paths, &state, session_id.as_deref())?;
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

#[tauri::command]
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

#[tauri::command]
pub fn applied_diffs(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    session_id: Option<String>,
) -> CommandResult<Vec<AppliedDiff>> {
    let root = require_root(&paths, &state, session_id.as_deref())?;
    restore_applied_diffs(&paths, &state, &root);
    let records = state.applied_diffs.lock().unwrap().clone();
    Ok(aggregate_applied_diffs(&root, &records))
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
                applied_at: last.applied_at.clone(),
                existed: first.existed,
                before_hash: first.before_hash.clone(),
                after_hash: content_hash(&current),
            })
        })
        .collect()
}

#[tauri::command]
pub fn read_workspace_file(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    path: String,
    session_id: Option<String>,
) -> CommandResult<WorkspaceFileContent> {
    let root = require_root(&paths, &state, session_id.as_deref())?;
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
            message: Some("File too large for full Code Viewport preview. Showing only content the agent actually reads.".to_string()),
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

/// Reads a produced artifact by absolute path for the Artifacts-card preview.
///
/// Unlike `read_workspace_file`, this is deliberately NOT bound to the selected
/// code-mode workspace root: deliverables live under the agentic output root
/// (`the_cave`) or, for `source_root_write` tasks, under the source root — and
/// either can sit outside a user-chosen workspace root, which is exactly the
/// case where the in-card preview used to fail with "Preview unavailable".
///
/// Reads stay confined to those two app-owned output roots. Arbitrary absolute
/// paths are rejected, so this widens the preview to the run's own output
/// without opening a general "read any file" surface.
#[tauri::command]
pub fn read_output_artifact(
    paths: State<'_, CodeDwellerPaths>,
    path: String,
) -> CommandResult<WorkspaceFileContent> {
    let target = artifact_within_output_roots(&paths, &path)?;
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

/// Canonicalizes an absolute artifact path and confirms it lives inside one of
/// the app-owned output roots (`the_cave` or the source root). Rejects relative
/// paths, missing files, and anything outside those roots.
fn artifact_within_output_roots(paths: &CodeDwellerPaths, path: &str) -> CommandResult<PathBuf> {
    let candidate = PathBuf::from(path);
    if !candidate.is_absolute() {
        return Err(CommandError::ToolFailed(
            "artifact path must be absolute".to_string(),
        ));
    }
    // Deliverables exist on disk, so canonicalize the file itself — this also
    // collapses any `..` before the containment check (SEC-PATHSAFE-001).
    let canonical = candidate
        .canonicalize()
        .map_err(|error| CommandError::ToolFailed(format!("resolve artifact: {error}")))?;
    let normalized_target = crate::path_safety::normalize(&canonical.to_string_lossy());
    for root in [&paths.the_cave, &paths.source_root] {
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
        "artifact is outside the run output roots".to_string(),
    ))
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
    let old_content = fs::read_to_string(&target).unwrap_or_default();
    let (added, removed) = diff_counts(&old_content, &new_content);
    let relative = normalize_relative(root, target);
    let diff = PendingDiff {
        path: relative.clone(),
        old_content,
        new_content,
        added,
        removed,
        registered_at: Local::now().to_rfc3339(),
        turn_id: turn_id.clone(),
    };
    state
        .pending_diffs
        .lock()
        .unwrap()
        .insert(relative.clone(), diff.clone());
    emit_code_mode_event(
        &app,
        &paths,
        "codeModePendingDiff",
        json!({
            "path": relative,
            "added": added,
            "removed": removed,
            "turnId": turn_id,
            "hostMessageId": turn_id,
        }),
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

fn code_mode_mutation_lease(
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

struct CodeModeSourceMutationEpoch {
    assigned: Option<crate::workspace_assignment::WorkspaceSourceMutationEpoch>,
    root: Option<crate::workspace_assignment::RootSourceMutationEpoch>,
}

impl CodeModeSourceMutationEpoch {
    fn close(&mut self) -> CommandResult<()> {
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

fn begin_code_mode_source_mutation(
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
    let result = apply_diff(&app, &paths, &state, &root, diff)?;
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
        applied.push(apply_diff(&app, &paths, &state, &root, diff)?);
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
    let removed = state.pending_diffs.lock().unwrap().remove(&path);
    let turn_id = removed.and_then(|diff| diff.turn_id);
    emit_code_mode_event(
        &app,
        &paths,
        "codeModeDiffRejected",
        json!({ "path": path, "turnId": turn_id, "hostMessageId": turn_id }),
    )?;
    build_tree(&root, &state.pending_diffs.lock().unwrap())
}

const MAX_APPLIED_PREVIEW_CHARS: usize = 40_000;

#[tauri::command]
pub fn applied_diff_preview(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    path: String,
    session_id: Option<String>,
) -> CommandResult<AppliedDiffPreview> {
    let root = require_root(&paths, &state, session_id.as_deref())?;
    restore_applied_diffs(&paths, &state, &root);
    // Earliest record for the path: the preview is the cumulative session
    // diff (session baseline → current file), not just the last rewrite.
    let applied = state
        .applied_diffs
        .lock()
        .unwrap()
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
    let mut command = Command::new("git");
    crate::windows_spawn::mark_no_window(&mut command);
    let output = command
        .args(["diff", "--no-index", "--"])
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
    undo_applied_diff_inner(&app, &paths, &state, &root, &path)?;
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
    restore_applied_diffs(&paths, &state, &root);
    // One undo per file: undo_applied_diff_inner restores the session baseline
    // and drops every record for the path, so duplicate paths would error.
    let mut seen = std::collections::HashSet::new();
    let paths_to_undo = state
        .applied_diffs
        .lock()
        .unwrap()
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
    for path in paths_to_undo {
        undo_applied_diff_inner(&app, &paths, &state, &root, &path)?;
    }
    if let Some(epoch) = source_mutation_epoch.as_mut() {
        epoch.close()?;
    }
    build_tree(&root, &state.pending_diffs.lock().unwrap())
}

#[tauri::command]
pub fn workspace_git_diff(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    scope: GitDiffScope,
    max_bytes: Option<u64>,
    cursor: Option<String>,
    session_id: Option<String>,
) -> CommandResult<WorkspaceGitDiff> {
    let root = require_root(&paths, &state, session_id.as_deref())?;
    git_diff_page_for_scope(
        &root,
        &scope,
        max_bytes.map(|value| value as usize),
        cursor.as_deref(),
        &[],
    )
}

#[tauri::command]
pub fn workspace_git_status(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    session_id: Option<String>,
) -> CommandResult<WorkspaceGitStatus> {
    let root = require_root(&paths, &state, session_id.as_deref())?;
    git_status_for_root(&root)
}

#[tauri::command]
pub fn workspace_git_branches(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    session_id: Option<String>,
) -> CommandResult<WorkspaceGitBranches> {
    let root = require_root(&paths, &state, session_id.as_deref())?;
    git_branches_for_root(&root)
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
    Ok(root.unwrap_or_else(|| paths.source_root.clone()))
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
        _ => Ok(legacy.unwrap_or_else(|| paths.source_root.clone())),
    }
}

pub(crate) fn current_root(
    paths: &CodeDwellerPaths,
    state: &CodeModeState,
    session_id: Option<&str>,
) -> CommandResult<Option<PathBuf>> {
    Ok(Some(workspace_root_for_session(paths, state, session_id)?))
}

fn require_root(
    paths: &CodeDwellerPaths,
    state: &CodeModeState,
    session_id: Option<&str>,
) -> CommandResult<PathBuf> {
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
    let mut existing = candidate.parent().unwrap_or(root);
    while !existing.exists() {
        existing = existing.parent().unwrap_or(root);
        if existing == root {
            break;
        }
    }
    let canonical_parent = existing
        .canonicalize()
        .map_err(|error| CommandError::ToolFailed(format!("resolve parent: {error}")))?;
    // Containment comparison is owned by the shared path-safety primitive
    // (SEC-PATHSAFE-001): normalize both canonicalized paths (verbatim-strip,
    // case-fold, separator-anchor) instead of a raw `Path::starts_with`, which
    // only matched correctly because both sides happened to be canonicalized.
    if !crate::path_safety::is_within(
        &crate::path_safety::normalize(&canonical_parent.to_string_lossy()),
        &crate::path_safety::normalize(&root.to_string_lossy()),
    ) {
        return Err(CommandError::ToolFailed(
            "path outside workspace root".to_string(),
        ));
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

fn normalize_relative(root: &Path, path: &Path) -> String {
    let root = strip_extended_prefix(root);
    let path = strip_extended_prefix(path);
    path.strip_prefix(&root)
        .unwrap_or(&path)
        .to_string_lossy()
        .replace('\\', "/")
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

fn build_tree(
    root: &Path,
    pending: &BTreeMap<String, PendingDiff>,
) -> CommandResult<WorkspaceTree> {
    let git_stats = git_diff_stats(root);
    let untracked = git_untracked_paths(root);
    let (files, total_files) = collect_files(root, pending, &git_stats, &untracked);
    let truncated = total_files > files.len();
    let branch = git_branch(root);
    let (aggregate_added, aggregate_removed) = aggregate_diff_counts(&git_stats, pending);
    let directory_stats = aggregate_directory_stats(&git_stats, pending);
    Ok(WorkspaceTree {
        root: root.to_string_lossy().to_string(),
        branch,
        files,
        aggregate_added,
        aggregate_removed,
        truncated,
        limit: MAX_TREE_FILES,
        total_files,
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

/// `.gitignore`-aware tree walk (via the `ignore` crate's `WalkBuilder`,
/// same walker `ripgrep` uses). Directories that are never useful in a code
/// viewport (`.git`, `node_modules`, `target`, `dist`) are always skipped,
/// even outside a `.gitignore` rule; everything else defers to gitignore
/// rules. Aggregation happens over the complete walk; only the returned render
/// list is capped after stable sorting.
fn collect_files(
    root: &Path,
    pending: &BTreeMap<String, PendingDiff>,
    git_stats: &BTreeMap<String, (u32, u32)>,
    untracked: &std::collections::HashSet<String>,
) -> (Vec<WorkspaceFileEntry>, usize) {
    let mut files = Vec::new();
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .filter_entry(|entry| {
            entry.file_type().is_some_and(|ft| !ft.is_dir())
                || !DEFAULT_TREE_SKIP.contains(&entry.file_name().to_string_lossy().as_ref())
        })
        .build();
    for entry in walker {
        let Ok(entry) = entry else { continue };
        let Some(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            continue;
        }
        let path = entry.path();
        let relative = normalize_relative(root, path);
        if relative.is_empty() {
            continue;
        }
        let pending_diff = pending.get(&relative);
        let git_diff = git_stats.get(&relative).copied().unwrap_or((0, 0));
        let has_git_diff = git_stats.contains_key(&relative);
        let is_untracked = untracked.contains(&relative);
        files.push(WorkspaceFileEntry {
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
        });
    }
    // Changed files (git diff or pending) must survive the render-slice cap.
    // Directory aggregates are computed over the full walk, so a changed file
    // dropped by truncation leaves its folder showing a +/- count that reveals
    // no children when expanded. Order changed files first, then alphabetical,
    // so the cap only ever sheds unchanged files.
    let is_changed = |file: &WorkspaceFileEntry| file.pending || file.added > 0 || file.removed > 0;
    files.sort_by(|left, right| {
        is_changed(right)
            .cmp(&is_changed(left))
            .then_with(|| left.path.cmp(&right.path))
    });
    let total_files = files.len();
    files.truncate(MAX_TREE_FILES);
    (files, total_files)
}

/// Untracked file paths (root-relative, `/`-separated) via
/// `git status --porcelain`. Never fabricates line counts for these — the
/// tree only surfaces the boolean `untracked` marker.
pub(crate) fn git_untracked_paths(root: &Path) -> std::collections::HashSet<String> {
    let Some(stdout) = run_git(root, &["status", "--porcelain", "--untracked-files=all"]) else {
        return std::collections::HashSet::new();
    };
    stdout
        .lines()
        .filter_map(|line| {
            if !line.starts_with("??") {
                return None;
            }
            let path = line.get(3..)?.trim();
            Some(path.replace('\\', "/"))
        })
        .collect()
}

fn git_branch(root: &Path) -> String {
    run_git(root, &["rev-parse", "--abbrev-ref", "HEAD"])
        .map(|stdout| stdout.trim().to_string())
        .filter(|branch| !branch.is_empty())
        .unwrap_or_else(|| "no-git".to_string())
}

fn git_diff_stats(root: &Path) -> BTreeMap<String, (u32, u32)> {
    let Some(stdout) = run_git(root, &["diff", "HEAD", "--numstat", "--"]) else {
        return BTreeMap::new();
    };
    let mut stats = BTreeMap::new();
    for line in stdout.lines() {
        let parts = line.split('\t').collect::<Vec<_>>();
        if parts.len() < 3 {
            continue;
        }
        let added = parts[0].parse::<u32>().unwrap_or(0);
        let removed = parts[1].parse::<u32>().unwrap_or(0);
        let path = parts[2].replace('\\', "/");
        stats.insert(path, (added, removed));
    }
    stats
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
) -> CommandResult<ApplyDiffResult> {
    let target = path_inside_root(root, &diff.path)?;
    // Preserve the stored provenance from when the diff was staged, so a staged
    // edit accepted later still restores with its originating turn.
    let turn_id = diff.turn_id.clone();
    let applied =
        apply_workspace_edit(app, paths, state, root, &target, diff.new_content, turn_id)?;
    emit_code_mode_event(
        app,
        paths,
        "codeModeDiffAccepted",
        json!({ "path": applied.path, "snapshotPath": applied.snapshot_path }),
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
) -> CommandResult<AppliedDiff> {
    // The first write after a restart must not append to an empty in-memory
    // list and replace the durable workspace history with only that record.
    restore_applied_diffs(paths, state, root);
    let relative = normalize_relative(root, target);
    let existed = target.exists();
    let old_bytes = fs::read(target).unwrap_or_default();
    let before_hash = content_hash(&old_bytes);
    let after_hash = content_hash(new_content.as_bytes());
    let old_content = String::from_utf8_lossy(&old_bytes);
    let (added, removed) = diff_counts(&old_content, &new_content);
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
    if let Err(error) = crate::tool_loop::invalidate_validation_after_mutation(paths, root, "code_mode_apply_workspace_edit") {
        // The mutation already committed: the command must not report
        // failure. Mark validation stale/unknown so no later pass can
        // claim the pre-mutation evidence is still current.
        crate::tool_loop::mark_validation_stale_after_bookkeeping_failure(
            paths, root, "code_mode_apply_workspace_edit",
            &error,
        );
    }
    let applied = AppliedDiff {
        path: relative.clone(),
        snapshot_path: snapshot_path.to_string_lossy().to_string(),
        added,
        removed,
        turn_id,
        applied_at: Local::now().to_rfc3339(),
        existed,
        before_hash,
        after_hash,
    };
    let mut records = state.applied_diffs.lock().unwrap();
    records.push(applied.clone());
    persist_applied_diff_ledger(&paths, root, &records)?;
    drop(records);
    emit_code_mode_event(
        app,
        paths,
        "codeModeDiffApplied",
        json!({
            "path": relative,
            "snapshotPath": applied.snapshot_path,
            "added": added,
            "removed": removed,
            "turnId": applied.turn_id,
            "hostMessageId": applied.turn_id,
            "appliedAt": applied.applied_at,
            "existed": applied.existed,
            "beforeHash": applied.before_hash,
            "afterHash": applied.after_hash,
        }),
    )?;
    Ok(applied)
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
        undo_applied_diff_inner(app, paths, state, root, &path)?;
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
    restore_applied_diffs(paths, state, root);
    let records = state.applied_diffs.lock().unwrap();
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

fn undo_applied_diff_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &CodeModeState,
    root: &Path,
    path: &str,
) -> CommandResult<AppliedDiff> {
    restore_applied_diffs(paths, state, root);
    // Undo restores the session baseline: the EARLIEST snapshot for the path.
    // The conflict check uses the LATEST record — the current bytes must still
    // match the last recorded write or an external edit would be destroyed.
    let (applied, latest) = {
        let records = state.applied_diffs.lock().unwrap();
        let earliest = records
            .iter()
            .find(|diff| diff.path == path)
            .cloned()
            .ok_or_else(|| CommandError::ToolFailed(format!("applied diff not found: {path}")))?;
        let latest = records
            .iter()
            .rev()
            .find(|diff| diff.path == path)
            .cloned()
            .expect("earliest record implies at least one match");
        (earliest, latest)
    };
    let target = path_inside_root(root, &applied.path)?;
    let current_bytes = fs::read(&target).unwrap_or_default();
    if applied_undo_conflicts(&latest, &current_bytes) {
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
    let mut records = state.applied_diffs.lock().unwrap();
    let remaining = records
        .iter()
        .filter(|record| record.path != applied.path)
        .cloned()
        .collect::<Vec<_>>();
    persist_applied_diff_ledger(&paths, root, &remaining)?;
    records.retain(|record| record.path != applied.path);
    drop(records);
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

fn read_applied_diff_ledger(paths: &CodeDwellerPaths) -> Result<AppliedDiffLedger, String> {
    let path = applied_diff_ledger_path(paths);
    if !path.is_file() {
        return Ok(AppliedDiffLedger {
            version: APPLIED_DIFF_LEDGER_VERSION,
            records: Vec::new(),
        });
    }
    let bytes = fs::read(&path).map_err(|error| format!("read applied diff ledger: {error}"))?;
    let ledger = serde_json::from_slice::<AppliedDiffLedger>(&bytes)
        .map_err(|error| format!("parse applied diff ledger: {error}"))?;
    if ledger.version != APPLIED_DIFF_LEDGER_VERSION {
        return Err(format!(
            "unsupported applied diff ledger version {}",
            ledger.version
        ));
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
) -> CommandResult<Vec<AppliedDiff>> {
    let ledger = read_applied_diff_ledger(paths)
        .map_err(|error| CommandError::ToolFailed(error.to_string()))?;
    let identity = workspace_identity(root);
    Ok(ledger
        .records
        .into_iter()
        .filter(|record| record.workspace_root == identity)
        .filter(|record| is_valid_persisted_applied_diff(paths, root, &record.diff))
        .map(|record| record.diff)
        .collect())
}

/// Replace the active workspace's records while preserving history belonging
/// to every other workspace in the shared app-data ledger.
fn persist_applied_diff_ledger(
    paths: &CodeDwellerPaths,
    root: &Path,
    records: &[AppliedDiff],
) -> CommandResult<()> {
    let mut ledger = read_applied_diff_ledger(paths)
        .map_err(|error| CommandError::ToolFailed(error.to_string()))?;
    let identity = workspace_identity(root);
    ledger
        .records
        .retain(|record| record.workspace_root != identity);
    ledger.records.extend(records.iter().cloned().map(|diff| PersistedAppliedDiff {
        workspace_root: identity.clone(),
        diff,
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

fn restore_applied_diffs(paths: &CodeDwellerPaths, state: &CodeModeState, root: &Path) {
    let mut applied_diffs = state.applied_diffs.lock().unwrap();
    if let Ok(records) = load_applied_diff_ledger(paths, root) {
        *applied_diffs = records;
    }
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
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(existing: *const u16, new_name: *const u16, flags: u32) -> i32;
    }

    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;
    let source = source
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let target = target
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let replaced = unsafe {
        MoveFileExW(
            source.as_ptr(),
            target.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if replaced == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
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
    emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::CodeWritten,
            payload: json!({
                "codeModeEvent": event_type,
                "payload": payload,
                "timestamp": Local::now().to_rfc3339()
            }),
        },
    )
}

fn run_git(root: &Path, args: &[&str]) -> Option<String> {
    let mut command = Command::new("git");
    crate::windows_spawn::mark_no_window(&mut command);
    command
        .arg("-C")
        .arg(strip_verbatim(root))
        .args(args)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).to_string())
}

/// Like `run_git` but keeps git's stderr so failures (dirty checkout, bad
/// refs, ...) can be surfaced to the user instead of swallowed.
fn run_git_checked(root: &Path, args: &[&str]) -> Result<String, String> {
    let mut command = Command::new("git");
    crate::windows_spawn::mark_no_window(&mut command);
    let output = command
        .arg("-C")
        .arg(strip_verbatim(root))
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
    fn diff_counts_uses_shared_line_semantics_for_shifted_large_file() {
        let old: String = (0..1000).map(|i| format!("line {i}\n")).collect();
        let new = old.replacen("line 4\n", "inserted\nline 4\n", 1);
        assert_eq!(diff_counts(&old, &new), (1, 0));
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
        let root = PathBuf::from(r"E:\code_dweller_tauri_dev");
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
    fn bounded_file_diff_pages_reassemble_to_the_exact_full_diff() {
        let root = temp_repo("git-diff-bounded-pages");
        let source = (0..2_000)
            .map(|index| format!("const line_{index} = '{}';", char::from_u32(0x1f980).unwrap()))
            .collect::<Vec<_>>()
            .join("\n");
        write(&root, "src/app.ts", &source);

        let mut cursor = None;
        let mut pages = Vec::new();
        let total_bytes;
        loop {
            let page = git_diff_page_for_scope(
                &root,
                &GitDiffScope::File {
                    path: "src/app.ts".to_string(),
                },
                Some(257),
                cursor.as_deref(),
                &[],
            )
            .expect("bounded diff page");
            assert!(page.diff.len() <= 257);
            assert_eq!(page.returned_bytes, page.diff.as_bytes().len() as u64);
            pages.push(page.diff.clone());
            cursor = page.next_cursor.clone();
            if cursor.is_none() {
                total_bytes = page.total_bytes;
                break;
            }
            assert!(!page.complete);
        }

        let full = git_diff_for_scope(
            &root,
            &GitDiffScope::File {
                path: "src/app.ts".to_string(),
            },
        )
        .expect("full diff for comparison");
        assert_eq!(pages.concat(), full.diff);
        assert_eq!(total_bytes, Some(full.diff.as_bytes().len() as u64));

        let _ = fs::remove_dir_all(root);
    }

    use crate::paths::CodeDwellerPaths;
    use std::sync::Mutex;

    static CURRENT_ROOT_LOCK: Mutex<()> = Mutex::new(());

    // The watcher fires on every write under the root, but `DEFAULT_TREE_SKIP`
    // governed only the tree walk — so build output and git internals cost a
    // full tree + diff + status refresh for directories the viewport will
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
                "{skipped} should not wake the viewport"
            );
        }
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
                "{visible} should wake the viewport"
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
        run_git_checked(root, args)
            .unwrap_or_else(|error| panic!("git {args:?} failed in test setup: {error}"));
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
        git(&root, &["config", "user.email", "test@example.com"]);
        git(&root, &["config", "user.name", "Code Dweller Test"]);
        git(&root, &["config", "commit.gpgsign", "false"]);
        write(&root, "src/app.ts", "line one\nline two\n");
        write(&root, "src/util.ts", "util one\n");
        write(&root, "readme.md", "hello\n");
        git(&root, &["add", "."]);
        git(&root, &["commit", "-m", "initial"]);
        root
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
            applied_at: "2026-07-13T00:00:00Z".to_string(),
            existed: true,
            before_hash: content_hash(b"before\n"),
            after_hash: content_hash(expected),
        };

        assert!(!applied_undo_conflicts(&applied, expected));
        assert!(applied_undo_conflicts(&applied, b"user changed this later\n"));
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
            applied_at: "2026-07-31T11:31:11Z".to_string(),
            existed: false,
            before_hash: content_hash(b""),
            after_hash: content_hash(b"created\n"),
        };

        persist_applied_diff_ledger(&paths, &workspace_root, &[record.clone()]).unwrap();

        let reloaded = load_applied_diff_ledger(&paths, &workspace_root).unwrap();
        assert_eq!(reloaded, vec![record]);
        assert!(!applied_undo_conflicts(&reloaded[0], b"created\n"));
        assert!(applied_undo_conflicts(&reloaded[0], b"edited after restart\n"));
        assert!(load_applied_diff_ledger(&paths, &other_workspace_root)
            .unwrap()
            .is_empty());

        let _ = fs::remove_dir_all(data_root);
        let _ = fs::remove_dir_all(workspace_root);
        let _ = fs::remove_dir_all(other_workspace_root);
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
            applied_at: "2026-07-31T11:31:11Z".to_string(),
            existed: true,
            before_hash: content_hash(b"before\n"),
            after_hash: content_hash(b"after\n"),
        };
        let first_record = record("first.md", &first_snapshot);
        let second_record = record("second.md", &second_snapshot);

        persist_applied_diff_ledger(&paths, &first_workspace, &[first_record.clone()]).unwrap();
        persist_applied_diff_ledger(&paths, &second_workspace, &[second_record.clone()]).unwrap();

        assert_eq!(
            load_applied_diff_ledger(&paths, &first_workspace).unwrap(),
            vec![first_record]
        );
        assert_eq!(
            load_applied_diff_ledger(&paths, &second_workspace).unwrap(),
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
            applied_at: "2026-07-31T11:31:11Z".to_string(),
            existed: true,
            before_hash: content_hash(b"before\n"),
            after_hash: content_hash(b"after\n"),
        };
        persist_applied_diff_ledger(&paths, &workspace_root, &[record]).unwrap();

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
}

fn ensure_git_repo(root: &Path) -> CommandResult<()> {
    let inside = run_git_checked(root, &["rev-parse", "--is-inside-work-tree"])
        .map(|stdout| stdout.trim() == "true")
        .unwrap_or(false);
    if inside {
        Ok(())
    } else {
        Err(CommandError::GitFailed(
            "The selected project root is not a git repository.".to_string(),
        ))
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
        if !crate::path_safety::is_within(
            &crate::path_safety::normalize(&canonical.to_string_lossy()),
            &crate::path_safety::normalize(&root.to_string_lossy()),
        ) {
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
    let descriptors = git_diff_file_descriptors(root, path.as_deref(), excluded_paths)
        .map_err(CommandError::GitFailed)?;

    if matches!(scope, GitDiffScope::File { .. }) {
        let Some(descriptor) = descriptors.first() else {
            return Ok(WorkspaceGitDiff {
                scope_kind: scope_kind.to_string(),
                path,
                diff: String::new(),
                file_index: Vec::new(),
                total_bytes: Some(0),
                returned_bytes: 0,
                next_cursor: None,
                complete: true,
            });
        };
        let materialized = materialize_git_diff(root, descriptor)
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

        let materialized = materialize_git_diff(root, &descriptor)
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
) -> Result<Vec<GitDiffFileDescriptor>, String> {
    let mut name_status_args = vec!["diff", "HEAD", "--name-status", "-z", "--"];
    if let Some(path) = path {
        name_status_args.push(path);
    }
    let name_status = run_git_checked(root, &name_status_args)?;
    let mut descriptors = parse_git_name_status(&name_status);

    let mut numstat_args = vec!["diff", "HEAD", "--numstat", "--no-renames", "-z", "--"];
    if let Some(path) = path {
        numstat_args.push(path);
    }
    let stats = parse_git_numstat(&run_git_checked(root, &numstat_args)?);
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
        descriptor.identity = existing_path
            .as_deref()
            .and_then(identity_for_diff_path);
    }

    let untracked = git_untracked_paths_for_scope(root, path)?;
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
        let identity = identity_for_diff_path(&absolute);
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
    Ok(descriptors)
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
    raw.split('\0')
        .filter_map(|record| {
            let fields = record.split('\t').collect::<Vec<_>>();
            if fields.len() != 3 || fields[2].is_empty() {
                return None;
            }
            let added = fields[0].parse::<u64>().unwrap_or(0);
            let removed = fields[1].parse::<u64>().unwrap_or(0);
            Some((fields[2].replace('\\', "/"), (added, removed)))
        })
        .collect()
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

fn materialize_git_diff(root: &Path, descriptor: &GitDiffFileDescriptor) -> Result<MaterializedGitDiff, String> {
    let mut command = Command::new("git");
    crate::windows_spawn::mark_no_window(&mut command);
    command.arg("-C").arg(strip_verbatim(root)).arg("diff");
    if descriptor.untracked {
        command.args(["--no-index", "--no-color", "--", "/dev/null"]);
        command.arg(&descriptor.path);
    } else {
        command.args(["HEAD", "--no-color", "--"]);
        command.arg(&descriptor.path);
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

fn read_git_diff_page(
    mut materialized: MaterializedGitDiff,
    cursor: Option<&str>,
    max_bytes: usize,
) -> Result<GitDiffPage, String> {
    let start_byte = cursor
        .unwrap_or("0")
        .parse::<u64>()
        .map_err(|_| "git_diff cursor must be a byte offset returned by the tool".to_string())?;
    if start_byte > materialized.total_bytes {
        return Err(format!(
            "git_diff cursor {start_byte} is past the diff size {}",
            materialized.total_bytes
        ));
    }
    materialized
        .file
        .as_file_mut()
        .seek(SeekFrom::Start(start_byte))
        .map_err(|error| format!("seek diff page: {error}"))?;
    let bytes_remaining = materialized.total_bytes.saturating_sub(start_byte);
    let read_limit = bytes_remaining.min(max_bytes.saturating_add(4) as u64) as usize;
    let mut buffer = vec![0u8; read_limit];
    let read = materialized
        .file
        .as_file_mut()
        .read(&mut buffer)
        .map_err(|error| format!("read diff page: {error}"))?;
    let mut returned_bytes = read.min(max_bytes);
    loop {
        match std::str::from_utf8(&buffer[..returned_bytes]) {
            Ok(_) => break,
            Err(error) if error.error_len().is_none() && returned_bytes > 0 => {
                returned_bytes -= 1;
            }
            Err(_) => return Err("git diff page contained invalid UTF-8".to_string()),
        }
    }
    if read > 0 && returned_bytes == 0 {
        return Err(
            "git_diff maxBytes is too small to return the next UTF-8 diff character".to_string(),
        );
    }
    let end_byte = start_byte.saturating_add(returned_bytes as u64);
    let has_more = end_byte < materialized.total_bytes;
    Ok(GitDiffPage {
        content: std::str::from_utf8(&buffer[..returned_bytes])
            .map_err(|_| "git diff page contained invalid UTF-8".to_string())?
            .to_string(),
        returned_bytes: returned_bytes as u64,
        total_bytes: materialized.total_bytes,
        complete: !has_more,
        next_cursor: has_more.then(|| end_byte.to_string()),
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
    let mut args = vec!["diff", "HEAD", "--no-color", "--"];
    if let Some(path) = path.as_deref() {
        args.push(path);
    }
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
    if let Some(path) = path {
        args.push(path);
    }
    let stdout = run_git_checked(root, &args)?;
    Ok(stdout
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(|path| path.replace('\\', "/"))
        .collect())
}

pub(crate) fn git_status_for_root(root: &Path) -> CommandResult<WorkspaceGitStatus> {
    ensure_git_repo(root)?;
    let raw = run_git_checked(root, &["status", "--porcelain=v2", "--branch"])
        .map_err(CommandError::GitFailed)?;
    let mut current_branch = String::new();
    let mut detached = false;
    let mut staged_count = 0u32;
    let mut unstaged_count = 0u32;
    let mut untracked_count = 0u32;
    let mut ahead = None;
    let mut behind = None;
    for line in raw.lines() {
        if let Some(head) = line.strip_prefix("# branch.head ") {
            if head == "(detached)" {
                detached = true;
                current_branch = run_git(root, &["rev-parse", "--short", "HEAD"])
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
    })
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
    .unwrap_or_default()
    .lines()
    .map(str::trim)
    .filter(|line| !line.is_empty() && !line.ends_with("/HEAD"))
    .map(String::from)
    .collect::<Vec<_>>();
    let current = run_git(root, &["rev-parse", "--abbrev-ref", "HEAD"])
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
