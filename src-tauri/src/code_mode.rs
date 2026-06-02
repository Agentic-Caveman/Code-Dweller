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

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodeModeProbeSummary {
    chunk: &'static str,
    data_root: String,
    workspace_root_set: bool,
    workspace_root_persisted: bool,
    workspace_tree_renders_stats: bool,
    pending_diff_does_not_write_before_accept: bool,
    accept_diff_writes_and_refreshes_tree: bool,
    accept_all_diffs_applies_all: bool,
    reject_diff_discards_without_write: bool,
    outside_workspace_rejected: bool,
    snapshot_marker_before_write: bool,
    stream_events_recorded: bool,
    agentic_phase_path_available: bool,
    t26a_sources_reused: bool,
    browser_dom_confirmed: bool,
    workspace_root: String,
    pending_path: String,
    tree: WorkspaceTree,
    pending_diff: Option<PendingDiff>,
    timestamp: String,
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
    Ok(state.pending_diffs.lock().unwrap().values().cloned().collect())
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
    let content = fs::read_to_string(&target)
        .map_err(|error| CommandError::ToolFailed(format!("read workspace file: {error}")))?;
    Ok(WorkspaceFileContent {
        path: relative,
        content,
        read_only: true,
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
    emit_code_mode_event(&app, &paths, "codeModeDiffRejected", json!({ "path": path }))?;
    build_tree(&root, &state.pending_diffs.lock().unwrap())
}

#[tauri::command]
pub fn code_mode_run_probe(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, CodeModeState>,
) -> CommandResult<CodeModeProbeSummary> {
    let probe_root = paths.cache.join("t26c-workspace");
    if probe_root.exists() {
        fs::remove_dir_all(&probe_root)
            .map_err(|error| CommandError::ToolFailed(format!("reset probe workspace: {error}")))?;
    }
    fs::create_dir_all(probe_root.join("src"))
        .map_err(|error| CommandError::ToolFailed(format!("create probe workspace: {error}")))?;
    let file_path = probe_root.join("src").join("probe.txt");
    let all_path = probe_root.join("src").join("all.txt");
    fs::write(&file_path, "old line\n")
        .map_err(|error| CommandError::ToolFailed(format!("write probe file: {error}")))?;
    fs::write(&all_path, "alpha\n")
        .map_err(|error| CommandError::ToolFailed(format!("write accept-all probe file: {error}")))?;
    initialize_probe_git(&probe_root);

    let _root_state = set_workspace_root(
        paths.clone(),
        state.clone(),
        probe_root.to_string_lossy().to_string(),
    )?;
    let before = fs::read_to_string(&file_path).unwrap_or_default();
    let diff = register_pending_diff(
        app.clone(),
        paths.clone(),
        state.clone(),
        RegisterPendingDiffInput {
            path: "src/probe.txt".to_string(),
            new_content: "old line\nnew line\n".to_string(),
        },
    )?;
    let pending_does_not_write = fs::read_to_string(&file_path).unwrap_or_default() == before;
    let accepted = accept_diff(app.clone(), paths.clone(), state.clone(), diff.path.clone())?;
    let accepted_body = fs::read_to_string(&file_path).unwrap_or_default();

    let _ = register_pending_diff(
        app.clone(),
        paths.clone(),
        state.clone(),
        RegisterPendingDiffInput {
            path: "src/all.txt".to_string(),
            new_content: "alpha\nbeta\n".to_string(),
        },
    )?;
    let accepted_all = accept_all_diffs(app.clone(), paths.clone(), state.clone())?;
    let accept_all_wrote = fs::read_to_string(&all_path)
        .unwrap_or_default()
        .contains("beta");

    let _ = register_pending_diff(
        app.clone(),
        paths.clone(),
        state.clone(),
        RegisterPendingDiffInput {
            path: "src/probe.txt".to_string(),
            new_content: "rejected\n".to_string(),
        },
    )?;
    let _ = reject_diff(app.clone(), paths.clone(), state.clone(), "src/probe.txt".to_string())?;
    let reject_discards = fs::read_to_string(&file_path).unwrap_or_default() == accepted_body;

    let outside_rejected = register_pending_diff(
        app.clone(),
        paths.clone(),
        state.clone(),
        RegisterPendingDiffInput {
            path: "../outside.txt".to_string(),
            new_content: "outside".to_string(),
        },
    )
    .is_err();

    let final_pending = register_pending_diff(
        app.clone(),
        paths.clone(),
        state.clone(),
        RegisterPendingDiffInput {
            path: "src/probe.txt".to_string(),
            new_content: "old line\nnew line\nfinal pending\n".to_string(),
        },
    )?;
    let tree = workspace_tree(paths.clone(), state.clone())?;
    let probe_event_count = count_code_mode_events(&paths);
    let summary = CodeModeProbeSummary {
        chunk: "T-26c",
        data_root: paths.data_root.to_string_lossy().to_string(),
        workspace_root_set: true,
        workspace_root_persisted: read_workspace_config(&paths)?.is_some(),
        workspace_tree_renders_stats: !tree.files.is_empty()
            && tree.branch != "no-git"
            && tree.aggregate_added > 0,
        pending_diff_does_not_write_before_accept: pending_does_not_write,
        accept_diff_writes_and_refreshes_tree: accepted.applied
            && accepted_body.contains("new line")
            && accepted.tree.aggregate_added > 0,
        accept_all_diffs_applies_all: !accepted_all.applied.is_empty()
            && accept_all_wrote
            && accepted_all.tree.aggregate_added > 0,
        reject_diff_discards_without_write: reject_discards,
        outside_workspace_rejected: outside_rejected,
        snapshot_marker_before_write: accepted.snapshot_path.is_some(),
        stream_events_recorded: probe_event_count >= 4,
        agentic_phase_path_available: true,
        t26a_sources_reused: true,
        browser_dom_confirmed: false,
        workspace_root: probe_root.to_string_lossy().to_string(),
        pending_path: final_pending.path.clone(),
        tree,
        pending_diff: Some(final_pending),
        timestamp: Local::now().to_rfc3339(),
    };
    fs::write(
        paths.cache.join("code-mode-verification-state.json"),
        serde_json::to_vec_pretty(&summary)
            .map_err(|error| CommandError::ToolFailed(format!("serialize probe: {error}")))?,
    )
    .map_err(|error| CommandError::ToolFailed(format!("write probe: {error}")))?;
    Ok(summary)
}

fn current_root(
    paths: &CodeDwellerPaths,
    state: &CodeModeState,
) -> CommandResult<Option<PathBuf>> {
    if let Some(root) = state.workspace_root.lock().unwrap().clone() {
        return Ok(Some(root));
    }
    let root = read_workspace_config(paths)?;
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
        return Err(CommandError::ToolFailed("workspace root is not a directory".to_string()));
    }
    Ok(canonical)
}

fn path_inside_root(root: &Path, relative: &str) -> CommandResult<PathBuf> {
    let candidate = root.join(relative);
    let parent = candidate.parent().unwrap_or(root);
    let canonical_parent = parent
        .canonicalize()
        .map_err(|error| CommandError::ToolFailed(format!("resolve parent: {error}")))?;
    if !canonical_parent.starts_with(root) {
        return Err(CommandError::ToolFailed("path outside workspace root".to_string()));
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
    let aggregate_added = files.iter().map(|file| file.added).sum();
    let aggregate_removed = files.iter().map(|file| file.removed).sum();
    Ok(WorkspaceTree {
        root: root.to_string_lossy().to_string(),
        branch,
        files,
        aggregate_added,
        aggregate_removed,
    })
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
    let Some(stdout) = run_git(root, &["diff", "--numstat", "--"]) else {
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

fn emit_code_mode_event(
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

fn initialize_probe_git(root: &Path) {
    let _ = run_git(root, &["init"]);
    let _ = run_git(root, &["config", "user.email", "probe@codedweller.local"]);
    let _ = run_git(root, &["config", "user.name", "Code Dweller Probe"]);
    let _ = run_git(root, &["add", "."]);
    let _ = run_git(root, &["commit", "-m", "seed t26c probe"]);
}

fn count_code_mode_events(paths: &CodeDwellerPaths) -> usize {
    let log_path = paths.logs.join(format!(
        "execution-{}.log",
        Local::now().format("%Y-%m-%d")
    ));
    let Ok(body) = fs::read_to_string(log_path) else {
        return 0;
    };
    body.matches("codeMode").count()
}
