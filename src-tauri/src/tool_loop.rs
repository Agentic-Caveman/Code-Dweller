//! Reliability and efficiency primitives for the production tool loop.
//!
//! This module deliberately owns deterministic, side-effect-sensitive behavior
//! (file identities, patch preparation/commit, validation selection, cache
//! provenance, and run metrics). `tools.rs` remains the permission/correlation
//! boundary and calls these helpers only after the normal gate has allowed a
//! tool.

use chrono::{DateTime, Utc};
use ignore::WalkBuilder;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

const TOOL_ERROR_PREFIX: &str = "CODEDWELLER_TOOL_ERROR:";
const MAX_CANDIDATES: usize = 3;
const MAX_CANDIDATE_PREVIEW_CHARS: usize = 480;
const MAX_CACHE_ENTRIES: usize = 512;
const MAX_VALIDATION_OUTPUT_BYTES: usize = 64 * 1024;
const VALIDATION_MANIFEST_PATH: &str = ".codedweller/project-validation.json";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FileBaseIdentity {
    pub sha256: String,
    pub byte_length: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modified_at: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum LineEnding {
    Lf,
    Crlf,
    Mixed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EditCandidate {
    pub start_line: usize,
    pub end_line: usize,
    pub preview: String,
    pub similarity: f64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PatchHunk {
    #[serde(alias = "old_string")]
    pub old_text: String,
    #[serde(alias = "new_string")]
    pub new_text: String,
    #[serde(default)]
    pub occurrence: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FilePatch {
    pub path: String,
    #[serde(default)]
    pub expected_base: Option<FileBaseIdentity>,
    pub hunks: Vec<PatchHunk>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AppliedFilePatch {
    pub status: String,
    pub path: String,
    pub before: FileBaseIdentity,
    pub after: FileBaseIdentity,
    pub line_ending: LineEnding,
    pub hunks_applied: usize,
    pub lines_added: usize,
    pub lines_removed: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ToolLoopError {
    pub code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub retryable: bool,
    #[serde(flatten)]
    pub details: BTreeMap<String, Value>,
}

impl std::fmt::Display for ToolLoopError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let encoded = serde_json::to_string(self).unwrap_or_else(|_| {
            format!("{{\"code\":\"{}\",\"retryable\":{}}}", self.code, self.retryable)
        });
        write!(formatter, "{TOOL_ERROR_PREFIX}{encoded}")
    }
}

impl std::error::Error for ToolLoopError {}

impl ToolLoopError {
    pub(crate) fn new(code: &str, path: Option<&Path>, retryable: bool) -> Self {
        Self {
            code: code.to_string(),
            path: path.map(|value| value.to_string_lossy().to_string()),
            retryable,
            details: BTreeMap::new(),
        }
    }

    pub(crate) fn detail(mut self, key: &str, value: impl Into<Value>) -> Self {
        self.details.insert(key.to_string(), value.into());
        self
    }
}

pub(crate) fn typed_error_payload(message: &str) -> Option<Value> {
    serde_json::from_str(message.strip_prefix(TOOL_ERROR_PREFIX)?).ok()
}

fn sha256_bytes(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(crate) fn file_identity(path: &Path) -> Result<FileBaseIdentity, ToolLoopError> {
    let bytes = fs::read(path).map_err(|error| {
        ToolLoopError::new("read_failed", Some(path), true).detail("rawError", error.to_string())
    })?;
    identity_from_bytes(path, &bytes)
}

fn identity_from_bytes(path: &Path, bytes: &[u8]) -> Result<FileBaseIdentity, ToolLoopError> {
    let modified_at = fs::metadata(path)
        .ok()
        .and_then(|metadata| metadata.modified().ok())
        .map(DateTime::<Utc>::from)
        .map(|timestamp| timestamp.to_rfc3339());
    Ok(FileBaseIdentity {
        sha256: sha256_bytes(bytes),
        byte_length: bytes.len() as u64,
        modified_at,
    })
}

fn identity_for_new_bytes(bytes: &[u8]) -> FileBaseIdentity {
    FileBaseIdentity {
        sha256: sha256_bytes(bytes),
        byte_length: bytes.len() as u64,
        modified_at: Some(Utc::now().to_rfc3339()),
    }
}

pub(crate) fn detect_line_ending(text: &str) -> LineEnding {
    let bytes = text.as_bytes();
    let mut crlf = 0usize;
    let mut lf = 0usize;
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'\r' && bytes.get(index + 1) == Some(&b'\n') {
            crlf += 1;
            index += 2;
            continue;
        }
        if bytes[index] == b'\n' {
            lf += 1;
        }
        index += 1;
    }
    match (crlf > 0, lf > 0) {
        (true, true) => LineEnding::Mixed,
        (true, false) => LineEnding::Crlf,
        _ => LineEnding::Lf,
    }
}

fn normalize_lf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn encode_line_endings(text: &str, line_ending: LineEnding) -> String {
    if line_ending == LineEnding::Crlf {
        normalize_lf(text).replace('\n', "\r\n")
    } else {
        normalize_lf(text)
    }
}

fn decode_utf8(bytes: &[u8], path: &Path) -> Result<(String, bool), ToolLoopError> {
    let (body, bom) = if bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
        (&bytes[3..], true)
    } else {
        (bytes, false)
    };
    String::from_utf8(body.to_vec())
        .map(|text| (text, bom))
        .map_err(|error| {
            ToolLoopError::new("unsupported_encoding", Some(path), false)
                .detail("rawError", error.to_string())
        })
}

fn encode_utf8(text: &str, bom: bool) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len() + usize::from(bom) * 3);
    if bom {
        bytes.extend_from_slice(&[0xef, 0xbb, 0xbf]);
    }
    bytes.extend_from_slice(text.as_bytes());
    bytes
}

fn check_expected_base(
    path: &Path,
    actual: &FileBaseIdentity,
    expected: Option<&FileBaseIdentity>,
) -> Result<(), ToolLoopError> {
    let Some(expected) = expected else {
        return Ok(());
    };
    if expected.sha256 == actual.sha256 && expected.byte_length == actual.byte_length {
        return Ok(());
    }
    Err(ToolLoopError::new("stale_base", Some(path), true)
        .detail("expectedSha256", expected.sha256.clone())
        .detail("actualSha256", actual.sha256.clone())
        .detail("expectedByteLength", expected.byte_length)
        .detail("actualByteLength", actual.byte_length))
}

fn matching_offsets(haystack: &str, needle: &str) -> Vec<usize> {
    if needle.is_empty() {
        return Vec::new();
    }
    haystack.match_indices(needle).map(|(offset, _)| offset).collect()
}

fn line_number_at(text: &str, offset: usize) -> usize {
    text[..offset.min(text.len())].bytes().filter(|byte| *byte == b'\n').count() + 1
}

fn bounded_preview(value: &str) -> String {
    let mut preview: String = value.chars().take(MAX_CANDIDATE_PREVIEW_CHARS).collect();
    if value.chars().count() > MAX_CANDIDATE_PREVIEW_CHARS {
        preview.push('…');
    }
    preview
}

fn token_similarity(left: &str, right: &str) -> f64 {
    let left = left.split_whitespace().collect::<BTreeSet<_>>();
    let right = right.split_whitespace().collect::<BTreeSet<_>>();
    if left.is_empty() && right.is_empty() {
        return 1.0;
    }
    let intersection = left.intersection(&right).count() as f64;
    let union = left.union(&right).count().max(1) as f64;
    intersection / union
}

fn nearest_candidates(content: &str, requested: &str) -> Vec<EditCandidate> {
    let requested = normalize_lf(requested);
    let line_count = requested.lines().count().max(1).min(80);
    let lines = normalize_lf(content)
        .lines()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    let mut candidates = lines
        .windows(line_count.min(lines.len().max(1)))
        .enumerate()
        .map(|(index, window)| {
            let text = window.join("\n");
            EditCandidate {
                start_line: index + 1,
                end_line: index + window.len(),
                preview: bounded_preview(&text),
                similarity: token_similarity(&requested, &text),
                sha256: sha256_bytes(text.as_bytes()),
            }
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|left, right| {
        right
            .similarity
            .total_cmp(&left.similarity)
            .then_with(|| left.start_line.cmp(&right.start_line))
    });
    candidates.truncate(MAX_CANDIDATES);
    candidates
}

#[derive(Debug)]
pub(crate) struct PreparedPatch {
    path: PathBuf,
    original_bytes: Vec<u8>,
    updated_bytes: Vec<u8>,
    result: AppliedFilePatch,
}

pub(crate) fn prepare_patch(path: &Path, patch: &FilePatch) -> Result<PreparedPatch, ToolLoopError> {
    if patch.hunks.is_empty() {
        return Err(ToolLoopError::new("invalid_range", Some(path), false)
            .detail("reason", "a file patch must contain at least one hunk"));
    }
    let original_bytes = fs::read(path).map_err(|error| {
        ToolLoopError::new("read_failed", Some(path), true).detail("rawError", error.to_string())
    })?;
    let before = identity_from_bytes(path, &original_bytes)?;
    check_expected_base(path, &before, patch.expected_base.as_ref())?;
    let (original_text, bom) = decode_utf8(&original_bytes, path)?;
    let line_ending = detect_line_ending(&original_text);
    if line_ending == LineEnding::Mixed {
        return Err(ToolLoopError::new("line_ending_mismatch", Some(path), true)
            .detail("detectedLineEnding", "mixed"));
    }

    let mut updated = normalize_lf(&original_text);
    let mut lines_added = 0usize;
    let mut lines_removed = 0usize;
    for (hunk_index, hunk) in patch.hunks.iter().enumerate() {
        let old_text = normalize_lf(&hunk.old_text);
        let new_text = normalize_lf(&hunk.new_text);
        let offsets = matching_offsets(&updated, &old_text);
        if offsets.is_empty() {
            return Err(ToolLoopError::new("target_not_found", Some(path), true)
                .detail("hunkIndex", hunk_index)
                .detail("nearestCandidates", json!(nearest_candidates(&updated, &old_text))));
        }
        let selected = if let Some(occurrence) = hunk.occurrence {
            if occurrence == 0 || occurrence > offsets.len() {
                return Err(ToolLoopError::new("invalid_range", Some(path), false)
                    .detail("hunkIndex", hunk_index)
                    .detail("occurrence", occurrence)
                    .detail("matchCount", offsets.len()));
            }
            occurrence - 1
        } else if offsets.len() == 1 {
            0
        } else {
            let candidates = offsets
                .iter()
                .take(16)
                .map(|offset| EditCandidate {
                    start_line: line_number_at(&updated, *offset),
                    end_line: line_number_at(&updated, offset + old_text.len()),
                    preview: bounded_preview(&old_text),
                    similarity: 1.0,
                    sha256: sha256_bytes(old_text.as_bytes()),
                })
                .collect::<Vec<_>>();
            return Err(ToolLoopError::new("ambiguous_match", Some(path), true)
                .detail("hunkIndex", hunk_index)
                .detail("matchCount", offsets.len())
                .detail("candidates", json!(candidates)));
        };
        let offset = offsets[selected];
        updated.replace_range(offset..offset + old_text.len(), &new_text);
        lines_removed += old_text.lines().count();
        lines_added += new_text.lines().count();
    }

    let updated_text = encode_line_endings(&updated, line_ending);
    let updated_bytes = encode_utf8(&updated_text, bom);
    let after = identity_for_new_bytes(&updated_bytes);
    Ok(PreparedPatch {
        path: path.to_path_buf(),
        original_bytes,
        updated_bytes,
        result: AppliedFilePatch {
            status: "success".to_string(),
            path: path.to_string_lossy().to_string(),
            before,
            after,
            line_ending,
            hunks_applied: patch.hunks.len(),
            lines_added,
            lines_removed,
        },
    })
}

pub(crate) fn proposed_patch_text(
    path: &Path,
    current_text: &str,
    expected_base: Option<FileBaseIdentity>,
    hunks: Vec<PatchHunk>,
) -> Result<String, ToolLoopError> {
    let current_bytes = current_text.as_bytes();
    let actual = identity_for_new_bytes(current_bytes);
    check_expected_base(path, &actual, expected_base.as_ref())?;
    let line_ending = detect_line_ending(current_text);
    if line_ending == LineEnding::Mixed {
        return Err(ToolLoopError::new("line_ending_mismatch", Some(path), true)
            .detail("detectedLineEnding", "mixed"));
    }
    let mut updated = normalize_lf(current_text);
    for (index, hunk) in hunks.iter().enumerate() {
        let old = normalize_lf(&hunk.old_text);
        let new = normalize_lf(&hunk.new_text);
        let offsets = matching_offsets(&updated, &old);
        if offsets.is_empty() {
            return Err(ToolLoopError::new("target_not_found", Some(path), true)
                .detail("hunkIndex", index)
                .detail("nearestCandidates", json!(nearest_candidates(&updated, &old))));
        }
        let occurrence = match hunk.occurrence {
            Some(value) if value > 0 && value <= offsets.len() => value - 1,
            Some(value) => {
                return Err(ToolLoopError::new("invalid_range", Some(path), false)
                    .detail("occurrence", value)
                    .detail("matchCount", offsets.len()));
            }
            None if offsets.len() == 1 => 0,
            None => {
                return Err(ToolLoopError::new("ambiguous_match", Some(path), true)
                    .detail("matchCount", offsets.len()));
            }
        };
        let offset = offsets[occurrence];
        updated.replace_range(offset..offset + old.len(), &new);
    }
    Ok(encode_line_endings(&updated, line_ending))
}

fn temp_path_for(path: &Path) -> PathBuf {
    let name = path.file_name().and_then(|value| value.to_str()).unwrap_or("file");
    path.with_file_name(format!(".{name}.codedweller-{}.tmp", Uuid::new_v4()))
}

fn stage_file(path: &Path, bytes: &[u8]) -> Result<PathBuf, ToolLoopError> {
    let parent = path.parent().ok_or_else(|| {
        ToolLoopError::new("invalid_range", Some(path), false)
            .detail("reason", "target has no parent directory")
    })?;
    fs::create_dir_all(parent).map_err(|error| {
        ToolLoopError::new("write_conflict", Some(path), true)
            .detail("rawError", error.to_string())
    })?;
    let temporary = temp_path_for(path);
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&temporary)
        .map_err(|error| {
            ToolLoopError::new("write_conflict", Some(path), true)
                .detail("rawError", error.to_string())
        })?;
    file.write_all(bytes)
        .and_then(|_| file.sync_all())
        .map_err(|error| {
            let _ = fs::remove_file(&temporary);
            ToolLoopError::new("write_conflict", Some(path), true)
                .detail("rawError", error.to_string())
        })?;
    Ok(temporary)
}

#[cfg(windows)]
fn replace_staged(temporary: &Path, target: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };
    let source = temporary.as_os_str().encode_wide().chain(Some(0)).collect::<Vec<_>>();
    let destination = target.as_os_str().encode_wide().chain(Some(0)).collect::<Vec<_>>();
    let ok = unsafe {
        MoveFileExW(
            source.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn replace_staged(temporary: &Path, target: &Path) -> std::io::Result<()> {
    fs::rename(temporary, target)
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), ToolLoopError> {
    let temporary = stage_file(path, bytes)?;
    replace_staged(&temporary, path).map_err(|error| {
        let _ = fs::remove_file(&temporary);
        ToolLoopError::new("write_conflict", Some(path), true)
            .detail("rawError", error.to_string())
    })
}

const PATCH_TRANSACTION_SCHEMA_VERSION: u32 = 3;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum PatchTransactionEntryState {
    Prepared,
    ReplacementStarted,
    Committed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct FilesystemVersionIdentity {
    file_id: String,
    modified: u128,
    changed: u128,
    byte_length: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PatchTransactionEntry {
    target_path: PathBuf,
    backup_path: Option<PathBuf>,
    staged_path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    staged_identity: Option<FileBaseIdentity>,
    original_identity: Option<FileBaseIdentity>,
    original_readonly: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    original_unix_mode: Option<u32>,
    state: PatchTransactionEntryState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    committed_version: Option<FilesystemVersionIdentity>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PatchTransactionJournal {
    schema_version: u32,
    transaction_id: String,
    state: String,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    entries: Vec<PatchTransactionEntry>,
    #[serde(default)]
    restored_paths: Vec<PathBuf>,
    #[serde(default)]
    unrestored_paths: Vec<PathBuf>,
    #[serde(default)]
    untouched_paths: Vec<PathBuf>,
}

#[derive(Debug)]
struct PreparedReplacement {
    path: PathBuf,
    original_bytes: Option<Vec<u8>>,
    updated_bytes: Vec<u8>,
    original_identity: Option<FileBaseIdentity>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PatchCommitResult {
    pub transaction_id: String,
    pub files: Vec<AppliedFilePatch>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FileWriteCommitResult {
    pub transaction_id: String,
    pub before: Option<FileBaseIdentity>,
    pub after: FileBaseIdentity,
}

fn transaction_journal_path(directory: &Path) -> PathBuf {
    directory.join("journal.json")
}

fn write_new_synced(path: &Path, bytes: &[u8]) -> Result<(), ToolLoopError> {
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(path)
        .map_err(|error| {
            ToolLoopError::new("transaction_prepare_failed", Some(path), true)
                .detail("rawError", error.to_string())
        })?;
    file.write_all(bytes).and_then(|_| file.sync_all()).map_err(|error| {
        ToolLoopError::new("transaction_prepare_failed", Some(path), true)
            .detail("rawError", error.to_string())
    })
}

fn persist_transaction_journal(
    directory: &Path,
    journal: &PatchTransactionJournal,
) -> Result<(), ToolLoopError> {
    let encoded = serde_json::to_vec_pretty(journal).map_err(|error| {
        ToolLoopError::new("transaction_journal_failed", Some(directory), true)
            .detail("rawError", error.to_string())
    })?;
    atomic_write(&transaction_journal_path(directory), &encoded).map_err(|error| {
        ToolLoopError::new("transaction_journal_failed", Some(directory), true)
            .detail("cause", serde_json::to_value(error).unwrap_or(Value::Null))
    })
}

#[cfg(unix)]
fn unix_mode(metadata: &fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    Some(metadata.permissions().mode())
}

#[cfg(not(unix))]
fn unix_mode(_metadata: &fs::Metadata) -> Option<u32> {
    None
}

fn apply_recorded_permissions(
    path: &Path,
    readonly: bool,
    mode: Option<u32>,
) -> std::io::Result<()> {
    let metadata = fs::metadata(path)?;
    let mut permissions = metadata.permissions();
    permissions.set_readonly(readonly);
    #[cfg(unix)]
    if let Some(mode) = mode {
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    fs::set_permissions(path, permissions)
}

fn make_target_replaceable(path: &Path) -> std::io::Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let metadata = fs::metadata(path)?;
    if metadata.permissions().readonly() {
        let mut permissions = metadata.permissions();
        permissions.set_readonly(false);
        fs::set_permissions(path, permissions)?;
    }
    Ok(())
}

fn identity_matches(path: &Path, expected: &FileBaseIdentity) -> bool {
    file_identity(path)
        .map(|actual| {
            actual.sha256 == expected.sha256 && actual.byte_length == expected.byte_length
        })
        .unwrap_or(false)
}

#[cfg(windows)]
fn filesystem_version_identity(path: &Path) -> Result<FilesystemVersionIdentity, String> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    };
    let file = fs::OpenOptions::new()
        .read(true)
        .open(path)
        .map_err(|error| error.to_string())?;
    let mut information = unsafe { std::mem::zeroed::<BY_HANDLE_FILE_INFORMATION>() };
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut information) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    let file_index = ((information.nFileIndexHigh as u64) << 32)
        | information.nFileIndexLow as u64;
    let modified = ((information.ftLastWriteTime.dwHighDateTime as u128) << 32)
        | information.ftLastWriteTime.dwLowDateTime as u128;
    let changed = ((information.ftCreationTime.dwHighDateTime as u128) << 32)
        | information.ftCreationTime.dwLowDateTime as u128;
    let byte_length = ((information.nFileSizeHigh as u64) << 32)
        | information.nFileSizeLow as u64;
    Ok(FilesystemVersionIdentity {
        file_id: format!("{}:{file_index}", information.dwVolumeSerialNumber),
        modified,
        changed,
        byte_length,
    })
}

#[cfg(unix)]
fn filesystem_version_identity(path: &Path) -> Result<FilesystemVersionIdentity, String> {
    use std::os::unix::fs::MetadataExt;
    let metadata = fs::metadata(path).map_err(|error| error.to_string())?;
    let modified = (metadata.mtime() as i128)
        .saturating_mul(1_000_000_000)
        .saturating_add(metadata.mtime_nsec() as i128) as u128;
    let changed = (metadata.ctime() as i128)
        .saturating_mul(1_000_000_000)
        .saturating_add(metadata.ctime_nsec() as i128) as u128;
    Ok(FilesystemVersionIdentity {
        file_id: format!("{}:{}", metadata.dev(), metadata.ino()),
        modified,
        changed,
        byte_length: metadata.len(),
    })
}

#[cfg(not(any(windows, unix)))]
fn filesystem_version_identity(_path: &Path) -> Result<FilesystemVersionIdentity, String> {
    Err("filesystem version identity is unavailable on this platform".to_string())
}

fn committed_version_matches(entry: &PatchTransactionEntry) -> Result<bool, String> {
    let expected = entry
        .committed_version
        .as_ref()
        .ok_or_else(|| "committed filesystem version identity is missing".to_string())?;
    filesystem_version_identity(&entry.target_path).map(|actual| actual == *expected)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RollbackDisposition {
    Restored,
    AlreadyOriginal,
    UntouchedExternal,
}

fn restore_transaction_entry(entry: &PatchTransactionEntry) -> Result<RollbackDisposition, String> {
    let original_matches = match entry.original_identity.as_ref() {
        Some(original) => identity_matches(&entry.target_path, original),
        None => !entry.target_path.exists(),
    };
    if original_matches {
        return Ok(RollbackDisposition::AlreadyOriginal);
    }
    match entry.state {
        PatchTransactionEntryState::Prepared => {
            return Ok(RollbackDisposition::UntouchedExternal);
        }
        PatchTransactionEntryState::ReplacementStarted => {
            return Err(format!(
                "replacement ownership is ambiguous; preserving live target: {}",
                entry.target_path.display()
            ));
        }
        PatchTransactionEntryState::Committed => {}
    }
    match committed_version_matches(entry) {
        Ok(true) => {}
        Ok(false) => {
            return Err(format!(
                "target filesystem version changed after transaction replacement: {}",
                entry.target_path.display()
            ));
        }
        Err(error) => {
            return Err(format!(
                "cannot prove transaction ownership of {}: {error}",
                entry.target_path.display()
            ));
        }
    }
    match (&entry.original_identity, &entry.backup_path) {
        (Some(expected), Some(backup_path)) => {
            let bytes = fs::read(backup_path)
                .map_err(|error| format!("read backup {}: {error}", backup_path.display()))?;
            make_target_replaceable(&entry.target_path).map_err(|error| {
                format!("make target replaceable {}: {error}", entry.target_path.display())
            })?;
            atomic_write(&entry.target_path, &bytes).map_err(|error| error.to_string())?;
            apply_recorded_permissions(
                &entry.target_path,
                entry.original_readonly,
                entry.original_unix_mode,
            )
            .map_err(|error| format!("restore permissions {}: {error}", entry.target_path.display()))?;
            if identity_matches(&entry.target_path, expected) {
                Ok(RollbackDisposition::Restored)
            } else {
                Err(format!(
                    "restored identity does not match {}",
                    entry.target_path.display()
                ))
            }
        }
        (None, None) => {
            if entry.target_path.exists() {
                make_target_replaceable(&entry.target_path).map_err(|error| error.to_string())?;
                fs::remove_file(&entry.target_path).map_err(|error| error.to_string())?;
            }
            if entry.target_path.exists() {
                Err(format!("created target still exists: {}", entry.target_path.display()))
            } else {
                Ok(RollbackDisposition::Restored)
            }
        }
        _ => Err("transaction journal has inconsistent backup metadata".to_string()),
    }
}

fn rollback_transaction(
    directory: &Path,
    journal: &mut PatchTransactionJournal,
    cause: &str,
) -> ToolLoopError {
    journal.state = "rollingBack".to_string();
    journal.updated_at = Utc::now();
    let _ = persist_transaction_journal(directory, journal);
    let mut restored = Vec::new();
    let mut unrestored = Vec::new();
    let mut untouched = Vec::new();
    let mut restoration_errors = BTreeMap::new();
    for entry in journal.entries.iter().rev() {
        match restore_transaction_entry(entry) {
            Ok(RollbackDisposition::Restored) => {
                restored.push(entry.target_path.to_string_lossy().to_string())
            }
            Ok(RollbackDisposition::AlreadyOriginal | RollbackDisposition::UntouchedExternal) => {
                untouched.push(entry.target_path.to_string_lossy().to_string())
            }
            Err(error) => {
                let path = entry.target_path.to_string_lossy().to_string();
                restoration_errors.insert(path.clone(), error);
                unrestored.push(path);
            }
        }
    }
    journal.restored_paths = restored.iter().map(PathBuf::from).collect();
    journal.unrestored_paths = unrestored.iter().map(PathBuf::from).collect();
    journal.untouched_paths = untouched.iter().map(PathBuf::from).collect();
    journal.updated_at = Utc::now();
    if unrestored.is_empty() {
        journal.state = "rolledBackVerified".to_string();
        let journal_persisted = persist_transaction_journal(directory, journal).is_ok();
        if journal_persisted {
            let _ = fs::remove_dir_all(directory);
        }
        ToolLoopError::new("write_conflict", None, true)
            .detail("rawError", cause)
            .detail("transactionId", journal.transaction_id.clone())
            .detail("transactionRolledBack", true)
            .detail("restoredFiles", json!(restored))
            .detail("untouchedFiles", json!(untouched))
    } else {
        journal.state = "partialRollback".to_string();
        let _ = persist_transaction_journal(directory, journal);
        ToolLoopError::new("partial_rollback", None, false)
            .detail("rawError", cause)
            .detail("transactionId", journal.transaction_id.clone())
            .detail("transactionRolledBack", false)
            .detail("restoredFiles", json!(restored))
            .detail("untouchedFiles", json!(untouched))
            .detail("unrestoredFiles", json!(unrestored))
            .detail("restorationErrors", json!(restoration_errors))
            .detail("recoveryArtifacts", directory.to_string_lossy().to_string())
    }
}

fn commit_replacements(
    transaction_store: &Path,
    replacements: &[PreparedReplacement],
) -> Result<String, ToolLoopError> {
    fs::create_dir_all(transaction_store).map_err(|error| {
        ToolLoopError::new("transaction_prepare_failed", Some(transaction_store), true)
            .detail("rawError", error.to_string())
    })?;
    let transaction_id = Uuid::new_v4().to_string();
    let directory = transaction_store.join(&transaction_id);
    fs::create_dir(&directory).map_err(|error| {
        ToolLoopError::new("transaction_prepare_failed", Some(&directory), true)
            .detail("rawError", error.to_string())
    })?;
    let mut entries = Vec::with_capacity(replacements.len());
    for (index, replacement) in replacements.iter().enumerate() {
        let backup_path = replacement.original_bytes.as_ref().map(|_| directory.join(format!("{index}.backup")));
        if let (Some(bytes), Some(path)) = (&replacement.original_bytes, &backup_path) {
            if let Err(error) = write_new_synced(path, bytes) {
                let _ = fs::remove_dir_all(&directory);
                return Err(error);
            }
        }
        let staged_path = directory.join(format!("{index}.staged"));
        if let Err(error) = write_new_synced(&staged_path, &replacement.updated_bytes) {
            let _ = fs::remove_dir_all(&directory);
            return Err(error);
        }
        let metadata = fs::metadata(&replacement.path).ok();
        let readonly = metadata.as_ref().map(|value| value.permissions().readonly()).unwrap_or(false);
        let mode = metadata.as_ref().and_then(unix_mode);
        if metadata.is_some() {
            if let Err(error) = apply_recorded_permissions(&staged_path, readonly, mode) {
                let _ = fs::remove_dir_all(&directory);
                return Err(ToolLoopError::new("transaction_prepare_failed", Some(&staged_path), true)
                    .detail("rawError", error.to_string()));
            }
        }
        entries.push(PatchTransactionEntry {
            target_path: replacement.path.clone(),
            backup_path,
            staged_path,
            staged_identity: Some(identity_for_new_bytes(&replacement.updated_bytes)),
            original_identity: replacement.original_identity.clone(),
            original_readonly: readonly,
            original_unix_mode: mode,
            state: PatchTransactionEntryState::Prepared,
            committed_version: None,
        });
    }
    let mut journal = PatchTransactionJournal {
        schema_version: PATCH_TRANSACTION_SCHEMA_VERSION,
        transaction_id: transaction_id.clone(),
        state: "prepared".to_string(),
        created_at: Utc::now(),
        updated_at: Utc::now(),
        entries,
        restored_paths: Vec::new(),
        unrestored_paths: Vec::new(),
        untouched_paths: Vec::new(),
    };
    if let Err(error) = persist_transaction_journal(&directory, &journal) {
        let _ = fs::remove_dir_all(&directory);
        return Err(error);
    }
    journal.state = "committing".to_string();
    journal.updated_at = Utc::now();
    persist_transaction_journal(&directory, &journal)?;

    for index in 0..replacements.len() {
        let replacement = &replacements[index];
        let current_matches = match &replacement.original_identity {
            Some(expected) => identity_matches(&replacement.path, expected),
            None => !replacement.path.exists(),
        };
        if !current_matches {
            return Err(rollback_transaction(&directory, &mut journal, "target changed after transaction preparation"));
        }
        journal.entries[index].state = PatchTransactionEntryState::ReplacementStarted;
        journal.updated_at = Utc::now();
        persist_transaction_journal(&directory, &journal)?;
        if let Err(error) = make_target_replaceable(&replacement.path)
            .and_then(|_| replace_staged(&journal.entries[index].staged_path, &replacement.path))
        {
            return Err(rollback_transaction(&directory, &mut journal, &error.to_string()));
        }
        let expected_updated = identity_for_new_bytes(&replacement.updated_bytes);
        if !identity_matches(&replacement.path, &expected_updated) {
            return Err(rollback_transaction(
                &directory,
                &mut journal,
                "replacement completed but final content identity did not match staged bytes",
            ));
        }
        if replacement.original_identity.is_some() {
            let entry = &journal.entries[index];
            if let Err(error) = apply_recorded_permissions(
                &replacement.path,
                entry.original_readonly,
                entry.original_unix_mode,
            ) {
                return Err(rollback_transaction(
                    &directory,
                    &mut journal,
                    &format!("preserve target permissions: {error}"),
                ));
            }
        }
        let committed_version = filesystem_version_identity(&replacement.path).map_err(|error| {
            rollback_transaction(
                &directory,
                &mut journal,
                &format!("capture committed filesystem version: {error}"),
            )
        })?;
        journal.entries[index].committed_version = Some(committed_version);
        journal.entries[index].state = PatchTransactionEntryState::Committed;
        journal.updated_at = Utc::now();
        if let Err(error) = persist_transaction_journal(&directory, &journal) {
            journal.entries[index].state = PatchTransactionEntryState::ReplacementStarted;
            journal.entries[index].committed_version = None;
            return Err(rollback_transaction(&directory, &mut journal, &error.to_string()));
        }
    }
    journal.state = "committed".to_string();
    journal.updated_at = Utc::now();
    persist_transaction_journal(&directory, &journal)?;
    let _ = fs::remove_dir_all(&directory);
    Ok(transaction_id)
}

pub(crate) fn commit_prepared_patches(
    transaction_store: &Path,
    prepared: Vec<PreparedPatch>,
) -> Result<PatchCommitResult, ToolLoopError> {
    if prepared.is_empty() {
        return Err(ToolLoopError::new("invalid_range", None, false)
            .detail("reason", "patch transaction must contain at least one file"));
    }
    let mut seen = HashSet::new();
    for item in &prepared {
        if !seen.insert(item.path.clone()) {
            return Err(ToolLoopError::new("write_conflict", Some(&item.path), false)
                .detail("reason", "the same file appears more than once in one transaction"));
        }
        let current = file_identity(&item.path)?;
        if current.sha256 != item.result.before.sha256
            || current.byte_length != item.result.before.byte_length
        {
            return Err(ToolLoopError::new("stale_base", Some(&item.path), true)
                .detail("expectedSha256", item.result.before.sha256.clone())
                .detail("actualSha256", current.sha256));
        }
    }

    let replacements = prepared
        .iter()
        .map(|item| PreparedReplacement {
            path: item.path.clone(),
            original_bytes: Some(item.original_bytes.clone()),
            updated_bytes: item.updated_bytes.clone(),
            original_identity: Some(item.result.before.clone()),
        })
        .collect::<Vec<_>>();
    let transaction_id = commit_replacements(transaction_store, &replacements)?;
    Ok(PatchCommitResult {
        transaction_id,
        files: prepared.into_iter().map(|item| item.result).collect(),
    })
}

pub(crate) fn apply_file_patches(
    root: &Path,
    transaction_store: &Path,
    patches: Vec<FilePatch>,
) -> Result<PatchCommitResult, ToolLoopError> {
    let mut prepared = Vec::with_capacity(patches.len());
    for patch in &patches {
        let path = resolve_inside_root(root, &patch.path)?;
        prepared.push(prepare_patch(&path, patch)?);
    }
    commit_prepared_patches(transaction_store, prepared)
}

pub(crate) fn commit_file_bytes(
    transaction_store: &Path,
    path: &Path,
    bytes: Vec<u8>,
    expected: Option<&FileBaseIdentity>,
    create_if_missing: bool,
) -> Result<FileWriteCommitResult, ToolLoopError> {
    let before = if path.exists() {
        let actual = file_identity(path)?;
        let expected = expected.ok_or_else(|| {
            ToolLoopError::new("expected_base_required", Some(path), true)
                .detail("reason", "existing files require expectedBase")
        })?;
        check_expected_base(path, &actual, Some(expected))?;
        Some(actual)
    } else {
        if !create_if_missing {
            return Err(ToolLoopError::new("create_not_allowed", Some(path), true)
                .detail("reason", "new files require createIfMissing: true"));
        }
        if expected.is_some() {
            return Err(ToolLoopError::new("stale_base", Some(path), true)
                .detail("actualSha256", "missing"));
        }
        None
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            ToolLoopError::new("write_conflict", Some(path), true)
                .detail("rawError", error.to_string())
        })?;
    }
    let after = identity_for_new_bytes(&bytes);
    let replacement = PreparedReplacement {
        path: path.to_path_buf(),
        original_bytes: if before.is_some() { Some(fs::read(path).map_err(|error| {
            ToolLoopError::new("read_failed", Some(path), true).detail("rawError", error.to_string())
        })?) } else { None },
        updated_bytes: bytes,
        original_identity: before.clone(),
    };
    let transaction_id = commit_replacements(transaction_store, &[replacement])?;
    Ok(FileWriteCommitResult { transaction_id, before, after })
}

pub(crate) fn recover_incomplete_transactions(
    paths: &crate::paths::CodeDwellerPaths,
) -> Result<(), ToolLoopError> {
    let store = paths.cache.join("tool-loop").join("transactions");
    if !store.exists() {
        return Ok(());
    }
    let directories = fs::read_dir(&store).map_err(|error| {
        ToolLoopError::new("transaction_recovery_failed", Some(&store), false)
            .detail("rawError", error.to_string())
    })?;
    let mut failures = Vec::new();
    for entry in directories.flatten() {
        let directory = entry.path();
        if !directory.is_dir() {
            continue;
        }
        let journal_path = transaction_journal_path(&directory);
        let mut journal = match fs::read(&journal_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<PatchTransactionJournal>(&bytes).ok())
        {
            Some(journal) => journal,
            None => {
                failures.push(json!({"directory":directory,"reason":"missing or invalid journal"}));
                continue;
            }
        };
        if journal.schema_version != PATCH_TRANSACTION_SCHEMA_VERSION {
            failures.push(json!({"directory":directory,"reason":"unsupported journal schema"}));
            continue;
        }
        if matches!(journal.state.as_str(), "committed" | "rolledBackVerified") {
            let _ = fs::remove_dir_all(&directory);
            continue;
        }
        let error = rollback_transaction(&directory, &mut journal, "application interrupted during staged commit");
        if error.code == "partial_rollback" {
            failures.push(serde_json::to_value(error).unwrap_or(Value::Null));
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(ToolLoopError::new("transaction_recovery_failed", Some(&store), false)
            .detail("failures", json!(failures)))
    }
}

pub(crate) fn resolve_inside_root(root: &Path, raw: &str) -> Result<PathBuf, ToolLoopError> {
    let candidate = if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        root.join(raw)
    };
    let normalized = lexical_normalize(&candidate);
    let normalized_root = lexical_normalize(root);
    if !normalized.starts_with(&normalized_root) {
        return Err(ToolLoopError::new("path_outside_project", Some(&candidate), false));
    }
    Ok(normalized)
}

fn lexical_normalize(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ToolCacheKey {
    pub tool: String,
    pub normalized_args_sha256: String,
    pub project_root_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository_tree_hash: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub file_hashes: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment_fingerprint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_policy_fingerprint: Option<String>,
    pub tool_schema_version: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CacheMetadata {
    pub hit: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_attempt_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    pub key_sha256: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub invalidation_basis: Vec<String>,
    pub workspace: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository_fingerprint: Option<String>,
    pub tool_schema_version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_policy_fingerprint: Option<String>,
    pub request_parameters_sha256: String,
}

#[derive(Clone)]
struct CacheEntry {
    value: Value,
    source_attempt_id: Option<String>,
    created_at: String,
    last_access: u64,
    project_root_id: String,
}

static TOOL_CACHE: LazyLock<Mutex<HashMap<String, CacheEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static CACHE_ACCESS_SEQUENCE: LazyLock<Mutex<u64>> = LazyLock::new(|| Mutex::new(0));

struct ValidationInFlight {
    gate: std::sync::Arc<tokio::sync::Mutex<()>>,
    outcome: Mutex<Option<Result<RawValidationCommandEvidence, ToolLoopError>>>,
    participants: std::sync::atomic::AtomicUsize,
}

static VALIDATION_IN_FLIGHT: LazyLock<
    tokio::sync::Mutex<HashMap<String, std::sync::Arc<ValidationInFlight>>>,
> = LazyLock::new(|| tokio::sync::Mutex::new(HashMap::new()));

async fn remove_validation_flight(
    key: &str,
    flight: &std::sync::Arc<ValidationInFlight>,
) {
    let mut in_flight = VALIDATION_IN_FLIGHT.lock().await;
    if flight
        .participants
        .load(std::sync::atomic::Ordering::Acquire)
        == 0
        && in_flight
        .get(key)
        .is_some_and(|existing| std::sync::Arc::ptr_eq(existing, flight))
    {
        in_flight.remove(key);
    }
}

struct ValidationFlightParticipant {
    key: String,
    flight: std::sync::Arc<ValidationInFlight>,
    active: bool,
}

impl ValidationFlightParticipant {
    fn new(key: String, flight: std::sync::Arc<ValidationInFlight>) -> Self {
        Self {
            key,
            flight,
            active: true,
        }
    }

    async fn release(mut self) {
        self.active = false;
        if self
            .flight
            .participants
            .fetch_sub(1, std::sync::atomic::Ordering::AcqRel)
            == 1
        {
            remove_validation_flight(&self.key, &self.flight).await;
        }
    }
}

impl Drop for ValidationFlightParticipant {
    fn drop(&mut self) {
        if !self.active
            || self
                .flight
                .participants
                .fetch_sub(1, std::sync::atomic::Ordering::AcqRel)
                != 1
        {
            return;
        }
        let key = self.key.clone();
        let flight = self.flight.clone();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                remove_validation_flight(&key, &flight).await;
            });
        }
    }
}

pub(crate) fn normalized_args_hash(args: &BTreeMap<String, Value>) -> String {
    let encoded = serde_json::to_vec(args).unwrap_or_default();
    sha256_bytes(&encoded)
}

pub(crate) fn cache_key_hash(key: &ToolCacheKey) -> String {
    sha256_bytes(&serde_json::to_vec(key).unwrap_or_default())
}

pub(crate) fn cache_lookup(
    key: &ToolCacheKey,
    session_key: &str,
) -> Option<(Value, CacheMetadata)> {
    let key_sha256 = cache_key_hash(key);
    let mut cache = TOOL_CACHE.lock().ok()?;
    let mut sequence = CACHE_ACCESS_SEQUENCE.lock().ok()?;
    *sequence = sequence.saturating_add(1);
    let entry = cache.get_mut(&key_sha256)?;
    entry.last_access = *sequence;
    let entry = entry.clone();
    drop(sequence);
    drop(cache);
    let _ = session_key;
    Some((
        entry.value,
        CacheMetadata {
            hit: true,
            source_attempt_id: entry.source_attempt_id,
            created_at: Some(entry.created_at),
            key_sha256,
            invalidation_basis: cache_invalidation_basis(key),
            workspace: key.project_root_id.clone(),
            repository_fingerprint: key.repository_tree_hash.clone(),
            tool_schema_version: key.tool_schema_version,
            effective_policy_fingerprint: key.effective_policy_fingerprint.clone(),
            request_parameters_sha256: key.normalized_args_sha256.clone(),
        },
    ))
}

pub(crate) fn cache_store(
    key: &ToolCacheKey,
    value: &Value,
    source_attempt_id: Option<String>,
) -> CacheMetadata {
    let key_sha256 = cache_key_hash(key);
    let created_at = Utc::now().to_rfc3339();
    if let Ok(mut cache) = TOOL_CACHE.lock() {
        let last_access = CACHE_ACCESS_SEQUENCE
            .lock()
            .map(|mut sequence| {
                *sequence = sequence.saturating_add(1);
                *sequence
            })
            .unwrap_or(0);
        if cache.len() >= MAX_CACHE_ENTRIES {
            if let Some(lru) = cache
                .iter()
                .min_by(|(left_key, left), (right_key, right)| {
                    left.last_access
                        .cmp(&right.last_access)
                        .then_with(|| left_key.cmp(right_key))
                })
                .map(|(key, _)| key.clone())
            {
                cache.remove(&lru);
            }
        }
        cache.insert(
            key_sha256.clone(),
            CacheEntry {
                value: value.clone(),
                source_attempt_id,
                created_at: created_at.clone(),
                last_access,
                project_root_id: key.project_root_id.clone(),
            },
        );
    }
    CacheMetadata {
        hit: false,
        source_attempt_id: None,
        created_at: Some(created_at),
        key_sha256,
        invalidation_basis: cache_invalidation_basis(key),
        workspace: key.project_root_id.clone(),
        repository_fingerprint: key.repository_tree_hash.clone(),
        tool_schema_version: key.tool_schema_version,
        effective_policy_fingerprint: key.effective_policy_fingerprint.clone(),
        request_parameters_sha256: key.normalized_args_sha256.clone(),
    }
}

pub(crate) fn invalidate_workspace_cache(project_root_id: &str) {
    if let Ok(mut cache) = TOOL_CACHE.lock() {
        cache.retain(|_, entry| entry.project_root_id != project_root_id);
    }
}

fn cache_invalidation_basis(key: &ToolCacheKey) -> Vec<String> {
    let mut basis = Vec::new();
    if key.repository_tree_hash.is_some() {
        basis.push("repositoryTreeHash".to_string());
    }
    if !key.file_hashes.is_empty() {
        basis.push("fileHashes".to_string());
    }
    if key.environment_fingerprint.is_some() {
        basis.push("environmentFingerprint".to_string());
    }
    if key.effective_policy_fingerprint.is_some() {
        basis.push("effectivePolicyFingerprint".to_string());
    }
    basis.push("toolSchemaVersion".to_string());
    basis
}

pub(crate) fn value_with_cache_metadata(mut value: Value, metadata: CacheMetadata) -> Value {
    if let Some(object) = value.as_object_mut() {
        object.insert("cache".to_string(), json!(metadata));
    }
    value
}

pub(crate) fn repository_tree_hash(root: &Path) -> Result<String, ToolLoopError> {
    let mut entries = Vec::new();
    let filter_root = root.to_path_buf();
    let walker = WalkBuilder::new(root)
        .hidden(false)
        .ignore(false)
        .git_ignore(false)
        .git_exclude(false)
        .filter_entry(move |entry| {
            if entry.path() == filter_root {
                return true;
            }
            let name = entry.file_name().to_string_lossy();
            !matches!(
                name.as_ref(),
                ".git"
                    | "target"
                    | ".cache"
                    | ".turbo"
                    | ".next"
                    | ".nuxt"
                    | ".vite"
                    | "dist"
                    | "build"
                    | "coverage"
                    | "__pycache__"
            )
        })
        .build();
    let dependency_inputs = HashSet::from([
        "package.json",
        "bun.lock",
        "bun.lockb",
        "package-lock.json",
        "pnpm-lock.yaml",
        "yarn.lock",
    ]);
    for entry in walker.filter_map(Result::ok).filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file())) {
        let path = entry.path();
        let relative = path.strip_prefix(root).unwrap_or(path);
        let inside_dependency_tree = relative
            .components()
            .any(|component| component.as_os_str() == "node_modules");
        if inside_dependency_tree
            && !path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| dependency_inputs.contains(name))
        {
            continue;
        }
        let bytes = fs::read(path).map_err(|error| {
            ToolLoopError::new("repository_fingerprint_failed", Some(path), true)
                .detail("rawError", error.to_string())
        })?;
        entries.push(format!(
            "{}:{}:{}",
            relative.to_string_lossy(),
            bytes.len(),
            sha256_bytes(&bytes)
        ));
    }
    entries.sort();
    Ok(sha256_bytes(entries.join("\n").as_bytes()))
}

