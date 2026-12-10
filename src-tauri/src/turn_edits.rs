//! Durable, turn-bound edit evidence and exact-turn undo.
//!
//! The Code Mode applied-diff ledger is intentionally a *workspace UI/history*
//! projection.  It is not the authority for turn undo: a path can have many
//! historical writes, and a request id is not the identity of the visible
//! assistant message.  This module owns the small amount of additional durable
//! state needed to make an exact turn inverse possible.
//!
//! The design is deliberately boring and fail closed:
//!
//! * bytes are written to a content-addressed private blob store;
//! * an evidence record is durably prepared before a source mutation starts;
//! * undo preflights every path against the turn's final `lastAfter` identity;
//! * promotion is a journaled multi-file transaction, never a best-effort loop;
//! * a missing/corrupt blob or ambiguous transaction disables the action rather
//!   than guessing from the live workspace or the Code Mode ledger.
//!
//! No type in this module is model-facing.  Snapshot artifact paths are kept in
//! the private record and are never returned by the diff-page command.

use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Write,
    path::{Component, Path, PathBuf},
    sync::{Mutex, OnceLock},
};
use tauri::State;
use uuid::Uuid;

pub(crate) const TURN_EDIT_EVIDENCE_SCHEMA_VERSION: u32 = 1;
pub(crate) const TURN_EDIT_UNDO_SCHEMA_VERSION: u32 = 1;
pub(crate) const MAX_TURN_EDIT_OPERATIONS: usize = 256;
pub(crate) const MAX_TURN_EDIT_FILES: usize = 64;
pub(crate) const MAX_TURN_EDIT_DIFF_PAGE_BYTES: usize = 64 * 1024;
pub(crate) const MAX_TURN_EDIT_SNAPSHOT_BYTES: u64 = 8 * 1024 * 1024;
const MAX_TURN_EDIT_DIFF_BODY_BYTES: usize = 4 * MAX_TURN_EDIT_DIFF_PAGE_BYTES;

