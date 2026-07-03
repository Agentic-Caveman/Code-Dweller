use crate::{
    commands::{CommandError, CommandResult},
    execution_stream::{emit_execution_event, ExecutionEvent, ExecutionEventType},
    paths::CodeDwellerPaths,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
};
use tauri::{AppHandle, State};

const CONFIG_FILE: &str = "code-mode.json";
const MAX_TREE_FILES: usize = 600;
const MAX_WORKSPACE_PREVIEW_BYTES: u64 = 1_000_000;

#[derive(Default)]
pub struct CodeModeState {
    workspace_root: Mutex<Option<PathBuf>>,
    pending_diffs: Mutex<BTreeMap<String, PendingDiff>>,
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
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceTree {
    root: String,
    branch: String,
    files: Vec<WorkspaceFileEntry>,
    aggregate_added: u32,
    aggregate_removed: u32,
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
    path: String,
    old_content: String,
    new_content: String,
    added: u32,
    removed: u32,
    registered_at: String,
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
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    path: String,
) -> CommandResult<WorkspaceRootState> {
    let root = canonical_existing_dir(&path)?;
    write_workspace_config(&paths, &root)?;
    *state.workspace_root.lock().unwrap() = Some(root.clone());
    Ok(WorkspaceRootState {
        root: Some(root.to_string_lossy().to_string()),
        persisted: true,
        dialog_available: false,
    })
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
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
) -> CommandResult<WorkspaceTree> {
    let root = require_root(&paths, &state)?;
    build_tree(&root, &state.pending_diffs.lock().unwrap())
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

#[tauri::command]
pub fn register_pending_diff(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    input: RegisterPendingDiffInput,
) -> CommandResult<PendingDiff> {
    let root = require_root(&paths, &state)?;
    let target = path_inside_root(&root, &input.path)?;
    let old_content = fs::read_to_string(&target).unwrap_or_default();
    let (added, removed) = diff_counts(&old_content, &input.new_content);
    let relative = normalize_relative(&root, &target);
    let diff = PendingDiff {
        path: relative.clone(),
        old_content,
        new_content: input.new_content,
        added,
        removed,
        registered_at: Local::now().to_rfc3339(),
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
        json!({ "path": relative, "added": added, "removed": removed }),
    )?;
    Ok(diff)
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
        .remove(&path)
        .ok_or_else(|| CommandError::ToolFailed(format!("pending diff not found: {path}")))?;
    apply_diff(&app, &paths, &state, &root, diff)
}

#[tauri::command]
pub fn accept_all_diffs(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
) -> CommandResult<AcceptAllDiffsResult> {
    let root = require_root(&paths, &state)?;
    let diffs = {
        let mut pending = state.pending_diffs.lock().unwrap();
        let diffs = pending.values().cloned().collect::<Vec<_>>();
        pending.clear();
        diffs
    };
    let mut applied = Vec::new();
    for diff in diffs {
        applied.push(apply_diff(&app, &paths, &state, &root, diff)?);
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
    state.pending_diffs.lock().unwrap().remove(&path);
    emit_code_mode_event(
        &app,
        &paths,
        "codeModeDiffRejected",
        json!({ "path": path }),
    )?;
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
    checkout_branch_at(&root, &branch_name)
}

#[tauri::command]
pub fn workspace_git_create_and_checkout_branch(
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
    branch_name: String,
) -> CommandResult<WorkspaceGitStatus> {
    let root = require_root(&paths, &state)?;
    create_and_checkout_branch_at(&root, &branch_name)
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

fn path_inside_root(root: &Path, relative: &str) -> CommandResult<PathBuf> {
    let candidate = root.join(relative);
    let parent = candidate.parent().unwrap_or(root);
    let canonical_parent = parent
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

fn normalize_relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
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
    let mut files = Vec::new();
    collect_files(root, root, pending, &git_stats, &mut files)?;
    files.sort_by(|left, right| left.path.cmp(&right.path));
    let branch = git_branch(root);
    let (aggregate_added, aggregate_removed) = aggregate_diff_counts(&git_stats, pending);
    Ok(WorkspaceTree {
        root: root.to_string_lossy().to_string(),
        branch,
        files,
        aggregate_added,
        aggregate_removed,
    })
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

fn collect_files(
    root: &Path,
    dir: &Path,
    pending: &BTreeMap<String, PendingDiff>,
    git_stats: &BTreeMap<String, (u32, u32)>,
    files: &mut Vec<WorkspaceFileEntry>,
) -> CommandResult<()> {
    if files.len() >= MAX_TREE_FILES {
        return Ok(());
    }
    let entries = fs::read_dir(dir)
        .map_err(|error| CommandError::ToolFailed(format!("read workspace tree: {error}")))?;
    for entry in entries {
        let entry = entry.map_err(|error| CommandError::ToolFailed(error.to_string()))?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if entry
            .file_type()
            .map_err(|error| CommandError::ToolFailed(error.to_string()))?
            .is_dir()
        {
            if ![".git", "node_modules", "target", "dist"].contains(&name.as_str()) {
                collect_files(root, &path, pending, git_stats, files)?;
            }
            continue;
        }
        let relative = normalize_relative(root, &path);
        let pending_diff = pending.get(&relative);
        let git_diff = git_stats.get(&relative).copied().unwrap_or((0, 0));
        files.push(WorkspaceFileEntry {
            path: relative,
            added: git_diff.0 + pending_diff.map(|diff| diff.added).unwrap_or(0),
            removed: git_diff.1 + pending_diff.map(|diff| diff.removed).unwrap_or(0),
            pending: pending_diff.is_some(),
        });
        if files.len() >= MAX_TREE_FILES {
            break;
        }
    }
    Ok(())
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
    let snapshot_path = write_accept_snapshot(paths, &diff)?;
    fs::write(&target, &diff.new_content)
        .map_err(|error| CommandError::ToolFailed(format!("write accepted diff: {error}")))?;
    emit_code_mode_event(
        app,
        paths,
        "codeModeDiffAccepted",
        json!({ "path": diff.path, "snapshotPath": snapshot_path }),
    )?;
    Ok(ApplyDiffResult {
        path: diff.path,
        applied: true,
        snapshot_path: Some(snapshot_path.to_string_lossy().to_string()),
        tree: build_tree(root, &state.pending_diffs.lock().unwrap())?,
    })
}

fn write_accept_snapshot(paths: &CodeDwellerPaths, diff: &PendingDiff) -> CommandResult<PathBuf> {
    let dir = paths.snapshots.join("code-mode");
    fs::create_dir_all(&dir)
        .map_err(|error| CommandError::ToolFailed(format!("create code snapshot: {error}")))?;
    let target = dir.join(format!(
        "{}-{}.json",
        Local::now().format("%Y%m%d%H%M%S%3f"),
        uuid::Uuid::new_v4()
    ));
    fs::write(
        &target,
        serde_json::to_vec_pretty(diff)
            .map_err(|error| CommandError::ToolFailed(format!("serialize snapshot: {error}")))?,
    )
    .map_err(|error| CommandError::ToolFailed(format!("write code snapshot: {error}")))?;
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