pub(crate) fn project_root_id(root: &Path) -> String {
    sha256_bytes(root.to_string_lossy().to_lowercase().as_bytes())
}

pub(crate) fn effective_policy_fingerprint(paths: &crate::paths::CodeDwellerPaths) -> String {
    let mut inputs = Vec::new();
    for name in ["protected-boundary-policy.json", "permissions.json"] {
        let path = paths.config.join(name);
        match fs::read(&path) {
            Ok(bytes) => inputs.push(format!("{name}:{}", sha256_bytes(&bytes))),
            Err(_) => inputs.push(format!("{name}:missing")),
        }
    }
    inputs.push(format!(
        "autonomousForcedDegraded:{}",
        std::env::var("CODE_DWELLER_FORCE_PERMISSION_BROKER_DEGRADED").is_ok()
    ));
    sha256_bytes(inputs.join("\n").as_bytes())
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ToolLoopEfficiencyMetrics {
    pub model_rounds: u64,
    pub tool_calls: u64,
    pub tool_attempts: u64,
    pub tool_batches: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeated_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unique_input_tokens_estimate: Option<u64>,
    pub cache_hits: u64,
    pub duplicate_requests_coalesced: u64,
    pub failed_attempts: u64,
    pub repaired_attempts: u64,
    pub repair_depth_max: u64,
    pub edit_failure_recovery_depth_max: u64,
    pub validation_runs: u64,
    pub duplicate_validation_runs: u64,
    pub plan_reopen_count: u64,
    pub tool_calls_after_displayed_completion: u64,
    pub model_wait_ms: u64,
    pub tool_execution_ms: u64,
    pub permission_wait_ms: u64,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MetricsState {
    metrics: ToolLoopEfficiencyMetrics,
    #[serde(default)]
    model_round_ids: HashSet<String>,
    #[serde(default)]
    batch_ids: HashSet<String>,
    #[serde(default)]
    attempt_depths: HashMap<String, u64>,
    #[serde(default)]
    edit_attempt_depths: HashMap<String, u64>,
    #[serde(default)]
    displayed_completion: bool,
    #[serde(default)]
    model_wait_observed: bool,
    #[serde(default)]
    permission_tracking_observed: bool,
}

static METRICS: LazyLock<Mutex<HashMap<String, MetricsState>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(crate) struct AttemptTimer {
    pub started: Instant,
    session_key: String,
    paths: crate::paths::CodeDwellerPaths,
    permission_wait_ms_at_start: u64,
    permission_timing: std::sync::Arc<Mutex<(Option<String>, Option<String>)>>,
}

pub(crate) struct PermissionTimer {
    started: Instant,
    session_key: String,
    timing: std::sync::Arc<Mutex<(Option<String>, Option<String>)>>,
}

pub(crate) struct ModelWaitTimer {
    started: Instant,
    session_key: String,
    paths: crate::paths::CodeDwellerPaths,
}

fn metrics_path(paths: &crate::paths::CodeDwellerPaths, session_key: &str) -> PathBuf {
    paths
        .cache
        .join("tool-loop")
        .join("metrics")
        .join(format!("{}.json", sha256_bytes(session_key.as_bytes())))
}

fn read_metrics_state(
    paths: &crate::paths::CodeDwellerPaths,
    session_key: &str,
) -> MetricsState {
    fs::read(metrics_path(paths, session_key))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn persist_metrics_state(
    paths: &crate::paths::CodeDwellerPaths,
    session_key: &str,
    state: &MetricsState,
) {
    let path = metrics_path(paths, session_key);
    let Some(parent) = path.parent() else { return; };
    if fs::create_dir_all(parent).is_err() {
        return;
    }
    if let Ok(bytes) = serde_json::to_vec_pretty(state) {
        let _ = atomic_write(&path, &bytes);
    }
}

fn ensure_metrics_loaded<'a>(
    states: &'a mut HashMap<String, MetricsState>,
    paths: &crate::paths::CodeDwellerPaths,
    session_key: &str,
) -> &'a mut MetricsState {
    if !states.contains_key(session_key) {
        states.insert(session_key.to_string(), read_metrics_state(paths, session_key));
    }
    states.get_mut(session_key).expect("metrics state inserted")
}

impl Drop for PermissionTimer {
    fn drop(&mut self) {
        if let Ok(mut timing) = self.timing.lock() {
            timing.1 = Some(Utc::now().to_rfc3339());
        }
        if let Ok(mut states) = METRICS.lock() {
            states
                .entry(self.session_key.clone())
                .or_default()
                .metrics
                .permission_wait_ms += self.started.elapsed().as_millis() as u64;
        }
    }
}

impl Drop for ModelWaitTimer {
    fn drop(&mut self) {
        if let Ok(mut states) = METRICS.lock() {
            let state = ensure_metrics_loaded(&mut states, &self.paths, &self.session_key);
            state.metrics.model_wait_ms = state
                .metrics
                .model_wait_ms
                .saturating_add(self.started.elapsed().as_millis() as u64);
            state.model_wait_observed = true;
            persist_metrics_state(&self.paths, &self.session_key, state);
        }
    }
}

pub(crate) fn record_permission_wait_started(
    session_key: &str,
    attempt: &AttemptTimer,
) -> PermissionTimer {
    if let Ok(mut timing) = attempt.permission_timing.lock() {
        timing.0 = Some(Utc::now().to_rfc3339());
    }
    PermissionTimer {
        started: Instant::now(),
        session_key: session_key.to_string(),
        timing: attempt.permission_timing.clone(),
    }
}

pub(crate) fn record_model_wait_started(
    paths: &crate::paths::CodeDwellerPaths,
    session_key: &str,
) -> ModelWaitTimer {
    ModelWaitTimer {
        started: Instant::now(),
        session_key: session_key.to_string(),
        paths: paths.clone(),
    }
}

pub(crate) fn record_attempt_started(
    paths: &crate::paths::CodeDwellerPaths,
    session_key: &str,
    model_round_id: Option<&str>,
    tool_batch_id: Option<&str>,
    tool: &str,
    _args_hash: &str,
    attempt_id: &str,
    parent_attempt_id: Option<&str>,
) -> AttemptTimer {
    let mut permission_wait_ms_at_start = 0;
    if let Ok(mut states) = METRICS.lock() {
        let state = ensure_metrics_loaded(&mut states, paths, session_key);
        permission_wait_ms_at_start = state.metrics.permission_wait_ms;
        state.metrics.tool_calls += 1;
        state.metrics.tool_attempts += 1;
        state.permission_tracking_observed = true;
        if state.displayed_completion {
            state.metrics.tool_calls_after_displayed_completion += 1;
        }
        if let Some(id) = model_round_id {
            if state.model_round_ids.insert(id.to_string()) {
                state.metrics.model_rounds += 1;
            }
        }
        if let Some(id) = tool_batch_id {
            if state.batch_ids.insert(id.to_string()) {
                state.metrics.tool_batches += 1;
            }
        }
        let depth = parent_attempt_id
            .and_then(|parent| state.attempt_depths.get(parent).copied())
            .map(|depth| depth.saturating_add(1))
            .unwrap_or(0);
        state.attempt_depths.insert(attempt_id.to_string(), depth);
        state.metrics.repair_depth_max = state.metrics.repair_depth_max.max(depth);
        if matches!(tool, "edit_file" | "apply_patch" | "write_file" | "write_file_chunked") {
            let edit_depth = parent_attempt_id
                .and_then(|parent| state.edit_attempt_depths.get(parent).copied())
                .map(|depth| depth.saturating_add(1))
                .unwrap_or(0);
            state.edit_attempt_depths.insert(attempt_id.to_string(), edit_depth);
            state.metrics.edit_failure_recovery_depth_max =
                state.metrics.edit_failure_recovery_depth_max.max(edit_depth);
        }
    }
    AttemptTimer {
        started: Instant::now(),
        session_key: session_key.to_string(),
        paths: paths.clone(),
        permission_wait_ms_at_start,
        permission_timing: std::sync::Arc::new(Mutex::new((None, None))),
    }
}

pub(crate) fn attempt_permission_timing(
    timer: &AttemptTimer,
) -> (Option<String>, Option<String>) {
    timer
        .permission_timing
        .lock()
        .map(|value| value.clone())
        .unwrap_or((None, None))
}

pub(crate) fn record_attempt_finished(timer: AttemptTimer, ok: bool, repaired: bool) {
    if let Ok(mut states) = METRICS.lock() {
        let state = ensure_metrics_loaded(&mut states, &timer.paths, &timer.session_key);
        let total_ms = timer.started.elapsed().as_millis() as u64;
        let permission_ms = state
            .metrics
            .permission_wait_ms
            .saturating_sub(timer.permission_wait_ms_at_start);
        state.metrics.tool_execution_ms += total_ms.saturating_sub(permission_ms);
        if !ok {
            state.metrics.failed_attempts += 1;
        }
        if repaired {
            state.metrics.repaired_attempts += 1;
        }
        persist_metrics_state(&timer.paths, &timer.session_key, state);
    }
}

pub(crate) fn attempt_elapsed(timer: &AttemptTimer) -> (u64, u64, u64) {
    let total_ms = timer.started.elapsed().as_millis() as u64;
    let permission_wait_ms = METRICS
        .lock()
        .ok()
        .and_then(|states| states.get(&timer.session_key).map(|state| state.metrics.permission_wait_ms))
        .unwrap_or(timer.permission_wait_ms_at_start)
        .saturating_sub(timer.permission_wait_ms_at_start);
    (
        total_ms,
        permission_wait_ms,
        total_ms.saturating_sub(permission_wait_ms),
    )
}

pub(crate) fn record_cache_hit(session_key: &str) {
    if let Ok(mut states) = METRICS.lock() {
        states.entry(session_key.to_string()).or_default().metrics.cache_hits += 1;
    }
}

fn record_duplicate_coalesced(session_key: &str) {
    if let Ok(mut states) = METRICS.lock() {
        states
            .entry(session_key.to_string())
            .or_default()
            .metrics
            .duplicate_requests_coalesced += 1;
    }
}

fn record_validation_run(session_key: &str, cache_hit: bool) {
    if let Ok(mut states) = METRICS.lock() {
        let metrics = &mut states.entry(session_key.to_string()).or_default().metrics;
        metrics.validation_runs += 1;
        if cache_hit {
            metrics.duplicate_validation_runs += 1;
        }
    }
}

pub(crate) fn record_plan_reopened(
    paths: &crate::paths::CodeDwellerPaths,
    session_key: &str,
) {
    if let Ok(mut states) = METRICS.lock() {
        let state = ensure_metrics_loaded(&mut states, paths, session_key);
        state.metrics.plan_reopen_count += 1;
        persist_metrics_state(paths, session_key, state);
    }
}

pub(crate) fn record_displayed_completion(
    paths: &crate::paths::CodeDwellerPaths,
    session_key: &str,
) {
    if let Ok(mut states) = METRICS.lock() {
        let state = ensure_metrics_loaded(&mut states, paths, session_key);
        state.displayed_completion = true;
        persist_metrics_state(paths, session_key, state);
    }
}

pub(crate) fn runtime_doctor_report(
    paths: &crate::paths::CodeDwellerPaths,
    session_key: &str,
) -> Value {
    let metrics = METRICS
        .lock()
        .ok()
        .map(|mut states| ensure_metrics_loaded(&mut states, paths, session_key).clone())
        .unwrap_or_else(|| read_metrics_state(paths, session_key));
    let mut findings = Vec::new();
    findings.push(format!(
        "This run used {} tool calls across {} model rounds.",
        metrics.metrics.tool_calls, metrics.metrics.model_rounds
    ));
    if metrics.metrics.failed_attempts > 0 {
        findings.push(format!(
            "{} tool attempts failed and required recovery.",
            metrics.metrics.failed_attempts
        ));
    }
    if metrics.metrics.cache_hits > 0 {
        findings.push(format!(
            "{} duplicate operations reused verified cached results.",
            metrics.metrics.cache_hits
        ));
    }
    if metrics.metrics.tool_calls_after_displayed_completion > 0 {
        findings.push(format!(
            "{} calls occurred after the plan was displayed as complete.",
            metrics.metrics.tool_calls_after_displayed_completion
        ));
    }
    let mut metric_status = BTreeMap::new();
    for name in [
        "modelRounds", "toolCalls", "toolAttempts", "toolBatches", "cacheHits",
        "duplicateRequestsCoalesced", "failedAttempts", "repairedAttempts", "repairDepthMax",
        "editFailureRecoveryDepthMax", "validationRuns", "duplicateValidationRuns",
        "planReopenCount", "toolCallsAfterDisplayedCompletion", "toolExecutionMs",
        "permissionWaitMs",
    ] {
        metric_status.insert(name, "measured");
    }
    metric_status.insert("repeatedInputTokens", "unavailable");
    metric_status.insert("uniqueInputTokensEstimate", "unavailable");
    metric_status.insert(
        "modelWaitMs",
        if metrics.model_wait_observed { "measured" } else { "unavailable" },
    );
    if !metrics.model_wait_observed {
        findings.push("Model wait timing is unavailable for this session; Runtime Doctor cannot conclude the run is healthy.".to_string());
    }
    findings.push("Repeated and unique input token metrics are unavailable because no authoritative per-round token-accounting source is recorded.".to_string());
    json!({
        "toolLoopEfficiency": metrics.metrics,
        "metricStatus": metric_status,
        "overallStatus": "incomplete",
        "findings": findings,
        "meanings": {
            "authoritativeContextUsed": "current model-facing context occupancy",
            "sessionProcessedTokens": "cumulative model work; repeated payloads remain counted",
            "toolLoopEfficiency": "progress, repetition, recovery, cache, and latency diagnostics"
        }
    })
}

#[tauri::command]
pub(crate) fn tool_loop_runtime_doctor(
    paths: tauri::State<'_, crate::paths::CodeDwellerPaths>,
    session_id: Option<String>,
) -> Value {
    runtime_doctor_report(&paths, session_id.as_deref().unwrap_or("unscoped"))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProjectValidationManifest {
    pub version: u32,
    #[serde(default)]
    pub package_manager: Option<PackageManager>,
    #[serde(default)]
    pub rust: Option<RustValidationPolicy>,
    pub commands: Vec<ValidationCommand>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PackageManager {
    Bun,
    Npm,
    Pnpm,
    Yarn,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RustValidationPolicy {
    #[serde(default)]
    pub edition: Option<String>,
    #[serde(default)]
    pub cargo_locked: Option<bool>,
    #[serde(default)]
    pub formatting_policy: Option<FormattingPolicy>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FormattingPolicy {
    CheckOnly,
    TargetedFiles,
    Disabled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ValidationCommand {
    pub id: String,
    pub label: String,
    pub argv: Vec<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    pub scope: ValidationScope,
    pub mandatory: bool,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    pub run_when: Vec<ValidationTrigger>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ValidationScope {
    Targeted,
    Package,
    Workspace,
    FullSuite,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum ValidationTrigger {
    FilesMatch { globs: Vec<String> },
    Always,
    Manual,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ValidateProjectRequest {
    #[serde(default)]
    pub changed_files: Vec<String>,
    #[serde(default)]
    pub include_full_suite: bool,
    #[serde(default)]
    pub command_ids: Vec<String>,
    #[serde(default)]
    pub capture_baseline: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum VerificationOutcomeStatus {
    Passed,
    Failed,
    PreExistingFailure,
    Skipped,
    Blocked,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawValidationCommandEvidence {
    evidence_id: String,
    success: bool,
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
    duration_ms: u64,
    cache: CacheMetadata,
    executable: String,
    argv: Vec<String>,
    cwd: String,
    source_manifest: String,
    risk_classification: String,
    pre_repository_fingerprint: String,
    post_repository_fingerprint: String,
    pre_environment_fingerprint: String,
    post_environment_fingerprint: String,
    stdout_truncated: bool,
    stderr_truncated: bool,
    termination: ProcessTerminationEvidence,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ValidationCommandResult {
    pub id: String,
    pub label: String,
    pub mandatory: bool,
    pub outcome: VerificationOutcomeStatus,
    pub evidence_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baseline_evidence_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub explanation: Option<String>,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u64,
    pub cache: CacheMetadata,
    pub executable: String,
    pub argv: Vec<String>,
    pub cwd: String,
    pub source_manifest: String,
    pub risk_classification: String,
    pub repository_fingerprint: String,
    pub post_repository_fingerprint: String,
    pub environment_fingerprint: String,
    pub post_environment_fingerprint: String,
    #[serde(default)]
    pub stdout_truncated: bool,
    #[serde(default)]
    pub stderr_truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub termination: Option<ProcessTerminationEvidence>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProcessTerminationEvidence {
    pub requested: bool,
    pub process_id: Option<u32>,
    pub tree_termination_attempted: bool,
    pub tree_termination_succeeded: bool,
    pub child_reaped: bool,
    pub exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BaselineRecord {
    evidence_id: String,
    failure_fingerprint: String,
    environment_fingerprint: String,
    repository_fingerprint: String,
    lineage_id: String,
    captured_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DurableValidationState {
    version: u32,
    workspace: String,
    workspace_root: String,
    lineage_id: String,
    lineage_origin_fingerprint: String,
    mutation_count: u64,
    repository_fingerprint: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    validated_repository_fingerprint: Option<String>,
    status: String,
    reason: String,
    manifest_fingerprint: String,
    effective_policy_fingerprint: String,
    environment_fingerprint: String,
    #[serde(default)]
    environment_binding_fingerprint: String,
    #[serde(default)]
    commands: Vec<ValidationCommandResult>,
    #[serde(default)]
    baselines: BTreeMap<String, BaselineRecord>,
    updated_at: String,
}

fn validation_state_directory(paths: &crate::paths::CodeDwellerPaths) -> PathBuf {
    paths.cache.join("tool-loop").join("validation")
}

fn validation_state_path(
    paths: &crate::paths::CodeDwellerPaths,
    root: &Path,
) -> PathBuf {
    validation_state_directory(paths).join(format!("{}.json", project_root_id(root)))
}

fn read_validation_state(
    paths: &crate::paths::CodeDwellerPaths,
    root: &Path,
) -> Result<Option<DurableValidationState>, ToolLoopError> {
    let path = validation_state_path(paths, root);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(ToolLoopError::new("validation_state_read_failed", Some(&path), true)
                .detail("rawError", error.to_string()))
        }
    };
    serde_json::from_slice(&bytes).map(Some).map_err(|error| {
        ToolLoopError::new("validation_state_invalid", Some(&path), true)
            .detail("rawError", error.to_string())
    })
}

fn persist_validation_state(
    paths: &crate::paths::CodeDwellerPaths,
    root: &Path,
    state: &DurableValidationState,
) -> Result<(), ToolLoopError> {
    let path = validation_state_path(paths, root);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            ToolLoopError::new("validation_state_write_failed", Some(parent), true)
                .detail("rawError", error.to_string())
        })?;
    }
    let bytes = serde_json::to_vec_pretty(state).map_err(|error| {
        ToolLoopError::new("validation_state_write_failed", Some(&path), true)
            .detail("rawError", error.to_string())
    })?;
    atomic_write(&path, &bytes).map_err(|error| {
        ToolLoopError::new("validation_state_write_failed", Some(&path), true)
            .detail("rawError", error.to_string())
    })
}

fn validation_manifest_fingerprint(root: &Path) -> Result<Option<String>, ToolLoopError> {
    let path = root.join(".codedweller").join("project-validation.json");
    match fs::read(&path) {
        Ok(bytes) => Ok(Some(sha256_bytes(&bytes))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(ToolLoopError::new("validation_manifest_read_failed", Some(&path), true)
            .detail("rawError", error.to_string())),
    }
}

fn baseline_key(command: &ValidationCommand, environment: &str) -> String {
    sha256_bytes(
        format!("{}\n{}\n{}", command.id, command.argv.join("\0"), environment).as_bytes(),
    )
}

fn validation_block_error(
    root: &Path,
    repository_fingerprint: &str,
    state: Option<&DurableValidationState>,
    reason: &str,
) -> ToolLoopError {
    let mut commands = state
        .map(|state| {
            state
                .commands
                .iter()
                .filter(|command| {
                    command.mandatory
                        && !matches!(
                            command.outcome,
                            VerificationOutcomeStatus::Passed
                                | VerificationOutcomeStatus::PreExistingFailure
                        )
                })
                .map(|command| {
                    json!({
                        "commandId": command.id,
                        "outcome": command.outcome,
                        "explanation": command.explanation,
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if let Ok(manifest) = load_validation_manifest(root) {
        let represented = commands
        .iter()
            .filter_map(|command| command.get("commandId").and_then(Value::as_str).map(ToString::to_string))
            .collect::<HashSet<_>>();
        for command in manifest.commands.iter().filter(|command| command.mandatory) {
            if represented.contains(&command.id) {
                continue;
            }
            let cwd = command.cwd.as_deref().map(|value| root.join(value)).unwrap_or_else(|| root.to_path_buf());
            commands.push(json!({
                "commandId": command.id,
                "outcome": "didNotRun",
                "explanation": reason,
                "executable": command.argv.first().cloned().unwrap_or_default(),
                "argv": command.argv,
                "cwd": cwd,
                "sourceManifest": root.join(VALIDATION_MANIFEST_PATH),
                "riskClassification": validation_command_risk(command),
            }));
        }
    }
    ToolLoopError::new("mandatory_validation_unresolved", Some(root), true)
        .detail("repositoryFingerprint", repository_fingerprint)
        .detail(
            "validationStatus",
            state.map(|state| state.status.clone()).unwrap_or_else(|| "missing".to_string()),
        )
        .detail("mandatoryCommands", json!(commands))
        .detail("reason", reason)
        .detail("retryValidation", true)
}

pub(crate) fn ensure_mandatory_validation_current(
    paths: &crate::paths::CodeDwellerPaths,
    root: &Path,
) -> Result<(), ToolLoopError> {
    let Some(manifest_fingerprint) = validation_manifest_fingerprint(root)? else {
        return Ok(());
    };
    let manifest = load_validation_manifest(root).map_err(|error| {
        validation_block_error(root, "unavailable", None, &format!("invalid mandatory validation manifest: {error}"))
    })?;
    if !manifest.commands.iter().any(|command| command.mandatory) {
        return Ok(());
    }
    let mandatory_commands = manifest
        .commands
        .iter()
        .filter(|command| command.mandatory)
        .collect::<Vec<_>>();
    let current_environment_binding =
        environment_binding_fingerprint(root, &mandatory_commands);
    let repository_fingerprint = repository_tree_hash(root)?;
    let state = read_validation_state(paths, root)?;
    let Some(state) = state.as_ref() else {
        return Err(validation_block_error(
            root,
            &repository_fingerprint,
            None,
            "mandatory validation has not run for this repository state",
        ));
    };
    let policy_fingerprint = effective_policy_fingerprint(paths);
    let current = state.status == "passed"
        && state.validated_repository_fingerprint.as_deref()
            == Some(repository_fingerprint.as_str())
        && state.manifest_fingerprint == manifest_fingerprint
        && state.effective_policy_fingerprint == policy_fingerprint
        && state.environment_binding_fingerprint == current_environment_binding;
    if current {
        Ok(())
    } else {
        Err(validation_block_error(
            root,
            &repository_fingerprint,
            Some(state),
            "mandatory validation is absent, stale, blocked, or failed for the current repository, environment, and policy state",
        ))
    }
}

pub(crate) fn invalidate_validation_after_mutation(
    paths: &crate::paths::CodeDwellerPaths,
    root: &Path,
    mutation: &str,
) -> Result<(), ToolLoopError> {
    let repository_fingerprint = repository_tree_hash(root)?;
    let workspace = project_root_id(root);
    invalidate_workspace_cache(&workspace);
    let manifest_fingerprint = validation_manifest_fingerprint(root)?.unwrap_or_default();
    let policy_fingerprint = effective_policy_fingerprint(paths);
    let mut state = read_validation_state(paths, root)?.unwrap_or_else(|| DurableValidationState {
        version: 1,
        workspace: workspace.clone(),
        workspace_root: root.to_string_lossy().to_string(),
        lineage_id: format!("lineage:{}", Uuid::new_v4()),
        lineage_origin_fingerprint: repository_fingerprint.clone(),
        mutation_count: 0,
        repository_fingerprint: repository_fingerprint.clone(),
        validated_repository_fingerprint: None,
        status: "stale".to_string(),
        reason: String::new(),
        manifest_fingerprint: manifest_fingerprint.clone(),
        effective_policy_fingerprint: policy_fingerprint.clone(),
        environment_fingerprint: String::new(),
        environment_binding_fingerprint: String::new(),
        commands: Vec::new(),
        baselines: BTreeMap::new(),
        updated_at: Utc::now().to_rfc3339(),
    });
    state.mutation_count = state.mutation_count.saturating_add(1);
    state.repository_fingerprint = repository_fingerprint;
    state.validated_repository_fingerprint = None;
    state.status = "stale".to_string();
    state.reason = format!("repository mutation invalidated prior validation: {mutation}");
    state.manifest_fingerprint = manifest_fingerprint;
    state.effective_policy_fingerprint = policy_fingerprint;
    state.updated_at = Utc::now().to_rfc3339();
    persist_validation_state(paths, root, &state)
}

fn load_validation_manifest(root: &Path) -> Result<ProjectValidationManifest, ToolLoopError> {
    let path = root.join(".codedweller").join("project-validation.json");
    let bytes = fs::read(&path).map_err(|error| {
        ToolLoopError::new("validation_manifest_missing", Some(&path), true)
            .detail("rawError", error.to_string())
            .detail("detectedProposal", detected_manifest(root))
    })?;
    let manifest = serde_json::from_slice::<ProjectValidationManifest>(&bytes).map_err(|error| {
        ToolLoopError::new("validation_manifest_invalid", Some(&path), false)
            .detail("rawError", error.to_string())
    })?;
    if manifest.version != 1 {
        return Err(ToolLoopError::new("validation_manifest_invalid", Some(&path), false)
            .detail("reason", "only manifest version 1 is supported"));
    }
    let mut ids = HashSet::new();
    for command in &manifest.commands {
        if command.id.trim().is_empty() || !ids.insert(command.id.clone()) || command.argv.is_empty() {
            return Err(ToolLoopError::new("validation_manifest_invalid", Some(&path), false)
                .detail("reason", "command ids must be unique/non-empty and argv must not be empty"));
        }
    }
    Ok(manifest)
}

pub(crate) fn detected_manifest(root: &Path) -> Value {
    let mut commands = Vec::new();
    let package_json = root.join("package.json");
    let bun = root.join("bun.lock").exists() || root.join("bun.lockb").exists();
    if package_json.exists() {
        let package_manager = if bun { "bun" } else { "npm" };
        let executable = if bun { "bun" } else { "npm" };
        if let Ok(value) = fs::read(&package_json).and_then(|bytes| {
            serde_json::from_slice::<Value>(&bytes)
                .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
        }) {
            if value.pointer("/scripts/build").and_then(Value::as_str).is_some() {
                commands.push(json!({
                    "id": "frontend-build", "label": "Frontend build",
                    "argv": [executable, "run", "build"], "scope": "package",
                    "mandatory": true, "runWhen": [{"kind":"files_match","globs":["src/**","package.json"]}]
                }));
            }
            if value.pointer("/scripts/test").and_then(Value::as_str).is_some() {
                commands.push(json!({
                    "id": "frontend-test", "label": "Frontend tests",
                    "argv": [executable, "test"], "scope": "full_suite",
                    "mandatory": true, "runWhen": [{"kind":"files_match","globs":["src/**","tests/**"]}]
                }));
            }
        }
        return json!({
            "version": 1,
            "packageManager": package_manager,
            "rust": if root.join("src-tauri/Cargo.toml").exists() { json!({"edition":"2021","cargoLocked":true,"formattingPolicy":"disabled"}) } else { Value::Null },
            "commands": with_rust_detection(root, commands)
        });
    }
    json!({
        "version": 1,
        "rust": if root.join("Cargo.toml").exists() { json!({"edition":"2021","cargoLocked":true,"formattingPolicy":"disabled"}) } else { Value::Null },
        "commands": with_rust_detection(root, commands)
    })
}

fn with_rust_detection(root: &Path, mut commands: Vec<Value>) -> Vec<Value> {
    let manifest = if root.join("src-tauri/Cargo.toml").exists() {
        Some("src-tauri/Cargo.toml")
    } else if root.join("Cargo.toml").exists() {
        Some("Cargo.toml")
    } else {
        None
    };
    if let Some(manifest) = manifest {
        commands.push(json!({
            "id":"rust-check", "label":"Rust check",
            "argv":["cargo","check","--locked","--manifest-path",manifest],
            "scope":"workspace", "mandatory":true,
            "runWhen":[{"kind":"files_match","globs":["src-tauri/**/*.rs","src-tauri/Cargo.toml","Cargo.toml"]}]
        }));
    }
    commands
}

fn glob_matches(glob: &str, path: &str) -> bool {
    let mut regex = String::from("^");
    let chars = glob.replace('\\', "/").chars().collect::<Vec<_>>();
    let mut index = 0usize;
    while index < chars.len() {
        match chars[index] {
            '*' if chars.get(index + 1) == Some(&'*') => {
                regex.push_str(".*");
                index += 2;
            }
            '*' => {
                regex.push_str("[^/]*");
                index += 1;
            }
            '?' => {
                regex.push_str("[^/]");
                index += 1;
            }
            value => {
                regex.push_str(&regex::escape(&value.to_string()));
                index += 1;
            }
        }
    }
    regex.push('$');
    Regex::new(&regex)
        .map(|compiled| compiled.is_match(&path.replace('\\', "/")))
        .unwrap_or(false)
}

fn command_applies(command: &ValidationCommand, request: &ValidateProjectRequest) -> bool {
    if request.command_ids.iter().any(|id| id == &command.id) {
        return true;
    }
    if command.scope == ValidationScope::FullSuite && !request.include_full_suite {
        return false;
    }
    command.run_when.iter().any(|trigger| match trigger {
        ValidationTrigger::Always => true,
        ValidationTrigger::Manual => false,
        ValidationTrigger::FilesMatch { globs } => request.changed_files.iter().any(|path| {
            globs.iter().any(|glob| glob_matches(glob, path))
        }),
    })
}

fn validate_command_policy(
    command: &ValidationCommand,
    manifest: &ProjectValidationManifest,
) -> Result<(), ToolLoopError> {
    let executable = command.argv.first().map(|value| value.to_ascii_lowercase()).unwrap_or_default();
    let executable_name = Path::new(&executable)
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or(&executable)
        .trim_end_matches(".exe");
    if matches!(
        executable.as_str(),
        "powershell" | "powershell.exe" | "pwsh" | "pwsh.exe" | "cmd" | "cmd.exe" | "sh" | "bash"
    ) {
        return Err(ToolLoopError::new("validation_shell_wrapper_denied", None, false)
            .detail("commandId", command.id.clone())
            .detail("executable", executable));
    }
    let allowed = matches!(
        executable_name,
        "bun"
            | "npm"
            | "pnpm"
            | "yarn"
            | "cargo"
            | "rustc"
            | "rustfmt"
            | "node"
            | "deno"
            | "python"
            | "python3"
            | "pytest"
            | "uv"
            | "ruff"
            | "mypy"
            | "tsc"
            | "vitest"
            | "eslint"
            | "biome"
            | "go"
            | "dotnet"
            | "java"
            | "gradle"
            | "gradlew"
            | "cmake"
            | "ctest"
            | "make"
    );
    if !allowed {
        return Err(ToolLoopError::new("validation_executable_denied", None, false)
            .detail("commandId", command.id.clone())
            .detail("executable", executable));
    }
    let subcommand = command.argv.get(1).map(|value| value.as_str()).unwrap_or("");
    let mutation_subcommand = match executable_name {
        "bun" | "npm" | "pnpm" | "yarn" => matches!(
            subcommand,
            "add" | "install" | "remove" | "uninstall" | "publish" | "link" | "unlink"
        ),
        "cargo" => matches!(subcommand, "install" | "publish" | "yank" | "login" | "owner"),
        "python" | "python3" => matches!(subcommand, "-c" | "-m"),
        "node" | "deno" => matches!(subcommand, "-e" | "--eval"),
        _ => false,
    };
    if mutation_subcommand {
        return Err(ToolLoopError::new("validation_command_not_read_only", None, false)
            .detail("commandId", command.id.clone())
            .detail("argv", json!(command.argv)));
    }
    if executable == "cargo" && command.argv.get(1).is_some_and(|arg| arg == "fmt") {
        let policy = manifest
            .rust
            .as_ref()
            .and_then(|rust| rust.formatting_policy)
            .unwrap_or(FormattingPolicy::Disabled);
        let check_only = command.argv.iter().any(|arg| arg == "--check");
        if policy == FormattingPolicy::Disabled || (policy == FormattingPolicy::CheckOnly && !check_only) {
            return Err(ToolLoopError::new("formatting_policy_denied", None, false)
                .detail("commandId", command.id.clone())
                .detail("formattingPolicy", json!(policy)));
        }
    }
    Ok(())
}

fn validation_command_risk(command: &ValidationCommand) -> String {
    let executable = command
        .argv
        .first()
        .map(|value| value.to_ascii_lowercase())
        .unwrap_or_default();
    if matches!(
        executable.as_str(),
        "bun" | "bun.exe" | "node" | "node.exe" | "python" | "python.exe" | "py" | "cargo"
    ) {
        "high: repository-controlled runner or interpreter may execute mutating scripts"
            .to_string()
    } else {
        "high: validation executable runs with repository working-directory access".to_string()
    }
}

pub(crate) fn validation_permission_preview(
    root: &Path,
    args: &BTreeMap<String, Value>,
) -> Result<Value, ToolLoopError> {
    let manifest = load_validation_manifest(root)?;
    let request = serde_json::from_value::<ValidateProjectRequest>(json!(args)).map_err(|error| {
        ToolLoopError::new("validation_request_invalid", Some(root), false)
            .detail("rawError", error.to_string())
    })?;
    let mut selected = manifest
        .commands
        .iter()
        .filter(|command| command.mandatory || command_applies(command, &request))
        .collect::<Vec<_>>();
    selected.sort_by(|left, right| left.id.cmp(&right.id));
    let source_manifest = root.join(VALIDATION_MANIFEST_PATH);
    let mut preview = Vec::with_capacity(selected.len());
    for command in selected {
        validate_command_policy(command, &manifest)?;
        let cwd = command
            .cwd
            .as_deref()
            .map(|value| resolve_inside_root(root, value))
            .transpose()?
            .unwrap_or_else(|| root.to_path_buf());
        preview.push(json!({
            "commandId": command.id,
            "executable": command.argv.first().cloned().unwrap_or_default(),
            "argv": command.argv,
            "cwd": cwd,
            "sourceManifest": source_manifest,
            "riskClassification": validation_command_risk(command),
            "mandatory": command.mandatory,
        }));
    }
    Ok(Value::Array(preview))
}

fn resolve_validation_executable(root: &Path, executable: &str) -> Option<PathBuf> {
    let raw = PathBuf::from(executable);
    let has_path_component = raw.is_absolute() || raw.components().count() > 1;
    if has_path_component {
        let candidate = if raw.is_absolute() { raw } else { root.join(raw) };
        return candidate.is_file().then(|| fs::canonicalize(&candidate).unwrap_or(candidate));
    }
    let mut names = vec![executable.to_string()];
    #[cfg(windows)]
    if Path::new(executable).extension().is_none() {
        let extensions = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
        names.extend(
            extensions
                .split(';')
                .filter(|extension| !extension.is_empty())
                .map(|extension| format!("{executable}{}", extension.to_ascii_lowercase())),
        );
        names.extend(
            extensions
                .split(';')
                .filter(|extension| !extension.is_empty())
                .map(|extension| format!("{executable}{}", extension.to_ascii_uppercase())),
        );
    }
    for directory in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        for name in &names {
            let candidate = directory.join(name);
            if candidate.is_file() {
                return Some(fs::canonicalize(&candidate).unwrap_or(candidate));
            }
        }
    }
    None
}

fn environment_binding_fingerprint(root: &Path, commands: &[&ValidationCommand]) -> String {
    let mut inputs = vec![
        format!("os:{}", std::env::consts::OS),
        format!("arch:{}", std::env::consts::ARCH),
        format!("path:{}", std::env::var("PATH").unwrap_or_default()),
    ];
    let lock_names = HashSet::from([
        "bun.lock", "bun.lockb", "package-lock.json", "pnpm-lock.yaml", "yarn.lock",
        "Cargo.lock", "uv.lock", "poetry.lock", "Pipfile.lock", "go.sum", "gradle.lockfile",
    ]);
    let walker = WalkBuilder::new(root)
        .hidden(false)
        .ignore(false)
        .git_ignore(false)
        .git_exclude(false)
        .filter_entry(|entry| entry.file_name().to_string_lossy().as_ref() != ".git")
        .build();
    for entry in walker.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|value| value.to_str()) else { continue; };
        if !entry.file_type().is_some_and(|kind| kind.is_file()) || !lock_names.contains(name) {
            continue;
        }
        if let Ok(bytes) = fs::read(path) {
            let relative = path.strip_prefix(root).unwrap_or(path).to_string_lossy().replace('\\', "/");
            inputs.push(format!("lock:{relative}:{}", sha256_bytes(&bytes)));
        }
    }
    let mut executables = commands
        .iter()
        .filter_map(|command| command.argv.first())
        .cloned()
        .collect::<Vec<_>>();
    executables.sort();
    executables.dedup();
    for executable in executables {
        match resolve_validation_executable(root, &executable) {
            Some(path) => match fs::read(&path) {
                Ok(bytes) => inputs.push(format!(
                    "executable:{executable}:{}:{}",
                    path.to_string_lossy(),
                    sha256_bytes(&bytes)
                )),
                Err(error) => inputs.push(format!(
                    "executable:{executable}:{}:unreadable:{error}",
                    path.to_string_lossy()
                )),
            },
            None => inputs.push(format!("executable:{executable}:missing")),
        }
    }
    inputs.sort();
    sha256_bytes(inputs.join("\n").as_bytes())
}

fn validation_failure_fingerprint(exit_code: Option<i32>, stdout: &str, stderr: &str) -> String {
    let normalized = format!(
        "{}\n{}\n{}",
        exit_code.unwrap_or(-1),
        stdout.lines().filter(|line| !line.trim().is_empty()).collect::<Vec<_>>().join("\n"),
        stderr.lines().filter(|line| !line.trim().is_empty()).collect::<Vec<_>>().join("\n")
    );
    sha256_bytes(normalized.as_bytes())
}

fn changed_files_implicated(changed_files: &[String], stdout: &str, stderr: &str) -> bool {
    let output = format!("{stdout}\n{stderr}").replace('\\', "/").to_ascii_lowercase();
    changed_files.iter().any(|path| {
        let path = path.replace('\\', "/").to_ascii_lowercase();
        let name = Path::new(&path).file_name().and_then(|value| value.to_str()).unwrap_or("");
        (!path.is_empty() && output.contains(&path)) || (!name.is_empty() && output.contains(name))
    })
}

#[derive(Debug)]
struct BoundedCapture {
    text: String,
    truncated: bool,
}

fn read_bounded_stream(mut reader: impl Read) -> std::io::Result<BoundedCapture> {
    const HEAD_BYTES: usize = MAX_VALIDATION_OUTPUT_BYTES / 2;
    const TAIL_BYTES: usize = MAX_VALIDATION_OUTPUT_BYTES - HEAD_BYTES;
    let mut head = Vec::with_capacity(HEAD_BYTES);
    let mut tail = Vec::with_capacity(TAIL_BYTES);
    let mut total = 0usize;
    let mut buffer = [0u8; 8192];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        total = total.saturating_add(read);
        let mut offset = 0usize;
        if head.len() < HEAD_BYTES {
            let take = (HEAD_BYTES - head.len()).min(read);
            head.extend_from_slice(&buffer[..take]);
            offset = take;
        }
        if offset < read {
            tail.extend_from_slice(&buffer[offset..read]);
            if tail.len() > TAIL_BYTES {
                let excess = tail.len() - TAIL_BYTES;
                tail.drain(..excess);
            }
        }
    }
    let truncated = total > MAX_VALIDATION_OUTPUT_BYTES;
    let bytes = if truncated {
        let omitted = total.saturating_sub(head.len() + tail.len());
        let mut combined = head;
        combined.extend_from_slice(format!("\n... {omitted} bytes omitted ...\n").as_bytes());
        combined.extend_from_slice(&tail);
        combined
    } else {
        head.extend_from_slice(&tail);
        head
    };
    Ok(BoundedCapture {
        text: String::from_utf8_lossy(&bytes).to_string(),
        truncated,
    })
}

#[cfg(windows)]
struct ProcessTreeGuard {
    handle: windows_sys::Win32::Foundation::HANDLE,
    armed: bool,
}

#[cfg(windows)]
unsafe impl Send for ProcessTreeGuard {}

#[cfg(windows)]
impl ProcessTreeGuard {
    fn assign(child: &std::process::Child) -> std::io::Result<Self> {
        use std::mem::size_of;
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let mut information: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        information.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let configured = unsafe {
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                &information as *const _ as *const _,
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        let assigned = if configured != 0 {
            unsafe { AssignProcessToJobObject(handle, child.as_raw_handle() as _) }
        } else {
            0
        };
        if configured == 0 || assigned == 0 {
            let error = std::io::Error::last_os_error();
            unsafe { CloseHandle(handle) };
            return Err(error);
        }
        Ok(Self { handle, armed: true })
    }

    fn terminate(&mut self) -> std::io::Result<()> {
        use windows_sys::Win32::System::JobObjects::TerminateJobObject;
        use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        let result = unsafe { TerminateJobObject(self.handle, 1) };
        if result == 0 {
            Err(std::io::Error::last_os_error())
        } else {
            let waited = unsafe { WaitForSingleObject(self.handle, 10_000) };
            if waited == WAIT_OBJECT_0 {
                self.armed = false;
                Ok(())
            } else {
                Err(std::io::Error::other(format!("job tree did not terminate; wait result {waited}")))
            }
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

#[cfg(windows)]
impl Drop for ProcessTreeGuard {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::JobObjects::TerminateJobObject;
        if self.armed {
            unsafe { TerminateJobObject(self.handle, 1) };
        }
        unsafe { CloseHandle(self.handle) };
    }
}

#[cfg(unix)]
struct ProcessTreeGuard {
    process_group_id: i32,
    armed: bool,
}

#[cfg(unix)]
unsafe extern "C" {
    #[link_name = "kill"]
    fn kill_process_group(process_group: i32, signal: i32) -> i32;
}

#[cfg(unix)]
const SIGKILL_SIGNAL: i32 = 9;

#[cfg(unix)]
impl ProcessTreeGuard {
    fn assign(child: &std::process::Child) -> std::io::Result<Self> {
        let process_group_id = i32::try_from(child.id())
            .map_err(|_| std::io::Error::other("validation process id exceeds i32"))?;
        Ok(Self {
            process_group_id,
            armed: true,
        })
    }

    fn terminate(&mut self) -> std::io::Result<()> {
        let result = unsafe { kill_process_group(-self.process_group_id, SIGKILL_SIGNAL) };
        if result == 0 {
            self.armed = false;
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

#[cfg(unix)]
impl Drop for ProcessTreeGuard {
    fn drop(&mut self) {
        if self.armed {
            unsafe {
                kill_process_group(-self.process_group_id, SIGKILL_SIGNAL);
            }
        }
    }
}

#[derive(Debug)]
struct ProcessRunResult {
    success: bool,
    exit_code: Option<i32>,
    stdout: BoundedCapture,
    stderr: BoundedCapture,
    termination: ProcessTerminationEvidence,
}

async fn run_process_bounded(
    executable: &str,
    argv: &[String],
    cwd: &Path,
    timeout: Duration,
) -> Result<ProcessRunResult, ToolLoopError> {
    let mut command = std::process::Command::new(executable);
    command
        .args(argv)
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000 | 0x00000200);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn().map_err(|error| {
        ToolLoopError::new("validation_spawn_failed", Some(cwd), true)
            .detail("executable", executable)
            .detail("argv", json!(argv))
            .detail("rawError", error.to_string())
    })?;
    let process_id = child.id();
    #[cfg(windows)]
    let mut tree_guard = match ProcessTreeGuard::assign(&child) {
        Ok(guard) => guard,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(ToolLoopError::new("validation_process_tree_unavailable", Some(cwd), true)
                .detail("processId", process_id)
                .detail("rawError", error.to_string()));
        }
    };
    #[cfg(unix)]
    let mut tree_guard = ProcessTreeGuard::assign(&child).map_err(|error| {
        let _ = child.kill();
        let _ = child.wait();
        ToolLoopError::new("validation_process_tree_unavailable", Some(cwd), true)
            .detail("processId", process_id)
            .detail("rawError", error.to_string())
    })?;
    let stdout = child.stdout.take().ok_or_else(|| {
        ToolLoopError::new("validation_capture_failed", Some(cwd), true)
            .detail("stream", "stdout")
    })?;
    let stderr = child.stderr.take().ok_or_else(|| {
        ToolLoopError::new("validation_capture_failed", Some(cwd), true)
            .detail("stream", "stderr")
    })?;
    let stdout_reader = std::thread::spawn(move || read_bounded_stream(stdout));
    let stderr_reader = std::thread::spawn(move || read_bounded_stream(stderr));
    let child = std::sync::Arc::new(Mutex::new(child));
    let wait_child = child.clone();
    let mut wait_task = tokio::task::spawn_blocking(move || {
        wait_child
            .lock()
            .map_err(|_| std::io::Error::other("validation child lock poisoned"))?
            .wait()
    });
    let mut termination = ProcessTerminationEvidence {
        requested: false,
        process_id: Some(process_id),
        tree_termination_attempted: false,
        tree_termination_succeeded: false,
        child_reaped: false,
        exit_code: None,
        raw_error: None,
    };
    let status = match tokio::time::timeout(timeout, &mut wait_task).await {
        Ok(joined) => joined
            .map_err(|error| ToolLoopError::new("validation_wait_failed", Some(cwd), true)
                .detail("rawError", error.to_string()))?
            .map_err(|error| ToolLoopError::new("validation_wait_failed", Some(cwd), true)
                .detail("rawError", error.to_string()))?,
        Err(_) => {
            termination.requested = true;
            termination.tree_termination_attempted = true;
            #[cfg(any(windows, unix))]
            match tree_guard.terminate() {
                Ok(()) => termination.tree_termination_succeeded = true,
                Err(error) => termination.raw_error = Some(error.to_string()),
            }
            #[cfg(not(any(windows, unix)))]
            {
                let result = child
                    .lock()
                    .map_err(|_| ToolLoopError::new("validation_termination_failed", Some(cwd), true))?
                    .kill();
                termination.tree_termination_succeeded = result.is_ok();
                if let Err(error) = result {
                    termination.raw_error = Some(error.to_string());
                }
            }
            let joined = tokio::time::timeout(Duration::from_secs(10), &mut wait_task)
                .await
                .map_err(|_| {
                    ToolLoopError::new("validation_termination_failed", Some(cwd), true)
                        .detail("processId", process_id)
                        .detail("termination", json!(termination))
                })?;
            joined
                .map_err(|error| ToolLoopError::new("validation_wait_failed", Some(cwd), true)
                    .detail("rawError", error.to_string()))?
                .map_err(|error| ToolLoopError::new("validation_wait_failed", Some(cwd), true)
                    .detail("rawError", error.to_string()))?
        }
    };
    termination.child_reaped = true;
    termination.exit_code = status.code();
    #[cfg(any(windows, unix))]
    tree_guard.disarm();
    let stdout = tokio::task::spawn_blocking(move || stdout_reader.join())
        .await
        .map_err(|error| ToolLoopError::new("validation_capture_failed", Some(cwd), true)
            .detail("rawError", error.to_string()))?
        .map_err(|_| ToolLoopError::new("validation_capture_failed", Some(cwd), true))?
        .map_err(|error| ToolLoopError::new("validation_capture_failed", Some(cwd), true)
            .detail("rawError", error.to_string()))?;
    let stderr = tokio::task::spawn_blocking(move || stderr_reader.join())
        .await
        .map_err(|error| ToolLoopError::new("validation_capture_failed", Some(cwd), true)
            .detail("rawError", error.to_string()))?
        .map_err(|_| ToolLoopError::new("validation_capture_failed", Some(cwd), true))?
        .map_err(|error| ToolLoopError::new("validation_capture_failed", Some(cwd), true)
            .detail("rawError", error.to_string()))?;
    Ok(ProcessRunResult {
        success: status.success() && !termination.requested,
        exit_code: status.code(),
        stdout,
        stderr,
        termination,
    })
}

const MAX_VALIDATION_STABILIZATION_PASSES: usize = 3;

fn classify_validation_evidence(
    command: &ValidationCommand,
    request: &ValidateProjectRequest,
    baseline: Option<&BaselineRecord>,
    lineage_id: &str,
    raw: RawValidationCommandEvidence,
) -> ValidationCommandResult {
    let failure_fingerprint = validation_failure_fingerprint(raw.exit_code, &raw.stdout, &raw.stderr);
    let mut baseline_evidence_id = None;
    let mut explanation = None;
    let mut outcome = if raw.success {
        VerificationOutcomeStatus::Passed
    } else if raw.termination.requested {
        explanation = Some("Validation timed out; the process tree was terminated and reaped.".to_string());
        VerificationOutcomeStatus::Blocked
    } else {
        VerificationOutcomeStatus::Failed
    };
    if !request.capture_baseline && !raw.success && !raw.termination.requested {
        if let Some(baseline) = baseline {
            if baseline.environment_fingerprint == raw.pre_environment_fingerprint
                && baseline.failure_fingerprint == failure_fingerprint
                && baseline.lineage_id == lineage_id
            {
                outcome = VerificationOutcomeStatus::PreExistingFailure;
                baseline_evidence_id = Some(baseline.evidence_id.clone());
                let implicated = changed_files_implicated(&request.changed_files, &raw.stdout, &raw.stderr);
                explanation = Some(format!(
                    "The failure exactly matches evidence captured at repository fingerprint {} before the first mutation in lineage {}; changed-file output overlap was {} and is supplemental only.",
                    baseline.repository_fingerprint,
                    baseline.lineage_id,
                    implicated
                ));
            }
        }
    }
    ValidationCommandResult {
        id: command.id.clone(),
        label: command.label.clone(),
        mandatory: command.mandatory,
        outcome,
        evidence_id: raw.evidence_id,
        baseline_evidence_id,
        explanation,
        exit_code: raw.exit_code,
        stdout: raw.stdout,
        stderr: raw.stderr,
        duration_ms: raw.duration_ms,
        cache: raw.cache,
        executable: raw.executable,
        argv: raw.argv,
        cwd: raw.cwd,
        source_manifest: raw.source_manifest,
        risk_classification: raw.risk_classification,
        repository_fingerprint: raw.pre_repository_fingerprint,
        post_repository_fingerprint: raw.post_repository_fingerprint,
        environment_fingerprint: raw.pre_environment_fingerprint,
        post_environment_fingerprint: raw.post_environment_fingerprint,
        stdout_truncated: raw.stdout_truncated,
        stderr_truncated: raw.stderr_truncated,
        termination: Some(raw.termination),
    }
}

async fn run_validation_command(
    _paths: &crate::paths::CodeDwellerPaths,
    root: &Path,
    manifest: &ProjectValidationManifest,
    command: &ValidationCommand,
    environment_commands: &[&ValidationCommand],
    policy_fingerprint: &str,
    session_key: &str,
    attempt_id: Option<String>,
) -> Result<RawValidationCommandEvidence, ToolLoopError> {
    validate_command_policy(command, manifest)?;
    let cwd = resolve_inside_root(root, command.cwd.as_deref().unwrap_or("."))?;
    let pre_repository_fingerprint = repository_tree_hash(root)?;
    let pre_environment_fingerprint = environment_binding_fingerprint(root, environment_commands);
    let args_map = BTreeMap::from([
        ("argv".to_string(), json!(command.argv)),
        ("cwd".to_string(), json!(cwd)),
    ]);
    let key = ToolCacheKey {
        tool: "validate_project".to_string(),
        normalized_args_sha256: normalized_args_hash(&args_map),
        project_root_id: project_root_id(root),
        repository_tree_hash: Some(pre_repository_fingerprint.clone()),
        file_hashes: BTreeMap::new(),
        runtime_kind: Some("direct_argv".to_string()),
        environment_fingerprint: Some(pre_environment_fingerprint.clone()),
        effective_policy_fingerprint: Some(policy_fingerprint.to_string()),
        tool_schema_version: 3,
    };
    // The in-flight map key carries the readable project root id so callers
    // (and tests) can scope entries to one workspace without reversing the hash.
    let key_sha256 = format!("{}|{}", key.project_root_id, cache_key_hash(&key));
    let (flight, coalesced, leader_guard) = {
        let mut in_flight = VALIDATION_IN_FLIGHT.lock().await;
        if let Some(existing) = in_flight.get(&key_sha256) {
            existing
                .participants
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            (existing.clone(), true, None)
        } else {
            let flight = std::sync::Arc::new(ValidationInFlight {
                gate: std::sync::Arc::new(tokio::sync::Mutex::new(())),
                outcome: Mutex::new(None),
                participants: std::sync::atomic::AtomicUsize::new(1),
            });
            let guard = flight.gate.clone().lock_owned().await;
            in_flight.insert(key_sha256.clone(), flight.clone());
            (flight, false, Some(guard))
        }
    };
    let participant = ValidationFlightParticipant::new(key_sha256.clone(), flight.clone());
    let gate_guard = match leader_guard {
        Some(guard) => guard,
        None => flight.gate.clone().lock_owned().await,
    };
    if coalesced {
        let published = flight
            .outcome
            .lock()
            .ok()
            .and_then(|outcome| outcome.clone());
        let shared = published.unwrap_or_else(|| {
            Err(ToolLoopError::new("validation_coalesced_operation_abandoned", None, true)
                .detail("cacheKey", key_sha256.clone()))
        });
        if shared.as_ref().is_ok_and(|result| !result.termination.requested) {
            record_duplicate_coalesced(session_key);
        }
        drop(gate_guard);
        participant.release().await;
        return shared;
    }
    if let Some((cached, metadata)) = cache_lookup(&key, session_key) {
        let decoded = serde_json::from_value(cached);
        let mut raw: RawValidationCommandEvidence = match decoded {
            Ok(raw) => raw,
            Err(error) => {
                let failure = ToolLoopError::new("cache_decode_failed", None, true)
                    .detail("rawError", error.to_string());
                if let Ok(mut outcome) = flight.outcome.lock() {
                    *outcome = Some(Err(failure.clone()));
                }
                drop(gate_guard);
                participant.release().await;
                return Err(failure);
            }
        };
        record_cache_hit(session_key);
        record_validation_run(session_key, true);
        raw.cache = metadata;
        if let Ok(mut outcome) = flight.outcome.lock() {
            *outcome = Some(Ok(raw.clone()));
        }
        drop(gate_guard);
        participant.release().await;
        return Ok(raw);
    }

    let executable = command.argv.first().cloned().unwrap_or_default();
    let process_args = command.argv.iter().skip(1).cloned().collect::<Vec<_>>();
    let started = Instant::now();
    let timeout = Duration::from_millis(command.timeout_ms.unwrap_or(120_000).clamp(100, 3_600_000));
    let process = match run_process_bounded(&executable, &process_args, &cwd, timeout).await {
        Ok(process) => process,
        Err(error) => {
            let failure = error
                .detail("commandId", command.id.clone())
                .detail("repositoryFingerprint", pre_repository_fingerprint.clone());
            if let Ok(mut outcome) = flight.outcome.lock() {
                *outcome = Some(Err(failure.clone()));
            }
            drop(gate_guard);
            participant.release().await;
            return Err(failure);
        }
    };
    let post_repository_fingerprint = repository_tree_hash(root)?;
    let post_environment_fingerprint = environment_binding_fingerprint(root, environment_commands);
    let mut raw = RawValidationCommandEvidence {
        evidence_id: format!("validation:{}", Uuid::new_v4()),
        success: process.success,
        exit_code: process.exit_code,
        stdout: process.stdout.text,
        stderr: process.stderr.text,
        duration_ms: started.elapsed().as_millis() as u64,
        cache: CacheMetadata {
            hit: false,
            source_attempt_id: None,
            created_at: None,
            key_sha256: cache_key_hash(&key),
            invalidation_basis: cache_invalidation_basis(&key),
            workspace: key.project_root_id.clone(),
            repository_fingerprint: key.repository_tree_hash.clone(),
            tool_schema_version: key.tool_schema_version,
            effective_policy_fingerprint: key.effective_policy_fingerprint.clone(),
            request_parameters_sha256: key.normalized_args_sha256.clone(),
        },
        executable,
        argv: command.argv.clone(),
        cwd: cwd.to_string_lossy().to_string(),
        source_manifest: root
            .join(".codedweller")
            .join("project-validation.json")
            .to_string_lossy()
            .to_string(),
        risk_classification: validation_command_risk(command),
        pre_repository_fingerprint,
        post_repository_fingerprint,
        pre_environment_fingerprint,
        post_environment_fingerprint,
        stdout_truncated: process.stdout.truncated,
        stderr_truncated: process.stderr.truncated,
        termination: process.termination,
    };
    let stable = raw.pre_repository_fingerprint == raw.post_repository_fingerprint
        && raw.pre_environment_fingerprint == raw.post_environment_fingerprint;
    if stable && !raw.termination.requested {
        let uncached = serde_json::to_value(&raw).unwrap_or(Value::Null);
        raw.cache = cache_store(&key, &uncached, attempt_id);
    }
    record_validation_run(session_key, false);
    if let Ok(mut outcome) = flight.outcome.lock() {
        *outcome = Some(Ok(raw.clone()));
    }
    drop(gate_guard);
    participant.release().await;
    Ok(raw)
}

pub(crate) async fn validate_project(
    paths: &crate::paths::CodeDwellerPaths,
    root: &Path,
    request: ValidateProjectRequest,
    session_key: &str,
    attempt_id: Option<String>,
) -> Result<Value, ToolLoopError> {
    let repository_fingerprint = repository_tree_hash(root)?;
    let workspace = project_root_id(root);
    let manifest_fingerprint = validation_manifest_fingerprint(root)?.unwrap_or_default();
    let policy_fingerprint = effective_policy_fingerprint(paths);
    let mut durable = read_validation_state(paths, root)?.unwrap_or_else(|| DurableValidationState {
        version: 1,
        workspace: workspace.clone(),
        workspace_root: root.to_string_lossy().to_string(),
        lineage_id: format!("lineage:{}", Uuid::new_v4()),
        lineage_origin_fingerprint: repository_fingerprint.clone(),
        mutation_count: 0,
        repository_fingerprint: repository_fingerprint.clone(),
        validated_repository_fingerprint: None,
        status: "blocked".to_string(),
        reason: "validation has not completed".to_string(),
        manifest_fingerprint: manifest_fingerprint.clone(),
        effective_policy_fingerprint: policy_fingerprint.clone(),
        environment_fingerprint: String::new(),
        environment_binding_fingerprint: String::new(),
        commands: Vec::new(),
        baselines: BTreeMap::new(),
        updated_at: Utc::now().to_rfc3339(),
    });
    durable.repository_fingerprint = repository_fingerprint.clone();
    durable.validated_repository_fingerprint = None;
    durable.status = "blocked".to_string();
    durable.reason = "validation started but has not produced complete mandatory evidence".to_string();
    durable.manifest_fingerprint = manifest_fingerprint.clone();
    durable.effective_policy_fingerprint = policy_fingerprint.clone();
    durable.commands.clear();
    durable.updated_at = Utc::now().to_rfc3339();
    persist_validation_state(paths, root, &durable)?;

    let manifest = match load_validation_manifest(root) {
        Ok(manifest) => manifest,
        Err(error) => {
            durable.reason = format!("validation manifest could not be loaded: {error}");
            durable.updated_at = Utc::now().to_rfc3339();
            let _ = persist_validation_state(paths, root, &durable);
            return Err(error.detail("repositoryFingerprint", repository_fingerprint));
        }
    };
    if request.capture_baseline && durable.mutation_count > 0 {
        durable.reason = "baseline capture rejected because this repository lineage already contains a mutation".to_string();
        durable.updated_at = Utc::now().to_rfc3339();
        persist_validation_state(paths, root, &durable)?;
        return Err(ToolLoopError::new("baseline_after_mutation", Some(root), false)
            .detail("lineageId", durable.lineage_id.clone())
            .detail("mutationCount", durable.mutation_count)
            .detail("lineageOriginFingerprint", durable.lineage_origin_fingerprint.clone())
            .detail("repositoryFingerprint", repository_fingerprint));
    }
    let requested_ids = request.command_ids.iter().cloned().collect::<HashSet<_>>();
    let known_ids = manifest.commands.iter().map(|command| command.id.clone()).collect::<HashSet<_>>();
    let unknown = requested_ids.difference(&known_ids).cloned().collect::<Vec<_>>();
    if !unknown.is_empty() {
        return Err(ToolLoopError::new("validation_command_unknown", None, false)
            .detail("commandIds", json!(unknown)));
    }
    let mut selected = manifest
        .commands
        .iter()
        .filter(|command| command.mandatory || command_applies(command, &request))
        .collect::<Vec<_>>();
    selected.sort_by(|left, right| left.id.cmp(&right.id));
    selected.dedup_by(|left, right| left.id == right.id);
    let mandatory_commands = manifest
        .commands
        .iter()
        .filter(|command| command.mandatory)
        .collect::<Vec<_>>();
    let mut skipped = Vec::new();
    for command in &manifest.commands {
        if !selected.iter().any(|selected| selected.id == command.id) {
            skipped.push(json!({
                "commandId": command.id,
                "reason": if command.scope == ValidationScope::FullSuite && !request.include_full_suite { "full_suite_not_requested" } else { "trigger_not_matched" }
            }));
        }
    }

    let mut stable_pass = None;
    for pass in 1..=MAX_VALIDATION_STABILIZATION_PASSES {
        let pass_repository = repository_tree_hash(root)?;
        let pass_environment = environment_binding_fingerprint(root, &selected);
        let mut commands = Vec::new();
        let mut changed = false;
        for command in selected.iter().copied() {
            let raw = match run_validation_command(
                paths,
                root,
                &manifest,
                command,
                &selected,
                &policy_fingerprint,
                session_key,
                attempt_id.clone(),
            )
            .await {
                Ok(raw) => raw,
                Err(error) => {
                    durable.status = "blocked".to_string();
                    durable.reason = format!("mandatory validation command {} could not complete: {error}", command.id);
                    durable.commands = commands;
                    durable.updated_at = Utc::now().to_rfc3339();
                    let _ = persist_validation_state(paths, root, &durable);
                    return Err(error);
                }
            };
            let command_stable = raw.pre_repository_fingerprint == pass_repository
                && raw.post_repository_fingerprint == pass_repository
                && raw.pre_environment_fingerprint == pass_environment
                && raw.post_environment_fingerprint == pass_environment;
            let key = baseline_key(command, &raw.pre_environment_fingerprint);
            let baseline = durable.baselines.get(&key).cloned();
            commands.push(classify_validation_evidence(
                command,
                &request,
                baseline.as_ref(),
                &durable.lineage_id,
                raw,
            ));
            if !command_stable {
                changed = true;
                break;
            }
        }
        let final_repository = repository_tree_hash(root)?;
        let final_environment = environment_binding_fingerprint(root, &selected);
        if !changed
            && commands.len() == selected.len()
            && final_repository == pass_repository
            && final_environment == pass_environment
        {
            stable_pass = Some((commands, final_repository, final_environment, pass));
            break;
        }
    }

    let Some((commands, final_repository_fingerprint, environment, stabilization_passes)) = stable_pass else {
        durable.repository_fingerprint = repository_tree_hash(root)?;
        durable.status = "blocked".to_string();
        durable.reason = "validation inputs or environment did not stabilize within the bounded pass limit".to_string();
        durable.commands.clear();
        durable.updated_at = Utc::now().to_rfc3339();
        persist_validation_state(paths, root, &durable)?;
        return Err(ToolLoopError::new("validation_unstable_state", Some(root), false)
            .detail("maxPasses", MAX_VALIDATION_STABILIZATION_PASSES as u64)
            .detail("repositoryFingerprint", durable.repository_fingerprint.clone()));
    };

    if request.capture_baseline {
        for result in &commands {
            if !matches!(result.outcome, VerificationOutcomeStatus::Passed) {
                let command = selected
                    .iter()
                    .copied()
                    .find(|command| command.id == result.id)
                    .expect("stable result belongs to selected command");
                durable.baselines.insert(
                    baseline_key(command, &result.environment_fingerprint),
                    BaselineRecord {
                        evidence_id: result.evidence_id.clone(),
                        failure_fingerprint: validation_failure_fingerprint(
                            result.exit_code,
                            &result.stdout,
                            &result.stderr,
                        ),
                        environment_fingerprint: result.environment_fingerprint.clone(),
                        repository_fingerprint: result.repository_fingerprint.clone(),
                        lineage_id: durable.lineage_id.clone(),
                        captured_at: Utc::now().to_rfc3339(),
                    },
                );
            }
        }
    }
    let mandatory_failures = commands
        .iter()
        .filter(|result| result.mandatory && matches!(result.outcome, VerificationOutcomeStatus::Failed | VerificationOutcomeStatus::Blocked))
        .map(|result| result.id.clone())
        .collect::<Vec<_>>();
    let optional_failures = commands
        .iter()
        .filter(|result| !result.mandatory && matches!(result.outcome, VerificationOutcomeStatus::Failed | VerificationOutcomeStatus::Blocked))
        .map(|result| result.id.clone())
        .collect::<Vec<_>>();
    let status = if request.capture_baseline {
        "blocked"
    } else if !mandatory_failures.is_empty() {
        "failed"
    } else if commands.is_empty() {
        "blocked"
    } else {
        "passed"
    };
    let final_environment_binding = environment_binding_fingerprint(root, &mandatory_commands);
    let final_manifest_fingerprint = validation_manifest_fingerprint(root)?.unwrap_or_default();
    durable.repository_fingerprint = final_repository_fingerprint.clone();
    durable.manifest_fingerprint = final_manifest_fingerprint.clone();
    durable.environment_fingerprint = environment.clone();
    durable.environment_binding_fingerprint = final_environment_binding.clone();
    durable.status = status.to_string();
    durable.reason = match status {
        "passed" => "all configured mandatory validation commands produced current evidence for one stable state".to_string(),
        "failed" => "one or more mandatory validation commands failed".to_string(),
        _ if request.capture_baseline => "baseline evidence captured; baseline capture is not completion approval".to_string(),
        _ => "no validation command produced completion evidence".to_string(),
    };
    durable.validated_repository_fingerprint =
        (status == "passed").then(|| final_repository_fingerprint.clone());
    durable.commands = commands.clone();
    durable.updated_at = Utc::now().to_rfc3339();
    persist_validation_state(paths, root, &durable)?;
    Ok(json!({
        "status": status,
        "commands": commands,
        "mandatoryFailures": mandatory_failures,
        "optionalFailures": optional_failures,
        "skipped": skipped,
        "environmentFingerprint": environment,
        "repositoryFingerprint": final_repository_fingerprint,
        "environmentBindingFingerprint": final_environment_binding,
        "effectivePolicyFingerprint": policy_fingerprint,
        "manifestFingerprint": final_manifest_fingerprint,
        "lineageId": durable.lineage_id,
        "mutationCount": durable.mutation_count,
        "baselineCaptured": request.capture_baseline,
        "stabilizationPasses": stabilization_passes,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root() -> PathBuf {
        let root = std::env::temp_dir().join(format!("codedweller-tool-loop-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn test_paths(base: &Path, root: &Path) -> crate::paths::CodeDwellerPaths {
        let paths = crate::paths::CodeDwellerPaths::from_roots(
            base.join("data"),
            "test".into(),
            root.to_path_buf(),
        );
        paths.ensure_directories().unwrap();
        paths
    }

    fn seed_current_validation_pass(paths: &crate::paths::CodeDwellerPaths, root: &Path) {
        let repository_fingerprint = repository_tree_hash(root).unwrap();
        let state = DurableValidationState {
            version: 1,
            workspace: project_root_id(root),
            workspace_root: root.to_string_lossy().to_string(),
            lineage_id: "lineage:seed".into(),
            lineage_origin_fingerprint: repository_fingerprint.clone(),
            mutation_count: 0,
            repository_fingerprint: repository_fingerprint.clone(),
            validated_repository_fingerprint: Some(repository_fingerprint),
            status: "passed".into(),
            reason: "seeded pass".into(),
            manifest_fingerprint: validation_manifest_fingerprint(root).unwrap().unwrap(),
            effective_policy_fingerprint: effective_policy_fingerprint(paths),
            environment_fingerprint: "seed-env".into(),
            environment_binding_fingerprint: load_validation_manifest(root)
                .ok()
                .map(|manifest| {
                    environment_binding_fingerprint(
                        root,
                        &manifest
                            .commands
                            .iter()
                            .filter(|command| command.mandatory)
                            .collect::<Vec<_>>(),
                    )
                })
                .unwrap_or_default(),
            commands: Vec::new(),
            baselines: BTreeMap::new(),
            updated_at: Utc::now().to_rfc3339(),
        };
        persist_validation_state(paths, root, &state).unwrap();
    }

    #[test]
    fn crlf_request_matches_lf_hunk_and_preserves_crlf() {
        let root = temp_root();
        let path = root.join("sample.txt");
        fs::write(&path, b"alpha\r\nbeta\r\ngamma\r\n").unwrap();
        let patch = FilePatch {
            path: "sample.txt".to_string(),
            expected_base: None,
            hunks: vec![PatchHunk {
                old_text: "alpha\nbeta\n".to_string(),
                new_text: "alpha\nBETA\n".to_string(),
                occurrence: None,
            }],
        };
        let transaction_store = root.join("transactions");
        let results = apply_file_patches(&root, &transaction_store, vec![patch]).unwrap();
        assert_eq!(results.files[0].line_ending, LineEnding::Crlf);
        assert_eq!(fs::read(&path).unwrap(), b"alpha\r\nBETA\r\ngamma\r\n");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn stale_base_rejects_without_mutation() {
        let root = temp_root();
        let path = root.join("sample.txt");
        fs::write(&path, "current\n").unwrap();
        let before = fs::read(&path).unwrap();
        let patch = FilePatch {
            path: "sample.txt".to_string(),
            expected_base: Some(FileBaseIdentity {
                sha256: sha256_bytes(b"old\n"),
                byte_length: 4,
                modified_at: None,
            }),
            hunks: vec![PatchHunk {
                old_text: "current".to_string(),
                new_text: "changed".to_string(),
                occurrence: None,
            }],
        };
        let error = apply_file_patches(&root, &root.join("transactions"), vec![patch]).unwrap_err();
        assert_eq!(error.code, "stale_base");
        assert_eq!(fs::read(&path).unwrap(), before);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn invalid_hunk_makes_multi_file_patch_write_nothing() {
        let root = temp_root();
        let first = root.join("first.txt");
        let second = root.join("second.txt");
        fs::write(&first, "one\n").unwrap();
        fs::write(&second, "two\n").unwrap();
        let patches = vec![
            FilePatch {
                path: "first.txt".to_string(),
                expected_base: None,
                hunks: vec![PatchHunk { old_text: "one".into(), new_text: "ONE".into(), occurrence: None }],
            },
            FilePatch {
                path: "second.txt".to_string(),
                expected_base: None,
                hunks: vec![PatchHunk { old_text: "missing".into(), new_text: "TWO".into(), occurrence: None }],
            },
        ];
        assert_eq!(apply_file_patches(&root, &root.join("transactions"), patches).unwrap_err().code, "target_not_found");
        assert_eq!(fs::read_to_string(first).unwrap(), "one\n");
        assert_eq!(fs::read_to_string(second).unwrap(), "two\n");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn incomplete_rollback_is_typed_and_retains_recovery_artifacts() {
        let root = temp_root();
        let directory = root.join("transactions").join("partial-test");
        fs::create_dir_all(&directory).unwrap();
        let restored_target = root.join("restored.txt");
        let unrestored_target = root.join("unrestored.txt");
        fs::write(&restored_target, "original-a").unwrap();
        fs::write(&unrestored_target, "original-b").unwrap();
        let restored_identity = file_identity(&restored_target).unwrap();
        let unrestored_identity = file_identity(&unrestored_target).unwrap();
        let restored_backup = directory.join("0.backup");
        fs::write(&restored_backup, "original-a").unwrap();
        fs::write(&restored_target, "updated-a").unwrap();
        fs::write(&unrestored_target, "updated-b").unwrap();
        let now = Utc::now();
        let mut journal = PatchTransactionJournal {
            schema_version: PATCH_TRANSACTION_SCHEMA_VERSION,
            transaction_id: "partial-test".into(),
            state: "committing".into(),
            created_at: now,
            updated_at: now,
            entries: vec![
                PatchTransactionEntry {
                    target_path: restored_target.clone(),
                    backup_path: Some(restored_backup),
                    staged_path: directory.join("0.staged"),
                    staged_identity: Some(identity_for_new_bytes(b"updated-a")),
                    original_identity: Some(restored_identity),
                    original_readonly: false,
                    original_unix_mode: None,
                    state: PatchTransactionEntryState::Committed,
                    committed_version: Some(filesystem_version_identity(&restored_target).unwrap()),
                },
                PatchTransactionEntry {
                    target_path: unrestored_target.clone(),
                    backup_path: Some(directory.join("missing.backup")),
                    staged_path: directory.join("1.staged"),
                    staged_identity: Some(identity_for_new_bytes(b"updated-b")),
                    original_identity: Some(unrestored_identity),
                    original_readonly: false,
                    original_unix_mode: None,
                    state: PatchTransactionEntryState::Committed,
                    committed_version: Some(filesystem_version_identity(&unrestored_target).unwrap()),
                },
            ],
            restored_paths: Vec::new(),
            unrestored_paths: Vec::new(),
            untouched_paths: Vec::new(),
        };
        let error = rollback_transaction(&directory, &mut journal, "forced replacement failure");
        assert_eq!(error.code, "partial_rollback");
        assert_eq!(error.details["transactionRolledBack"], json!(false));
        assert_eq!(fs::read_to_string(&restored_target).unwrap(), "original-a");
        assert_eq!(fs::read_to_string(&unrestored_target).unwrap(), "updated-b");
        assert!(directory.join("journal.json").exists());
        assert!(error.details["unrestoredFiles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|path| path.as_str() == Some(unrestored_target.to_string_lossy().as_ref())));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn rollback_restores_only_transaction_owned_targets() {
        let root = temp_root();
        let directory = root.join("transactions").join("external-conflict");
        fs::create_dir_all(&directory).unwrap();
        let committed_target = root.join("committed.txt");
        let untouched_target = root.join("untouched.txt");
        fs::write(&committed_target, "original-a").unwrap();
        fs::write(&untouched_target, "original-b").unwrap();
        let committed_original = file_identity(&committed_target).unwrap();
        let untouched_original = file_identity(&untouched_target).unwrap();
        let committed_backup = directory.join("0.backup");
        let untouched_backup = directory.join("1.backup");
        fs::write(&committed_backup, "original-a").unwrap();
        fs::write(&untouched_backup, "original-b").unwrap();
        fs::write(&committed_target, "transaction-a").unwrap();
        fs::write(&untouched_target, "transaction-b").unwrap();
        let now = Utc::now();
        let mut journal = PatchTransactionJournal {
            schema_version: PATCH_TRANSACTION_SCHEMA_VERSION,
            transaction_id: "external-conflict".into(),
            state: "committing".into(),
            created_at: now,
            updated_at: now,
            entries: vec![
                PatchTransactionEntry {
                    target_path: committed_target.clone(),
                    backup_path: Some(committed_backup),
                    staged_path: directory.join("0.staged"),
                    staged_identity: Some(identity_for_new_bytes(b"transaction-a")),
                    original_identity: Some(committed_original),
                    original_readonly: false,
                    original_unix_mode: None,
                    state: PatchTransactionEntryState::Committed,
                    committed_version: Some(filesystem_version_identity(&committed_target).unwrap()),
                },
                PatchTransactionEntry {
                    target_path: untouched_target.clone(),
                    backup_path: Some(untouched_backup),
                    staged_path: directory.join("1.staged"),
                    staged_identity: Some(identity_for_new_bytes(b"transaction-b")),
                    original_identity: Some(untouched_original),
                    original_readonly: false,
                    original_unix_mode: None,
                    state: PatchTransactionEntryState::Prepared,
                    committed_version: None,
                },
            ],
            restored_paths: Vec::new(),
            unrestored_paths: Vec::new(),
            untouched_paths: Vec::new(),
        };

        let error = rollback_transaction(&directory, &mut journal, "second target changed");

        assert_eq!(error.code, "write_conflict");
        assert_eq!(error.details["transactionRolledBack"], json!(true));
        assert_eq!(fs::read_to_string(&committed_target).unwrap(), "original-a");
        assert_eq!(fs::read_to_string(&untouched_target).unwrap(), "transaction-b");
        assert!(error.details["untouchedFiles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|path| path.as_str() == Some(untouched_target.to_string_lossy().as_ref())));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn rollback_preserves_identical_external_create_for_prepared_entry() {
        let root = temp_root();
        let directory = root.join("transactions").join("external-create");
        fs::create_dir_all(&directory).unwrap();
        let target = root.join("created.txt");
        fs::write(&target, "transaction-x").unwrap();
        let now = Utc::now();
        let mut journal = PatchTransactionJournal {
            schema_version: PATCH_TRANSACTION_SCHEMA_VERSION,
            transaction_id: "external-create".into(),
            state: "committing".into(),
            created_at: now,
            updated_at: now,
            entries: vec![PatchTransactionEntry {
                target_path: target.clone(),
                backup_path: None,
                staged_path: directory.join("0.staged"),
                staged_identity: Some(identity_for_new_bytes(b"transaction-x")),
                original_identity: None,
                original_readonly: false,
                original_unix_mode: None,
                state: PatchTransactionEntryState::Prepared,
                committed_version: None,
            }],
            restored_paths: Vec::new(),
            unrestored_paths: Vec::new(),
            untouched_paths: Vec::new(),
        };

        let error = rollback_transaction(&directory, &mut journal, "target appeared before replacement");

        assert_eq!(error.code, "write_conflict");
        assert_eq!(fs::read_to_string(&target).unwrap(), "transaction-x");
        assert!(error.details["untouchedFiles"]
            .as_array()
            .unwrap()
            .iter()
            .any(|path| path.as_str() == Some(target.to_string_lossy().as_ref())));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn rollback_preserves_replacement_started_target_as_ambiguous() {
        let root = temp_root();
        let directory = root.join("transactions").join("replacement-started");
        fs::create_dir_all(&directory).unwrap();
        let target = root.join("ambiguous.txt");
        fs::write(&target, "original").unwrap();
        let original = file_identity(&target).unwrap();
        let backup = directory.join("0.backup");
        fs::write(&backup, "original").unwrap();
        fs::write(&target, "transaction-x").unwrap();
        let now = Utc::now();
        let mut journal = PatchTransactionJournal {
            schema_version: PATCH_TRANSACTION_SCHEMA_VERSION,
            transaction_id: "replacement-started".into(),
            state: "committing".into(),
            created_at: now,
            updated_at: now,
            entries: vec![PatchTransactionEntry {
                target_path: target.clone(),
                backup_path: Some(backup),
                staged_path: directory.join("0.staged"),
                staged_identity: Some(identity_for_new_bytes(b"transaction-x")),
                original_identity: Some(original),
                original_readonly: false,
                original_unix_mode: None,
                state: PatchTransactionEntryState::ReplacementStarted,
                committed_version: None,
            }],
            restored_paths: Vec::new(),
            unrestored_paths: Vec::new(),
            untouched_paths: Vec::new(),
        };

        let error = rollback_transaction(&directory, &mut journal, "application interrupted");

        assert_eq!(error.code, "partial_rollback");
        assert_eq!(fs::read_to_string(&target).unwrap(), "transaction-x");
        assert!(error.details["restorationErrors"]
            .as_object()
            .unwrap()
            .values()
            .any(|value| value.as_str().is_some_and(|message| message.contains("ambiguous"))));
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn timed_out_validation_terminates_descendant_process_tree() {
        let root = temp_root();
        let marker = root.join("descendant-survived.txt");
        let child_script = root.join("child.ps1");
        let parent_script = root.join("parent.ps1");
        let child_path = child_script.to_string_lossy().replace('\'', "''");
        let marker_path = marker.to_string_lossy().replace('\'', "''");
        fs::write(
            &child_script,
            format!("Start-Sleep -Seconds 3\nSet-Content -LiteralPath '{marker_path}' -Value survived\nStart-Sleep -Seconds 30\n"),
        )
        .unwrap();
        fs::write(
            &parent_script,
            format!("$child = Start-Process -FilePath 'powershell.exe' -ArgumentList @('-NoProfile','-ExecutionPolicy','Bypass','-File','{child_path}') -PassThru -WindowStyle Hidden\nStart-Sleep -Seconds 30\n"),
        )
        .unwrap();
        let args = vec![
            "-NoProfile".into(),
            "-ExecutionPolicy".into(),
            "Bypass".into(),
            "-File".into(),
            parent_script.to_string_lossy().to_string(),
        ];
        let result = run_process_bounded(
            "powershell.exe",
            &args,
            &root,
            Duration::from_millis(1_500),
        )
        .await
        .unwrap();
        assert!(result.termination.requested);
        assert!(result.termination.tree_termination_succeeded);
        assert!(result.termination.child_reaped);
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert!(!marker.exists(), "descendant continued after timeout");
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn validation_waiters_share_blocked_outcome_without_rerun_or_coalesced_metric() {
        let base = temp_root();
        let root = base.join("project");
        fs::create_dir_all(&root).unwrap();
        let script = root.join("blocked-validation.js");
        fs::write(&script, "await Bun.sleep(30_000);\n").unwrap();
        let command = ValidationCommand {
            id: "blocked-shared".into(),
            label: "blocked shared".into(),
            argv: vec!["bun".into(), script.to_string_lossy().to_string()],
            cwd: None,
            scope: ValidationScope::Workspace,
            mandatory: true,
            run_when: vec![ValidationTrigger::Always],
            timeout_ms: Some(250),
        };
        let manifest = ProjectValidationManifest {
            version: 1,
            package_manager: Some(PackageManager::Bun),
            rust: None,
            commands: vec![command.clone()],
        };
        let policy = "coalescing-policy";
        let session = format!("coalescing-session-{}", Uuid::new_v4());
        let paths = test_paths(&base, &root);
        let environment_commands = vec![&command];

        let (first, second) = tokio::join!(
            run_validation_command(
                &paths,
                &root,
                &manifest,
                &command,
                &environment_commands,
                policy,
                &session,
                Some("attempt-one".into()),
            ),
            run_validation_command(
                &paths,
                &root,
                &manifest,
                &command,
                &environment_commands,
                policy,
                &session,
                Some("attempt-two".into()),
            )
        );
        let first = first.unwrap();
        let second = second.unwrap();
        assert!(first.termination.requested);
        assert!(second.termination.requested);
        assert_eq!(first.evidence_id, second.evidence_id);
        let report = runtime_doctor_report(&paths, &session);
        assert_eq!(
            report["toolLoopEfficiency"]["duplicateRequestsCoalesced"],
            json!(0)
        );
        let root_prefix = format!("{}|", project_root_id(&root));
        assert!(VALIDATION_IN_FLIGHT
            .lock()
            .await
            .keys()
            .all(|key| !key.starts_with(&root_prefix)));
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn cache_key_changes_when_file_hash_changes() {
        let mut hashes = BTreeMap::new();
        hashes.insert("a.txt".to_string(), "one".to_string());
        let mut key = ToolCacheKey {
            tool: "read_file".into(),
            normalized_args_sha256: "args".into(),
            project_root_id: "root".into(),
            repository_tree_hash: None,
            file_hashes: hashes,
            runtime_kind: None,
            environment_fingerprint: None,
            effective_policy_fingerprint: Some("v1".into()),
            tool_schema_version: 2,
        };
        let first = cache_key_hash(&key);
        key.file_hashes.insert("a.txt".to_string(), "two".to_string());
        assert_ne!(first, cache_key_hash(&key));
    }

    #[test]
    fn repository_fingerprint_changes_for_same_length_content_changes() {
        let root = temp_root();
        let path = root.join("same-size.txt");
        fs::write(&path, "alpha").unwrap();
        let first = repository_tree_hash(&root).unwrap();
        fs::write(&path, "bravo").unwrap();
        let second = repository_tree_hash(&root).unwrap();
        assert_ne!(first, second);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn generated_build_output_does_not_change_validation_input_fingerprint() {
        let root = temp_root();
        fs::write(root.join("source.rs"), "fn main() {}\n").unwrap();
        let first = repository_tree_hash(&root).unwrap();
        fs::create_dir_all(root.join("target").join("debug")).unwrap();
        fs::write(root.join("target").join("debug").join("artifact.bin"), b"one").unwrap();
        fs::create_dir_all(root.join("dist")).unwrap();
        fs::write(root.join("dist").join("bundle.js"), "generated").unwrap();
        let second = repository_tree_hash(&root).unwrap();
        assert_eq!(first, second);
        fs::write(root.join("source.rs"), "fn main() { println!(\"changed\"); }\n").unwrap();
        assert_ne!(second, repository_tree_hash(&root).unwrap());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn shared_raw_failure_is_classified_per_caller_baseline_context() {
        let command = ValidationCommand {
            id: "failing".into(),
            label: "Failing".into(),
            argv: vec!["false".into()],
            cwd: None,
            scope: ValidationScope::Workspace,
            mandatory: true,
            timeout_ms: None,
            run_when: vec![ValidationTrigger::Always],
        };
        let cache = CacheMetadata {
            hit: false,
            source_attempt_id: None,
            created_at: None,
            key_sha256: "key".into(),
            invalidation_basis: Vec::new(),
            workspace: "workspace".into(),
            repository_fingerprint: Some("repository".into()),
            tool_schema_version: 3,
            effective_policy_fingerprint: Some("policy".into()),
            request_parameters_sha256: "args".into(),
        };
        let raw = RawValidationCommandEvidence {
            evidence_id: "shared-evidence".into(),
            success: false,
            exit_code: Some(1),
            stdout: "same failure".into(),
            stderr: String::new(),
            duration_ms: 1,
            cache,
            executable: "false".into(),
            argv: command.argv.clone(),
            cwd: ".".into(),
            source_manifest: "manifest".into(),
            risk_classification: "verification".into(),
            pre_repository_fingerprint: "repository".into(),
            post_repository_fingerprint: "repository".into(),
            pre_environment_fingerprint: "environment".into(),
            post_environment_fingerprint: "environment".into(),
            stdout_truncated: false,
            stderr_truncated: false,
            termination: ProcessTerminationEvidence {
                requested: false,
                process_id: None,
                tree_termination_attempted: false,
                tree_termination_succeeded: false,
                child_reaped: true,
                exit_code: Some(1),
                raw_error: None,
            },
        };
        let baseline = BaselineRecord {
            evidence_id: "baseline-evidence".into(),
            failure_fingerprint: validation_failure_fingerprint(Some(1), "same failure", ""),
            environment_fingerprint: "environment".into(),
            repository_fingerprint: "repository".into(),
            lineage_id: "lineage".into(),
            captured_at: Utc::now().to_rfc3339(),
        };
        let capture = ValidateProjectRequest {
            changed_files: Vec::new(),
            include_full_suite: false,
            command_ids: Vec::new(),
            capture_baseline: true,
        };
        let normal = ValidateProjectRequest {
            capture_baseline: false,
            ..capture.clone()
        };
        let captured = classify_validation_evidence(&command, &capture, Some(&baseline), "lineage", raw.clone());
        let reused = classify_validation_evidence(&command, &normal, Some(&baseline), "lineage", raw);
        assert!(matches!(captured.outcome, VerificationOutcomeStatus::Failed));
        assert!(matches!(reused.outcome, VerificationOutcomeStatus::PreExistingFailure));
        assert_eq!(captured.evidence_id, reused.evidence_id);
        assert_eq!(reused.baseline_evidence_id.as_deref(), Some("baseline-evidence"));
    }

    #[test]
    fn repository_fingerprint_includes_git_ignored_dependencies_and_configuration() {
        let root = temp_root();
        fs::write(root.join(".gitignore"), "node_modules/\nignored.env\n").unwrap();
        fs::create_dir_all(root.join("node_modules").join("fixture")).unwrap();
        let dependency = root.join("node_modules").join("fixture").join("package.json");
        let ignored_config = root.join("ignored.env");
        fs::write(&dependency, "{\"version\":1}").unwrap();
        fs::write(&ignored_config, "MODE=one").unwrap();
        let first = repository_tree_hash(&root).unwrap();
        fs::write(&dependency, "{\"version\":2}").unwrap();
        let second = repository_tree_hash(&root).unwrap();
        assert_ne!(first, second);
        fs::write(&ignored_config, "MODE=two").unwrap();
        let third = repository_tree_hash(&root).unwrap();
        assert_ne!(second, third);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn formatting_policy_blocks_broad_cargo_fmt() {
        let manifest = ProjectValidationManifest {
            version: 1,
            package_manager: Some(PackageManager::Bun),
            rust: Some(RustValidationPolicy {
                edition: Some("2021".into()),
                cargo_locked: Some(true),
                formatting_policy: Some(FormattingPolicy::Disabled),
            }),
            commands: Vec::new(),
        };
        let command = ValidationCommand {
            id: "fmt".into(),
            label: "format".into(),
            argv: vec!["cargo".into(), "fmt".into()],
            cwd: None,
            scope: ValidationScope::Workspace,
            mandatory: true,
            timeout_ms: None,
            run_when: vec![ValidationTrigger::Always],
        };
        assert_eq!(validate_command_policy(&command, &manifest).unwrap_err().code, "formatting_policy_denied");
    }

    #[test]
    fn runtime_doctor_persists_measured_metrics_and_marks_unavailable_metrics() {
        let base = temp_root();
        let root = base.join("project");
        fs::create_dir_all(&root).unwrap();
        let paths = test_paths(&base, &root);
        let session = format!("metrics:{}", Uuid::new_v4());
        let root_timer = record_attempt_started(
            &paths,
            &session,
            Some("round-1"),
            Some("batch-1"),
            "edit_file",
            "args-a",
            "attempt-a",
            None,
        );
        record_attempt_finished(root_timer, false, false);
        let repair_timer = record_attempt_started(
            &paths,
            &session,
            Some("round-1"),
            Some("batch-1"),
            "edit_file",
            "args-b",
            "attempt-b",
            Some("attempt-a"),
        );
        record_attempt_finished(repair_timer, true, true);
        {
            let _model_wait = record_model_wait_started(&paths, &session);
            std::thread::sleep(Duration::from_millis(2));
        }
        let report = runtime_doctor_report(&paths, &session);
        assert_eq!(report["metricStatus"]["modelWaitMs"], json!("measured"));
        assert_eq!(report["metricStatus"]["repeatedInputTokens"], json!("unavailable"));
        assert_eq!(report["overallStatus"], json!("incomplete"));
        assert_eq!(report["toolLoopEfficiency"]["repairDepthMax"], json!(1));
        assert_eq!(report["toolLoopEfficiency"]["editFailureRecoveryDepthMax"], json!(1));
        assert!(report["toolLoopEfficiency"].get("repeatedInputTokens").is_none());

        METRICS.lock().unwrap().remove(&session);
        let after_restart = runtime_doctor_report(&paths, &session);
        assert_eq!(after_restart["toolLoopEfficiency"]["toolAttempts"], json!(2));
        assert_eq!(after_restart["metricStatus"]["modelWaitMs"], json!("measured"));
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn durable_validation_pass_is_required_and_invalidated_by_mutation() {
        let base = temp_root();
        let root = base.join("project");
        let data = base.join("data");
        fs::create_dir_all(root.join(".codedweller")).unwrap();
        fs::write(root.join("source.txt"), "before\n").unwrap();
        fs::write(
            root.join(VALIDATION_MANIFEST_PATH),
            r#"{"version":1,"commands":[{"id":"check","label":"check","argv":["bun","--version"],"scope":"workspace","mandatory":true,"runWhen":[{"kind":"always"}]}]}"#,
        )
        .unwrap();
        let paths = crate::paths::CodeDwellerPaths::from_roots(data, "test".into(), root.clone());
        paths.ensure_directories().unwrap();
        let missing = ensure_mandatory_validation_current(&paths, &root).unwrap_err();
        assert_eq!(missing.code, "mandatory_validation_unresolved");
        assert!(!missing.details["mandatoryCommands"].as_array().unwrap().is_empty());

        let repository_fingerprint = repository_tree_hash(&root).unwrap();
        let manifest_fingerprint = validation_manifest_fingerprint(&root).unwrap().unwrap();
        let policy_fingerprint = effective_policy_fingerprint(&paths);
        let state = DurableValidationState {
            version: 1,
            workspace: project_root_id(&root),
            workspace_root: root.to_string_lossy().to_string(),
            lineage_id: "lineage:test".into(),
            lineage_origin_fingerprint: repository_fingerprint.clone(),
            mutation_count: 0,
            repository_fingerprint: repository_fingerprint.clone(),
            validated_repository_fingerprint: Some(repository_fingerprint),
            status: "passed".into(),
            reason: "mandatory commands passed".into(),
            manifest_fingerprint,
            effective_policy_fingerprint: policy_fingerprint,
            environment_fingerprint: "env:test".into(),
            environment_binding_fingerprint: environment_binding_fingerprint(
                &root,
                &load_validation_manifest(&root)
                    .unwrap()
                    .commands
                    .iter()
                    .filter(|command| command.mandatory)
                    .collect::<Vec<_>>(),
            ),
            commands: Vec::new(),
            baselines: BTreeMap::new(),
            updated_at: Utc::now().to_rfc3339(),
        };
        persist_validation_state(&paths, &root, &state).unwrap();
        ensure_mandatory_validation_current(&paths, &root).unwrap();

        fs::write(root.join("source.txt"), "after\n").unwrap();
        invalidate_validation_after_mutation(&paths, &root, "test_edit").unwrap();
        let stale = ensure_mandatory_validation_current(&paths, &root).unwrap_err();
        assert_eq!(stale.code, "mandatory_validation_unresolved");
        let persisted = read_validation_state(&paths, &root).unwrap().unwrap();
        assert_eq!(persisted.status, "stale");
        assert!(persisted.validated_repository_fingerprint.is_none());
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn durable_validation_pass_becomes_stale_when_validation_executable_changes() {
        let base = temp_root();
        let root = base.join("project");
        let executable = base.join("validator.bin");
        fs::create_dir_all(root.join(".codedweller")).unwrap();
        fs::write(&executable, "validator-version-one").unwrap();
        fs::write(
            root.join(VALIDATION_MANIFEST_PATH),
            serde_json::to_vec(&json!({
                "version": 1,
                "commands": [{
                    "id": "external-validator",
                    "label": "external validator",
                    "argv": [executable.to_string_lossy()],
                    "scope": "workspace",
                    "mandatory": true,
                    "runWhen": [{"kind":"always"}]
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        let paths = test_paths(&base, &root);
        seed_current_validation_pass(&paths, &root);
        ensure_mandatory_validation_current(&paths, &root).unwrap();

        fs::write(&executable, "validator-version-two").unwrap();

        let stale = ensure_mandatory_validation_current(&paths, &root).unwrap_err();
        assert_eq!(stale.code, "mandatory_validation_unresolved");
        let _ = fs::remove_dir_all(base);
    }

    #[tokio::test]
    async fn spawn_and_manifest_failures_replace_an_older_pass_with_durable_blocked_state() {
        let base = temp_root();
        let root = base.join("project");
        fs::create_dir_all(root.join(".codedweller")).unwrap();
        let nonexistent_bun = root.join("missing").join("bun.exe");
        let manifest = json!({
            "version":1,
            "commands":[{
                "id":"spawn",
                "label":"spawn",
                "argv":[nonexistent_bun],
                "scope":"workspace",
                "mandatory":true,
                "runWhen":[{"kind":"always"}]
            }]
        });
        fs::write(root.join(VALIDATION_MANIFEST_PATH), serde_json::to_vec(&manifest).unwrap()).unwrap();
        let paths = test_paths(&base, &root);
        seed_current_validation_pass(&paths, &root);
        let request = ValidateProjectRequest {
            changed_files: Vec::new(),
            include_full_suite: false,
            command_ids: Vec::new(),
            capture_baseline: false,
        };
        let spawn_error = validate_project(&paths, &root, request.clone(), "spawn-session", None)
            .await
            .unwrap_err();
        assert_eq!(spawn_error.code, "validation_spawn_failed");
        let after_spawn = read_validation_state(&paths, &root).unwrap().unwrap();
        assert_eq!(after_spawn.status, "blocked");
        assert!(after_spawn.validated_repository_fingerprint.is_none());

        fs::write(root.join(VALIDATION_MANIFEST_PATH), b"{ invalid json").unwrap();
        seed_current_validation_pass(&paths, &root);
        let config_error = validate_project(&paths, &root, request, "config-session", None)
            .await
            .unwrap_err();
        assert_eq!(config_error.code, "validation_manifest_invalid");
        let after_config = read_validation_state(&paths, &root).unwrap().unwrap();
        assert_eq!(after_config.status, "blocked");
        assert!(after_config.validated_repository_fingerprint.is_none());
        let _ = fs::remove_dir_all(base);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn validation_timeout_cannot_preserve_an_older_pass() {
        let base = temp_root();
        let root = base.join("project");
        fs::create_dir_all(root.join(".codedweller")).unwrap();
        let manifest = json!({
            "version":1,
            "commands":[{
                "id":"timeout",
                "label":"timeout",
                "argv":["bun","-e","setTimeout(() => {}, 30000)"],
                "scope":"workspace",
                "mandatory":true,
                "timeoutMs":250,
                "runWhen":[{"kind":"always"}]
            }]
        });
        fs::write(root.join(VALIDATION_MANIFEST_PATH), serde_json::to_vec(&manifest).unwrap()).unwrap();
        let paths = test_paths(&base, &root);
        seed_current_validation_pass(&paths, &root);
        let report = validate_project(
            &paths,
            &root,
            ValidateProjectRequest {
                changed_files: Vec::new(),
                include_full_suite: false,
                command_ids: Vec::new(),
                capture_baseline: false,
            },
            "timeout-session",
            None,
        )
        .await
        .unwrap();
        assert_ne!(report["status"], json!("passed"));
        let state = read_validation_state(&paths, &root).unwrap().unwrap();
        assert_ne!(state.status, "passed");
        assert!(state.validated_repository_fingerprint.is_none());
        assert!(state.commands[0].termination.as_ref().unwrap().requested);
        let _ = fs::remove_dir_all(base);
    }
}
