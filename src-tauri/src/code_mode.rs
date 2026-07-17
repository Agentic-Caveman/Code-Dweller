use crate::{
    commands::{CommandError, CommandResult},
    execution_stream::{emit_execution_event, ExecutionEvent, ExecutionEventType},
    paths::CodeDwellerPaths,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
};
use tauri::{AppHandle, Emitter, State};

const CONFIG_FILE: &str = "code-mode.json";
const MAX_TREE_FILES: usize = 600;
const MAX_WORKSPACE_PREVIEW_BYTES: u64 = 1_000_000;
const TREE_CHANGED_EVENT: &str = "codeModeTreeChanged";
const WATCH_DEBOUNCE_MS: u64 = 300;
const DEFAULT_TREE_SKIP: &[&str] = &[".git", "node_modules", "target", "dist"];

#[derive(Default)]
pub struct CodeModeState {
    workspace_root: Mutex<Option<PathBuf>>,
    edit_policy: Mutex<EditPolicy>,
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

#[derive(Debug, Clone, Deserialize, Serialize)]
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

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceGitDiff {
    scope_kind: String,
    path: Option<String>,
    diff: String,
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
) -> CommandResult<WorkspaceRootState> {
    let root = canonical_existing_dir(&path)?;
    write_workspace_config(&paths, &root)?;
    *state.workspace_root.lock().unwrap() = Some(root.clone());
    ensure_watcher(&app, &state, &root);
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
fn ensure_watcher(app: &AppHandle, state: &CodeModeState, root: &Path) {
    {
        let watched = state.watched_root.lock().unwrap();
        if watched.as_deref() == Some(root) {
            return;
        }
    }
    use notify_debouncer_mini::{new_debouncer, notify::RecursiveMode};
    let app_for_watcher = app.clone();
    let result = new_debouncer(
        std::time::Duration::from_millis(WATCH_DEBOUNCE_MS),
        move |events: notify_debouncer_mini::DebounceEventResult| {
            if events.is_ok() {
                let _ = app_for_watcher.emit(
                    TREE_CHANGED_EVENT,
                    json!({ "timestamp": Local::now().to_rfc3339() }),
                );
            }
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
) -> CommandResult<WorkspaceRootState> {
    let root = current_root(&paths, &state)?;
    Ok(WorkspaceRootState {
        root: root.map(|path| path.to_string_lossy().to_string()),
        persisted: true,
        dialog_available: false,
    })
}

#[tauri::command]
pub fn workspace_tree(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
) -> CommandResult<WorkspaceTree> {
    let root = require_root(&paths, &state)?;
    ensure_watcher(&app, &state, &root);
    build_tree(&root, &state.pending_diffs.lock().unwrap())
}

/// Absolute, workspace-contained path for a root-relative path. Used by the
/// frontend "Copy path" tree action.
#[tauri::command]
pub fn workspace_absolute_path(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    path: String,
) -> CommandResult<String> {
    let root = require_root(&paths, &state)?;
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
) -> CommandResult<()> {
    let root = require_root(&paths, &state)?;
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
pub fn get_edit_policy(state: State<'_, CodeModeState>) -> CommandResult<EditPolicy> {
    Ok(*state.edit_policy.lock().unwrap())
}

#[tauri::command]
pub fn set_edit_policy(
    state: State<'_, CodeModeState>,
    policy: EditPolicy,
) -> CommandResult<EditPolicy> {
    *state.edit_policy.lock().unwrap() = policy;
    Ok(policy)
}

#[tauri::command]
pub fn pending_diffs(
    _paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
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
) -> CommandResult<Vec<AppliedDiff>> {
    let records = state.applied_diffs.lock().unwrap().clone();
    let root = require_root(&paths, &state)?;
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
) -> CommandResult<WorkspaceFileContent> {
    let root = require_root(&paths, &state)?;
    let target = path_inside_root(&root, &path)?;
    let relative = normalize_relative(&root, &target);
    let metadata = fs::metadata(&target).map_err(|error| {
        CommandError::ToolFailed(format!("read workspace file metadata: {error}"))
    })?;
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
) -> CommandResult<PendingDiff> {
    let root = require_root(&paths, &state)?;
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

pub(crate) fn current_edit_policy(state: &CodeModeState) -> EditPolicy {
    *state.edit_policy.lock().unwrap()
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

#[tauri::command]
pub fn accept_diff(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    path: String,
) -> CommandResult<ApplyDiffResult> {
    let root = require_root(&paths, &state)?;
    let diff = state
        .pending_diffs
        .lock()
        .unwrap()
        .get(&path)
        .cloned()
        .ok_or_else(|| CommandError::ToolFailed(format!("pending diff not found: {path}")))?;
    let result = apply_diff(&app, &paths, &state, &root, diff)?;
    state.pending_diffs.lock().unwrap().remove(&path);
    Ok(result)
}

#[tauri::command]
pub fn accept_all_diffs(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
) -> CommandResult<AcceptAllDiffsResult> {
    let root = require_root(&paths, &state)?;
    let diffs = {
        state
            .pending_diffs
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect::<Vec<_>>()
    };
    let mut applied = Vec::new();
    for diff in diffs {
        let path = diff.path.clone();
        applied.push(apply_diff(&app, &paths, &state, &root, diff)?);
        state.pending_diffs.lock().unwrap().remove(&path);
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
) -> CommandResult<WorkspaceTree> {
    let root = require_root(&paths, &state)?;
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
) -> CommandResult<AppliedDiffPreview> {
    let root = require_root(&paths, &state)?;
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
    let raw = git_no_index_diff(Path::new(&applied.snapshot_path), &target);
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
    })
}

/// `git diff --no-index` between two files. It exits non-zero when the files
/// differ (the normal case), so the status is intentionally ignored and only
/// stdout is captured.
fn git_no_index_diff(old: &Path, new: &Path) -> String {
    Command::new("git")
        .args(["diff", "--no-index", "--"])
        .arg(old)
        .arg(new)
        .output()
        .ok()
        .map(|output| String::from_utf8_lossy(&output.stdout).to_string())
        .unwrap_or_default()
}

#[tauri::command]
pub fn undo_applied_diff(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    path: String,
) -> CommandResult<WorkspaceTree> {
    let root = require_root(&paths, &state)?;
    undo_applied_diff_inner(&app, &paths, &state, &root, &path)?;
    build_tree(&root, &state.pending_diffs.lock().unwrap())
}

#[tauri::command]
pub fn undo_all_applied_diffs(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
) -> CommandResult<WorkspaceTree> {
    let root = require_root(&paths, &state)?;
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
    for path in paths_to_undo {
        undo_applied_diff_inner(&app, &paths, &state, &root, &path)?;
    }
    build_tree(&root, &state.pending_diffs.lock().unwrap())
}

#[tauri::command]
pub fn workspace_git_diff(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    scope: GitDiffScope,
) -> CommandResult<WorkspaceGitDiff> {
    let root = require_root(&paths, &state)?;
    git_diff_for_scope(&root, &scope)
}

#[tauri::command]
pub fn workspace_git_status(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
) -> CommandResult<WorkspaceGitStatus> {
    let root = require_root(&paths, &state)?;
    git_status_for_root(&root)
}

#[tauri::command]
pub fn workspace_git_branches(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
) -> CommandResult<WorkspaceGitBranches> {
    let root = require_root(&paths, &state)?;
    git_branches_for_root(&root)
}

#[tauri::command]
pub fn workspace_git_checkout_branch(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    branch_name: String,
) -> CommandResult<WorkspaceGitStatus> {
    let root = require_root(&paths, &state)?;
    let status = checkout_branch_at(&root, &branch_name)?;
    crate::tool_loop::invalidate_validation_after_mutation(&paths, &root, "workspace_git_checkout_branch")
        .map_err(|error| CommandError::ToolFailed(error.to_string()))?;
    Ok(status)
}

#[tauri::command]
pub fn workspace_git_create_and_checkout_branch(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    branch_name: String,
) -> CommandResult<WorkspaceGitStatus> {
    let root = require_root(&paths, &state)?;
    let status = create_and_checkout_branch_at(&root, &branch_name)?;
    crate::tool_loop::invalidate_validation_after_mutation(&paths, &root, "workspace_git_create_and_checkout_branch")
        .map_err(|error| CommandError::ToolFailed(error.to_string()))?;
    Ok(status)
}

pub(crate) fn current_root(
    paths: &CodeDwellerPaths,
    state: &CodeModeState,
) -> CommandResult<Option<PathBuf>> {
    if let Some(root) = state.workspace_root.lock().unwrap().clone() {
        return Ok(Some(root));
    }
    let root = read_workspace_config(paths)?;
    let root = root.or_else(|| Some(paths.source_root.clone()));
    if let Some(root) = &root {
        *state.workspace_root.lock().unwrap() = Some(root.clone());
    }
    Ok(root)
}

fn require_root(paths: &CodeDwellerPaths, state: &CodeModeState) -> CommandResult<PathBuf> {
    current_root(paths, state)?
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

fn read_workspace_config(paths: &CodeDwellerPaths) -> CommandResult<Option<PathBuf>> {
    let path = paths.config.join(CONFIG_FILE);
    if !path.is_file() {
        return Ok(None);
    }
    let raw = fs::read_to_string(&path)
        .map_err(|error| CommandError::ToolFailed(format!("read code mode config: {error}")))?;
    let value: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|error| CommandError::ToolFailed(format!("parse code mode config: {error}")))?;
    Ok(value
        .get("workspaceRoot")
        .and_then(serde_json::Value::as_str)
        .and_then(|path| canonical_existing_dir(path).ok()))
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
    files.sort_by(|left, right| left.path.cmp(&right.path));
    let total_files = files.len();
    files.truncate(MAX_TREE_FILES);
    (files, total_files)
}

/// Untracked file paths (root-relative, `/`-separated) via
/// `git status --porcelain`. Never fabricates line counts for these — the
/// tree only surfaces the boolean `untracked` marker.
fn git_untracked_paths(root: &Path) -> std::collections::HashSet<String> {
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
    let shared = old_lines
        .iter()
        .zip(new_lines.iter())
        .filter(|(left, right)| left == right)
        .count();
    (
        new_lines.len().saturating_sub(shared) as u32,
        old_lines.len().saturating_sub(shared) as u32,
    )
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
        !existed,
    )
    .map_err(|error| CommandError::ToolFailed(error.to_string()))?;
    crate::tool_loop::invalidate_validation_after_mutation(paths, root, "code_mode_apply_workspace_edit")
        .map_err(|error| CommandError::ToolFailed(error.to_string()))?;
    // Spec §7.5: a verified task whose deliverable scope covers this file is
    // no longer verified once the file changes.
    let _ = crate::task_board::reopen_completed_tasks_touching(app, paths, target);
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
    state.applied_diffs.lock().unwrap().push(applied.clone());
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

fn undo_applied_diff_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    state: &CodeModeState,
    root: &Path,
    path: &str,
) -> CommandResult<AppliedDiff> {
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
            false,
        )
        .map_err(|error| CommandError::ToolFailed(error.to_string()))?;
    } else if target.exists() {
        fs::remove_file(&target).map_err(|error| {
            CommandError::ToolFailed(format!("remove new file on undo: {error}"))
        })?;
    }
    crate::tool_loop::invalidate_validation_after_mutation(paths, root, "code_mode_undo_workspace_edit")
        .map_err(|error| CommandError::ToolFailed(error.to_string()))?;
    // The file is back at its session baseline — every apply record for the
    // path is now history, not just the one whose snapshot was restored.
    let mut records = state.applied_diffs.lock().unwrap();
    records.retain(|record| record.path != applied.path);
    drop(records);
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
    Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).to_string())
}

/// Like `run_git` but keeps git's stderr so failures (dirty checkout, bad
/// refs, ...) can be surfaced to the user instead of swallowed.
fn run_git_checked(root: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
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
    use crate::paths::CodeDwellerPaths;
    use std::sync::Mutex;

    static CURRENT_ROOT_LOCK: Mutex<()> = Mutex::new(());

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

        let resolved = current_root(&paths, &state)
            .unwrap()
            .expect("source root fallback");

        assert_eq!(normalized(&resolved), normalized(&source_root));

        let _ = fs::remove_dir_all(data_root);
        let _ = fs::remove_dir_all(source_root);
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

pub(crate) fn git_diff_for_scope(
    root: &Path,
    scope: &GitDiffScope,
) -> CommandResult<WorkspaceGitDiff> {
    ensure_git_repo(root)?;
    let (scope_kind, path) = match scope {
        GitDiffScope::File { path } => ("file", Some(validate_scope_path(root, path)?)),
        GitDiffScope::Folder { path } => ("folder", Some(validate_scope_path(root, path)?)),
        GitDiffScope::All => ("all", None),
    };
    let mut args = vec!["diff", "--no-color", "--"];
    if let Some(path) = path.as_deref() {
        args.push(path);
    }
    let diff = run_git_checked(root, &args).map_err(CommandError::GitFailed)?;
    Ok(WorkspaceGitDiff {
        scope_kind: scope_kind.to_string(),
        path,
        diff,
    })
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