/// The result vocabulary is intentionally closed.  Callers must not turn a
/// partial transaction into a generic success value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TurnUndoStatus {
    Undone,
    AlreadyUndone,
    Conflict,
    PartialUndo,
    Unsupported,
    NotFound,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnUndoConflict {
    pub path: String,
    pub expected_sha256: String,
    pub actual_sha256: String,
    pub expected_existed: bool,
    pub actual_existed: bool,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnUndoResult {
    pub evidence_id: String,
    pub status: TurnUndoStatus,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub restored_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unrestored_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<TurnUndoConflict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnEditDiffPage {
    pub evidence_id: String,
    pub path: String,
    pub diff: String,
    pub returned_bytes: u64,
    pub total_bytes: u64,
    pub complete: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    /// `tracked` is the only value that promises a complete historical diff.
    /// Unsupported/untracked evidence may still expose a safe explanatory page,
    /// but it never claims an inverse.
    pub coverage: TurnEditCoverage,
    /// The historical diff body exceeded the bounded reconstruction budget.
    /// `nextCursor` is then absent because the remaining body was never
    /// materialized.
    #[serde(default)]
    pub truncated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnEditCoverage {
    Tracked,
    UntrackedMutation,
    Unsupported,
}

impl TurnEditCoverage {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Tracked => "tracked",
            Self::UntrackedMutation => "untracked_mutation",
            Self::Unsupported => "unsupported",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum OperationState {
    Prepared,
    Committed,
    Aborted,
    Uncertain,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SnapshotRef {
    pub(crate) existed: bool,
    pub(crate) sha256: String,
    pub(crate) byte_length: u64,
    /// Relative to the private `turn-edits` directory.  This is deliberately
    /// not an absolute machine path: it is portable in an export and never
    /// crosses the command response boundary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    artifact_path: Option<String>,
}

impl SnapshotRef {
    fn missing() -> Self {
        Self {
            existed: false,
            sha256: sha256_bytes(&[]),
            byte_length: 0,
            artifact_path: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OperationProvenance {
    request_id: Option<String>,
    tool_call_id: Option<String>,
    attempt_id: Option<String>,
    model_round_id: Option<String>,
    tool_batch_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OperationRecord {
    operation_id: String,
    path: String,
    /// Canonical additional writable root for a non-primary file.  `None` is
    /// the legacy/primary-workspace representation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    root: Option<String>,
    /// Root-relative path for rooted records.  Legacy records use `path`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    relative_path: Option<String>,
    tool_name: String,
    provenance: OperationProvenance,
    before: SnapshotRef,
    after: SnapshotRef,
    added: u32,
    removed: u32,
    state: OperationState,
    created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    committed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    aborted_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PathSummary {
    first_before: SnapshotRef,
    last_after: SnapshotRef,
    operation_ids: Vec<String>,
    added: u32,
    removed: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    relative_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    display_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkspaceIdentity {
    project_id: Option<String>,
    workspace_id: String,
    incarnation: String,
    assignment_revision: Option<u32>,
    effective_root: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TurnEditContext {
    pub session_id: String,
    /// Canonical exact visible assistant message.  Never a request id.
    pub assistant_message_id: String,
    pub request_id: Option<String>,
    pub tool_call_id: Option<String>,
    pub attempt_id: Option<String>,
    pub model_round_id: Option<String>,
    pub tool_batch_id: Option<String>,
    pub workspace: WorkspaceIdentity,
}

impl TurnEditContext {
    fn operation_provenance(&self) -> OperationProvenance {
        OperationProvenance {
            request_id: self.request_id.clone(),
            tool_call_id: self.tool_call_id.clone(),
            attempt_id: self.attempt_id.clone(),
            model_round_id: self.model_round_id.clone(),
            tool_batch_id: self.tool_batch_id.clone(),
        }
    }

    fn validate(&self) -> Result<(), String> {
        if self.session_id.trim().is_empty() {
            return Err("turn edit evidence requires a session id".to_string());
        }
        if self.assistant_message_id.trim().is_empty() {
            return Err("turn edit evidence requires a real hostMessageId".to_string());
        }
        if crate::code_mode::is_incognito_session_id(&self.session_id) {
            return Err("turn edit evidence is unsupported for incognito sessions".to_string());
        }
        if self.workspace.workspace_id.trim().is_empty()
            || self.workspace.incarnation.trim().is_empty()
            || self.workspace.effective_root.trim().is_empty()
        {
            return Err(
                "turn edit evidence requires workspace assignment/incarnation identity".to_string(),
            );
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TurnEditEvidence {
    schema_version: u32,
    evidence_id: String,
    session_id: String,
    assistant_message_id: String,
    workspace: WorkspaceIdentity,
    provenance: OperationProvenance,
    coverage: TurnEditCoverage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unsupported_reason: Option<String>,
    operations: Vec<OperationRecord>,
    paths: BTreeMap<String, PathSummary>,
    created_at: String,
    updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    undone_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    partial_undo: Option<PartialUndoState>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CoverageMarker {
    schema_version: u32,
    marker_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    request_id: Option<String>,
    coverage: TurnEditCoverage,
    reason: String,
    created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PartialUndoState {
    recovery_id: String,
    restored_paths: Vec<String>,
    unrestored_paths: Vec<String>,
    detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PreparedEvidenceOperation {
    pub evidence_id: String,
    pub operation_id: String,
    pub session_id: String,
    pub request_id: Option<String>,
    pub assistant_message_id: String,
    pub workspace_id: String,
    pub workspace_incarnation: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relative_path: Option<String>,
    pub before: SnapshotRef,
    pub after: SnapshotRef,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UndoEntryState {
    target_path: PathBuf,
    state: UndoEntryStatus,
    preimage: SnapshotRef,
    desired: SnapshotRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    staged_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum UndoEntryStatus {
    Prepared,
    ReplacementStarted,
    Committed,
    Restored,
    Unrestored,
    Untouched,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UndoJournal {
    schema_version: u32,
    recovery_id: String,
    evidence_id: String,
    session_id: String,
    assistant_message_id: String,
    state: String,
    created_at: String,
    updated_at: String,
    entries: Vec<UndoEntryState>,
    #[serde(default)]
    restored_paths: Vec<String>,
    #[serde(default)]
    unrestored_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PromotionFailure {
    Conflict(Vec<TurnUndoConflict>),
    Partial {
        recovery_id: String,
        restored_paths: Vec<String>,
        unrestored_paths: Vec<String>,
        detail: String,
    },
}

fn snapshot_line_counts(
    paths: &CodeDwellerPaths,
    before: &SnapshotRef,
    after: &SnapshotRef,
) -> Result<(u32, u32), String> {
    let before_bytes = read_snapshot(paths, before)?;
    let after_bytes = read_snapshot(paths, after)?;
    let before_text = String::from_utf8_lossy(&before_bytes);
    let after_text = String::from_utf8_lossy(&after_bytes);
    let before_lines = before_text.lines().collect::<Vec<_>>();
    let after_lines = after_text.lines().collect::<Vec<_>>();
    Ok(crate::tool_semantics::line_diff_counts(
        &before_lines,
        &after_lines,
    ))
}

/// Rebuild the per-path projection from committed operations.
///
/// Counts are always the net surviving turn delta: the first committed
/// `before` snapshot versus the latest committed `after` snapshot. Repeated
/// rewrites of the same lines therefore do not inflate +/- totals, while edits
/// to different lines naturally accumulate. This mirrors the actual diff body
/// and keeps live/final turn summaries on the same source of truth.
fn rebuild_path_summaries(
    paths: &CodeDwellerPaths,
    record: &mut TurnEditEvidence,
) -> Result<(), String> {
    record.paths.clear();
    for operation in record
        .operations
        .iter()
        .filter(|operation| operation.state == OperationState::Committed)
    {
        let key = operation_path_key(operation);
        let summary = record
            .paths
            .entry(key)
            .or_insert_with(|| PathSummary {
                first_before: operation.before.clone(),
                last_after: operation.after.clone(),
                operation_ids: Vec::new(),
                added: 0,
                removed: 0,
                root: operation.root.clone(),
                relative_path: operation.relative_path.clone(),
                display_path: operation.root.as_ref().map(|_| operation.path.clone()),
            });
        summary.last_after = operation.after.clone();
        summary.operation_ids.push(operation.operation_id.clone());
    }
    for summary in record.paths.values_mut() {
        let (added, removed) =
            snapshot_line_counts(paths, &summary.first_before, &summary.last_after)?;
        summary.added = added;
        summary.removed = removed;
    }
    Ok(())
}

/// Return the authoritative net +/- for one path in a turn: first committed
/// before snapshot to latest committed after snapshot. This is the one number
/// both live review and the final transcript card should publish.
pub(crate) fn turn_path_net_counts(
    paths: &CodeDwellerPaths,
    evidence_id: &str,
    path: &str,
) -> Result<(u32, u32), String> {
    let _guard = store_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // Finalization durably rebuilds this projection before it returns. Read
    // that projection directly instead of diffing the same snapshots twice on
    // every mutation/event emission.
    let record = read_record(paths, evidence_id)?;
    let summary = record
        .paths
        .get(path)
        .or_else(|| {
            record
                .paths
                .values()
                .find(|summary| summary.display_path.as_deref() == Some(path))
        })
        .ok_or_else(|| format!("path is not committed in this turn evidence: {path}"))?;
    Ok((summary.added, summary.removed))
}

/// Report durable turn coverage; missing or unreadable evidence cannot
/// authorize the UI to promise exact Undo.
pub(crate) fn evidence_coverage(paths: &CodeDwellerPaths, evidence_id: &str) -> TurnEditCoverage {
    let _guard = store_lock().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    read_record(paths, evidence_id).map(|record| record.coverage).unwrap_or(TurnEditCoverage::Unsupported)
}

#[cfg(test)]
fn workspace_test_bypass(record: &TurnEditEvidence) -> bool {
    record.workspace.workspace_id == "workspace-test"
}

#[cfg(not(test))]
fn workspace_test_bypass(_record: &TurnEditEvidence) -> bool {
    false
}

fn store_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn evidence_root(paths: &CodeDwellerPaths) -> PathBuf {
    paths.snapshots.join("turn-edits")
}

fn records_root(paths: &CodeDwellerPaths) -> PathBuf {
    evidence_root(paths).join("records")
}

fn blobs_root(paths: &CodeDwellerPaths) -> PathBuf {
    evidence_root(paths).join("blobs")
}

fn journals_root(paths: &CodeDwellerPaths) -> PathBuf {
    evidence_root(paths).join("undo-journals")
}

fn markers_root(paths: &CodeDwellerPaths) -> PathBuf {
    evidence_root(paths).join("markers")
}

fn ensure_store(paths: &CodeDwellerPaths) -> Result<(), String> {
    for directory in [
        evidence_root(paths),
        records_root(paths),
        blobs_root(paths),
        journals_root(paths),
        markers_root(paths),
    ] {
        fs::create_dir_all(&directory)
            .map_err(|error| format!("create turn-edit evidence directory: {error}"))?;
    }
    Ok(())
}

fn sha256_bytes(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn now_stamp() -> String {
    Utc::now().to_rfc3339()
}

fn clean_id(value: Option<&str>, _label: &str) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
}

fn replace_file_atomically(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("evidence record has no parent: {}", path.display()))?;
    fs::create_dir_all(parent).map_err(|error| format!("create evidence directory: {error}"))?;
    let temporary = parent.join(format!(
        ".{}.tmp-{}",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("evidence"),
        Uuid::new_v4()
    ));
    {
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&temporary)
            .map_err(|error| format!("create temporary evidence file: {error}"))?;
        file.write_all(bytes)
            .and_then(|_| file.sync_all())
            .map_err(|error| format!("write temporary evidence file: {error}"))?;
    }
    let result = crate::tool_loop::replace_staged(&temporary, path)
        .map_err(|error| format!("commit evidence file: {error}"));
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|error| format!("serialize turn-edit evidence: {error}"))?;
    replace_file_atomically(path, &bytes)
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, String> {
    let bytes = fs::read(path).map_err(|error| format!("read {}: {error}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|error| format!("parse {}: {error}", path.display()))
}

fn safe_evidence_id(value: &str) -> Option<&str> {
    (value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')))
    .then_some(value)
}

fn record_path(paths: &CodeDwellerPaths, evidence_id: &str) -> PathBuf {
    let safe = safe_evidence_id(evidence_id).unwrap_or("__invalid_evidence_id__");
    records_root(paths).join(format!("{safe}.json"))
}

fn journal_path(paths: &CodeDwellerPaths, recovery_id: &str) -> PathBuf {
    journals_root(paths).join(format!("{}.json", recovery_id))
}

fn all_record_paths(paths: &CodeDwellerPaths) -> Result<Vec<PathBuf>, String> {
    let directory = records_root(paths);
    if !directory.is_dir() {
        return Ok(Vec::new());
    }
    let mut records = fs::read_dir(&directory)
        .map_err(|error| format!("read turn-edit records: {error}"))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file() && path.extension().and_then(|ext| ext.to_str()) == Some("json")
        })
        .collect::<Vec<_>>();
    records.sort();
    Ok(records)
}

fn read_record(paths: &CodeDwellerPaths, evidence_id: &str) -> Result<TurnEditEvidence, String> {
    let record = read_json::<TurnEditEvidence>(&record_path(paths, evidence_id))?;
    if record.schema_version != TURN_EDIT_EVIDENCE_SCHEMA_VERSION {
        return Err(format!(
            "turn-edit evidence {} uses unsupported schema {}",
            evidence_id, record.schema_version
        ));
    }
    Ok(record)
}

fn write_record(paths: &CodeDwellerPaths, record: &TurnEditEvidence) -> Result<(), String> {
    write_json(&record_path(paths, &record.evidence_id), record)
}

fn find_record_for_turn_locked(
    paths: &CodeDwellerPaths,
    context: &TurnEditContext,
) -> Result<Option<TurnEditEvidence>, String> {
    for path in all_record_paths(paths)? {
        let candidate = match read_json::<TurnEditEvidence>(&path) {
            Ok(value) => value,
            Err(_) => continue,
        };
        if candidate.session_id == context.session_id
            && candidate.assistant_message_id == context.assistant_message_id
            && candidate.workspace.workspace_id == context.workspace.workspace_id
            && candidate.workspace.incarnation == context.workspace.incarnation
        {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

fn normalized_root_identity(root: &Path) -> String {
    crate::path_safety::resolve_with_execution_path(root).comparison_identity
}

fn relative_path_from_identity(root: &str, target: &str) -> Result<String, String> {
    if root == target {
        return Err("turn-edit evidence target cannot be a writable root".to_string());
    }
    let separator = if cfg!(windows) { '\\' } else { '/' };
    let prefix = format!("{root}{separator}");
    target
        .strip_prefix(&prefix)
        .filter(|relative| !relative.is_empty())
        .map(|relative| relative.replace('\\', "/"))
        .ok_or_else(|| "turn-edit evidence target is outside its root".to_string())
}

fn rooted_display_path(root: &str, relative: &str) -> String {
    format!("{root}/{relative}").replace('\\', "/")
}

fn evidence_path_key(path: &str, root: Option<&str>, relative: Option<&str>) -> String {
    match (root, relative) {
        (Some(root), Some(relative)) => format!("{root}\0{relative}"),
        _ => path.to_string(),
    }
}

fn operation_path_key(operation: &OperationRecord) -> String {
    evidence_path_key(
        &operation.path,
        operation.root.as_deref(),
        operation.relative_path.as_deref(),
    )
}

fn summary_display_path<'a>(key: &'a str, summary: &'a PathSummary) -> &'a str {
    summary.display_path.as_deref().unwrap_or(key)
}

fn summary_relative_path<'a>(key: &'a str, summary: &'a PathSummary) -> &'a str {
    summary.relative_path.as_deref().unwrap_or(key)
}

fn validate_path(root: &Path, relative: &str) -> Result<PathBuf, String> {
    if relative.trim().is_empty() {
        return Err("turn-edit evidence path is empty".to_string());
    }
    let candidate = Path::new(relative);
    if candidate.is_absolute() {
        return Err("turn-edit evidence path must be workspace-relative".to_string());
    }
    if candidate
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err("turn-edit evidence path contains parent traversal".to_string());
    }
    let target = crate::code_mode::path_inside_root(root, relative)
        .map_err(|error| format!("turn-edit evidence path is outside workspace: {error:?}"))?;
    if !crate::path_safety::contains(root, &target) {
        return Err("turn-edit evidence path resolves outside its root".to_string());
    }
    Ok(target)
}

fn read_bounded_bytes(path: &Path, label: &str) -> Result<Vec<u8>, String> {
    let metadata = fs::metadata(path).map_err(|error| format!("{label} metadata: {error}"))?;
    if metadata.len() > MAX_TURN_EDIT_SNAPSHOT_BYTES {
        return Err(format!(
            "{label} exceeds the {} byte evidence snapshot limit",
            MAX_TURN_EDIT_SNAPSHOT_BYTES
        ));
    }
    fs::read(path).map_err(|error| format!("{label}: {error}"))
}

fn blob_path(paths: &CodeDwellerPaths, digest: &str) -> PathBuf {
    blobs_root(paths).join(digest)
}

fn persist_blob(paths: &CodeDwellerPaths, bytes: &[u8]) -> Result<SnapshotRef, String> {
    if bytes.len() as u64 > MAX_TURN_EDIT_SNAPSHOT_BYTES {
        return Err(format!(
            "evidence snapshot exceeds the {} byte limit",
            MAX_TURN_EDIT_SNAPSHOT_BYTES
        ));
    }
    ensure_store(paths)?;
    let digest = sha256_bytes(bytes);
    let target = blob_path(paths, &digest);
    if target.exists() {
        let existing = read_bounded_bytes(&target, "read evidence blob")?;
        if existing != bytes {
            return Err(format!(
                "content-addressed evidence blob {digest} is corrupt"
            ));
        }
    } else {
        replace_file_atomically(&target, bytes)?;
        // A concurrent writer may have won the race.  Verify the final bytes;
        // never silently accept a hash/path collision.
        let existing = read_bounded_bytes(&target, "verify evidence blob")?;
        if existing != bytes {
            return Err(format!(
                "content-addressed evidence blob {digest} is corrupt"
            ));
        }
    }
    Ok(SnapshotRef {
        existed: true,
        sha256: digest.clone(),
        byte_length: bytes.len() as u64,
        artifact_path: Some(format!("blobs/{digest}")),
    })
}

fn snapshot_for_bytes(
    paths: &CodeDwellerPaths,
    bytes: &[u8],
    existed: bool,
) -> Result<SnapshotRef, String> {
    if !existed {
        return Ok(SnapshotRef::missing());
    }
    persist_blob(paths, bytes)
}

fn read_snapshot(paths: &CodeDwellerPaths, snapshot: &SnapshotRef) -> Result<Vec<u8>, String> {
    if !snapshot.existed {
        return Ok(Vec::new());
    }
    let relative = snapshot
        .artifact_path
        .as_deref()
        .ok_or_else(|| "existing evidence snapshot has no artifact reference".to_string())?;
    let relative = Path::new(relative);
    if relative.is_absolute()
        || relative
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return Err("evidence snapshot artifact path escapes the private store".to_string());
    }
    let path = evidence_root(paths).join(relative);
    let root = blobs_root(paths);
    if !crate::path_safety::contains(&root, &path) {
        return Err("evidence snapshot artifact is outside the private blob store".to_string());
    }
    let bytes = read_bounded_bytes(&path, "read evidence snapshot")?;
    if bytes.len() as u64 != snapshot.byte_length || sha256_bytes(&bytes) != snapshot.sha256 {
        return Err("evidence snapshot failed hash or byte-length validation".to_string());
    }
    Ok(bytes)
}

fn current_snapshot(path: &Path) -> Result<(bool, String, u64), String> {
    if !path.exists() {
        return Ok((false, sha256_bytes(&[]), 0));
    }
    let bytes = read_bounded_bytes(path, &format!("read current file {}", path.display()))?;
    Ok((true, sha256_bytes(&bytes), bytes.len() as u64))
}

fn snapshot_matches(path: &Path, expected: &SnapshotRef) -> Result<bool, String> {
    let (existed, digest, length) = current_snapshot(path)?;
    Ok(existed == expected.existed
        && (!expected.existed || (digest == expected.sha256 && length == expected.byte_length)))
}

fn conflict_for(
    relative: &str,
    target: &Path,
    expected: &SnapshotRef,
) -> Result<TurnUndoConflict, String> {
    let (actual_existed, actual_sha256, _) =
        current_snapshot(target).unwrap_or((false, sha256_bytes(&[]), 0));
    Ok(TurnUndoConflict {
        path: relative.to_string(),
        expected_sha256: expected.sha256.clone(),
        actual_sha256,
        expected_existed: expected.existed,
        actual_existed,
        reason: "current file does not equal the turn's lastAfter snapshot".to_string(),
    })
}

/// Resolve the authoritative workspace assignment for a real chat turn.  This
/// deliberately refuses incognito and unassigned sessions instead of inventing
/// a path identity.
pub(crate) fn context_for_metadata(
    paths: &CodeDwellerPaths,
    metadata: &crate::tools::ToolExecutionMetadata,
    root: &Path,
) -> Result<TurnEditContext, String> {
    let session_id = metadata
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "turn edit evidence requires sessionId".to_string())?
        .to_string();
    if crate::code_mode::is_incognito_session_id(&session_id) {
        return Err("turn edit evidence is unsupported for incognito sessions".to_string());
    }
    let assistant_message_id = metadata
        .host_message_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            "turn edit evidence requires a real hostMessageId; requestId is not a turn identity"
                .to_string()
        })?
        .to_string();
    let root_text = root.to_string_lossy().to_string();
    // A normal main-chat Code Mode operation has already had its pre-bind
    // transition performed by `require_root`.  Repeating the transition here
    // covers tool execution paths that resolve a root before that helper runs.
    let resolved = match crate::workspace_assignment::resolve_effective_workspace(
        paths,
        &session_id,
        Some(&root_text),
    ) {
        Ok(crate::workspace_assignment::EffectiveWorkspace::Unassigned(
            crate::workspace_assignment::UnassignedReason::PreBind
            | crate::workspace_assignment::UnassignedReason::LegacyUnreconciled,
        )) => {
            crate::workspace_assignment::bind_session_for_project_operation(
                paths,
                &session_id,
                Some(&root_text),
                crate::workspace_assignment::ProjectOperation::MainTurn,
            )
            .map_err(|error| format!("bind workspace for turn evidence: {error:?}"))?;
            crate::workspace_assignment::resolve_effective_workspace(
                paths,
                &session_id,
                Some(&root_text),
            )
            .map_err(|error| format!("resolve workspace for turn evidence: {error:?}"))?
        }
        Ok(value) => value,
        Err(error) => return Err(format!("resolve workspace for turn evidence: {error:?}")),
    };
    let assigned = match resolved {
        crate::workspace_assignment::EffectiveWorkspace::Assigned(value) => value,
        crate::workspace_assignment::EffectiveWorkspace::NotApplicable => {
            return Err("turn edit evidence is unsupported for incognito sessions".to_string())
        }
        other => {
            return Err(format!(
                "workspace assignment is not authoritative: {other:?}"
            ))
        }
    };
    if crate::path_safety::normalize(&assigned.effective_root)
        != normalized_root_identity(root)
    {
        return Err(
            "turn edit evidence root does not match the authoritative workspace assignment"
                .to_string(),
        );
    }
    let context = TurnEditContext {
        session_id,
        assistant_message_id,
        request_id: clean_id(metadata.request_id.as_deref(), "request"),
        tool_call_id: clean_id(metadata.tool_call_id.as_deref(), "tool-call"),
        attempt_id: clean_id(metadata.attempt_id.as_deref(), "attempt"),
        model_round_id: clean_id(metadata.model_round_id.as_deref(), "round"),
        tool_batch_id: clean_id(metadata.tool_batch_id.as_deref(), "batch"),
        workspace: WorkspaceIdentity {
            project_id: assigned.project_id,
            workspace_id: assigned.workspace.workspace_id,
            incarnation: assigned.effective_workspace.incarnation,
            assignment_revision: Some(assigned.assignment_revision),
            effective_root: assigned.effective_root,
        },
    };
    context.validate()?;
    Ok(context)
}

/// A deterministic constructor for focused unit tests and maintenance callers
/// that already hold a verified workspace identity.
#[cfg(test)]
pub(crate) fn context_for_test(
    session_id: impl Into<String>,
    assistant_message_id: impl Into<String>,
    root: impl Into<PathBuf>,
) -> TurnEditContext {
    let root = root.into();
    TurnEditContext {
        session_id: session_id.into(),
        assistant_message_id: assistant_message_id.into(),
        request_id: None,
        tool_call_id: None,
        attempt_id: None,
        model_round_id: None,
        tool_batch_id: None,
        workspace: WorkspaceIdentity {
            project_id: None,
            workspace_id: "workspace-test".to_string(),
            incarnation: "incarnation-test".to_string(),
            assignment_revision: Some(1),
            effective_root: root.to_string_lossy().to_string(),
        },
    }
}

/// Prepare one immutable operation before a source mutation.  The operation is
/// already durable when this function returns; callers must not catch an error
/// and continue to the underlying write.
pub(crate) fn prepare_operation(
    paths: &CodeDwellerPaths,
    context: &TurnEditContext,
    root: &Path,
    relative_path: &str,
    before: &[u8],
    after: &[u8],
    before_existed: bool,
    after_existed: bool,
    tool_name: &str,
    added: u32,
    removed: u32,
) -> Result<PreparedEvidenceOperation, String> {
    context.validate()?;
    ensure_store(paths)?;
    let target = validate_path(root, relative_path)?;
    let root_identity = normalized_root_identity(root);
    let primary_identity = normalized_root_identity(Path::new(&context.workspace.effective_root));
    let (display_path, serialized_root, serialized_relative) = if root_identity == primary_identity {
        (relative_path.to_string(), None, None)
    } else {
        (
            rooted_display_path(&root_identity, relative_path),
            Some(root_identity.clone()),
            Some(relative_path.to_string()),
        )
    };
    let path_key = evidence_path_key(
        &display_path,
        serialized_root.as_deref(),
        serialized_relative.as_deref(),
    );
    let (actual_existed, actual_hash, actual_len) = current_snapshot(&target)?;
    if actual_existed != before_existed
        || (before_existed
            && (actual_hash != sha256_bytes(before) || actual_len != before.len() as u64))
    {
        return Err(
            "turn edit evidence stale base: target changed before evidence preparation".to_string(),
        );
    }
    // Hold the store lock across blob persistence and the record write so a
    // second writer cannot observe a blob without its durable reference (or
    // vice versa).
    let _guard = store_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let before_snapshot = snapshot_for_bytes(paths, before, before_existed)?;
    let after_snapshot = snapshot_for_bytes(paths, after, after_existed)?;
    let operation_id = Uuid::new_v4().to_string();
    let evidence_id = Uuid::new_v4().to_string();
    let now = now_stamp();
    let record = {
        let mut existing = find_record_for_turn_locked(paths, context)?;
        // Coverage describes whether the whole turn is undoable, not whether
        // this file operation can be recorded. Preserve any existing warning
        // while still preparing exact snapshots for subsequent writes.
        if existing.is_none() {
            existing = Some(TurnEditEvidence {
                schema_version: TURN_EDIT_EVIDENCE_SCHEMA_VERSION,
                evidence_id: evidence_id.clone(),
                session_id: context.session_id.clone(),
                assistant_message_id: context.assistant_message_id.clone(),
                workspace: context.workspace.clone(),
                provenance: context.operation_provenance(),
                coverage: TurnEditCoverage::Tracked,
                unsupported_reason: None,
                operations: Vec::new(),
                paths: BTreeMap::new(),
                created_at: now.clone(),
                updated_at: now.clone(),
                undone_at: None,
                partial_undo: None,
            });
        }
        let Some(record) = existing.as_mut() else {
            return Err("turn edit evidence record could not be created".to_string());
        };
        if record.operations.len() >= MAX_TURN_EDIT_OPERATIONS {
            return Err("turn edit evidence operation budget exceeded".to_string());
        }
        if !record.paths.contains_key(&path_key) && record.paths.len() >= MAX_TURN_EDIT_FILES {
            return Err("turn edit evidence file budget exceeded".to_string());
        }
        let operation = OperationRecord {
            operation_id: operation_id.clone(),
            path: display_path.clone(),
            root: serialized_root.clone(),
            relative_path: serialized_relative.clone(),
            tool_name: tool_name.to_string(),
            provenance: context.operation_provenance(),
            before: before_snapshot.clone(),
            after: after_snapshot.clone(),
            added,
            removed,
            state: OperationState::Prepared,
            created_at: now.clone(),
            committed_at: None,
            aborted_at: None,
        };
        // A prepared operation is not yet a source fact. Rebuild summaries
        // from committed operations only; rejected/never-accepted staging must
        // never become an Undo target.
        rebuild_path_summaries(paths, record)?;
        record.operations.push(operation);
        record.updated_at = now;
        write_record(paths, record)?;
        record.clone()
    };
    // A turn's evidence id is minted with its first operation.  If this was a
    // later operation, the record already had a durable id; retain it.
    if record.evidence_id != evidence_id {
        // The operation was written under the existing record id.  The caller
        // receives the actual id below; no additional write is needed.
    }
    Ok(PreparedEvidenceOperation {
        evidence_id: record.evidence_id,
        operation_id,
        session_id: context.session_id.clone(),
        request_id: context.request_id.clone(),
        assistant_message_id: context.assistant_message_id.clone(),
        workspace_id: context.workspace.workspace_id.clone(),
        workspace_incarnation: context.workspace.incarnation.clone(),
        path: display_path,
        root: serialized_root,
        relative_path: serialized_relative,
        before: before_snapshot,
        after: after_snapshot,
    })
}

/// Prepare evidence for a target that was already admitted by the file
/// mutation gate. The same authorized root list is used to choose the rooted
/// serialization; no outside path becomes evidence merely because it is
/// absolute.
pub(crate) fn prepare_operation_for_target(
    paths: &CodeDwellerPaths,
    context: &TurnEditContext,
    workspace_root: &Path,
    target: &Path,
    additional_writable_roots: &[String],
    before: &[u8],
    after: &[u8],
    before_existed: bool,
    after_existed: bool,
    tool_name: &str,
    added: u32,
    removed: u32,
) -> Result<PreparedEvidenceOperation, String> {
    let target_identity = crate::path_safety::resolve_with_execution_path(target).comparison_identity;
    let workspace_identity = normalized_root_identity(workspace_root);
    if workspace_identity
        != normalized_root_identity(Path::new(&context.workspace.effective_root))
    {
        return Err("turn-edit evidence workspace root does not match its authoritative context".to_string());
    }
    let evidence_root = if crate::path_safety::is_within(&target_identity, &workspace_identity) {
        workspace_root.to_path_buf()
    } else {
        let root = additional_writable_roots
            .iter()
            .filter(|root| crate::path_safety::is_within(&target_identity, root))
            .max_by_key(|root| root.len())
            .ok_or_else(|| "turn-edit evidence target is not in an authorized writable root".to_string())?;
        PathBuf::from(root)
    };
    let evidence_root_identity = normalized_root_identity(&evidence_root);
    let relative = relative_path_from_identity(&evidence_root_identity, &target_identity)?;
    let checked_target = validate_path(&evidence_root, &relative)?;
    if crate::path_safety::resolve_with_execution_path(&checked_target).comparison_identity
        != target_identity
    {
        return Err("turn-edit evidence target changed while rooted evidence was prepared".to_string());
    }
    prepare_operation(
        paths,
        context,
        &evidence_root,
        &relative,
        before,
        after,
        before_existed,
        after_existed,
        tool_name,
        added,
        removed,
    )
}

fn find_operation<'a>(
    record: &'a mut TurnEditEvidence,
    operation_id: &str,
) -> Option<&'a mut OperationRecord> {
    record
        .operations
        .iter_mut()
        .find(|operation| operation.operation_id == operation_id)
}

pub(crate) fn finalize_operation(
    paths: &CodeDwellerPaths,
    prepared: &PreparedEvidenceOperation,
    actual_after: &[u8],
) -> Result<(), String> {
    let _guard = store_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut record = read_record(paths, &prepared.evidence_id)?;
    let actual_hash = sha256_bytes(actual_after);
    let actual_len = actual_after.len() as u64;
    let operation = find_operation(&mut record, &prepared.operation_id)
        .ok_or_else(|| "prepared turn-edit operation disappeared".to_string())?;
    if operation.after.sha256 != actual_hash || operation.after.byte_length != actual_len {
        operation.state = OperationState::Uncertain;
        record.coverage = TurnEditCoverage::UntrackedMutation;
        record.unsupported_reason =
            Some("post-mutation bytes did not match prepared evidence".to_string());
        rebuild_path_summaries(paths, &mut record)?;
        record.updated_at = now_stamp();
        write_record(paths, &record)?;
        return Err("post-mutation bytes did not match prepared turn evidence".to_string());
    }
    operation.state = OperationState::Committed;
    operation.committed_at = Some(now_stamp());
    rebuild_path_summaries(paths, &mut record)?;
    record.updated_at = now_stamp();
    write_record(paths, &record)
}

/// Finalize a multi-file mutation as one evidence transition.
///
/// Every prepared operation is verified before any operation is marked
/// committed, so a failed multi-file transaction cannot leave half the turn
/// looking undoable. The patch transaction calls this while it can still roll
/// the source mutation back if durable evidence finalization fails.
pub(crate) fn finalize_operations(
    paths: &CodeDwellerPaths,
    operations: &[(&PreparedEvidenceOperation, &[u8])],
) -> Result<(), String> {
    let Some((first, _)) = operations.first() else {
        return Err("no prepared turn-edit operations to finalize".to_string());
    };
    if operations
        .iter()
        .any(|(prepared, _)| prepared.evidence_id != first.evidence_id)
    {
        return Err("multi-file turn evidence crossed evidence records".to_string());
    }
    let _guard = store_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut record = read_record(paths, &first.evidence_id)?;

    // Verify the complete batch first. Nothing in the durable record changes
    // until every committed file matches the bytes prepared before mutation.
    for (prepared, actual_after) in operations {
        let operation = record
            .operations
            .iter()
            .find(|operation| operation.operation_id == prepared.operation_id)
            .ok_or_else(|| "prepared turn-edit operation disappeared".to_string())?;
        if operation.state != OperationState::Prepared {
            return Err("prepared turn-edit operation is no longer pending".to_string());
        }
        if operation.after.sha256 != sha256_bytes(actual_after)
            || operation.after.byte_length != actual_after.len() as u64
        {
            return Err("post-mutation bytes did not match prepared turn evidence".to_string());
        }
    }

    let committed_at = now_stamp();
    for (prepared, _) in operations {
        let operation = find_operation(&mut record, &prepared.operation_id)
            .ok_or_else(|| "prepared turn-edit operation disappeared".to_string())?;
        operation.state = OperationState::Committed;
        operation.committed_at = Some(committed_at.clone());
    }
    rebuild_path_summaries(paths, &mut record)?;
    record.updated_at = committed_at;
    write_record(paths, &record)
}

pub(crate) fn abort_operation(
    paths: &CodeDwellerPaths,
    prepared: &PreparedEvidenceOperation,
    detail: impl Into<String>,
) -> Result<(), String> {
    let _guard = store_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut record = read_record(paths, &prepared.evidence_id)?;
    let operation = find_operation(&mut record, &prepared.operation_id)
        .ok_or_else(|| "prepared turn-edit operation disappeared".to_string())?;
    if operation.state != OperationState::Prepared {
        return Ok(());
    }
    operation.state = OperationState::Aborted;
    operation.aborted_at = Some(now_stamp());
    rebuild_path_summaries(paths, &mut record)?;
    record.updated_at = now_stamp();
    write_record(paths, &record).map_err(|error| {
        format!("{error}; {}", detail.into())
    })
}

pub(crate) fn mark_untracked_mutation(
    paths: &CodeDwellerPaths,
    context: &TurnEditContext,
    reason: impl Into<String>,
) -> Result<String, String> {
    context.validate()?;
    ensure_store(paths)?;
    let _guard = store_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let now = now_stamp();
    let reason = reason.into();
    let mut record = match find_record_for_turn_locked(paths, context)? {
        Some(record) => record,
        None => TurnEditEvidence {
            schema_version: TURN_EDIT_EVIDENCE_SCHEMA_VERSION,
            evidence_id: Uuid::new_v4().to_string(),
            session_id: context.session_id.clone(),
            assistant_message_id: context.assistant_message_id.clone(),
            workspace: context.workspace.clone(),
            provenance: context.operation_provenance(),
            coverage: TurnEditCoverage::UntrackedMutation,
            unsupported_reason: Some(reason.clone()),
            operations: Vec::new(),
            paths: BTreeMap::new(),
            created_at: now.clone(),
            updated_at: now.clone(),
            undone_at: None,
            partial_undo: None,
        },
    };
    record.coverage = TurnEditCoverage::UntrackedMutation;
    record.unsupported_reason = Some(reason);
    record.updated_at = now;
    write_record(paths, &record)?;
    Ok(record.evidence_id)
}

pub(crate) fn mark_untracked_turn_by_identifiers(
    paths: &CodeDwellerPaths,
    session_id: Option<&str>,
    assistant_message_id: Option<&str>,
    reason: impl Into<String>,
) -> Result<Option<String>, String> {
    let (Some(session_id), Some(assistant_message_id)) = (
        session_id.map(str::trim).filter(|value| !value.is_empty()),
        assistant_message_id.map(str::trim).filter(|value| !value.is_empty()),
    ) else {
        return Ok(None);
    };
    let _guard = store_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let reason = reason.into();
    let mut marked = None;
    for path in all_record_paths(paths)? {
        let Ok(mut record) = read_json::<TurnEditEvidence>(&path) else {
            continue;
        };
        if record.session_id == session_id && record.assistant_message_id == assistant_message_id {
            record.coverage = TurnEditCoverage::UntrackedMutation;
            record.unsupported_reason = Some(reason.clone());
            record.updated_at = now_stamp();
            write_record(paths, &record)?;
            marked = Some(record.evidence_id);
        }
    }
    Ok(marked)
}

/// Record an explicit non-tracked mutation marker when no canonical assistant
/// message exists (incognito or host-less execution). It deliberately carries
/// no fake assistant identity and therefore cannot ever be used for Undo.
pub(crate) fn mark_untracked_without_turn(
    paths: &CodeDwellerPaths,
    session_id: Option<&str>,
    request_id: Option<&str>,
    coverage: TurnEditCoverage,
    reason: impl Into<String>,
) -> Result<String, String> {
    if !matches!(coverage, TurnEditCoverage::UntrackedMutation | TurnEditCoverage::Unsupported) {
        return Err("coverage marker must be untracked or unsupported".to_string());
    }
    ensure_store(paths)?;
    let _guard = store_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let marker_id = Uuid::new_v4().to_string();
    let marker = CoverageMarker {
        schema_version: TURN_EDIT_EVIDENCE_SCHEMA_VERSION,
        marker_id: marker_id.clone(),
        session_id: session_id.map(str::trim).filter(|value| !value.is_empty()).map(str::to_string),
        request_id: request_id.map(str::trim).filter(|value| !value.is_empty()).map(str::to_string),
        coverage,
        reason: reason.into(),
        created_at: now_stamp(),
    };
    write_json(
        &markers_root(paths).join(format!("{marker_id}.json")),
        &marker,
    )?;
    Ok(marker_id)
}

pub(crate) fn mark_unsupported(
    paths: &CodeDwellerPaths,
    context: &TurnEditContext,
    reason: impl Into<String>,
) -> Result<String, String> {
    context.validate()?;
    ensure_store(paths)?;
    let _guard = store_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let now = now_stamp();
    let reason = reason.into();
    let mut record = match find_record_for_turn_locked(paths, &context)? {
        Some(record) => record,
        None => TurnEditEvidence {
            schema_version: TURN_EDIT_EVIDENCE_SCHEMA_VERSION,
            evidence_id: Uuid::new_v4().to_string(),
            session_id: context.session_id.clone(),
            assistant_message_id: context.assistant_message_id.clone(),
            workspace: context.workspace.clone(),
            provenance: context.operation_provenance(),
            coverage: TurnEditCoverage::Unsupported,
            unsupported_reason: Some(reason.clone()),
            operations: Vec::new(),
            paths: BTreeMap::new(),
            created_at: now.clone(),
            updated_at: now.clone(),
            undone_at: None,
            partial_undo: None,
        },
    };
    record.coverage = TurnEditCoverage::Unsupported;
    record.unsupported_reason = Some(reason);
    record.updated_at = now;
    write_record(paths, &record)?;
    Ok(record.evidence_id)
}

/// Paths whose surviving committed operations belong to this evidence turn.
/// Primary-root records retain their legacy relative spelling; rooted records
/// return their stable display spelling so the transcript can fetch the exact
/// historical diff without receiving the private blob location.
pub(crate) fn committed_paths_for_evidence(
    paths: &CodeDwellerPaths,
    session_id: &str,
    evidence_id: &str,
) -> Result<Vec<String>, String> {
    let Some(record) = record_for_session(paths, session_id, evidence_id)? else {
        return Ok(Vec::new());
    };
    Ok(record
        .paths
        .iter()
        .map(|(key, summary)| summary_display_path(key, summary).to_string())
        .collect())
}

fn record_for_session(
    paths: &CodeDwellerPaths,
    session_id: &str,
    evidence_id: &str,
) -> Result<Option<TurnEditEvidence>, String> {
    if session_id.trim().is_empty() || evidence_id.trim().is_empty() {
        return Ok(None);
    }
    let path = record_path(paths, evidence_id);
    if !path.is_file() {
        return Ok(None);
    }
    let record = read_record(paths, evidence_id)?;
    if record.session_id != session_id {
        return Ok(None);
    }
    Ok(Some(record))
}

// The authorship tracker is intentionally independent of Git AI: it uses our
// own immutable, backend-authored turn snapshots and Code Dweller's accepted
// session-family set. Git AI's checkpoint/replay design is the reference, not
// a source of trust or a runtime dependency.
#[derive(Clone)]
struct GitAttributionLine {
    text: String,
    baseline_index: Option<usize>,
    author: Option<String>,
    tainted: bool,
}

fn git_attribution_lines(bytes: &[u8]) -> Option<Vec<String>> {
    let content = std::str::from_utf8(bytes).ok()?;
    Some(content.split_inclusive('\n').map(str::to_owned).collect())
}

/// Map unchanged lines with a bounded LCS. When different optimal mappings
/// could carry different ownership across duplicate lines, do not guess.
fn git_attribution_matches(before: &[GitAttributionLine], after: &[String]) -> Option<Vec<(usize, usize)>> {
    const MAX_DIFF_CELLS: usize = 500_000;
    let mut prefix = 0;
    while prefix < before.len() && prefix < after.len()
        && before[prefix].text == after[prefix]
    { prefix += 1; }
    let mut old_end = before.len();
    let mut new_end = after.len();
    while old_end > prefix && new_end > prefix
        && before[old_end - 1].text == after[new_end - 1]
    { old_end -= 1; new_end -= 1; }
    let n = old_end - prefix;
    let m = new_end - prefix;
    let width = m.checked_add(1)?;
    if n.checked_add(1)?.checked_mul(width)? > MAX_DIFF_CELLS { return None; }
    let mut lengths = vec![0u32; (n + 1) * width];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lengths[i * width + j] = if before[prefix + i].text == after[prefix + j] {
                1 + lengths[(i + 1) * width + j + 1]
            } else {
                lengths[(i + 1) * width + j].max(lengths[i * width + j + 1])
            };
        }
    }
    let mut matches = (0..prefix).map(|i| (i, i)).collect::<Vec<_>>();
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if before[prefix + i].text == after[prefix + j] {
            matches.push((prefix + i, prefix + j));
            i += 1; j += 1;
        } else {
            let skip_old = lengths[(i + 1) * width + j];
            let skip_new = lengths[i * width + j + 1];
            if skip_old == skip_new && skip_old != 0 {
                return None; // Ambiguous repeated-line mapping.
            }
            if skip_old >= skip_new { i += 1; } else { j += 1; }
        }
    }
    matches.extend((0..before.len() - old_end).map(|offset| (old_end + offset, new_end + offset)));
    Some(matches)
}

/// Replay a checkpoint transition, preserving ownership of unchanged lines.
/// A previously unowned inserted line taints replacements derived from it:
/// the next agent must not launder an unrelated author's content simply by
/// editing the same line.
fn apply_git_attribution_transition(
    state: &mut Vec<GitAttributionLine>,
    deleted_baseline: &mut [Option<String>],
    after: &[u8],
    actor: Option<&str>,
    allowed: &BTreeSet<String>,
) -> Option<()> {
    let new_lines = git_attribution_lines(after)?;
    let matches = git_attribution_matches(state, &new_lines)?;
    let mut next = Vec::with_capacity(new_lines.len());
    let mut old_at = 0;
    let mut new_at = 0;
    for (old_stop, new_stop) in matches.into_iter()
        .chain(std::iter::once((state.len(), new_lines.len())))
    {
        let replaced = &state[old_at..old_stop];
        let tainted = actor.is_none() || replaced.iter().any(|line|
            line.tainted || line.baseline_index.is_none()
                && !line.author.as_ref().is_some_and(|id| allowed.contains(id))
        );
        for line in replaced {
            if let Some(index) = line.baseline_index {
                deleted_baseline[index] = actor.map(str::to_owned);
            }
        }
        for text in &new_lines[new_at..new_stop] {
            next.push(GitAttributionLine {
                text: text.clone(),
                baseline_index: None,
                author: actor.map(str::to_owned),
                tainted,
            });
        }
        if old_stop < state.len() {
            next.push(state[old_stop].clone());
        }
        old_at = old_stop + usize::from(old_stop < state.len());
        new_at = new_stop + usize::from(new_stop < new_lines.len());
    }
    *state = next;
    Some(())
}

struct GitAttributionCheckpoint {
    when: String,
    operation_id: String,
    session_id: String,
    before: SnapshotRef,
    after: SnapshotRef,
}

#[derive(Default)]
pub(crate) struct GitCheckpointScope {
    pub(crate) automatic: BTreeSet<String>,
    pub(crate) review_required: BTreeSet<String>,
}

#[cfg(windows)]
fn git_checkpoint_path(root: &Path, target: &Path, recorded: &str) -> Option<String> {
    // Checkpoints may store folded Windows paths, but Git tree paths are case-sensitive.
    // Recover spelling only when Windows resolves the recorded name to the same path.
    if !fs::symlink_metadata(target).ok()?.is_file() { return None; }
    let actual = target.canonicalize().ok()?;
    let relative = crate::path_safety::resolved_relative(root, &actual)?.to_str()?.replace('\\', "/");
    relative.eq_ignore_ascii_case(recorded).then_some(relative)
}

/// Files whose *entire present Git diff* is attributable to committed,
/// immutable turn snapshots from an accepted session family. Historical
/// fingerprints remain a separate fallback; a path-only log is not proof.
///
/// A gap between two checkpoints is replayed as an UNOWNED edit. The result
/// is intentionally whole-file eligibility (not hunk staging), matching the
/// current Commit UI's explicit whole-file review semantics.
pub(crate) fn git_attributed_files_for_sessions(
    paths: &CodeDwellerPaths,
    root: &Path,
    allowed: &BTreeSet<String>,
) -> Result<GitCheckpointScope, String> {
    let root_id = normalized_root_identity(root);
    #[cfg(windows)]
    let canonical_root = root.canonicalize().map_err(|error| error.to_string())?;
    let mut by_file = BTreeMap::<String, Vec<GitAttributionCheckpoint>>::new();
    for record_path in all_record_paths(paths)? {
        let Some(id) = record_path.file_stem().and_then(|name| name.to_str()) else { continue };
        // Fail closed on corrupt records. Accepting a partial ledger could
        // incorrectly certify a diff after silently dropping another writer.
        let record = read_record(paths, id)?;
        if crate::path_safety::normalize(&record.workspace.effective_root) != root_id { continue; }
        for op in record.operations {
            if op.state != OperationState::Committed { continue; }
            // Secondary-root edits are not part of this primary Git tree's
            // attribution proof. They remain exact-turn evidence, but must
            // never become fake automatic coverage for the workspace Git UI.
            if op.root.is_some() { continue; }
            let relative = op.relative_path.as_deref().unwrap_or(&op.path);
            let Ok(_target) = crate::code_mode::path_inside_root(root, relative) else { continue };
            let Some(when) = op.committed_at else { continue };
            #[cfg(windows)]
            let canonical_path = git_checkpoint_path(&canonical_root, &_target, relative);
            #[cfg(windows)]
            let relative = canonical_path.as_deref().unwrap_or(relative);
            by_file.entry(relative.to_string()).or_default().push(GitAttributionCheckpoint {
                when, operation_id: op.operation_id,
                session_id: record.session_id.clone(),
                before: op.before, after: op.after,
            });
        }
    }
    let mut verified = GitCheckpointScope::default();
    for (path, mut operations) in by_file {
        if !operations.iter().any(|op| allowed.contains(&op.session_id)) { continue; }
        // Participation is proven even when exclusive authorship is not.
        // Preserve review eligibility for accepted edits with incomplete
        // checkpoints; never silently exclude them from the Commit dialog.
        verified.review_required.insert(path.clone());
        let target = root.join(&path);
        let current_bytes = match fs::symlink_metadata(&target) {
            Ok(info) if info.is_file() && !info.file_type().is_symlink() => fs::read(&target).ok(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            _ => None,
        };
        let Some(current_bytes) = current_bytes else { continue };
        // A Git symlink or submodule is not an ordinary text file, even if
        // 'git show HEAD:path' can return bytes for its object. Never confer
        // ownership without a mode-aware proof of that entry type.
        if !crate::code_mode::git_tree_entry_is_regular_or_missing(root, "HEAD", &path)
            .map_err(|error| format!("{error:?}"))?
        { continue; }
        let mut head = crate::host_git::command(root).map_err(|error| error.to_string())?;
        let base = match head.args(["show", &format!("HEAD:{path}")]).output() {
            Ok(result) if result.status.success() => Some(result.stdout),
            _ => None,
        };
        // A Git read failure for an existing path is not an absent baseline.
        // The ordinary-entry check above has already ruled out special modes.
        if base.is_none() {
            let mut inspect = crate::host_git::command(root).map_err(|error| error.to_string())?;
            let output = inspect.args(["ls-tree", "-z", "HEAD", "--", &path])
                .output().map_err(|error| error.to_string())?;
            if !output.status.success() || !output.stdout.is_empty() { continue; }
        }
        // A file created with no baseline is eligible only after its first
        // checkpoint actually creates it. Deleted files and Git special
        // entries require mode-aware proof, so stay on the review path.
        let baseline_existed = base.is_some();
        let baseline = base.unwrap_or_default();
        if baseline == current_bytes { continue; }
        operations.sort_by(|a, b| (&a.when, &a.operation_id).cmp(&(&b.when, &b.operation_id)));
        // Commits that predate today's HEAD are not replayable against it.
        // Require an exact HEAD anchor; never treat a dirty first preimage
        // as though the accepted worker created its existing unowned edits.
        let baseline_hash = sha256_bytes(&baseline);
        let anchor = operations.iter().position(|op|
            op.before.existed == baseline_existed
                && op.before.sha256 == baseline_hash
                && op.before.byte_length == baseline.len() as u64
        );
        let Some(anchor) = anchor else { continue };
        let checkpoints = &operations[anchor..];
        let first = &checkpoints[0].before;
        // Exact snapshots prove ownership without matching individual lines when
        // every write from HEAD to disk belongs to the accepted session family.
        let end = checkpoints.iter().try_fold(first, |previous, op| {
            (previous == &op.before && op.after.existed && allowed.contains(&op.session_id))
                .then_some(&op.after)
        });
        if end.is_some_and(|last| last.byte_length == current_bytes.len() as u64
            && last.sha256 == sha256_bytes(&current_bytes))
            && read_snapshot(paths, first).is_ok_and(|bytes| std::str::from_utf8(&bytes).is_ok())
            && checkpoints.iter().all(|op| read_snapshot(paths, &op.after)
                .is_ok_and(|bytes| std::str::from_utf8(&bytes).is_ok()))
        {
            verified.review_required.remove(&path);
            verified.automatic.insert(path);
            continue;
        }

        let Some(lines) = git_attribution_lines(&baseline) else { continue };
        let mut state = lines.iter().enumerate().map(|(i, text)| GitAttributionLine {
            text: text.clone(), baseline_index: Some(i), author: None, tainted: false,
        }).collect::<Vec<_>>();
        let mut deleted = vec![None; lines.len()];
        let mut cursor = baseline;
        let mut failed = false;
        for op in checkpoints {
            let Ok(before) = read_snapshot(paths, &op.before) else { failed = true; break };
            let Ok(after) = read_snapshot(paths, &op.after) else { failed = true; break };
            if cursor != before
                && apply_git_attribution_transition(&mut state, &mut deleted, &before, None, allowed).is_none()
            { failed = true; break; }
            if apply_git_attribution_transition(&mut state, &mut deleted, &after, Some(&op.session_id), allowed).is_none()
            { failed = true; break; }
            cursor = after;
        }
        if failed { continue; }
        if cursor != current_bytes
            && apply_git_attribution_transition(&mut state, &mut deleted, &current_bytes, None, allowed).is_none()
        { continue; }
        let surviving = state.iter().filter_map(|line| line.baseline_index).collect::<BTreeSet<_>>();
        let owned_additions = state.iter().filter(|line| line.baseline_index.is_none())
            .all(|line| !line.tainted && line.author.as_ref().is_some_and(|id| allowed.contains(id)));
        let owned_deletions = deleted.iter().enumerate()
            .filter(|(i, _)| !surviving.contains(i))
            .all(|(_, owner)| owner.as_ref().is_some_and(|id| allowed.contains(id)));
        if owned_additions && owned_deletions {
            verified.review_required.remove(&path);
            verified.automatic.insert(path);
        }
    }
    Ok(verified)
}

fn make_diff(
    path: &str,
    before: &[u8],
    after: &[u8],
    before_existed: bool,
    after_existed: bool,
) -> (String, bool) {
    let old_name = if before_existed {
        format!("a/{path}")
    } else {
        "/dev/null".to_string()
    };
    let new_name = if after_existed {
        format!("b/{path}")
    } else {
        "/dev/null".to_string()
    };
    let old = String::from_utf8_lossy(before);
    let new = String::from_utf8_lossy(after);
    let old_lines = old.lines().collect::<Vec<_>>();
    let new_lines = new.lines().collect::<Vec<_>>();
    let body = crate::tool_semantics::unified_line_diff(&old_lines, &new_lines);
    if body.is_empty() {
        return (String::new(), false);
    }
    let mut output = format!("--- {old_name}\n+++ {new_name}\n");
    for line in body.split_inclusive('\n') {
        if output.len().saturating_add(line.len()) > MAX_TURN_EDIT_DIFF_BODY_BYTES {
            return (output, true);
        }
        output.push_str(line);
    }
    (output, false)
}

fn summary_target_without_current_authority(
    record: &TurnEditEvidence,
    key: &str,
    summary: &PathSummary,
) -> Result<PathBuf, String> {
    let root = PathBuf::from(
        summary
            .root
            .as_deref()
            .unwrap_or(&record.workspace.effective_root),
    );
    validate_path(&root, summary_relative_path(key, summary))
}

/// Resolve one recorded target and prove that the exact root captured for it
/// is still authorized. Primary workspace authority comes from the already
/// checked assignment; secondary authority must still contain the exact
/// canonical root that was captured when the file was written.
fn summary_target_for_undo(
    record: &TurnEditEvidence,
    key: &str,
    summary: &PathSummary,
    additional_writable_roots: &[String],
) -> Result<PathBuf, String> {
    let primary_root = PathBuf::from(&record.workspace.effective_root);
    let root = PathBuf::from(
        summary
            .root
            .as_deref()
            .unwrap_or(&record.workspace.effective_root),
    );
    let target = validate_path(&root, summary_relative_path(key, summary))?;
    let root_identity = normalized_root_identity(&root);
    let primary_identity = normalized_root_identity(&primary_root);
    let target_identity = crate::path_safety::resolve_with_execution_path(&target).comparison_identity;
    if root_identity == primary_identity {
        if !crate::path_safety::is_within(&target_identity, &primary_identity) {
            return Err("turn-edit evidence primary target escaped its workspace".to_string());
        }
    } else if !additional_writable_roots.iter().any(|candidate| {
        crate::path_safety::normalize(candidate) == root_identity
    }) {
        return Err("turn-edit evidence secondary writable root is no longer authorized".to_string());
    } else if !crate::path_safety::is_within(&target_identity, &root_identity) {
        return Err("turn-edit evidence secondary target escaped its authorized root".to_string());
    }
    Ok(target)
}

fn read_page_bytes(
    paths: &CodeDwellerPaths,
    record: &TurnEditEvidence,
    path: &str,
) -> Result<(String, u64, bool), String> {
    let summary = record
        .paths
        .get(path)
        .or_else(|| {
            record
                .paths
                .values()
                .find(|summary| summary.display_path.as_deref() == Some(path))
        })
        .ok_or_else(|| format!("path is not part of this evidence: {path}"))?;
    let before = read_snapshot(paths, &summary.first_before)?;
    let after = read_snapshot(paths, &summary.last_after)?;
    let (diff, truncated) = make_diff(
        path,
        &before,
        &after,
        summary.first_before.existed,
        summary.last_after.existed,
    );
    let total_bytes = if truncated {
        before.len() as u64 + after.len() as u64 + 64
    } else {
        diff.len() as u64
    };
    Ok((diff, total_bytes, truncated))
}

pub(crate) fn read_turn_edit_diff_page(
    paths: &CodeDwellerPaths,
    session_id: &str,
    evidence_id: &str,
    path: &str,
    cursor: Option<&str>,
    max_bytes: Option<usize>,
) -> CommandResult<TurnEditDiffPage> {
    let record = record_for_session(paths, session_id, evidence_id)
        .map_err(|error| CommandError::ToolFailed(error))?
        .ok_or_else(|| CommandError::ToolFailed("turn edit evidence not found".to_string()))?;
    let requested = max_bytes
        .unwrap_or(MAX_TURN_EDIT_DIFF_PAGE_BYTES)
        .clamp(1, MAX_TURN_EDIT_DIFF_PAGE_BYTES);
    let (diff, total_bytes, truncated) =
        read_page_bytes(paths, &record, path).map_err(|error| CommandError::ToolFailed(error))?;
    let offset = cursor
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(0)
        .min(diff.len());
    // Leave room for the fixed response envelope so the serialized Tauri
    // response, not merely the diff field, is bounded by 64 KiB.
    let body_budget = requested.saturating_sub(1024).max(1);
    let end = offset.saturating_add(body_budget).min(diff.len());
    let slice = &diff.as_bytes()[offset..end];
    let slice = String::from_utf8_lossy(slice).to_string();
    let mut page = TurnEditDiffPage {
        evidence_id: evidence_id.chars().take(256).collect(),
        path: path.chars().take(1024).collect(),
        diff: slice,
        returned_bytes: end.saturating_sub(offset) as u64,
        total_bytes,
        complete: !truncated && end >= diff.len(),
        next_cursor: (!truncated && end < diff.len()).then(|| end.to_string()),
        coverage: record.coverage,
        truncated,
    };
    // JSON escaping can expand a diff body (and a long path) beyond the byte
    // budget. Measure the actual wire representation and trim until the hard
    // response cap is true, rather than trusting a character estimate.
    loop {
        let encoded_len = serde_json::to_vec(&page)
            .map_err(|error| CommandError::SerializationFailed(error.to_string()))?
            .len();
        if encoded_len <= MAX_TURN_EDIT_DIFF_PAGE_BYTES {
            return Ok(page);
        }
        if page.diff.is_empty() {
            return Err(CommandError::ToolFailed(
                "turn edit diff page metadata exceeds the 64 KiB response cap".to_string(),
            ));
        }
        let reduce = encoded_len
            .saturating_sub(MAX_TURN_EDIT_DIFF_PAGE_BYTES)
            .saturating_add(256)
            .min(page.diff.len());
        let mut new_len = page.diff.len() - reduce;
        while new_len > 0 && !page.diff.is_char_boundary(new_len) {
            new_len -= 1;
        }
        page.diff.truncate(new_len);
        let returned = page.diff.len() as u64;
        page.returned_bytes = returned;
        page.complete = !truncated && offset as u64 + returned >= total_bytes;
        page.next_cursor = (!truncated && !page.complete)
            .then(|| (offset + page.diff.len()).to_string());
    }
}

fn evidence_workspace_root(
    paths: &CodeDwellerPaths,
    session_id: &str,
    evidence_id: &str,
) -> Result<Option<(TurnEditEvidence, PathBuf)>, String> {
    Ok(
        record_for_session(paths, session_id, evidence_id)?.map(|record| {
            let root = PathBuf::from(&record.workspace.effective_root);
            (record, root)
        }),
    )
}

#[tauri::command]
pub fn undo_assistant_turn(
    app: tauri::AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    state: State<'_, crate::code_mode::CodeModeState>,
    session_id: String,
    evidence_id: String,
) -> CommandResult<TurnUndoResult> {
    let session_id = crate::session_identity::require_session_id(Some(&session_id))?;
    let (record, root) = match evidence_workspace_root(paths.inner(), &session_id, &evidence_id)
        .map_err(CommandError::ToolFailed)?
    {
        Some(value) => value,
        None => return Ok(empty_undo_result(evidence_id, TurnUndoStatus::NotFound)),
    };
    if crate::code_mode::is_incognito_session_id(&session_id) {
        return Ok(empty_undo_result(evidence_id, TurnUndoStatus::Unsupported));
    }
    let _lease =
        crate::code_mode::code_mode_mutation_lease(paths.inner(), Some(&session_id), &root)?;
    let mut epoch =
        crate::code_mode::begin_code_mode_source_mutation(paths.inner(), Some(&session_id), &root)?;
    let result = match undo_evidence(paths.inner(), &session_id, &evidence_id) {
        Ok(result) => result,
        Err(error) => {
            let _ = epoch.close();
            return Err(error);
        }
    };
    epoch.close()?;
    if result.status == TurnUndoStatus::Undone {
        let turn_paths = committed_paths_for_evidence(paths.inner(), &session_id, &evidence_id)
            .map_err(CommandError::ToolFailed)?;
        crate::code_mode::reconcile_applied_diff_ledger_after_turn_undo(
            paths.inner(),
            &state,
            &root,
            &session_id,
            &evidence_id,
            &turn_paths,
        )?;
    }
    if result.status == TurnUndoStatus::Undone {
        for path in &result.restored_paths {
            crate::code_mode::emit_code_mode_event_with_provenance(
                &app,
                paths.inner(),
                "codeModeDiffUndone",
                serde_json::json!({
                    "path": path,
                    "evidenceId": evidence_id,
                    "coverage": "tracked",
                    "turnId": record.assistant_message_id.clone(),
                    "hostMessageId": record.assistant_message_id.clone(),
                }),
                Some(&session_id),
                record.provenance.request_id.as_deref(),
                Some(&record.assistant_message_id),
                Some(&evidence_id),
            )?;
        }
    }
    Ok(result)
}

#[tauri::command]
pub fn turn_edit_diff_page(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
    evidence_id: String,
    path: String,
    cursor: Option<String>,
    max_bytes: Option<u64>,
) -> CommandResult<TurnEditDiffPage> {
    read_turn_edit_diff_page(
        paths.inner(),
        &session_id,
        &evidence_id,
        &path,
        cursor.as_deref(),
        max_bytes.map(|value| value as usize),
    )
}

fn empty_undo_result(evidence_id: String, status: TurnUndoStatus) -> TurnUndoResult {
    TurnUndoResult {
        evidence_id,
        status,
        restored_paths: Vec::new(),
        unrestored_paths: Vec::new(),
        conflicts: Vec::new(),
        recovery_id: None,
        detail: None,
    }
}

fn undo_staging_root(paths: &CodeDwellerPaths, recovery_id: &str) -> PathBuf {
    evidence_root(paths).join("undo-staging").join(recovery_id)
}

fn stage_bytes_for_target(
    paths: &CodeDwellerPaths,
    recovery_id: &str,
    path: &Path,
    bytes: &[u8],
) -> Result<PathBuf, String> {
    let staging_root = undo_staging_root(paths, recovery_id);
    fs::create_dir_all(&staging_root)
        .map_err(|error| format!("create private undo staging directory: {error}"))?;
    let staged = staging_root.join(format!(
        "{}-{}.staged",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("file"),
        Uuid::new_v4()
    ));
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&staged)
        .map_err(|error| format!("stage undo replacement: {error}"))?;
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(|error| format!("write undo replacement: {error}"))?;
    Ok(staged)
}

fn current_matches_path(path: &Path, expected: &SnapshotRef) -> Result<bool, String> {
    snapshot_matches(path, expected)
}

fn read_journal(path: &Path) -> Result<UndoJournal, String> {
    let journal = read_json::<UndoJournal>(path)?;
    if journal.schema_version != TURN_EDIT_UNDO_SCHEMA_VERSION {
        return Err(format!(
            "unsupported undo journal schema {}",
            journal.schema_version
        ));
    }
    Ok(journal)
}

fn write_journal(path: &Path, journal: &UndoJournal) -> Result<(), String> {
    let mut journal = journal.clone();
    journal.updated_at = now_stamp();
    write_json(path, &journal)
}

fn rollback_journal(
    paths: &CodeDwellerPaths,
    journal_path: &Path,
    journal: &mut UndoJournal,
    cause: &str,
) -> PromotionFailure {
    journal.state = "rollingBack".to_string();
    journal.updated_at = now_stamp();
    let _ = write_journal(journal_path, journal);
    let mut restored = Vec::new();
    let mut unrestored = Vec::new();
    for entry in journal.entries.iter_mut().rev() {
        let target = entry.target_path.clone();
        let current = current_snapshot(&target).unwrap_or((false, sha256_bytes(&[]), 0));
        let desired_matches = current.0 == entry.desired.existed
            && (!entry.desired.existed
                || (current.1 == entry.desired.sha256 && current.2 == entry.desired.byte_length));
        let preimage_matches = current.0 == entry.preimage.existed
            && (!entry.preimage.existed
                || (current.1 == entry.preimage.sha256 && current.2 == entry.preimage.byte_length));
        if preimage_matches {
            entry.state = UndoEntryStatus::Untouched;
            continue;
        }
        if !desired_matches {
            entry.state = UndoEntryStatus::Unrestored;
            unrestored.push(target.to_string_lossy().to_string());
            continue;
        }
        let result = if should_force_partial_rollback() {
            Err("injected rollback failure".to_string())
        } else if entry.preimage.existed {
            read_snapshot(paths, &entry.preimage).and_then(|bytes| {
                let rollback_stage = stage_bytes_for_target(paths, &journal.recovery_id, &target, &bytes)?;
                crate::tool_loop::replace_staged(&rollback_stage, &target)
                    .map_err(|error| error.to_string())
            })
        } else if target.exists() {
            fs::remove_file(&target).map_err(|error| error.to_string())
        } else {
            Ok(())
        };
        match result {
            Ok(()) => {
                entry.state = UndoEntryStatus::Restored;
                restored.push(target.to_string_lossy().to_string());
            }
            Err(error) => {
                entry.state = UndoEntryStatus::Unrestored;
                entry.error = Some(error);
                unrestored.push(target.to_string_lossy().to_string());
            }
        }
    }
    for entry in &journal.entries {
        if let Some(staged) = entry.staged_path.as_deref() {
            let _ = fs::remove_file(staged);
        }
    }
    if unrestored.is_empty() {
        let _ = fs::remove_dir_all(undo_staging_root(paths, &journal.recovery_id));
    }
    journal.restored_paths = restored;
    journal.unrestored_paths = unrestored.clone();
    journal.detail = Some(cause.to_string());
    if unrestored.is_empty() {
        journal.state = "rolledBack".to_string();
        let _ = write_journal(journal_path, journal);
        PromotionFailure::Conflict(Vec::new())
    } else {
        journal.state = "partialUndo".to_string();
        let _ = write_journal(journal_path, journal);
        PromotionFailure::Partial {
            recovery_id: journal.recovery_id.clone(),
            restored_paths: journal.restored_paths.clone(),
            unrestored_paths: journal.unrestored_paths.clone(),
            detail: cause.to_string(),
        }
    }
}

fn undo_journal_for_record(
    paths: &CodeDwellerPaths,
    record: &TurnEditEvidence,
    additional_writable_roots: &[String],
) -> Result<UndoJournal, String> {
    ensure_store(paths)?;
    let recovery_id = Uuid::new_v4().to_string();
    let mut entries = Vec::with_capacity(record.paths.len());
    for (key, summary) in &record.paths {
        let target = summary_target_for_undo(record, key, summary, additional_writable_roots)?;
        let preimage = summary.last_after.clone();
        let desired = summary.first_before.clone();
        let staged = if desired.existed {
            let bytes = read_snapshot(paths, &desired)?;
            Some(stage_bytes_for_target(paths, &recovery_id, &target, &bytes)?)
        } else {
            Some(stage_bytes_for_target(paths, &recovery_id, &target, b"delete")?)
        };
        entries.push(UndoEntryState {
            target_path: target.clone(),
            state: UndoEntryStatus::Prepared,
            preimage,
            desired,
            staged_path: staged.map(|path| path.to_string_lossy().to_string()),
            error: None,
        });
    }
    let journal = UndoJournal {
        schema_version: TURN_EDIT_UNDO_SCHEMA_VERSION,
        recovery_id: recovery_id.clone(),
        evidence_id: record.evidence_id.clone(),
        session_id: record.session_id.clone(),
        assistant_message_id: record.assistant_message_id.clone(),
        state: "prepared".to_string(),
        created_at: now_stamp(),
        updated_at: now_stamp(),
        entries,
        restored_paths: Vec::new(),
        unrestored_paths: Vec::new(),
        detail: None,
    };
    write_journal(&journal_path(paths, &recovery_id), &journal)?;
    Ok(journal)
}

fn promote_undo(
    paths: &CodeDwellerPaths,
    record: &TurnEditEvidence,
    journal: &mut UndoJournal,
    additional_writable_roots: &[String],
) -> Result<(), PromotionFailure> {
    let journal_path = journal_path(paths, &journal.recovery_id);
    journal.state = "committing".to_string();
    journal.updated_at = now_stamp();
    if let Err(error) = write_journal(&journal_path, journal) {
        return Err(PromotionFailure::Partial {
            recovery_id: journal.recovery_id.clone(),
            restored_paths: Vec::new(),
            unrestored_paths: record
                .paths
                .iter()
                .map(|(key, summary)| summary_display_path(key, summary).to_string())
                .collect(),
            detail: error,
        });
    }
    for (index, (key, summary)) in record.paths.iter().enumerate() {
        let display_path = summary_display_path(key, summary);
        let target = match summary_target_for_undo(record, key, summary, additional_writable_roots) {
            Ok(target) => target,
            Err(error) => return Err(rollback_journal(paths, &journal_path, journal, &error)),
        };
        let (desired, staged) = {
            let entry = &mut journal.entries[index];
            if !current_matches_path(&target, &entry.preimage).unwrap_or(false) {
                let conflict =
                    conflict_for(display_path, &target, &entry.preimage).unwrap_or(TurnUndoConflict {
                        path: display_path.to_string(),
                        expected_sha256: entry.preimage.sha256.clone(),
                        actual_sha256: String::new(),
                        expected_existed: entry.preimage.existed,
                        actual_existed: target.exists(),
                        reason: "target changed during undo promotion".to_string(),
                    });
                let rollback = rollback_journal(
                    paths,
                    &journal_path,
                    journal,
                    "target changed during undo promotion",
                );
                return match rollback {
                    PromotionFailure::Partial {
                        recovery_id,
                        restored_paths,
                        unrestored_paths,
                        detail,
                    } => Err(PromotionFailure::Partial {
                        recovery_id,
                        restored_paths,
                        unrestored_paths,
                        detail,
                    }),
                    PromotionFailure::Conflict(_) => {
                        Err(PromotionFailure::Conflict(vec![conflict]))
                    }
                };
            }
            entry.state = UndoEntryStatus::ReplacementStarted;
            (entry.desired.clone(), entry.staged_path.clone())
        };
        journal.updated_at = now_stamp();
        if let Err(error) = write_journal(&journal_path, journal) {
            return Err(rollback_journal(paths, &journal_path, journal, &error));
        }
        #[cfg(test)]
        if should_force_undo_failure(index) {
            return Err(rollback_journal(
                paths,
                &journal_path,
                journal,
                "injected second-file promotion failure",
            ));
        }
        let result = if desired.existed {
            let staged = staged
                .as_deref()
                .ok_or_else(|| "undo replacement has no staged bytes".to_string());
            match staged {
                Ok(staged) => crate::tool_loop::replace_staged(Path::new(staged), &target)
                    .map_err(|error| error.to_string()),
                Err(error) => Err(error),
            }
        } else if target.exists() {
            fs::remove_file(&target).map_err(|error| error.to_string())
        } else {
            Ok(())
        };
        if let Err(error) = result {
            return Err(rollback_journal(paths, &journal_path, journal, &error));
        }
        if !current_matches_path(&target, &desired).unwrap_or(false) {
            return Err(rollback_journal(
                paths,
                &journal_path,
                journal,
                "undo replacement identity verification failed",
            ));
        }
        journal.entries[index].state = UndoEntryStatus::Committed;
        journal.updated_at = now_stamp();
        if let Err(error) = write_journal(&journal_path, journal) {
            return Err(rollback_journal(paths, &journal_path, journal, &error));
        }
    }
    for entry in &journal.entries {
        if let Some(staged) = entry.staged_path.as_deref() {
            let _ = fs::remove_file(staged);
        }
    }
    let _ = fs::remove_dir_all(undo_staging_root(paths, &journal.recovery_id));
    journal.state = "completed".to_string();
    journal.updated_at = now_stamp();
    if let Err(error) = write_journal(&journal_path, journal) {
        return Err(rollback_journal(paths, &journal_path, journal, &error));
    }
    Ok(())
}

fn validate_record_for_undo(
    record: &TurnEditEvidence,
    additional_writable_roots: &[String],
) -> Result<Vec<TurnUndoConflict>, String> {
    let mut conflicts = Vec::new();
    for (key, summary) in &record.paths {
        let target = summary_target_for_undo(record, key, summary, additional_writable_roots)?;
        if !current_matches_path(&target, &summary.last_after)? {
            conflicts.push(conflict_for(
                summary_display_path(key, summary),
                &target,
                &summary.last_after,
            )?);
        }
    }
    Ok(conflicts)
}

fn update_record_undo_state(
    paths: &CodeDwellerPaths,
    record: &TurnEditEvidence,
    result: &TurnUndoResult,
) -> Result<(), String> {
    let _guard = store_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut current = read_record(paths, &record.evidence_id)?;
    match result.status {
        TurnUndoStatus::Undone | TurnUndoStatus::AlreadyUndone => {
            current.undone_at = Some(now_stamp());
            current.partial_undo = None;
        }
        TurnUndoStatus::PartialUndo => {
            current.partial_undo = Some(PartialUndoState {
                recovery_id: result.recovery_id.clone().unwrap_or_default(),
                restored_paths: result.restored_paths.clone(),
                unrestored_paths: result.unrestored_paths.clone(),
                detail: result.detail.clone().unwrap_or_default(),
            });
        }
        _ => {}
    }
    current.updated_at = now_stamp();
    write_record(paths, &current)
}

/// Exact turn undo, including the required all-path preflight.
pub(crate) fn undo_evidence(
    paths: &CodeDwellerPaths,
    session_id: &str,
    evidence_id: &str,
) -> CommandResult<TurnUndoResult> {
    let record = match record_for_session(paths, session_id, evidence_id)
        .map_err(CommandError::ToolFailed)?
    {
        Some(record) => record,
        None => {
            return Ok(empty_undo_result(
                evidence_id.to_string(),
                TurnUndoStatus::NotFound,
            ))
        }
    };
    if record.paths.is_empty()
        || !record
            .operations
            .iter()
            .any(|operation| operation.state == OperationState::Committed)
    {
        let mut result = empty_undo_result(evidence_id.to_string(), TurnUndoStatus::Unsupported);
        result.detail = Some("turn evidence has no committed path snapshots".to_string());
        return Ok(result);
    }
    if record.coverage != TurnEditCoverage::Tracked {
        let mut result = empty_undo_result(evidence_id.to_string(), TurnUndoStatus::Unsupported);
        result.detail = Some(
            record
                .unsupported_reason
                .unwrap_or_else(|| record.coverage.as_str().to_string()),
        );
        return Ok(result);
    }
    if let Some(partial) = record.partial_undo.as_ref() {
        return Ok(TurnUndoResult {
            evidence_id: evidence_id.to_string(),
            status: TurnUndoStatus::PartialUndo,
            restored_paths: partial.restored_paths.clone(),
            unrestored_paths: partial.unrestored_paths.clone(),
            recovery_id: Some(partial.recovery_id.clone()),
            detail: Some(partial.detail.clone()),
            conflicts: Vec::new(),
        });
    }
    if record.undone_at.is_some() {
        return Ok(empty_undo_result(
            evidence_id.to_string(),
            TurnUndoStatus::AlreadyUndone,
        ));
    }
    let root = PathBuf::from(&record.workspace.effective_root);
    match crate::workspace_assignment::resolve_effective_workspace(
        paths,
        session_id,
        Some(&root.to_string_lossy()),
    ) {
        Ok(crate::workspace_assignment::EffectiveWorkspace::Assigned(current))
            if current.effective_workspace.workspace_id == record.workspace.workspace_id
                && current.effective_workspace.incarnation == record.workspace.incarnation
                && crate::path_safety::normalize(&current.effective_root)
                    == normalized_root_identity(&root) => {}
        Ok(crate::workspace_assignment::EffectiveWorkspace::Unassigned(
            crate::workspace_assignment::UnassignedReason::NoSessionRecord,
        )) if workspace_test_bypass(&record) => {
            // Focused maintenance/tests may use a durable evidence record without
            // a session file. A real session with any other untrusted state is
            // refused below.
        }
        _ => {
            return Ok(empty_undo_result(
                evidence_id.to_string(),
                TurnUndoStatus::Unsupported,
            ));
        }
    }
    // Secondary roots are a live capability, not part of the workspace
    // assignment identity. Resolve them again at Undo time so revocation or a
    // changed delegation boundary cannot reuse yesterday's write authority.
    let additional_writable_roots =
        crate::workspace_assignment::effective_additional_writable_scopes_for_session(
            paths,
            session_id,
        );
    let conflicts = match validate_record_for_undo(&record, &additional_writable_roots) {
        Ok(conflicts) => conflicts,
        Err(error) => {
            let mut result = empty_undo_result(evidence_id.to_string(), TurnUndoStatus::Unsupported);
            result.detail = Some(format!("evidence preflight unavailable: {error}"));
            return Ok(result);
        }
    };
    if !conflicts.is_empty() {
        let mut result = empty_undo_result(evidence_id.to_string(), TurnUndoStatus::Conflict);
        result.conflicts = conflicts;
        result.detail = Some("one or more paths diverged; no files were written".to_string());
        return Ok(result);
    }
    // Validate every immutable snapshot before creating a journal.  A corrupt
    // blob therefore disables Undo before any staging or target write.
    for summary in record.paths.values() {
        if let Err(error) = read_snapshot(paths, &summary.first_before)
            .and_then(|_| read_snapshot(paths, &summary.last_after))
        {
            let mut result = empty_undo_result(evidence_id.to_string(), TurnUndoStatus::Unsupported);
            result.detail = Some(format!("evidence snapshot unavailable: {error}"));
            return Ok(result);
        }
    }
    let mut journal = match undo_journal_for_record(paths, &record, &additional_writable_roots) {
        Ok(journal) => journal,
        Err(error) => {
            let mut result = empty_undo_result(evidence_id.to_string(), TurnUndoStatus::Unsupported);
            result.detail = Some(format!("undo journal could not be prepared: {error}"));
            return Ok(result);
        }
    };
    match promote_undo(paths, &record, &mut journal, &additional_writable_roots) {
        Ok(()) => {
            let result = TurnUndoResult {
                evidence_id: evidence_id.to_string(),
                status: TurnUndoStatus::Undone,
                restored_paths: record
                    .paths
                    .iter()
                    .map(|(key, summary)| summary_display_path(key, summary).to_string())
                    .collect(),
                unrestored_paths: Vec::new(),
                conflicts: Vec::new(),
                recovery_id: Some(journal.recovery_id.clone()),
                detail: None,
            };
            update_record_undo_state(paths, &record, &result).map_err(CommandError::ToolFailed)?;
            Ok(result)
        }
        Err(PromotionFailure::Conflict(conflicts)) => {
            let mut result = empty_undo_result(evidence_id.to_string(), TurnUndoStatus::Conflict);
            result.recovery_id = Some(journal.recovery_id.clone());
            if conflicts.is_empty() {
                result.detail = Some("undo promotion rolled back before a durable commit".to_string());
            } else {
                result.conflicts = conflicts;
            }
            Ok(result)
        }
        Err(PromotionFailure::Partial {
            recovery_id,
            restored_paths,
            unrestored_paths,
            detail,
        }) => {
            let result = TurnUndoResult {
                evidence_id: evidence_id.to_string(),
                status: TurnUndoStatus::PartialUndo,
                restored_paths,
                unrestored_paths,
                conflicts: Vec::new(),
                recovery_id: Some(recovery_id),
                detail: Some(detail),
            };
            update_record_undo_state(paths, &record, &result).map_err(CommandError::ToolFailed)?;
            Ok(result)
        }
    }
}

fn all_marker_paths(paths: &CodeDwellerPaths) -> Result<Vec<PathBuf>, String> {
    let directory = markers_root(paths);
    if !directory.is_dir() {
        return Ok(Vec::new());
    }
    let mut paths = fs::read_dir(&directory)
        .map_err(|error| format!("read evidence markers: {error}"))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .collect::<Vec<_>>();
    paths.sort();
    Ok(paths)
}

fn all_journal_paths(paths: &CodeDwellerPaths) -> Result<Vec<PathBuf>, String> {
    let directory = journals_root(paths);
    if !directory.is_dir() {
        return Ok(Vec::new());
    }
    let mut paths = fs::read_dir(&directory)
        .map_err(|error| format!("read undo journals: {error}"))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .collect::<Vec<_>>();
    paths.sort();
    Ok(paths)
}

/// Startup reconciliation.  It runs before snapshot cleanup and is allowed to
/// quarantine an uncertain transaction, but never deletes the only recovery
/// artifacts needed to explain it.
pub(crate) fn reconcile_startup(paths: &CodeDwellerPaths) -> Result<(), String> {
    let _guard = store_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    ensure_store(paths)?;
    let mut failures = Vec::new();
    for record_file in all_record_paths(paths)? {
        let mut record = match read_json::<TurnEditEvidence>(&record_file) {
            Ok(value) => value,
            Err(error) => {
                failures.push(error);
                continue;
            }
        };
        let root = PathBuf::from(&record.workspace.effective_root);
        let mut changed = false;
        for operation in &mut record.operations {
            if operation.state != OperationState::Prepared {
                continue;
            }
            let operation_root = operation
                .root
                .as_deref()
                .map(PathBuf::from)
                .unwrap_or_else(|| root.clone());
            let operation_relative = operation
                .relative_path
                .as_deref()
                .unwrap_or(&operation.path);
            let Ok(target) = validate_path(&operation_root, operation_relative) else {
                operation.state = OperationState::Uncertain;
                record.coverage = TurnEditCoverage::UntrackedMutation;
                changed = true;
                continue;
            };
            let actual = current_snapshot(&target).unwrap_or((false, sha256_bytes(&[]), 0));
            let after = &operation.after;
            let before = &operation.before;
            if actual.0 == after.existed
                && (after.existed == false
                    || (actual.1 == after.sha256 && actual.2 == after.byte_length))
            {
                operation.state = OperationState::Committed;
                operation.committed_at = Some(now_stamp());
                changed = true;
            } else if actual.0 == before.existed
                && (before.existed == false
                    || (actual.1 == before.sha256 && actual.2 == before.byte_length))
            {
                operation.state = OperationState::Aborted;
                operation.aborted_at = Some(now_stamp());
                changed = true;
            } else {
                operation.state = OperationState::Uncertain;
                record.coverage = TurnEditCoverage::UntrackedMutation;
                record.unsupported_reason =
                    Some("startup found an uncertain prepared mutation".to_string());
                changed = true;
            }
        }
        if changed {
            if let Err(error) = rebuild_path_summaries(paths, &mut record) {
                failures.push(error);
                continue;
            }
            record.updated_at = now_stamp();
            if let Err(error) = write_record(paths, &record) {
                failures.push(error);
            }
        }
    }
    for journal_file in all_journal_paths(paths)? {
        let mut journal = match read_journal(&journal_file) {
            Ok(value) => value,
            Err(error) => {
                failures.push(error);
                continue;
            }
        };
        if journal.state == "completed" {
            if let Ok(mut record) = read_record(paths, &journal.evidence_id) {
                record.undone_at = Some(now_stamp());
                record.partial_undo = None;
                record.updated_at = now_stamp();
                let _ = write_record(paths, &record);
            }
            continue;
        }
        if matches!(journal.state.as_str(), "rolledBack" | "quarantined") {
            // Quarantined journals failed ownership validation. A partialUndo
            // still has its recorded before-images and MUST be reconciled.
            continue;
        }
        // A journal with staged paths but no promotion is safe to roll back. If
        // ownership is ambiguous, the rollback routine records the exact paths
        // and leaves the journal in place for a later repair pass.
        let Some(record) = record_for_session(paths, &journal.session_id, &journal.evidence_id)
            .ok()
            .flatten()
        else {
            failures.push(format!(
                "undo journal {} has no durable evidence",
                journal.recovery_id
            ));
            continue;
        };
        let journal_targets_valid = journal.entries.len() == record.paths.len()
            && record
                .paths
                .iter()
                .zip(journal.entries.iter())
                .all(|((key, summary), entry)| {
                    summary_target_without_current_authority(&record, key, summary)
                        .map(|target| {
                            crate::path_safety::normalize(&target.to_string_lossy())
                                == crate::path_safety::normalize(
                                    &entry.target_path.to_string_lossy(),
                                )
                        })
                        .unwrap_or(false)
                });
        if !journal_targets_valid {
            journal.state = "quarantined".to_string();
            journal.detail = Some("undo journal target escaped the evidence workspace".to_string());
            let _ = write_journal(&journal_file, &journal);
            failures.push(format!(
                "undo journal {} targets a path outside its evidence workspace",
                journal.recovery_id
            ));
            continue;
        }
        let outcome = rollback_journal(
            paths,
            &journal_file,
            &mut journal,
            "application interrupted during undo",
        );
        match outcome {
            PromotionFailure::Partial {
                unrestored_paths, ..
            } => {
                if let Ok(mut record) = read_record(paths, &journal.evidence_id) {
                    record.partial_undo = Some(PartialUndoState {
                        recovery_id: journal.recovery_id.clone(),
                        restored_paths: journal.restored_paths.clone(),
                        unrestored_paths,
                        detail: "startup reconciliation found ambiguous undo ownership".to_string(),
                    });
                    let _ = write_record(paths, &record);
                }
            }
            PromotionFailure::Conflict(_) => {
                if let Ok(mut record) = read_record(paths, &journal.evidence_id) {
                    record.partial_undo = None;
                    record.updated_at = now_stamp();
                    let _ = write_record(paths, &record);
                }
            }
        }
    }
    if failures.is_empty() {
        remove_unreferenced_blobs(paths)?;
        Ok(())
    } else {
        Err(failures.join("; "))
    }
}

fn remove_unreferenced_blobs(paths: &CodeDwellerPaths) -> Result<(), String> {
    let mut referenced = BTreeSet::new();
    for path in all_record_paths(paths)? {
        let record = read_json::<TurnEditEvidence>(&path)?;
        for operation in record.operations {
            for snapshot in [operation.before, operation.after] {
                if let Some(artifact) = snapshot.artifact_path {
                    referenced.insert(artifact.replace('\\', "/"));
                }
            }
        }
    }
    let directory = blobs_root(paths);
    if !directory.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(&directory)
        .map_err(|error| format!("read evidence blobs: {error}"))?
        .flatten()
    {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().replace('\\', "/");
        if !referenced.contains(&format!("blobs/{name}")) {
            let _ = fs::remove_file(path);
        }
    }
    Ok(())
}

/// Permanent session deletion is the only lifecycle boundary that removes
/// evidence.  Soft trash intentionally leaves it intact.
pub(crate) fn remove_session_evidence(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> Result<(), String> {
    let _guard = store_lock()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut quarantined = false;
    for path in all_record_paths(paths)? {
        match read_json::<TurnEditEvidence>(&path) {
            Ok(record) if record.session_id == session_id => {
                let _ = fs::remove_file(path);
            }
            Ok(_) => {}
            Err(_) => {
                let quarantine = path.with_extension(format!("quarantine-{}", Uuid::new_v4()));
                if fs::rename(&path, &quarantine).is_ok() {
                    quarantined = true;
                }
            }
        }
    }
    for path in all_marker_paths(paths)? {
        let Ok(marker) = read_json::<CoverageMarker>(&path) else {
            continue;
        };
        if marker.session_id.as_deref() == Some(session_id) {
            let _ = fs::remove_file(path);
        }
    }
    for path in all_journal_paths(paths)? {
        let Ok(journal) = read_json::<UndoJournal>(&path) else {
            continue;
        };
        if journal.session_id == session_id {
            let _ = fs::remove_file(path);
        }
    }
    if quarantined {
        // A corrupt record may still reference blobs; do not run destructive
        // GC until an operator/reconciliation pass has inspected the quarantine.
        return Ok(());
    }
    remove_unreferenced_blobs(paths)
}

// Failure injections are local to the current test thread. A process-global
// setting made unrelated parallel undo tests fail as PartialUndo.
#[cfg(test)]
thread_local! {
    static FORCE_UNDO_FAILURE_INDEX: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    static FORCE_PARTIAL_ROLLBACK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) fn set_force_undo_failure_index(index: Option<usize>) {
    FORCE_UNDO_FAILURE_INDEX.with(|failure| failure.set(index));
}

#[cfg(not(test))]
fn should_force_partial_rollback() -> bool {
    false
}

#[cfg(test)]
fn should_force_partial_rollback() -> bool {
    FORCE_PARTIAL_ROLLBACK.with(std::cell::Cell::get)
}

#[cfg(test)]
pub(crate) fn set_force_partial_rollback(value: bool) {
    FORCE_PARTIAL_ROLLBACK.with(|failure| failure.set(value));
}

#[cfg(test)]
fn should_force_undo_failure(index: usize) -> bool {
    FORCE_UNDO_FAILURE_INDEX.with(|failure| failure.get() == Some(index))
}

#[cfg(test)]
fn test_paths(label: &str) -> (PathBuf, CodeDwellerPaths) {
    let root =
        std::env::temp_dir().join(format!("codedweller-turn-edits-{label}-{}", Uuid::new_v4()));
    fs::create_dir_all(&root).unwrap();
    let paths =
        CodeDwellerPaths::from_roots(root.join("data"), "test".to_string(), root.join("source"));
    fs::create_dir_all(&paths.snapshots).unwrap();
    (root, paths)
}

#[cfg(test)]
fn write_test_file(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, bytes).unwrap();
}

#[cfg(test)]
fn prepare_test_operation(
    paths: &CodeDwellerPaths,
    root: &Path,
    context: &TurnEditContext,
    relative: &str,
    before: &[u8],
    after: &[u8],
) -> PreparedEvidenceOperation {
    let target = root.join(relative);
    let before_existed = target.exists();
    prepare_operation(
        paths,
        context,
        root,
        relative,
        before,
        after,
        before_existed,
        true,
        "write_file",
        1,
        1,
    )
    .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracked_writes_after_untracked_effects_preserve_incomplete_undo_coverage() {
        for (coverage, reason) in [
            (TurnEditCoverage::UntrackedMutation, "delegate_agent mutation is not covered by turn-edit evidence"),
            (TurnEditCoverage::UntrackedMutation, "run_command mutation is not covered by turn-edit evidence"),
            (TurnEditCoverage::Unsupported, "apply_patch mutation is not covered by turn-edit evidence"),
        ] {
            let (temp, paths) = test_paths("mixed");
            let root = temp.join("workspace");
            fs::create_dir_all(&root).unwrap();
            let context = context_for_test("session-a", "assistant-a", &root);
            let evidence_id = if coverage == TurnEditCoverage::Unsupported {
                mark_unsupported(&paths, &context, reason).unwrap()
            } else {
                mark_untracked_mutation(&paths, &context, reason).unwrap()
            };
            // Reproduce the failed brief creation, then another tracked edit
            // in the same turn. Both retain the original coverage marker.
            for (before, after) in [(b"".as_slice(), b"brief v1".as_slice()), (b"brief v1".as_slice(), b"brief v2".as_slice())] {
                let prepared = prepare_test_operation(&paths, &root, &context, "brief.md", before, after);
                assert_eq!(prepared.evidence_id, evidence_id);
                write_test_file(&root.join("brief.md"), after);
                finalize_operation(&paths, &prepared, after).unwrap();
                let record = read_record(&paths, &evidence_id).unwrap();
                assert_eq!(record.coverage, coverage);
                assert_eq!(evidence_coverage(&paths, &evidence_id), coverage);
                assert_eq!(record.unsupported_reason.as_deref(), Some(reason));
                assert!(record.paths.contains_key("brief.md"));
            }
            let record = read_record(&paths, &evidence_id).unwrap();
            assert_eq!(record.operations.len(), 2);
            assert!(record.operations.iter().all(|operation| operation.state == OperationState::Committed));
            let undo = undo_evidence(&paths, "session-a", &evidence_id).unwrap();
            assert_eq!(undo.status, TurnUndoStatus::Unsupported);
            assert_eq!(undo.detail.as_deref(), Some(reason));
            assert_eq!(fs::read(root.join("brief.md")).unwrap(), b"brief v2");
            assert_eq!(evidence_coverage(&paths, "missing"), TurnEditCoverage::Unsupported);
            let _ = fs::remove_dir_all(temp);
        }
    }

    #[test]
    fn untracked_marker_never_becomes_turn_evidence() {
        let (temp, paths) = test_paths("coverage-marker");
        let marker = mark_untracked_without_turn(
            &paths,
            Some("incognito-1"),
            Some("request-1"),
            TurnEditCoverage::Unsupported,
            "incognito write",
        )
        .unwrap();
        assert!(!marker.is_empty());
        assert!(undo_evidence(&paths, "incognito-1", &marker).unwrap().status == TurnUndoStatus::NotFound);
        remove_session_evidence(&paths, "incognito-1").unwrap();
        assert!(!markers_root(&paths).join(format!("{marker}.json")).exists());
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn abort_after_commit_is_a_noop() {
        let (temp, paths) = test_paths("abort-committed");
        let root = temp.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let file = root.join("file");
        write_test_file(&file, b"v1");
        let context = context_for_test("session-a", "assistant-a", &root);
        let prepared = prepare_test_operation(&paths, &root, &context, "file", b"v1", b"v2");
        write_test_file(&file, b"v2");
        finalize_operation(&paths, &prepared, b"v2").unwrap();
        abort_operation(&paths, &prepared, "late reject").unwrap();
        assert_eq!(undo_evidence(&paths, "session-a", &prepared.evidence_id).unwrap().status, TurnUndoStatus::Undone);
        assert_eq!(fs::read(&file).unwrap(), b"v1");
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn multi_file_finalization_commits_one_tracked_turn_and_undoes_both_files() {
        let (temp, paths) = test_paths("multi-file-finalize");
        let root = temp.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let a = root.join("a.txt");
        let b = root.join("b.txt");
        write_test_file(&a, b"a1\n");
        write_test_file(&b, b"b1\n");
        let context = context_for_test("session-a", "assistant-a", &root);
        let prepared_a = prepare_test_operation(&paths, &root, &context, "a.txt", b"a1\n", b"a2\n");
        let prepared_b = prepare_test_operation(&paths, &root, &context, "b.txt", b"b1\n", b"b2\n");
        assert_eq!(prepared_a.evidence_id, prepared_b.evidence_id);

        write_test_file(&a, b"a2\n");
        write_test_file(&b, b"b2\n");
        finalize_operations(
            &paths,
            &[
                (&prepared_a, b"a2\n".as_slice()),
                (&prepared_b, b"b2\n".as_slice()),
            ],
        )
        .unwrap();

        let page_a = read_turn_edit_diff_page(
            &paths,
            "session-a",
            &prepared_a.evidence_id,
            "a.txt",
            None,
            None,
        )
        .unwrap();
        let page_b = read_turn_edit_diff_page(
            &paths,
            "session-a",
            &prepared_a.evidence_id,
            "b.txt",
            None,
            None,
        )
        .unwrap();
        assert_eq!(page_a.coverage, TurnEditCoverage::Tracked);
        assert_eq!(page_b.coverage, TurnEditCoverage::Tracked);
        assert!(page_a.diff.contains("-a1"));
        assert!(page_a.diff.contains("+a2"));
        assert!(page_b.diff.contains("-b1"));
        assert!(page_b.diff.contains("+b2"));

        let undo = undo_evidence(&paths, "session-a", &prepared_a.evidence_id).unwrap();
        assert_eq!(undo.status, TurnUndoStatus::Undone);
        assert_eq!(fs::read(&a).unwrap(), b"a1\n");
        assert_eq!(fs::read(&b).unwrap(), b"b1\n");
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn legacy_primary_evidence_without_root_fields_remains_undoable() {
        let (temp, paths) = test_paths("legacy-primary-record");
        let root = temp.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let file = root.join("file.txt");
        write_test_file(&file, b"before");
        let context = context_for_test("session-a", "assistant-a", &root);
        let prepared = prepare_test_operation(&paths, &root, &context, "file.txt", b"before", b"after");
        write_test_file(&file, b"after");
        finalize_operation(&paths, &prepared, b"after").unwrap();

        let record_path = record_path(&paths, &prepared.evidence_id);
        let mut legacy = serde_json::to_value(read_record(&paths, &prepared.evidence_id).unwrap()).unwrap();
        for operation in legacy["operations"].as_array_mut().unwrap() {
            operation.as_object_mut().unwrap().remove("root");
            operation.as_object_mut().unwrap().remove("relativePath");
        }
        for summary in legacy["paths"].as_object_mut().unwrap().values_mut() {
            summary.as_object_mut().unwrap().remove("root");
            summary.as_object_mut().unwrap().remove("relativePath");
            summary.as_object_mut().unwrap().remove("displayPath");
        }
        fs::write(&record_path, serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();

        let undo = undo_evidence(&paths, "session-a", &prepared.evidence_id).unwrap();
        assert_eq!(undo.status, TurnUndoStatus::Undone);
        assert_eq!(fs::read(&file).unwrap(), b"before");
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn apply_patch_transaction_can_be_exact_turn_evidence() {
        let (temp, paths) = test_paths("apply-patch-evidence");
        let root = temp.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let a = root.join("a.txt");
        let b = root.join("b.txt");
        write_test_file(&a, b"alpha old\n");
        write_test_file(&b, b"beta old\n");
        let patches = vec![
            crate::tool_loop::FilePatch {
                path: "a.txt".to_string(),
                expected_base: Some(crate::tool_loop::file_identity(&a).unwrap()),
                hunks: vec![crate::tool_loop::PatchHunk {
                    old_text: "alpha old".to_string(),
                    new_text: "alpha new".to_string(),
                    occurrence: None,
                }],
            },
            crate::tool_loop::FilePatch {
                path: "b.txt".to_string(),
                expected_base: Some(crate::tool_loop::file_identity(&b).unwrap()),
                hunks: vec![crate::tool_loop::PatchHunk {
                    old_text: "beta old".to_string(),
                    new_text: "beta new".to_string(),
                    occurrence: None,
                }],
            },
        ];
        let prepared = crate::tool_loop::prepare_file_patches(
            &root,
            patches,
            crate::tool_loop::MutationGateContext {
                tool_name: "apply_patch",
                source_session: "session-a",
                authorization: None,
                additional_writable_roots: &[],
                protected_roots: &[],
            },
        )
        .unwrap();
        assert_eq!(fs::read(&a).unwrap(), b"alpha old\n");
        assert_eq!(fs::read(&b).unwrap(), b"beta old\n");

        let context = context_for_test("session-a", "assistant-a", &root);
        let mut evidence = Vec::new();
        for patch in &prepared {
            let relative = crate::code_mode::normalize_relative(&root, &patch.path);
            evidence.push(
                prepare_operation(
                    &paths,
                    &context,
                    &root,
                    &relative,
                    &patch.original_bytes,
                    &patch.updated_bytes,
                    true,
                    true,
                    "apply_patch",
                    patch.result.lines_added as u32,
                    patch.result.lines_removed as u32,
                )
                .unwrap(),
            );
        }
        let transaction_store = paths.cache.join("tool-loop").join("transactions");
        crate::tool_loop::commit_prepared_patches_with_hook(
            &transaction_store,
            prepared,
            |_| {
                let actual_a = fs::read(&a).unwrap();
                let actual_b = fs::read(&b).unwrap();
                finalize_operations(
                    &paths,
                    &[
                        (&evidence[0], actual_a.as_slice()),
                        (&evidence[1], actual_b.as_slice()),
                    ],
                )
                .map_err(|error| {
                    crate::tool_loop::ToolLoopError::new("turn_edit_evidence_finalize_failed", None, true)
                        .detail("reason", error)
                })
            },
        )
        .unwrap();

        let page = read_turn_edit_diff_page(
            &paths,
            "session-a",
            &evidence[0].evidence_id,
            "a.txt",
            None,
            None,
        )
        .unwrap();
        assert_eq!(page.coverage, TurnEditCoverage::Tracked);
        assert!(page.diff.contains("alpha old"));
        assert!(page.diff.contains("alpha new"));
        assert_eq!(fs::read(&a).unwrap(), b"alpha new\n");
        assert_eq!(fs::read(&b).unwrap(), b"beta new\n");
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn cross_root_apply_patch_evidence_preserves_each_root_for_diff_and_undo() {
        let _additional_roots_test = crate::path_authority::additional_roots_test_guard();
        crate::path_authority::reset_additional_roots_for_tests();
        let (temp, paths) = test_paths("cross-root-apply-patch");
        let primary = temp.join("primary");
        let secondary = temp.join("secondary");
        fs::create_dir_all(&primary).unwrap();
        fs::create_dir_all(secondary.join("nested")).unwrap();
        let primary_file = primary.join("primary.txt");
        let secondary_file = secondary.join("nested/secondary.txt");
        write_test_file(&primary_file, b"primary before\n");
        write_test_file(&secondary_file, b"secondary before\n");
        crate::path_authority::add_additional_root(
            &paths,
            "session-a",
            &secondary.to_string_lossy(),
        )
        .unwrap();
        let additional_roots =
            crate::workspace_assignment::effective_additional_writable_scopes_for_session(
                &paths,
                "session-a",
            );

        let context = context_for_test("session-a", "assistant-a", &primary);
        let primary_prepared = prepare_test_operation(
            &paths,
            &primary,
            &context,
            "primary.txt",
            b"primary before\n",
            b"primary after\n",
        );
        let secondary_prepared = prepare_operation_for_target(
            &paths,
            &context,
            &primary,
            &secondary_file,
            &additional_roots,
            b"secondary before\n",
            b"secondary after\n",
            true,
            true,
            "apply_patch",
            1,
            1,
        )
        .unwrap();
        write_test_file(&primary_file, b"primary after\n");
        write_test_file(&secondary_file, b"secondary after\n");
        finalize_operations(
            &paths,
            &[
                (&primary_prepared, b"primary after\n".as_slice()),
                (&secondary_prepared, b"secondary after\n".as_slice()),
            ],
        )
        .unwrap();

        let record = read_record(&paths, &primary_prepared.evidence_id).unwrap();
        let secondary_summary = record
            .paths
            .values()
            .find(|summary| summary.display_path.as_deref() == Some(secondary_prepared.path.as_str()))
            .expect("secondary path is stored with its root identity");
        assert_eq!(
            secondary_summary.root.as_deref(),
            Some(crate::path_safety::resolve_with_execution_path(&secondary).comparison_identity.as_str())
        );
        assert_eq!(secondary_summary.relative_path.as_deref(), Some("nested/secondary.txt"));
        assert_eq!(
            turn_path_net_counts(
                &paths,
                &primary_prepared.evidence_id,
                &secondary_prepared.path,
            )
            .unwrap(),
            (1, 1)
        );

        let secondary_page = read_turn_edit_diff_page(
            &paths,
            "session-a",
            &primary_prepared.evidence_id,
            &secondary_prepared.path,
            None,
            None,
        )
        .unwrap();
        assert!(secondary_page.diff.contains("secondary before"));
        assert!(secondary_page.diff.contains("secondary after"));

        let undo = undo_evidence(&paths, "session-a", &primary_prepared.evidence_id).unwrap();
        assert_eq!(undo.status, TurnUndoStatus::Undone);
        assert_eq!(fs::read(&primary_file).unwrap(), b"primary before\n");
        assert_eq!(fs::read(&secondary_file).unwrap(), b"secondary before\n");
        crate::path_authority::reset_additional_roots_for_tests();
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn cross_root_undo_refuses_after_secondary_permission_is_revoked() {
        let _additional_roots_test = crate::path_authority::additional_roots_test_guard();
        crate::path_authority::reset_additional_roots_for_tests();
        let (temp, paths) = test_paths("cross-root-revoked");
        let primary = temp.join("primary");
        let secondary = temp.join("secondary");
        fs::create_dir_all(&primary).unwrap();
        fs::create_dir_all(&secondary).unwrap();
        let primary_file = primary.join("primary.txt");
        let secondary_file = secondary.join("secondary.txt");
        write_test_file(&primary_file, b"primary before");
        write_test_file(&secondary_file, b"secondary before");
        crate::path_authority::add_additional_root(
            &paths,
            "session-a",
            &secondary.to_string_lossy(),
        )
        .unwrap();
        let additional_roots =
            crate::workspace_assignment::effective_additional_writable_scopes_for_session(
                &paths,
                "session-a",
            );
        let context = context_for_test("session-a", "assistant-a", &primary);
        let primary_prepared = prepare_test_operation(
            &paths,
            &primary,
            &context,
            "primary.txt",
            b"primary before",
            b"primary after",
        );
        let secondary_prepared = prepare_operation_for_target(
            &paths,
            &context,
            &primary,
            &secondary_file,
            &additional_roots,
            b"secondary before",
            b"secondary after",
            true,
            true,
            "apply_patch",
            1,
            1,
        )
        .unwrap();
        write_test_file(&primary_file, b"primary after");
        write_test_file(&secondary_file, b"secondary after");
        finalize_operations(
            &paths,
            &[
                (&primary_prepared, b"primary after".as_slice()),
                (&secondary_prepared, b"secondary after".as_slice()),
            ],
        )
        .unwrap();
        crate::path_authority::remove_additional_root_for_session(
            &paths,
            "session-a",
            &secondary.to_string_lossy(),
        )
        .unwrap();

        let undo = undo_evidence(&paths, "session-a", &primary_prepared.evidence_id).unwrap();
        assert_eq!(undo.status, TurnUndoStatus::Unsupported);
        assert_eq!(fs::read(&primary_file).unwrap(), b"primary after");
        assert_eq!(fs::read(&secondary_file).unwrap(), b"secondary after");
        crate::path_authority::reset_additional_roots_for_tests();
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn cross_root_undo_reports_conflict_for_changed_secondary_target_without_writes() {
        let _additional_roots_test = crate::path_authority::additional_roots_test_guard();
        crate::path_authority::reset_additional_roots_for_tests();
        let (temp, paths) = test_paths("cross-root-conflict");
        let primary = temp.join("primary");
        let secondary = temp.join("secondary");
        fs::create_dir_all(&primary).unwrap();
        fs::create_dir_all(&secondary).unwrap();
        let primary_file = primary.join("primary.txt");
        let secondary_file = secondary.join("secondary.txt");
        write_test_file(&primary_file, b"primary before");
        write_test_file(&secondary_file, b"secondary before");
        crate::path_authority::add_additional_root(
            &paths,
            "session-a",
            &secondary.to_string_lossy(),
        )
        .unwrap();
        let additional_roots =
            crate::workspace_assignment::effective_additional_writable_scopes_for_session(
                &paths,
                "session-a",
            );
        let context = context_for_test("session-a", "assistant-a", &primary);
        let primary_prepared = prepare_test_operation(
            &paths,
            &primary,
            &context,
            "primary.txt",
            b"primary before",
            b"primary after",
        );
        let secondary_prepared = prepare_operation_for_target(
            &paths,
            &context,
            &primary,
            &secondary_file,
            &additional_roots,
            b"secondary before",
            b"secondary after",
            true,
            true,
            "apply_patch",
            1,
            1,
        )
        .unwrap();
        write_test_file(&primary_file, b"primary after");
        write_test_file(&secondary_file, b"secondary after");
        finalize_operations(
            &paths,
            &[
                (&primary_prepared, b"primary after".as_slice()),
                (&secondary_prepared, b"secondary after".as_slice()),
            ],
        )
        .unwrap();
        write_test_file(&secondary_file, b"external change");

        let undo = undo_evidence(&paths, "session-a", &primary_prepared.evidence_id).unwrap();
        assert_eq!(undo.status, TurnUndoStatus::Conflict);
        assert_eq!(fs::read(&primary_file).unwrap(), b"primary after");
        assert_eq!(fs::read(&secondary_file).unwrap(), b"external change");
        crate::path_authority::reset_additional_roots_for_tests();
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn rooted_evidence_rejects_parent_traversal_before_reading_outside_bytes() {
        let (temp, paths) = test_paths("rooted-traversal");
        let primary = temp.join("primary");
        let secondary = temp.join("secondary");
        let outside = temp.join("outside.txt");
        fs::create_dir_all(&primary).unwrap();
        fs::create_dir_all(&secondary).unwrap();
        write_test_file(&outside, b"outside");
        let context = context_for_test("session-a", "assistant-a", &primary);
        let result = prepare_operation(
            &paths,
            &context,
            &secondary,
            "../outside.txt",
            b"outside",
            b"tampered",
            true,
            true,
            "apply_patch",
            1,
            1,
        );
        assert!(result.is_err());
        assert_eq!(fs::read(&outside).unwrap(), b"outside");
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn rooted_evidence_rejects_a_workspace_root_that_does_not_match_turn_identity() {
        let (temp, paths) = test_paths("rooted-context-mismatch");
        let primary = temp.join("primary");
        let secondary = temp.join("secondary");
        fs::create_dir_all(&primary).unwrap();
        fs::create_dir_all(&secondary).unwrap();
        let file = secondary.join("file.txt");
        write_test_file(&file, b"before");
        let context = context_for_test("session-a", "assistant-a", &primary);
        let roots = vec![normalized_root_identity(&secondary)];
        let result = prepare_operation_for_target(
            &paths,
            &context,
            &secondary,
            &file,
            &roots,
            b"before",
            b"after",
            true,
            true,
            "apply_patch",
            1,
            1,
        );
        assert!(result.is_err());
        assert_eq!(fs::read(&file).unwrap(), b"before");
        let _ = fs::remove_dir_all(temp);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn rooted_evidence_rejects_symlink_target_escape() {
        let _additional_roots_test = crate::path_authority::additional_roots_test_guard();
        crate::path_authority::reset_additional_roots_for_tests();
        let (temp, paths) = test_paths("rooted-symlink");
        let primary = temp.join("primary");
        let secondary = temp.join("secondary");
        let outside = temp.join("outside.txt");
        fs::create_dir_all(&primary).unwrap();
        fs::create_dir_all(&secondary).unwrap();
        write_test_file(&outside, b"outside");
        let link = secondary.join("link.txt");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        #[cfg(windows)]
        if std::os::windows::fs::symlink_file(&outside, &link).is_err() {
            crate::path_authority::reset_additional_roots_for_tests();
            let _ = fs::remove_dir_all(temp);
            return;
        }
        let context = context_for_test("session-a", "assistant-a", &primary);
        let roots = vec![normalized_root_identity(&secondary)];
        let result = prepare_operation_for_target(
            &paths,
            &context,
            &primary,
            &link,
            &roots,
            b"outside",
            b"tampered",
            true,
            true,
            "apply_patch",
            1,
            1,
        );
        assert!(result.is_err());
        assert_eq!(fs::read(&outside).unwrap(), b"outside");
        crate::path_authority::reset_additional_roots_for_tests();
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn cross_root_undo_partial_rollback_reconciles_without_fake_coverage() {
        let _additional_roots_test = crate::path_authority::additional_roots_test_guard();
        crate::path_authority::reset_additional_roots_for_tests();
        let (temp, paths) = test_paths("cross-root-partial");
        let primary = temp.join("primary");
        let secondary = temp.join("secondary");
        fs::create_dir_all(&primary).unwrap();
        fs::create_dir_all(&secondary).unwrap();
        let primary_file = primary.join("primary.txt");
        let secondary_file = secondary.join("secondary.txt");
        write_test_file(&primary_file, b"primary before");
        write_test_file(&secondary_file, b"secondary before");
        crate::path_authority::add_additional_root(
            &paths,
            "session-a",
            &secondary.to_string_lossy(),
        )
        .unwrap();
        let roots = crate::workspace_assignment::effective_additional_writable_scopes_for_session(
            &paths,
            "session-a",
        );
        let context = context_for_test("session-a", "assistant-a", &primary);
        let primary_prepared = prepare_test_operation(
            &paths,
            &primary,
            &context,
            "primary.txt",
            b"primary before",
            b"primary after",
        );
        let secondary_prepared = prepare_operation_for_target(
            &paths,
            &context,
            &primary,
            &secondary_file,
            &roots,
            b"secondary before",
            b"secondary after",
            true,
            true,
            "apply_patch",
            1,
            1,
        )
        .unwrap();
        write_test_file(&primary_file, b"primary after");
        write_test_file(&secondary_file, b"secondary after");
        finalize_operations(
            &paths,
            &[
                (&primary_prepared, b"primary after".as_slice()),
                (&secondary_prepared, b"secondary after".as_slice()),
            ],
        )
        .unwrap();

        set_force_undo_failure_index(Some(1));
        set_force_partial_rollback(true);
        let partial = undo_evidence(&paths, "session-a", &primary_prepared.evidence_id).unwrap();
        set_force_partial_rollback(false);
        set_force_undo_failure_index(None);
        assert_eq!(partial.status, TurnUndoStatus::PartialUndo);
        assert_eq!(evidence_coverage(&paths, &primary_prepared.evidence_id), TurnEditCoverage::Tracked);
        reconcile_startup(&paths).unwrap();
        let final_undo = undo_evidence(&paths, "session-a", &primary_prepared.evidence_id).unwrap();
        assert_eq!(final_undo.status, TurnUndoStatus::Undone);
        assert_eq!(fs::read(&primary_file).unwrap(), b"primary before");
        assert_eq!(fs::read(&secondary_file).unwrap(), b"secondary before");
        crate::path_authority::reset_additional_roots_for_tests();
        let _ = fs::remove_dir_all(temp);
    }

    #[cfg(windows)]
    #[test]
    fn rooted_evidence_normalizes_windows_verbatim_secondary_root() {
        let _additional_roots_test = crate::path_authority::additional_roots_test_guard();
        crate::path_authority::reset_additional_roots_for_tests();
        let (temp, paths) = test_paths("rooted-verbatim");
        let primary = temp.join("primary");
        let secondary = temp.join("secondary");
        fs::create_dir_all(&primary).unwrap();
        fs::create_dir_all(&secondary).unwrap();
        let file = secondary.join("file.txt");
        write_test_file(&file, b"before");
        crate::path_authority::add_additional_root(
            &paths,
            "session-a",
            &secondary.to_string_lossy(),
        )
        .unwrap();
        let roots = crate::workspace_assignment::effective_additional_writable_scopes_for_session(
            &paths,
            "session-a",
        );
        let prefixed_root = PathBuf::from(format!(r"\\?\{}", secondary.display()));
        let prefixed_file = prefixed_root.join("file.txt");
        let context = context_for_test("session-a", "assistant-a", &primary);
        let prepared = prepare_operation_for_target(
            &paths,
            &context,
            &primary,
            &prefixed_file,
            &roots,
            b"before",
            b"after",
            true,
            true,
            "apply_patch",
            1,
            1,
        )
        .unwrap();
        write_test_file(&file, b"after");
        finalize_operation(&paths, &prepared, b"after").unwrap();
        assert_eq!(undo_evidence(&paths, "session-a", &prepared.evidence_id).unwrap().status, TurnUndoStatus::Undone);
        assert_eq!(fs::read(&file).unwrap(), b"before");
        crate::path_authority::reset_additional_roots_for_tests();
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn repeated_same_file_edits_report_net_surviving_turn_changes() {
        let (temp, paths) = test_paths("net-surviving-counts");
        let root = temp.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let target = root.join("src/app.ts");
        let original = b"const a = 0;\nconst b = 0;\nconst c = 0;\n";
        let first = b"const a = 1;\nconst b = 0;\nconst c = 0;\n";
        let same_line_again = b"const a = 2;\nconst b = 0;\nconst c = 0;\n";
        let different_line_too = b"const a = 2;\nconst b = 1;\nconst c = 0;\n";
        write_test_file(&target, original);
        let context = context_for_test("session-a", "assistant-a", &root);

        let one = prepare_test_operation(&paths, &root, &context, "src/app.ts", original, first);
        write_test_file(&target, first);
        finalize_operation(&paths, &one, first).unwrap();
        assert_eq!(turn_path_net_counts(&paths, &one.evidence_id, "src/app.ts").unwrap(), (1, 1));

        let two = prepare_test_operation(
            &paths,
            &root,
            &context,
            "src/app.ts",
            first,
            same_line_again,
        );
        write_test_file(&target, same_line_again);
        finalize_operation(&paths, &two, same_line_again).unwrap();
        assert_eq!(
            turn_path_net_counts(&paths, &one.evidence_id, "src/app.ts").unwrap(),
            (1, 1),
            "rewriting the same changed line must not count it twice"
        );

        let three = prepare_test_operation(
            &paths,
            &root,
            &context,
            "src/app.ts",
            same_line_again,
            different_line_too,
        );
        write_test_file(&target, different_line_too);
        finalize_operation(&paths, &three, different_line_too).unwrap();
        assert_eq!(
            turn_path_net_counts(&paths, &one.evidence_id, "src/app.ts").unwrap(),
            (2, 2),
            "a separately changed line must increase the surviving turn diff"
        );

        let record = read_record(&paths, &one.evidence_id).unwrap();
        let summary = record.paths.get("src/app.ts").unwrap();
        assert_eq!((summary.added, summary.removed), (2, 2));
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn oversized_snapshot_is_refused_before_mutation() {
        let (temp, paths) = test_paths("snapshot-limit");
        let root = temp.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let file = root.join("file");
        write_test_file(&file, b"v1");
        let context = context_for_test("session-a", "assistant-a", &root);
        let oversized = vec![b'x'; MAX_TURN_EDIT_SNAPSHOT_BYTES as usize + 1];
        let result = prepare_operation(
            &paths,
            &context,
            &root,
            "file",
            b"v1",
            &oversized,
            true,
            true,
            "write_file",
            1,
            1,
        );
        assert!(result.is_err());
        assert_eq!(fs::read(&file).unwrap(), b"v1");
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn undo_staging_stays_outside_the_workspace() {
        let (temp, paths) = test_paths("private-staging");
        let root = temp.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let file = root.join("file");
        write_test_file(&file, b"v1");
        let context = context_for_test("session-a", "assistant-a", &root);
        let prepared = prepare_test_operation(&paths, &root, &context, "file", b"v1", b"v2");
        write_test_file(&file, b"v2");
        finalize_operation(&paths, &prepared, b"v2").unwrap();
        let record = read_record(&paths, &prepared.evidence_id).unwrap();
        let journal = undo_journal_for_record(&paths, &record, &[]).unwrap();
        let staged = PathBuf::from(journal.entries[0].staged_path.as_ref().unwrap());
        assert!(staged.starts_with(evidence_root(&paths)));
        assert!(!staged.starts_with(&root));
        let _ = fs::remove_dir_all(undo_staging_root(&paths, &journal.recovery_id));
        let _ = fs::remove_file(journal_path(&paths, &journal.recovery_id));
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn invalid_evidence_id_cannot_escape_the_record_store() {
        let (temp, paths) = test_paths("evidence-id");
        let root = temp.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let result = undo_evidence(&paths, "session-a", "../escape");
        assert_eq!(result.unwrap().status, TurnUndoStatus::NotFound);
        assert!(!temp.join("escape.json").exists());
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn corrupt_record_is_quarantined_instead_of_blocking_deletion() {
        let (temp, paths) = test_paths("corrupt-delete");
        let corrupt = records_root(&paths).join("corrupt.json");
        fs::create_dir_all(corrupt.parent().unwrap()).unwrap();
        fs::write(&corrupt, b"{not-json").unwrap();
        remove_session_evidence(&paths, "session-a").unwrap();
        let quarantined = fs::read_dir(corrupt.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .any(|entry| entry.file_name().to_string_lossy().contains("quarantine-"));
        assert!(quarantined);
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn exact_turn_undo_conflicts_after_later_same_path_edit() {
        let (temp, paths) = test_paths("conflict");
        let root = temp.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let file = root.join("file.ts");
        write_test_file(&file, b"v1");
        let context = context_for_test("session-a", "assistant-a", &root);
        let a = prepare_test_operation(&paths, &root, &context, "file.ts", b"v1", b"v2");
        write_test_file(&file, b"v2");
        finalize_operation(&paths, &a, b"v2").unwrap();
        let b_context = context_for_test("session-a", "assistant-b", &root);
        let b = prepare_test_operation(&paths, &root, &b_context, "file.ts", b"v2", b"v3");
        write_test_file(&file, b"v3");
        finalize_operation(&paths, &b, b"v3").unwrap();

        let result = undo_evidence(&paths, "session-a", &a.evidence_id).unwrap();
        assert_eq!(result.status, TurnUndoStatus::Conflict);
        assert_eq!(fs::read(&file).unwrap(), b"v3");
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn exact_turn_undo_restores_first_before_without_later_edit() {
        let (temp, paths) = test_paths("restore");
        let root = temp.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let file = root.join("file.ts");
        write_test_file(&file, b"v1");
        let context = context_for_test("session-a", "assistant-a", &root);
        let prepared = prepare_test_operation(&paths, &root, &context, "file.ts", b"v1", b"v2");
        write_test_file(&file, b"v2");
        finalize_operation(&paths, &prepared, b"v2").unwrap();
        let result = undo_evidence(&paths, "session-a", &prepared.evidence_id).unwrap();
        assert_eq!(result.status, TurnUndoStatus::Undone);
        assert_eq!(fs::read(&file).unwrap(), b"v1");
        assert_eq!(
            undo_evidence(&paths, "session-a", &prepared.evidence_id)
                .unwrap()
                .status,
            TurnUndoStatus::AlreadyUndone
        );
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn unrelated_file_does_not_block_exact_undo() {
        let (temp, paths) = test_paths("unrelated");
        let root = temp.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let file = root.join("file.ts");
        let other = root.join("other.ts");
        write_test_file(&file, b"v1");
        write_test_file(&other, b"other");
        let context = context_for_test("session-a", "assistant-a", &root);
        let prepared = prepare_test_operation(&paths, &root, &context, "file.ts", b"v1", b"v2");
        write_test_file(&file, b"v2");
        finalize_operation(&paths, &prepared, b"v2").unwrap();
        write_test_file(&other, b"changed later");
        assert_eq!(
            undo_evidence(&paths, "session-a", &prepared.evidence_id)
                .unwrap()
                .status,
            TurnUndoStatus::Undone
        );
        assert_eq!(fs::read(&file).unwrap(), b"v1");
        assert_eq!(fs::read(&other).unwrap(), b"changed later");
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn multi_file_preflight_conflict_writes_nothing() {
        let (temp, paths) = test_paths("multi-conflict");
        let root = temp.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let first = root.join("first");
        let second = root.join("second");
        write_test_file(&first, b"a1");
        write_test_file(&second, b"b1");
        let context = context_for_test("session-a", "assistant-a", &root);
        let one = prepare_test_operation(&paths, &root, &context, "first", b"a1", b"a2");
        write_test_file(&first, b"a2");
        finalize_operation(&paths, &one, b"a2").unwrap();
        let two = prepare_test_operation(&paths, &root, &context, "second", b"b1", b"b2");
        write_test_file(&second, b"b2");
        finalize_operation(&paths, &two, b"b2").unwrap();
        write_test_file(&second, b"external");
        let result = undo_evidence(&paths, "session-a", &one.evidence_id).unwrap();
        assert_eq!(result.status, TurnUndoStatus::Conflict);
        assert_eq!(fs::read(&first).unwrap(), b"a2");
        assert_eq!(fs::read(&second).unwrap(), b"external");
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn reject_after_accept_does_not_poison_turn_undo_summaries() {
        let (temp, paths) = test_paths("reject-after-accept");
        let root = temp.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let file = root.join("file");
        write_test_file(&file, b"v1");
        let context = context_for_test("session-a", "assistant-a", &root);
        let accepted = prepare_test_operation(&paths, &root, &context, "file", b"v1", b"v2");
        write_test_file(&file, b"v2");
        finalize_operation(&paths, &accepted, b"v2").unwrap();
        let rejected = prepare_test_operation(&paths, &root, &context, "file", b"v2", b"v3");
        abort_operation(&paths, &rejected, "rejected staged edit").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"v2");
        let result = undo_evidence(&paths, "session-a", &accepted.evidence_id).unwrap();
        assert_eq!(result.status, TurnUndoStatus::Undone);
        assert_eq!(fs::read(&file).unwrap(), b"v1");
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn forced_second_file_failure_is_durable_partial_undo() {
        let (temp, paths) = test_paths("multi-partial");
        let root = temp.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let first = root.join("first");
        let second = root.join("second");
        write_test_file(&first, b"a1");
        write_test_file(&second, b"b1");
        let context = context_for_test("session-a", "assistant-a", &root);
        let one = prepare_test_operation(&paths, &root, &context, "first", b"a1", b"a2");
        write_test_file(&first, b"a2");
        finalize_operation(&paths, &one, b"a2").unwrap();
        let two = prepare_test_operation(&paths, &root, &context, "second", b"b1", b"b2");
        write_test_file(&second, b"b2");
        finalize_operation(&paths, &two, b"b2").unwrap();
        set_force_undo_failure_index(Some(1));
        set_force_partial_rollback(true);
        let result = undo_evidence(&paths, "session-a", &one.evidence_id).unwrap();
        set_force_partial_rollback(false);
        set_force_undo_failure_index(None);
        assert_eq!(result.status, TurnUndoStatus::PartialUndo);
        assert!(result.recovery_id.is_some());
        let journal = journal_path(&paths, result.recovery_id.as_deref().unwrap());
        assert!(journal.is_file());
        reconcile_startup(&paths).unwrap();
        assert_eq!(fs::read(&first).unwrap(), b"a2");
        assert_eq!(undo_evidence(&paths, "session-a", &one.evidence_id).unwrap().status, TurnUndoStatus::Undone);
        assert_eq!(fs::read(&first).unwrap(), b"a1");
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn permanent_session_cleanup_removes_only_that_sessions_evidence_and_blobs() {
        let (temp, paths) = test_paths("retention");
        let root = temp.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let first = root.join("first");
        let second = root.join("second");
        write_test_file(&first, b"a1");
        write_test_file(&second, b"b1");
        let first_context = context_for_test("session-a", "assistant-a", &root);
        let first_prepared =
            prepare_test_operation(&paths, &root, &first_context, "first", b"a1", b"a2");
        write_test_file(&first, b"a2");
        finalize_operation(&paths, &first_prepared, b"a2").unwrap();
        let second_context = context_for_test("session-b", "assistant-b", &root);
        let second_prepared =
            prepare_test_operation(&paths, &root, &second_context, "second", b"b1", b"b2");
        write_test_file(&second, b"b2");
        finalize_operation(&paths, &second_prepared, b"b2").unwrap();
        remove_session_evidence(&paths, "session-a").unwrap();
        assert!(!record_path(&paths, &first_prepared.evidence_id).exists());
        assert_eq!(
            undo_evidence(&paths, "session-b", &second_prepared.evidence_id)
                .unwrap()
                .status,
            TurnUndoStatus::Undone
        );
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn sessions_cannot_read_or_undo_each_other_evidence() {
        let (temp, paths) = test_paths("isolation");
        let root = temp.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let file = root.join("file");
        write_test_file(&file, b"v1");
        let context = context_for_test("session-a", "assistant-a", &root);
        let prepared = prepare_test_operation(&paths, &root, &context, "file", b"v1", b"v2");
        write_test_file(&file, b"v2");
        finalize_operation(&paths, &prepared, b"v2").unwrap();
        assert_eq!(
            undo_evidence(&paths, "session-b", &prepared.evidence_id)
                .unwrap()
                .status,
            TurnUndoStatus::NotFound
        );
        assert_eq!(fs::read(&file).unwrap(), b"v2");
        assert!(read_turn_edit_diff_page(
            &paths,
            "session-b",
            &prepared.evidence_id,
            "file",
            None,
            None
        )
        .is_err());
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn stale_staged_base_is_refused_before_mutation() {
        let (temp, paths) = test_paths("stale-base");
        let root = temp.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let file = root.join("file");
        write_test_file(&file, b"v1");
        let context = context_for_test("session-a", "assistant-a", &root);
        write_test_file(&file, b"external");
        let result = prepare_operation(
            &paths,
            &context,
            &root,
            "file",
            b"v1",
            b"v2",
            true,
            true,
            "write_file",
            1,
            1,
        );
        assert!(result.is_err());
        assert_eq!(fs::read(&file).unwrap(), b"external");
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn historical_calendar_preview_matches_recorded_net_counts() {
        let (temp, paths) = test_paths("calendar-preview");
        let root = temp.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let file = root.join("calendar.html");
        let before: String = (1..=164).map(|i| format!("<div>line {i}</div>\n")).collect();
        let after = before.replace("<div>line 80</div>\n<div>line 81</div>\n", "<div>updated</div>\n");
        write_test_file(&file, before.as_bytes());
        let context = context_for_test("session-a", "assistant-a", &root);
        let prepared = prepare_test_operation(&paths, &root, &context, "calendar.html", before.as_bytes(), after.as_bytes());
        write_test_file(&file, after.as_bytes());
        finalize_operation(&paths, &prepared, after.as_bytes()).unwrap();
        let page = read_turn_edit_diff_page(&paths, "session-a", &prepared.evidence_id, "calendar.html", None, None).unwrap();
        assert!(page.complete);
        assert!(!page.truncated);
        assert!(page.diff.contains("@@ -78,6 +78,5 @@"));
        assert_eq!(page.diff.lines().filter(|l| l.starts_with('+') && !l.starts_with("+++ ")).count(), 1);
        assert_eq!(page.diff.lines().filter(|l| l.starts_with('-') && !l.starts_with("--- ")).count(), 2);
        assert!(!page.diff.contains("line 164"));
        assert!(!page.diff.contains("line 1</div>"));
        let record = read_record(&paths, &prepared.evidence_id).unwrap();
        let summary = &record.paths["calendar.html"];
        assert_eq!(snapshot_line_counts(&paths, &summary.first_before, &summary.last_after).unwrap(), (1, 2));
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn historical_diff_page_does_not_read_live_file() {
        let (temp, paths) = test_paths("diff");
        let root = temp.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let file = root.join("file");
        write_test_file(&file, b"v1");
        let context = context_for_test("session-a", "assistant-a", &root);
        let prepared = prepare_test_operation(&paths, &root, &context, "file", b"v1", b"v2");
        write_test_file(&file, b"v2");
        finalize_operation(&paths, &prepared, b"v2").unwrap();
        write_test_file(&file, b"v3");
        let page = read_turn_edit_diff_page(
            &paths,
            "session-a",
            &prepared.evidence_id,
            "file",
            None,
            Some(64 * 1024),
        )
        .unwrap();
        assert!(page.diff.contains("-v1"));
        assert!(page.diff.contains("+v2"));
        assert!(!page.diff.contains("v3"));
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn diff_page_wire_response_is_hard_capped_at_64_kib() {
        let (temp, paths) = test_paths("diff-cap");
        let root = temp.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let file = root.join("file");
        let before = "old\n".repeat(20_000).into_bytes();
        let after = "new\n".repeat(20_000).into_bytes();
        write_test_file(&file, &before);
        let context = context_for_test("session-a", "assistant-a", &root);
        let prepared = prepare_test_operation(&paths, &root, &context, "file", &before, &after);
        write_test_file(&file, &after);
        finalize_operation(&paths, &prepared, &after).unwrap();
        let page = read_turn_edit_diff_page(
            &paths,
            "session-a",
            &prepared.evidence_id,
            "file",
            None,
            Some(64 * 1024),
        )
        .unwrap();
        assert!(serde_json::to_vec(&page).unwrap().len() <= MAX_TURN_EDIT_DIFF_PAGE_BYTES);
        assert!(!page.complete);
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn corrupt_snapshot_disables_undo_without_writes() {
        let (temp, paths) = test_paths("corrupt");
        let root = temp.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let file = root.join("file");
        write_test_file(&file, b"v1");
        let context = context_for_test("session-a", "assistant-a", &root);
        let prepared = prepare_test_operation(&paths, &root, &context, "file", b"v1", b"v2");
        write_test_file(&file, b"v2");
        finalize_operation(&paths, &prepared, b"v2").unwrap();
        let record = read_record(&paths, &prepared.evidence_id).unwrap();
        let blob = evidence_root(&paths).join(
            record.paths["file"]
                .first_before
                .artifact_path
                .as_ref()
                .unwrap(),
        );
        fs::write(blob, b"corrupt").unwrap();
        let result = undo_evidence(&paths, "session-a", &prepared.evidence_id).unwrap();
        assert_eq!(result.status, TurnUndoStatus::Unsupported);
        assert_eq!(fs::read(&file).unwrap(), b"v2");
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn startup_reconciles_prepared_undo_without_applying_a_partial_promotion() {
        let (temp, paths) = test_paths("prepared-undo");
        let root = temp.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let file = root.join("file");
        write_test_file(&file, b"v1");
        let context = context_for_test("session-a", "assistant-a", &root);
        let prepared = prepare_test_operation(&paths, &root, &context, "file", b"v1", b"v2");
        write_test_file(&file, b"v2");
        finalize_operation(&paths, &prepared, b"v2").unwrap();
        let record = read_record(&paths, &prepared.evidence_id).unwrap();
        let journal = undo_journal_for_record(&paths, &record, &[]).unwrap();
        assert_eq!(journal.state, "prepared");
        reconcile_startup(&paths).unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"v2");
        let recovered = read_journal(&journal_path(&paths, &journal.recovery_id)).unwrap();
        assert_eq!(recovered.state, "rolledBack");
        assert_eq!(
            undo_evidence(&paths, "session-a", &prepared.evidence_id)
                .unwrap()
                .status,
            TurnUndoStatus::Undone
        );
        assert_eq!(fs::read(&file).unwrap(), b"v1");
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn startup_reconciles_prepared_operation_and_prepared_undo() {
        let (temp, paths) = test_paths("reconcile");
        let root = temp.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let file = root.join("file");
        write_test_file(&file, b"v1");
        let context = context_for_test("session-a", "assistant-a", &root);
        let prepared = prepare_test_operation(&paths, &root, &context, "file", b"v1", b"v2");
        write_test_file(&file, b"v2");
        reconcile_startup(&paths).unwrap();
        assert_eq!(
            undo_evidence(&paths, "session-a", &prepared.evidence_id)
                .unwrap()
                .status,
            TurnUndoStatus::Undone
        );
        assert_eq!(fs::read(&file).unwrap(), b"v1");
        let _ = fs::remove_dir_all(temp);
    }
}
