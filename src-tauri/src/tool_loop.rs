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
#[cfg(test)]
use crate::flint::process_tree::ProcessTreeGuard;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{self, Write};
#[cfg(test)]
use std::io::Read;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::process::Stdio;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

const TOOL_ERROR_PREFIX: &str = "CODEDWELLER_TOOL_ERROR:";
const MAX_CANDIDATES: usize = 3;
const MAX_CANDIDATE_PREVIEW_CHARS: usize = 480;
const MAX_CACHE_ENTRIES: usize = 512;
const MAX_FILE_BASE_TOKENS: usize = 4096;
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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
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
    /// Present only when the edit also repaired a mixed-ending file, so the
    /// extra changed lines in the diff are explained rather than mysterious.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line_ending_normalized: Option<LineEndingNormalization>,
    pub hunks_applied: usize,
    pub lines_added: usize,
    pub lines_removed: usize,
}

#[derive(Debug, Clone)]
struct FileBaseTokenRecord {
    session_key: String,
    path_identity: String,
    identity: FileBaseIdentity,
}

#[derive(Default)]
struct FileBaseTokenStore {
    entries: HashMap<String, FileBaseTokenRecord>,
    order: VecDeque<String>,
}

static FILE_BASE_TOKENS: LazyLock<Mutex<FileBaseTokenStore>> =
    LazyLock::new(|| Mutex::new(FileBaseTokenStore::default()));

pub(crate) fn issue_file_base_token(
    session_key: &str,
    path: &Path,
    identity: &FileBaseIdentity,
) -> String {
    let token = format!("base:{}", Uuid::new_v4().simple());
    let record = FileBaseTokenRecord {
        session_key: session_key.to_string(),
        path_identity: crate::path_safety::resolve_for_containment(path),
        identity: identity.clone(),
    };
    let mut store = FILE_BASE_TOKENS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    while store.entries.len() >= MAX_FILE_BASE_TOKENS {
        let Some(oldest) = store.order.pop_front() else {
            break;
        };
        store.entries.remove(&oldest);
    }
    store.order.push_back(token.clone());
    store.entries.insert(token.clone(), record);
    token
}

pub(crate) fn resolve_file_base_token(
    session_key: &str,
    path: &Path,
    token: &str,
) -> Result<FileBaseIdentity, ToolLoopError> {
    let path_identity = crate::path_safety::resolve_for_containment(path);
    let store = FILE_BASE_TOKENS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(record) = store.entries.get(token) else {
        return Err(ToolLoopError::new("invalid_base_token", Some(path), true)
            .detail("reason", "baseToken is unknown or expired; reread the file"));
    };
    if record.session_key != session_key {
        return Err(ToolLoopError::new("invalid_base_token", Some(path), true)
            .detail("reason", "baseToken belongs to a different session; reread the file"));
    }
    if record.path_identity != path_identity {
        return Err(ToolLoopError::new("invalid_base_token", Some(path), true)
            .detail("reason", "baseToken belongs to a different file; reread this file"));
    }
    Ok(record.identity.clone())
}

/// Resolve the model-authored base-token field without weakening the actual
/// read-before-write proof. Some local models defensively rewrite an opaque
/// `base:...` value into a `{{secret:...}}` placeholder even though this token
/// is not a credential. In that one transport shape, recover the most recent
/// token that this host itself issued for the same session + canonical path.
///
/// A real `base:` token stays strict: wrong-session/path/unknown tokens are
/// never silently substituted. The recovered identity is still checked against
/// the live file by the normal stale-base gate before any mutation happens.
pub(crate) fn resolve_model_file_base_token(
    session_key: &str,
    path: &Path,
    token: &str,
) -> Result<FileBaseIdentity, ToolLoopError> {
    match resolve_file_base_token(session_key, path, token) {
        Ok(identity) => Ok(identity),
        Err(error) if token.trim().starts_with("{{secret:") => {
            let path_identity = crate::path_safety::resolve_for_containment(path);
            let store = FILE_BASE_TOKENS
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let recovered = store.order.iter().rev().find_map(|issued| {
                let record = store.entries.get(issued)?;
                (record.session_key == session_key && record.path_identity == path_identity)
                    .then(|| record.identity.clone())
            });
            recovered.ok_or_else(|| {
                error.detail(
                    "reason",
                    "baseToken was rewritten as a secret placeholder, but no read_file token exists for this session and file; reread the file",
                )
            })
        }
        Err(error) => Err(error),
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LineEndingNormalization {
    pub from: LineEnding,
    pub to: LineEnding,
    pub normalized_lines: usize,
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

/// Error channel for a bound filesystem mutation whose transaction machinery
/// can fail independently of the OS operation itself. The OS error is retained
/// verbatim so Flint can preserve C09's typed `IoFailure`; journal/preparation
/// failures become an explicit `Other` only at the Flint host boundary.
pub(crate) enum BoundFilesystemCommitError {
    Io(io::Error),
    Transaction(ToolLoopError),
}

impl BoundFilesystemCommitError {
    pub(crate) fn into_io_error(self) -> io::Error {
        match self {
            Self::Io(error) => error,
            Self::Transaction(error) => io::Error::other(error.to_string()),
        }
    }
}

impl From<io::Error> for BoundFilesystemCommitError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<ToolLoopError> for BoundFilesystemCommitError {
    fn from(error: ToolLoopError) -> Self {
        Self::Transaction(error)
    }
}

pub(crate) fn typed_error_payload(message: &str) -> Option<Value> {
    serde_json::from_str(message.strip_prefix(TOOL_ERROR_PREFIX)?).ok()
}

/// Parse a typed tool-error payload embedded anywhere in a message.
///
/// Some hosts wrap their own prose around the payload they were handed — Flint
/// renders `Flint could not <action> <path>: <host error>` around the host
/// error verbatim — so the payload is a suffix rather than the whole string.
/// The prefix-anchored form stays the fast path.
pub(crate) fn embedded_typed_error_payload(message: &str) -> Option<Value> {
    if let Some(payload) = typed_error_payload(message) {
        return Some(payload);
    }
    let (_, tail) = message.rsplit_once(TOOL_ERROR_PREFIX)?;
    serde_json::from_str(tail).ok()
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

/// How a rewrite should terminate its lines, and what it repairs by doing so.
///
/// `detected` is what the file is today and may be `Mixed`; `write` is what the
/// rewrite emits and never is. A mixed file is not a file the editor should
/// refuse: refusing left the native path permanently locked out of any file a
/// stray ending had touched, so edits escaped to raw shell — outside the
/// transaction store, undo, and the diff timeline — and each escape wrote more
/// stray endings. Rewriting to the dominant ending repairs the file on first
/// touch instead, and `normalized_lines` reports the strays that changed so the
/// repair is visible rather than silent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LineEndingPlan {
    pub detected: LineEnding,
    pub write: LineEnding,
    pub normalized_lines: usize,
}

pub(crate) fn plan_line_ending(text: &str) -> LineEndingPlan {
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
        // Ties go to CRLF: a lone stray LF in an otherwise CRLF file is the
        // common damage case, and the tie only arises on tiny files.
        (true, true) => LineEndingPlan {
            detected: LineEnding::Mixed,
            write: if crlf >= lf { LineEnding::Crlf } else { LineEnding::Lf },
            normalized_lines: crlf.min(lf),
        },
        (true, false) => LineEndingPlan {
            detected: LineEnding::Crlf,
            write: LineEnding::Crlf,
            normalized_lines: 0,
        },
        _ => LineEndingPlan {
            detected: LineEnding::Lf,
            write: LineEnding::Lf,
            normalized_lines: 0,
        },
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

/// How a file's bytes encode its text, so a rewrite can put it back the way it
/// was found.
///
/// UTF-16 is here because refusing it was never a decision - the editor works
/// on Rust strings, Rust strings are UTF-8, and the refusal was just the error
/// branch of that conversion. It locked the editor out of files that older
/// Windows and Java projects are full of, and the agent answered by editing
/// them through a spawned process instead, outside the transaction store.
///
/// Detection is by byte-order mark only. A BOM is conclusive; guessing between
/// Windows-1252, Latin-1 and friends is not, and a wrong guess corrupts every
/// non-ASCII character in the file while the undo snapshot records the damage
/// as if it were intended. Those still refuse, and now say what was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TextEncoding {
    Utf8 { bom: bool },
    Utf16Le,
    Utf16Be,
}

fn decode_text(bytes: &[u8], path: &Path) -> Result<(String, TextEncoding), ToolLoopError> {
    let decode_utf16 = |body: &[u8], big_endian: bool| -> Result<String, ToolLoopError> {
        if body.len() % 2 != 0 {
            return Err(ToolLoopError::new("unsupported_encoding", Some(path), false)
                .detail("detectedEncoding", if big_endian { "utf-16be" } else { "utf-16le" })
                .detail("reason", "file ends mid-character: odd byte length for a 16-bit encoding"));
        }
        let units = body
            .chunks_exact(2)
            .map(|pair| {
                if big_endian {
                    u16::from_be_bytes([pair[0], pair[1]])
                } else {
                    u16::from_le_bytes([pair[0], pair[1]])
                }
            })
            .collect::<Vec<_>>();
        String::from_utf16(&units).map_err(|error| {
            ToolLoopError::new("unsupported_encoding", Some(path), false)
                .detail("detectedEncoding", if big_endian { "utf-16be" } else { "utf-16le" })
                .detail("rawError", error.to_string())
        })
    };
    if let Some(body) = bytes.strip_prefix(&[0xff, 0xfe]) {
        return decode_utf16(body, false).map(|text| (text, TextEncoding::Utf16Le));
    }
    if let Some(body) = bytes.strip_prefix(&[0xfe, 0xff]) {
        return decode_utf16(body, true).map(|text| (text, TextEncoding::Utf16Be));
    }
    let (body, bom) = match bytes.strip_prefix(&[0xef, 0xbb, 0xbf]) {
        Some(body) => (body, true),
        None => (bytes, false),
    };
    String::from_utf8(body.to_vec())
        .map(|text| (text, TextEncoding::Utf8 { bom }))
        .map_err(|error| {
            ToolLoopError::new("unsupported_encoding", Some(path), false)
                .detail("detectedEncoding", "unknown (not utf-8, and no utf-16 byte-order mark)")
                .detail("rawError", error.to_string())
        })
}

fn encode_text(text: &str, encoding: TextEncoding) -> Vec<u8> {
    match encoding {
        TextEncoding::Utf8 { bom } => {
            let mut bytes = Vec::with_capacity(text.len() + usize::from(bom) * 3);
            if bom {
                bytes.extend_from_slice(&[0xef, 0xbb, 0xbf]);
            }
            bytes.extend_from_slice(text.as_bytes());
            bytes
        }
        TextEncoding::Utf16Le | TextEncoding::Utf16Be => {
            let big_endian = encoding == TextEncoding::Utf16Be;
            let mut bytes = Vec::with_capacity(text.len() * 2 + 2);
            bytes.extend_from_slice(if big_endian { &[0xfe, 0xff] } else { &[0xff, 0xfe] });
            for unit in text.encode_utf16() {
                bytes.extend_from_slice(&if big_endian {
                    unit.to_be_bytes()
                } else {
                    unit.to_le_bytes()
                });
            }
            bytes
        }
    }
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
    pub(crate) path: PathBuf,
    pub(crate) original_bytes: Vec<u8>,
    pub(crate) updated_bytes: Vec<u8>,
    pub(crate) result: AppliedFilePatch,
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
    let (original_text, encoding) = decode_text(&original_bytes, path)?;
    let plan = plan_line_ending(&original_text);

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

    let updated_text = encode_line_endings(&updated, plan.write);
    let updated_bytes = encode_text(&updated_text, encoding);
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
            line_ending: plan.write,
            line_ending_normalized: (plan.detected == LineEnding::Mixed).then_some(
                LineEndingNormalization {
                    from: LineEnding::Mixed,
                    to: plan.write,
                    normalized_lines: plan.normalized_lines,
                },
            ),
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
    let plan = plan_line_ending(current_text);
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
    Ok(encode_line_endings(&updated, plan.write))
}

fn temp_path_for(path: &Path) -> PathBuf {
    let name = path.file_name().and_then(|value| value.to_str()).unwrap_or("file");
    path.with_file_name(format!(".{name}.codedweller-{}.tmp", Uuid::new_v4()))
}

/// Staged bytes must live on the same volume as the target: `replace_staged`
/// uses `MoveFileExW` without `MOVEFILE_COPY_ALLOWED`, which fails with
/// `ERROR_NOT_SAME_DEVICE` across volumes. The transaction store lives under the
/// app data root, so staging there breaks every write to another drive.
fn staged_path_for(path: &Path) -> PathBuf {
    let name = path.file_name().and_then(|value| value.to_str()).unwrap_or("file");
    path.with_file_name(format!(".{name}.codedweller-{}.staged", Uuid::new_v4()))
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

#[derive(Debug)]
pub(crate) struct StagedReplaceFailure {
    pub operation: &'static str,
    pub error: std::io::Error,
    pub operation_duration_us: u128,
    pub gate_wait_us: u128,
    pub initial_move_error: Option<i32>,
}

impl StagedReplaceFailure {
    pub(crate) fn new(operation: &'static str, error: std::io::Error, elapsed: std::time::Duration) -> Self {
        Self { operation, error, operation_duration_us: elapsed.as_micros(), gate_wait_us: 0, initial_move_error: None }
    }
}

impl std::fmt::Display for StagedReplaceFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { self.error.fmt(f) }
}

pub(crate) fn replace_session_staged(temporary: &Path, target: &Path) -> Result<(), StagedReplaceFailure> {
    #[cfg(windows)]
    { replace_staged_windows(temporary, target, true) }
    #[cfg(not(windows))]
    {
        let started = std::time::Instant::now();
        fs::rename(temporary, target).map_err(|error| StagedReplaceFailure::new("rename", error, started.elapsed()))
    }
}

#[cfg(windows)]
pub(crate) fn replace_staged(temporary: &Path, target: &Path) -> std::io::Result<()> {
    replace_staged_windows(temporary, target, false).map_err(|failure| failure.error)
}

#[cfg(windows)]
fn replace_staged_windows(temporary: &Path, target: &Path, allow_open_readers: bool) -> Result<(), StagedReplaceFailure> {
    use std::os::windows::{ffi::{OsStrExt, OsStringExt}, fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        SetFileInformationByHandle, FileRenameInfoEx, FILE_RENAME_INFO, DELETE, FILE_FLAG_OPEN_REPARSE_POINT,
    };
    // Windows MoveFileExW does not automatically accept a staged filename that
    // crosses MAX_PATH. Canonicalize only the existing parent, never the leaf:
    // the target may be absent or a link that must be replaced, not followed.
    // On Windows canonicalize returns an absolute verbatim (\\?\) path.
    let verbatim_parent_path = |path: &Path| -> std::io::Result<Vec<u16>> {
        let parent = path.parent().filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let leaf = path.file_name().ok_or_else(|| std::io::Error::new(
            std::io::ErrorKind::InvalidInput, "staged replacement requires a filename",
        ))?;
        let absolute = parent.canonicalize()?.join(leaf);
        Ok(absolute.as_os_str().encode_wide().chain(Some(0)).collect())
    };
    let started = std::time::Instant::now();
    let source = verbatim_parent_path(temporary)
        .map_err(|error| StagedReplaceFailure::new("canonicalize_source_parent", error, started.elapsed()))?;
    let started = std::time::Instant::now();
    let destination = verbatim_parent_path(target)
        .map_err(|error| StagedReplaceFailure::new("canonicalize_target_parent", error, started.elapsed()))?;
    let investigation_started = std::time::Instant::now();
    let ok = unsafe {
        MoveFileExW(
            source.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok == 0 {
        let error = std::io::Error::last_os_error();
        #[cfg(test)]
        crate::sessions::session_persistence_tests::record_operation(
            "MoveFileExW", 9, target, investigation_started.elapsed(), error.raw_os_error(),
        );
        if !allow_open_readers || !matches!(error.raw_os_error(), Some(5 | 32)) {
            return Err(StagedReplaceFailure::new("MoveFileExW", error, investigation_started.elapsed()));
        }
        let initial_move_error = error.raw_os_error();
        // POSIX replacement keeps an existing reader's old snapshot valid across processes.
        let result = (|| {
            use windows_sys::Wdk::Storage::FileSystem::{FILE_RENAME_POSIX_SEMANTICS, FILE_RENAME_REPLACE_IF_EXISTS};
            let started = std::time::Instant::now();
            let source_path = std::ffi::OsString::from_wide(&source[..source.len() - 1]);
            let file = fs::OpenOptions::new().access_mode(DELETE)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(source_path)
                .map_err(|error| StagedReplaceFailure::new("CreateFileW(staged source)", error, started.elapsed()))?;
            let size = std::mem::size_of::<FILE_RENAME_INFO>() + destination.len() * 2;
            let size_u32 = u32::try_from(size).map_err(|_| StagedReplaceFailure::new(
                "encode_rename_information", std::io::Error::other("rename information exceeds Windows buffer limit"), started.elapsed(),
            ))?;
            // usize storage supplies HANDLE alignment plus space for the trailing UTF-16 name.
            let mut storage = vec![0usize; size.div_ceil(std::mem::size_of::<usize>())];
            let info = storage.as_mut_ptr().cast::<FILE_RENAME_INFO>();
            unsafe {
                (*info).Anonymous.Flags = FILE_RENAME_REPLACE_IF_EXISTS | FILE_RENAME_POSIX_SEMANTICS;
                (*info).FileNameLength = ((destination.len() - 1) * 2) as u32;
                std::ptr::copy_nonoverlapping(destination.as_ptr(), std::ptr::addr_of_mut!((*info).FileName).cast::<u16>(), destination.len());
            }
            let started = std::time::Instant::now();
            let ok = unsafe { SetFileInformationByHandle(file.as_raw_handle(), FileRenameInfoEx, info.cast(), size_u32) };
            let result = if ok == 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) };
            #[cfg(test)]
            crate::sessions::session_persistence_tests::record_operation(
                "SetFileInformationByHandle(FileRenameInfoEx)", 3, target, started.elapsed(), result.as_ref().err().and_then(std::io::Error::raw_os_error),
            );
            result.map_err(|error| StagedReplaceFailure::new("SetFileInformationByHandle(FileRenameInfoEx)", error, started.elapsed()))
        })();
        result.map_err(|mut failure| { failure.initial_move_error = initial_move_error; failure })
    } else {
        #[cfg(test)]
        crate::sessions::session_persistence_tests::record_operation(
            "MoveFileExW", 9, target, investigation_started.elapsed(), None,
        );
        Ok(())
    }
}

#[cfg(not(windows))]
pub(crate) fn replace_staged(temporary: &Path, target: &Path) -> std::io::Result<()> {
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
pub(crate) struct FilesystemVersionIdentity {
    pub(crate) file_id: String,
    pub(crate) modified: u128,
    pub(crate) changed: u128,
    pub(crate) byte_length: u64,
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

/// A removal marker is intent evidence, never a snapshot of a directory.
/// This also recognizes schema-3 journals written by older versions.
fn removal_intent(directory: &Path, journal: &PatchTransactionJournal) -> Option<&'static str> {
    let [entry] = journal.entries.as_slice() else { return None };
    if entry.staged_path != directory.join("removed.marker") { return None; }
    match fs::read(&entry.staged_path).ok()?.as_slice() {
        b"recursive" => Some("recursive directory removal"),
        b"single" => Some("single-file removal"),
        _ => None,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TransactionRecoveryIncident {
    pub transaction_id: String,
    pub status: String,
    pub reason: String,
    pub evidence_path: String,
    pub target_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_event_id: Option<String>,
}

/// Recovery evidence lives at <data>/cache/tool-loop/{transactions,transaction-quarantine}/<id>.
/// Only that known layout can write to the app's ordinary Runtime Logs.
fn transaction_incident_log_paths(evidence: &Path) -> Option<crate::paths::CodeDwellerPaths> {
    let store = evidence.parent()?;
    if !matches!(store.file_name()?.to_str()?, "transactions" | "transaction-quarantine") {
        return None;
    }
    let tool_loop = store.parent()?;
    if tool_loop.file_name()?.to_str()? != "tool-loop" { return None; }
    let cache = tool_loop.parent()?;
    if cache.file_name()?.to_str()? != "cache" { return None; }
    Some(crate::paths::CodeDwellerPaths::for_data_root(cache.parent()?.to_path_buf()))
}

fn record_transaction_incident_in_runtime_logs(incident: &mut TransactionRecoveryIncident) {
    let evidence = Path::new(&incident.evidence_path);
    let Some(paths) = transaction_incident_log_paths(evidence) else { return };
    let marker = evidence.join("runtime-log-recorded.marker");
    let event_id = format!("transaction-recovery-{}", incident.transaction_id);
    if marker.is_file() {
        incident.log_event_id = Some(event_id);
        return;
    }
    let event = json!({
        "type": "transactionRecoveryIncident",
        "eventId": event_id,
        "source": "tool-loop",
        "status": "unresolved",
        "cause": "transaction_recovery_failed",
        "summary": "An earlier file operation was interrupted. Remaining files were left untouched during recovery.",
        "payload": {
            "transactionId": incident.transaction_id,
            "recoveryStatus": incident.status,
            "reason": incident.reason,
            "affectedPaths": incident.target_paths,
            "evidencePath": incident.evidence_path,
        }
    });
    if let Err(error) = crate::execution_stream::append_daily_log_line(&paths, &event) {
        eprintln!("[transaction-recovery] could not record incident in Runtime Logs: {error:?}");
        return;
    }
    incident.log_event_id = Some(event_id);
    if let Err(error) = fs::write(&marker, b"recorded") {
        eprintln!("[transaction-recovery] could not mark Runtime Logs incident recorded: {error}");
    }
}

fn quarantine_transaction(
    directory: &Path,
    mut journal: Option<&mut PatchTransactionJournal>,
    status: &str,
    reason: &str,
) -> TransactionRecoveryIncident {
    let transaction_id = journal.as_ref().map(|value| value.transaction_id.clone())
        .or_else(|| directory.file_name().map(|name| name.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "unknown".to_string());
    let target_paths = journal.as_ref().map(|value| value.entries.iter()
        .map(|entry| entry.target_path.to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    if let Some(journal) = journal.as_deref_mut() {
        journal.state = status.to_string();
        journal.updated_at = Utc::now();
        if let Err(error) = persist_transaction_journal(directory, journal) {
            eprintln!("[transaction-recovery] could not mark {transaction_id} terminal: {error}");
        }
    }
    let quarantine_root = directory.parent().unwrap_or(directory)
        .parent().unwrap_or(directory).join("transaction-quarantine");
    let destination = quarantine_root.join(&transaction_id);
    let mut evidence = directory.to_path_buf();
    if let Err(error) = fs::create_dir_all(&quarantine_root) {
        eprintln!("[transaction-recovery] cannot create quarantine directory: {error}");
    } else {
        let destination = if destination.exists() {
            quarantine_root.join(format!("{transaction_id}-{}", Uuid::new_v4()))
        } else { destination };
        match fs::rename(directory, &destination) {
            Ok(()) => evidence = destination,
            Err(error) => eprintln!("[transaction-recovery] cannot quarantine {transaction_id}: {error}"),
        }
    }
    let mut incident = TransactionRecoveryIncident {
        transaction_id,
        status: status.to_string(),
        reason: reason.to_string(),
        evidence_path: evidence.to_string_lossy().into_owned(),
        target_paths,
        log_event_id: None,
    };
    record_transaction_incident_in_runtime_logs(&mut incident);
    if let Err(error) = fs::write(evidence.join("incident.json"),
        serde_json::to_vec_pretty(&incident).unwrap_or_default()) {
        eprintln!("[transaction-recovery] could not save incident: {error}");
    }
    eprintln!("[transaction-recovery] {}: {} (evidence: {})", incident.status, incident.reason, incident.evidence_path);
    incident
}

/// Read durable evidence from both the quarantine and an active store that
/// could not be renamed. Merely listing incidents never changes a live target.
#[tauri::command]
pub(crate) fn tool_loop_transaction_incidents(
    paths: tauri::State<'_, crate::paths::CodeDwellerPaths>,
) -> Result<Vec<TransactionRecoveryIncident>, String> {
    let base = paths.cache.join("tool-loop");
    let mut result = Vec::new();
    for location in [base.join("transaction-quarantine"), base.join("transactions")] {
        if !location.exists() { continue; }
        let entries = fs::read_dir(&location)
            .map_err(|error| format!("read transaction incident store {}: {error}", location.display()))?;
        for entry in entries {
            let entry = entry.map_err(|error| error.to_string())?;
            let directory = entry.path();
            if !directory.is_dir() { continue; }
            if let Ok(bytes) = fs::read(directory.join("incident.json")) {
                if let Ok(mut incident) = serde_json::from_slice::<TransactionRecoveryIncident>(&bytes) {
                    record_transaction_incident_in_runtime_logs(&mut incident);
                    result.push(incident);
                    continue;
                }
            }
            if location.ends_with("transactions") { continue; }
            let journal = fs::read(transaction_journal_path(&directory)).ok()
                .and_then(|bytes| serde_json::from_slice::<PatchTransactionJournal>(&bytes).ok());
            let mut incident = TransactionRecoveryIncident {
                transaction_id: directory.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                status: journal.as_ref().map(|value| value.state.clone()).unwrap_or_else(|| "quarantined".into()),
                reason: "Transaction evidence could not be fully decoded; no files were changed during recovery".into(),
                evidence_path: directory.to_string_lossy().into_owned(),
                target_paths: journal.map(|value| value.entries.into_iter()
                    .map(|entry| entry.target_path.to_string_lossy().into_owned()).collect()).unwrap_or_default(),
                log_event_id: None,
            };
            record_transaction_incident_in_runtime_logs(&mut incident);
            result.push(incident);
        }
    }
    result.sort_by(|left, right| left.transaction_id.cmp(&right.transaction_id));
    Ok(result)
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
    if let Err(error) = file.write_all(bytes).and_then(|_| file.sync_all()) {
        // create_new succeeded, so this operation created the file. Never
        // leave its partial contents behind if writing or syncing fails.
        drop(file);
        let mut failure = ToolLoopError::new("transaction_prepare_failed", Some(path), true)
            .detail("rawError", error.to_string());
        if let Err(cleanup_error) = fs::remove_file(path) {
            failure = failure.detail("cleanupError", cleanup_error.to_string());
        }
        return Err(failure);
    }
    Ok(())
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

fn restore_transaction_entry(
    entry: &PatchTransactionEntry,
    single_file_removal: bool,
) -> Result<RollbackDisposition, String> {
    if single_file_removal && entry.state != PatchTransactionEntryState::Prepared {
        // Removal journals differ from a file-creation journal: the original
        // definitely existed, even if the pre-delete content was unreadable.
        // Only a genuinely absent target may be recreated from its saved bytes.
        match fs::symlink_metadata(&entry.target_path) {
            Ok(_) => {
                return if entry.original_identity.as_ref().is_some_and(|original|
                    identity_matches(&entry.target_path, original)) {
                    Ok(RollbackDisposition::AlreadyOriginal)
                } else {
                    Err(format!("single-file removal target changed; preserving live target: {}",
                        entry.target_path.display()))
                };
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("inspect deleted file {}: {error}", entry.target_path.display())),
        }
        let (Some(original), Some(backup_path)) =
            (&entry.original_identity, &entry.backup_path) else {
            return Err(format!("deleted file has no recoverable backup: {}", entry.target_path.display()));
        };
        let bytes = fs::read(backup_path)
            .map_err(|error| format!("read deleted file backup {}: {error}", backup_path.display()))?;
        if bytes.len() as u64 != original.byte_length || sha256_bytes(&bytes) != original.sha256 {
            return Err(format!("deleted file backup is corrupt: {}", backup_path.display()));
        }
        // Hard-linking a fully staged file creates the missing name atomically.
        // Some filesystems cannot create hard links; fall back to create_new,
        // which still refuses to overwrite a target created in the meantime.
        let staged = stage_file(&entry.target_path, &bytes).map_err(|error| error.to_string())?;
        let restored = fs::hard_link(&staged, &entry.target_path).or_else(|link_error| {
            write_new_synced(&entry.target_path, &bytes).map_err(|write_error| {
                io::Error::other(format!(
                    "hard-link restore failed: {link_error}; non-overwriting restore failed: {write_error}"
                ))
            })
        });
        let _ = fs::remove_file(&staged);
        restored.map_err(|error| format!("restore deleted file without overwriting {}: {error}",
            entry.target_path.display()))?;
        apply_recorded_permissions(&entry.target_path, entry.original_readonly, entry.original_unix_mode)
            .map_err(|error| format!("restore deleted file permissions {}: {error}", entry.target_path.display()))?;
        return if identity_matches(&entry.target_path, original) {
            Ok(RollbackDisposition::Restored)
        } else {
            Err(format!("restored deleted file content does not match backup: {}", entry.target_path.display()))
        };
    }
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

fn single_file_removal_cannot_be_recovered(entry: &PatchTransactionEntry) -> bool {
    if entry.state == PatchTransactionEntryState::Prepared { return false; }
    match fs::symlink_metadata(&entry.target_path) {
        Ok(_) => !entry.original_identity.as_ref().is_some_and(|original|
            identity_matches(&entry.target_path, original)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let (Some(original), Some(backup)) = (&entry.original_identity, &entry.backup_path) else {
                return true;
            };
            match fs::read(backup) {
                Ok(bytes) => bytes.len() as u64 != original.byte_length || sha256_bytes(&bytes) != original.sha256,
                Err(error) => error.kind() == io::ErrorKind::NotFound,
            }
        }
        // Sharing violations and other inspection failures may clear later.
        Err(_) => false,
    }
}

fn rollback_transaction(
    directory: &Path,
    journal: &mut PatchTransactionJournal,
    cause: &str,
) -> ToolLoopError {
    let intent = removal_intent(directory, journal);
    if intent == Some("recursive directory removal")
        && journal.entries.iter().any(|entry| entry.state != PatchTransactionEntryState::Prepared)
    {
        let incident = quarantine_transaction(directory, Some(journal), "abandonedIrreversible",
            &format!("recursive directory removal was interrupted: {cause}; the live target was preserved"));
        return ToolLoopError::new("irreversible_delete_abandoned", None, false)
            .detail("transactionId", incident.transaction_id)
            .detail("recoveryArtifacts", incident.evidence_path)
            .detail("transactionRolledBack", false);
    }
    journal.state = "rollingBack".to_string();
    journal.updated_at = Utc::now();
    let _ = persist_transaction_journal(directory, journal);
    let mut restored = Vec::new();
    let mut unrestored = Vec::new();
    let mut untouched = Vec::new();
    let mut restoration_errors = BTreeMap::new();
    for entry in journal.entries.iter().rev() {
        match restore_transaction_entry(entry, intent == Some("single-file removal")) {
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
            // Staged files live beside their targets; a verified rollback owns
            // the ones that were never moved into place.
            for entry in &journal.entries {
                let _ = fs::remove_file(&entry.staged_path);
            }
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
        let irrecoverable_removal = intent == Some("single-file removal")
            && journal.entries.iter().any(single_file_removal_cannot_be_recovered);
        let evidence = if irrecoverable_removal {
            quarantine_transaction(directory, Some(&mut *journal), "abandonedIrreversible",
                &format!("Single-file removal cannot be safely restored: {cause}; live target preserved"))
                .evidence_path
        } else {
            // Reversible edits/creates, and single-file removals with a valid
            // backup, keep their retryable journal for future recovery.
            let _ = persist_transaction_journal(directory, journal);
            directory.to_string_lossy().into_owned()
        };
        ToolLoopError::new("partial_rollback", None, false)
            .detail("rawError", cause)
            .detail("transactionId", journal.transaction_id.clone())
            .detail("transactionRolledBack", false)
            .detail("restoredFiles", json!(restored))
            .detail("untouchedFiles", json!(untouched))
            .detail("unrestoredFiles", json!(unrestored))
            .detail("restorationErrors", json!(restoration_errors))
            .detail("recoveryArtifacts", evidence)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CommittedFileEvidence {
    pub(crate) path: PathBuf,
    pub(crate) before: Option<FileBaseIdentity>,
    pub(crate) after: FileBaseIdentity,
}

#[derive(Debug, Clone)]
pub(crate) struct CommittedWriteEvidence {
    pub(crate) transaction_id: String,
    pub(crate) files: Vec<CommittedFileEvidence>,
}

fn commit_replacements_with_hook<F>(
    transaction_store: &Path,
    replacements: &[PreparedReplacement],
    on_committed: F,
) -> Result<String, ToolLoopError>
where
    F: FnOnce(&CommittedWriteEvidence) -> Result<(), ToolLoopError>,
{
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
    let mut entries: Vec<PatchTransactionEntry> = Vec::with_capacity(replacements.len());
    let discard_prepared = |entries: &[PatchTransactionEntry]| {
        for entry in entries {
            let _ = fs::remove_file(&entry.staged_path);
        }
        let _ = fs::remove_dir_all(&directory);
    };
    for (index, replacement) in replacements.iter().enumerate() {
        let backup_path = replacement.original_bytes.as_ref().map(|_| directory.join(format!("{index}.backup")));
        if let (Some(bytes), Some(path)) = (&replacement.original_bytes, &backup_path) {
            if let Err(error) = write_new_synced(path, bytes) {
                discard_prepared(&entries);
                return Err(error);
            }
        }
        // Staged beside the target, not inside the transaction store, so the
        // commit-time move never crosses a volume boundary.
        let staged_path = staged_path_for(&replacement.path);
        if let Some(parent) = staged_path.parent() {
            if let Err(error) = fs::create_dir_all(parent) {
                discard_prepared(&entries);
                return Err(ToolLoopError::new("transaction_prepare_failed", Some(parent), true)
                    .detail("rawError", error.to_string()));
            }
        }
        if let Err(error) = write_new_synced(&staged_path, &replacement.updated_bytes) {
            let _ = fs::remove_file(&staged_path);
            discard_prepared(&entries);
            return Err(error);
        }
        let metadata = fs::metadata(&replacement.path).ok();
        let readonly = metadata.as_ref().map(|value| value.permissions().readonly()).unwrap_or(false);
        let mode = metadata.as_ref().and_then(unix_mode);
        if metadata.is_some() {
            if let Err(error) = apply_recorded_permissions(&staged_path, readonly, mode) {
                let _ = fs::remove_file(&staged_path);
                discard_prepared(&entries);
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
        discard_prepared(&journal.entries);
        return Err(error);
    }
    journal.state = "committing".to_string();
    journal.updated_at = Utc::now();
    if let Err(error) = persist_transaction_journal(&directory, &journal) {
        discard_prepared(&journal.entries);
        return Err(error);
    }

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
        if let Err(error) = persist_transaction_journal(&directory, &journal) {
            return Err(rollback_transaction(&directory, &mut journal, &error.to_string()));
        }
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
    if let Err(error) = persist_transaction_journal(&directory, &journal) {
        return Err(rollback_transaction(&directory, &mut journal, &error.to_string()));
    }
    let evidence = CommittedWriteEvidence {
        transaction_id: transaction_id.clone(),
        files: journal
            .entries
            .iter()
            .map(|entry| CommittedFileEvidence {
                path: entry.target_path.clone(),
                before: entry.original_identity.clone(),
                after: entry
                    .staged_identity
                    .clone()
                    .expect("committed replacement always has staged identity"),
            })
            .collect(),
    };
    if let Err(error) = on_committed(&evidence) {
        return Err(rollback_transaction(
            &directory,
            &mut journal,
            &format!("durable post-commit evidence failed: {error}"),
        ));
    }
    let _ = fs::remove_dir_all(&directory);
    Ok(transaction_id)
}

pub(crate) fn commit_prepared_patches_with_hook<F>(
    transaction_store: &Path,
    prepared: Vec<PreparedPatch>,
    on_committed: F,
) -> Result<PatchCommitResult, ToolLoopError>
where
    F: FnOnce(&CommittedWriteEvidence) -> Result<(), ToolLoopError>,
{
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
    let transaction_id =
        commit_replacements_with_hook(transaction_store, &replacements, on_committed)?;
    Ok(PatchCommitResult {
        transaction_id,
        files: prepared.into_iter().map(|item| item.result).collect(),
    })
}

#[cfg(test)]
pub(crate) fn apply_file_patches(
    root: &Path,
    transaction_store: &Path,
    patches: Vec<FilePatch>,
) -> Result<PatchCommitResult, ToolLoopError> {
    apply_file_patches_with_hook(
        root,
        transaction_store,
        patches,
        MutationGateContext {
            tool_name: "apply_patch",
            source_session: "unscoped",
            authorization: None,
            additional_writable_roots: &[],
            protected_roots: &[],
        },
        |_| Ok(()),
    )
}

pub(crate) fn apply_file_patches_with_hook<F>(
    root: &Path,
    transaction_store: &Path,
    patches: Vec<FilePatch>,
    gate: MutationGateContext<'_>,
    on_committed: F,
) -> Result<PatchCommitResult, ToolLoopError>
where
    F: FnOnce(&CommittedWriteEvidence) -> Result<(), ToolLoopError>,
{
    let prepared = prepare_file_patches(root, patches, gate)?;
    commit_prepared_patches_with_hook(transaction_store, prepared, on_committed)
}

/// Resolve and fully plan a patch batch without mutating the workspace.
///
/// Main-chat mutation authority uses this as the common pre-mutation boundary:
/// every expected base and hunk is validated first, then staging or exact-turn
/// evidence can be prepared from the exact before/after bytes before anything
/// reaches disk.
pub(crate) fn prepare_file_patches(
    root: &Path,
    patches: Vec<FilePatch>,
    gate: MutationGateContext<'_>,
) -> Result<Vec<PreparedPatch>, ToolLoopError> {
    let mut prepared = Vec::with_capacity(patches.len());
    for patch in &patches {
        let path = resolve_for_mutation_with(root, &patch.path, &gate)?;
        prepared.push(prepare_patch(&path, patch)?);
    }
    Ok(prepared)
}

pub(crate) fn commit_file_bytes(
    transaction_store: &Path,
    path: &Path,
    bytes: Vec<u8>,
    expected: Option<&FileBaseIdentity>,
) -> Result<FileWriteCommitResult, ToolLoopError> {
    commit_file_bytes_with_hook(transaction_store, path, bytes, expected, |_| Ok(()))
}

pub(crate) fn commit_file_bytes_with_hook<F>(
    transaction_store: &Path,
    path: &Path,
    bytes: Vec<u8>,
    expected: Option<&FileBaseIdentity>,
    on_committed: F,
) -> Result<FileWriteCommitResult, ToolLoopError>
where
    F: FnOnce(&CommittedWriteEvidence) -> Result<(), ToolLoopError>,
{
    let before = if path.exists() {
        let actual = file_identity(path)?;
        let expected = expected.ok_or_else(|| {
            ToolLoopError::new("expected_base_required", Some(path), true)
                .detail("reason", "existing files require expectedBase")
        })?;
        check_expected_base(path, &actual, Some(expected))?;
        Some(actual)
    } else {
        // Target does not exist: creation is always allowed. A supplied
        // expectedBase still refuses the write rather than silently creating,
        // because the caller believed it was replacing known prior content.
        // This is deliberately not stale_base: nothing changed underneath, the
        // target was never there, so re-reading cannot resolve it and the only
        // correct retry is the same write with expectedBase omitted.
        if expected.is_some() {
            return Err(ToolLoopError::new("base_target_missing", Some(path), true)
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
    let transaction_id =
        commit_replacements_with_hook(transaction_store, &[replacement], on_committed)?;
    Ok(FileWriteCommitResult { transaction_id, before, after })
}

/// Commit bytes through a file handle that Flint already authorized.
///
/// This keeps the transaction journal, backup, and staged-byte artifacts of
/// [`commit_file_bytes`] while making the final target operation handle-bound.
/// The target path is journal metadata only; it is never reopened here. The
/// canonical path derived from the live handle is recorded so recovery does
/// not retain the caller's replaceable reparse spelling.
pub(crate) fn commit_bound_file_bytes(
    transaction_store: &Path,
    target: &mut crate::flint::io::FlintBoundFile,
    bytes: Vec<u8>,
) -> Result<FileWriteCommitResult, ToolLoopError> {
    commit_bound_file_bytes_inner(transaction_store, target, bytes, false, None)
}

#[cfg(test)]
pub(crate) fn commit_bound_file_bytes_fail_before_promotion(
    transaction_store: &Path,
    target: &mut crate::flint::io::FlintBoundFile,
    bytes: Vec<u8>,
) -> Result<FileWriteCommitResult, ToolLoopError> {
    commit_bound_file_bytes_inner(transaction_store, target, bytes, true, None)
}

pub(crate) fn commit_bound_timestamp_create(
    transaction_store: &Path,
    target: &mut crate::flint::io::FlintBoundFile,
    stamp: std::time::SystemTime,
) -> Result<FileWriteCommitResult, ToolLoopError> {
    if target.existed() {
        return Err(ToolLoopError::new("write_conflict", Some(target.bound_path()), false));
    }
    commit_bound_file_bytes_inner(transaction_store, target, Vec::new(), false, Some(stamp))
}

fn commit_bound_file_bytes_inner(
    transaction_store: &Path,
    target: &mut crate::flint::io::FlintBoundFile,
    bytes: Vec<u8>,
    fail_before_promotion: bool,
    timestamp: Option<std::time::SystemTime>,
) -> Result<FileWriteCommitResult, ToolLoopError> {
    let target_path = target.bound_path().to_path_buf();
    #[cfg(windows)]
    if target.is_native_placeholder() {
        if fail_before_promotion {
            return Err(ToolLoopError::new("transaction_prepare_failed", Some(&target_path), true)
                .detail("rawError", "injected failure before native staged promotion"));
        }
        return commit_native_placeholder_bytes(target, bytes);
    }
    let existed = target.existed();
    let exclusive_create = timestamp.is_some();
    let metadata = if existed {
        Some(target.metadata().map_err(|error| {
            ToolLoopError::new("read_failed", Some(&target_path), true)
                .detail("rawError", error.to_string())
        })?)
    } else {
        None
    };
    let original_bytes = if existed {
        Some(target.read_contents().map_err(|error| {
            ToolLoopError::new("read_failed", Some(&target_path), true)
                .detail("rawError", error.to_string())
        })?)
    } else {
        None
    };
    let before = match (metadata.as_ref(), original_bytes.as_deref()) {
        (Some(metadata), Some(original)) => Some(bound_file_base_identity(metadata, original)),
        _ => None,
    };
    let original_readonly = metadata
        .as_ref()
        .is_some_and(|metadata| metadata.permissions().readonly());
    let original_unix_mode = metadata.as_ref().and_then(unix_mode);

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
    let backup_path = original_bytes
        .as_ref()
        .map(|_| directory.join("before.backup"));
    if let (Some(original), Some(backup)) = (&original_bytes, &backup_path) {
        if let Err(error) = write_new_synced(backup, original) {
            let _ = fs::remove_dir_all(&directory);
            return Err(error);
        }
    }

    let stage_name = std::ffi::OsString::from(format!(
        ".codedweller-{transaction_id}.staged"
    ));
    let mut staged = target.create_staged_sibling(&stage_name).map_err(|error| {
        let _ = fs::remove_dir_all(&directory);
        ToolLoopError::new("transaction_prepare_failed", Some(&target_path), true)
            .detail("rawError", error.to_string())
    })?;
    let staged_path = staged.bound_path().to_path_buf();
    if let Err(error) = staged.write_all_synced(&bytes) {
        let _ = staged.discard();
        let _ = fs::remove_dir_all(&directory);
        return Err(ToolLoopError::new(
            "transaction_prepare_failed",
            Some(&staged_path),
            true,
        )
        .detail("rawError", error.to_string()));
    }
    if let Some(metadata) = metadata.as_ref() {
        if let Err(error) = staged.set_permissions(metadata.permissions()) {
            let _ = staged.discard();
            let _ = fs::remove_dir_all(&directory);
            return Err(ToolLoopError::new(
                "transaction_prepare_failed",
                Some(&staged_path),
                true,
            )
            .detail("rawError", error.to_string()));
        }
    }

    if let Some(stamp) = timestamp {
        if let Err(error) = staged.set_times_synced(stamp) {
            let _ = staged.discard();
            let _ = fs::remove_dir_all(&directory);
            return Err(ToolLoopError::new("transaction_prepare_failed", Some(&target_path), true)
                .detail("rawError", error.to_string()));
        }
    }

    let mut journal = PatchTransactionJournal {
        schema_version: PATCH_TRANSACTION_SCHEMA_VERSION,
        transaction_id: transaction_id.clone(),
        state: "prepared".to_string(),
        created_at: Utc::now(),
        updated_at: Utc::now(),
        entries: vec![PatchTransactionEntry {
            target_path: target_path.clone(),
            backup_path,
            staged_path,
            staged_identity: Some(identity_for_new_bytes(&bytes)),
            original_identity: before.clone(),
            original_readonly,
            original_unix_mode,
            state: PatchTransactionEntryState::Prepared,
            committed_version: None,
        }],
        restored_paths: Vec::new(),
        unrestored_paths: Vec::new(),
        untouched_paths: Vec::new(),
    };
    if let Err(error) = persist_transaction_journal(&directory, &journal) {
        let _ = staged.discard();
        let _ = fs::remove_dir_all(&directory);
        return Err(error);
    }
    journal.state = "committing".to_string();
    journal.updated_at = Utc::now();
    if let Err(error) = persist_transaction_journal(&directory, &journal) {
        let _ = staged.discard();
        let _ = fs::remove_dir_all(&directory);
        return Err(error);
    }
    journal.entries[0].state = PatchTransactionEntryState::ReplacementStarted;
    journal.updated_at = Utc::now();
    if let Err(error) = persist_transaction_journal(&directory, &journal) {
        let _ = staged.discard();
        let _ = fs::remove_dir_all(&directory);
        return Err(error);
    }

    if fail_before_promotion {
        let _ = staged.discard();
        journal.state = "rolledBackVerified".to_string();
        journal.updated_at = Utc::now();
        let _ = persist_transaction_journal(&directory, &journal);
        let _ = fs::remove_dir_all(&directory);
        return Err(ToolLoopError::new(
            "transaction_prepare_failed",
            Some(&target_path),
            true,
        )
        .detail("rawError", "injected failure before bound staged promotion")
        .detail("transactionId", transaction_id)
        .detail("transactionRolledBack", true));
    }

    let promoted = if exclusive_create { target.promote_staged_no_replace(&mut staged) } else { target.promote_staged(&mut staged) };
    if let Err(error) = promoted {
        let _ = staged.discard();
        if exclusive_create {
            // Timestamp creation never owns a racing file on a failed
            // no-replace promotion. Recovery must not claim the live name.
            journal.state = "rolledBackVerified".to_string();
            journal.updated_at = Utc::now();
            if persist_transaction_journal(&directory, &journal).is_ok() {
                let _ = fs::remove_dir_all(&directory);
            }
            return Err(ToolLoopError::new("write_conflict", Some(&target_path), true)
                .detail("rawError", error.to_string())
                .detail("transactionId", transaction_id));
        }
        // A failed promotion can have passed the kernel commit boundary.
        // Never assert a verified rollback until the original target has
        // actually been checked against the journal's before-image.
        return Err(rollback_transaction(&directory, &mut journal, &error.to_string()));
    }

    let committed_version = match target.version_identity() {
        Ok(identity) => identity,
        Err(error) if exclusive_create => return Err(ToolLoopError::new("transaction_finalize_failed", Some(&target_path), false)
            .detail("rawError", error.to_string()).detail("transactionId", transaction_id)
            .detail("transactionCommitted", true).detail("recoveryArtifacts", directory.to_string_lossy())),
        Err(error) => return Err(rollback_transaction(&directory, &mut journal,
            &format!("capture bound file version after promotion: {error}"))),
    };
    let updated_metadata = match target.metadata() {
        Ok(metadata) => metadata,
        Err(error) if exclusive_create => return Err(ToolLoopError::new("transaction_finalize_failed", Some(&target_path), false)
            .detail("rawError", error.to_string()).detail("transactionId", transaction_id)
            .detail("transactionCommitted", true).detail("recoveryArtifacts", directory.to_string_lossy())),
        Err(error) => return Err(rollback_transaction(&directory, &mut journal,
            &format!("inspect bound file after promotion: {error}"))),
    };
    let after = bound_file_base_identity(
        &updated_metadata,
        &bytes,
    );
    journal.entries[0].committed_version = Some(committed_version);
    journal.entries[0].state = PatchTransactionEntryState::Committed;
    journal.state = "committed".to_string();
    journal.updated_at = Utc::now();
    if let Err(error) = persist_transaction_journal(&directory, &journal) {
        if exclusive_create {
            // The fully staged object was already promoted. Never let a
            // failed final journal write trigger a blind path-based rollback
            // over a third party's later replacement.
            return Err(error.detail("transactionCommitted", true)
                .detail("recoveryArtifacts", directory.to_string_lossy()));
        }
        return Err(rollback_transaction(&directory, &mut journal, &error.to_string()));
    }
    let _ = fs::remove_dir_all(&directory);
    Ok(FileWriteCommitResult {
        transaction_id,
        before,
        after,
    })
}


// Early native outputs are created with kernel deletion-on-close still armed.
// The durable record owns exactly one file and its parent, not a general
// path-based deletion capability. A live lease excludes startup recovery.
#[cfg(windows)]
const NATIVE_PLACEHOLDER_PREFIX: &str = "native-placeholder-";

#[cfg(windows)]
#[derive(Serialize, Deserialize)]
struct NativePlaceholderRecord {
    schema: u32,
    id: String,
    target: crate::flint::io::NativeRecoveryEntry,
}

#[cfg(windows)]
pub(crate) struct NativePlaceholderLease {
    directory: PathBuf,
    record: NativePlaceholderRecord,
    guard: Mutex<Option<fs::File>>,
}

#[cfg(windows)]
impl NativePlaceholderLease {
    pub(crate) fn begin(store: &Path, target: crate::flint::io::NativeRecoveryEntry) -> io::Result<Self> {
        use std::os::windows::fs::OpenOptionsExt;
        let id = Uuid::new_v4().to_string();
        let directory = store.join(format!("{NATIVE_PLACEHOLDER_PREFIX}{id}"));
        let record = NativePlaceholderRecord { schema: 1, id, target };
        fs::create_dir_all(store)?;
        fs::create_dir(&directory)?;
        let result = (|| {
            let mut file = fs::OpenOptions::new().read(true).write(true).create_new(true)
                .share_mode(0).open(directory.join("native-placeholder.json"))?;
            file.write_all(&serde_json::to_vec_pretty(&record).map_err(io::Error::other)?)?;
            file.sync_all()?;
            Ok::<_, io::Error>(file)
        })();
        match result {
            Ok(file) => Ok(Self { directory, record, guard: Mutex::new(Some(file)) }),
            Err(error) => {
                let _ = fs::remove_dir_all(&directory);
                Err(error)
            }
        }
    }

    fn stage_name(&self) -> String {
        format!(".codedweller-{}.native-stage", self.record.id)
    }

    fn publication_path(&self) -> PathBuf { self.directory.join("native-publication.json") }

    fn prepare_publication(&self, stage: &crate::flint::io::NativeRecoveryEntry) -> Result<(), ToolLoopError> {
        validate_native_stage(&self.record, stage).map_err(|e| ToolLoopError::new(
            "transaction_prepare_failed", Some(&stage.path), true).detail("rawError", e.to_string()))?;
        if self.guard.lock().unwrap_or_else(|p| p.into_inner()).is_none() {
            return Err(ToolLoopError::new("transaction_prepare_failed", Some(&self.directory), false)
                .detail("rawError", "native placeholder journal already finalized"));
        }
        // Write atomically inside the journal directory. The stage remains
        // kernel-owned until this record is synced and installed.
        let bytes = serde_json::to_vec_pretty(stage).map_err(|e|
            ToolLoopError::new("transaction_journal_failed", Some(&self.directory), true).detail("rawError", e.to_string()))?;
        atomic_write(&self.publication_path(), &bytes)
    }

    pub(crate) fn finish_cleanup(&self) -> io::Result<()> {
        match fs::symlink_metadata(self.publication_path()) {
            // A recorded stage may still exist. Recovery must independently
            // establish ownership; never discard evidence merely on abort.
            Ok(_) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => self.finish(),
            Err(e) => Err(e),
        }
    }

    fn finish(&self) -> io::Result<()> {
        let mut guard = self.guard.lock().unwrap_or_else(|p| p.into_inner());
        if guard.is_some() {
            mark_native_finalized(&self.directory)?;
            guard.take();
        }
        discard_finalized_native_journal(&self.directory)
    }
}

#[cfg(windows)]
fn validate_native_stage(record: &NativePlaceholderRecord, stage: &crate::flint::io::NativeRecoveryEntry) -> io::Result<()> {
    let expected = record.target.path.with_file_name(format!(".codedweller-{}.native-stage", record.id));
    if stage.path != expected || stage.parent != record.target.parent ||
        stage.version.object == record.target.version.object {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "native publication record has inconsistent object identities"));
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) fn commit_native_placeholder_bytes(
    target: &mut crate::flint::io::FlintBoundFile, bytes: Vec<u8>,
) -> Result<FileWriteCommitResult, ToolLoopError> {
    let path = target.bound_path().to_path_buf();
    let err = |error: io::Error| ToolLoopError::new("transaction_prepare_failed", Some(&path), true)
        .detail("rawError", error.to_string());
    let lease = target.native_placeholder_lease().ok_or_else(|| err(io::Error::other("native placeholder journal absent")))?;
    let mut staged = target.create_native_publication_stage(std::ffi::OsStr::new(&lease.stage_name())).map_err(err)?;
    staged.write_all_synced(&bytes).map_err(err)?;
    let stage = staged.native_recovery_entry().map_err(err)?;
    // Do not expose an unjournaled staging file if the process dies.
    lease.prepare_publication(&stage)?;
    staged.release_native_stage().map_err(err)?;
    if !stage.version.eq(&staged.native_recovery_entry().map_err(err)?.version) {
        return Err(err(io::Error::other("native publication stage version changed on release")));
    }
    if let Err(error) = target.promote_staged(&mut staged) {
        // On failure the stage is still owned by its bound handle. Remove
        // only that object; retain the record if compensation is uncertain.
        if staged.discard().is_ok() {
            let _ = fs::remove_file(lease.publication_path());
        }
        return Err(ToolLoopError::new("write_conflict", Some(&path), true)
            .detail("rawError", error.to_string()).detail("nativePlaceholderCleanupRequired", true));
    }
    let committed_error = |error: io::Error| ToolLoopError::new("transaction_finalize_failed", Some(&path), false)
        .detail("rawError", error.to_string()).detail("transactionCommitted", true)
        .detail("recoveryArtifacts", lease.directory.to_string_lossy());
    let after = bound_file_base_identity(&target.metadata().map_err(committed_error)?, &bytes);
    lease.finish().map_err(committed_error)?;
    Ok(FileWriteCommitResult { transaction_id: lease.record.id.clone(), before: None, after })
}

#[cfg(windows)]
fn mark_native_finalized(directory: &Path) -> io::Result<()> {
    atomic_write(&directory.join("native-finalized"), b"complete").map_err(|e| io::Error::other(e.to_string()))
}

#[cfg(windows)]
fn discard_finalized_native_journal(directory: &Path) -> io::Result<()> {
    let marker = directory.join("native-finalized");
    // Keep the terminal marker until every other artifact is gone. A
    // crash during retirement cannot revert a committed record to cleanup.
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let path = entry?.path();
        if path != marker {
            match fs::remove_file(&path) {
                Ok(()) => {},
                Err(e) if e.kind() == io::ErrorKind::NotFound => {},
                Err(e) => return Err(e),
            }
        }
    }
    match fs::remove_file(marker) {
        Ok(()) => {},
        Err(e) if e.kind() == io::ErrorKind::NotFound => {},
        Err(e) => return Err(e),
    }
    match fs::remove_dir(directory) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(windows)]
fn recover_native_placeholder(directory: &Path) -> io::Result<()> {
    use std::io::Read as _;
    use std::os::windows::fs::OpenOptionsExt;
    let journal_path = directory.join("native-placeholder.json");
    let mut journal_file = match fs::OpenOptions::new().read(true).share_mode(0).open(&journal_path) {
        Ok(file) => file,
        // Another live instance owns this lease. Never touch its file or
        // report a crash incident for an active transaction.
        Err(e) if e.raw_os_error() == Some(32) => return Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if fs::read(directory.join("native-finalized")).ok().as_deref() == Some(b"complete") {
                return discard_finalized_native_journal(directory);
            }
            // An empty directory can remain after the last cleanup step or
            // a crash before the initial record. No live name is authorized.
            return fs::remove_dir(directory);
        }
        Err(e) => return Err(e),
    };
    if fs::read(directory.join("native-finalized")).ok().as_deref() == Some(b"complete") {
        drop(journal_file);
        return discard_finalized_native_journal(directory);
    }
    fn read_record<T: serde::de::DeserializeOwned>(file: &mut fs::File) -> io::Result<T> {
        let mut bytes = Vec::new();
        file.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > 1024 * 1024 { return Err(io::Error::other("oversized native recovery record")); }
        serde_json::from_slice(&bytes).map_err(io::Error::other)
    }
    let record: NativePlaceholderRecord = read_record(&mut journal_file)?;
    let canonical = Uuid::parse_str(&record.id).map_err(io::Error::other)?.to_string();
    if record.schema != 1 || record.id != canonical ||
        directory.file_name().and_then(|n| n.to_str()) != Some(&format!("{NATIVE_PLACEHOLDER_PREFIX}{canonical}")) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid native placeholder recovery journal"));
    }
    let stage = match fs::File::open(directory.join("native-publication.json")) {
        Ok(mut f) => {
            let entry: crate::flint::io::NativeRecoveryEntry = read_record(&mut f)?;
            validate_native_stage(&record, &entry)?;
            Some(entry)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    // Bind both names relative to the exact original parent. Hold the
    // no-write/no-delete guards until compensation completes.
    let mut live = record.target.bind_guard()?;
    let mut staged = match stage.as_ref() {
        Some(stage) => stage.bind_guard()?,
        None => None,
    };
    if let Some(target) = live.as_ref() {
        if let Some(stage) = stage.as_ref() {
            if stage.has_object(target)? {
                // Publication passed the rename boundary. Preserve output
                // even if it was subsequently modified by a third party.
                if staged.is_some() { return Err(io::Error::other("native published output has unexpected surviving stage name")); }
                drop(live);
                mark_native_finalized(directory)?;
                drop(journal_file);
                return discard_finalized_native_journal(directory);
            }
        }
        if !record.target.matches(target)? {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "native placeholder changed; live file preserved"));
        }
    }
    if let Some(target) = staged.as_mut() {
        if !stage.as_ref().unwrap().matches(target)? {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "native publication stage changed; live file preserved"));
        }
    }
    if let Some(target) = staged.as_mut() { target.remove_transaction_entry()?; }
    if let Some(target) = live.as_mut() { target.remove_transaction_entry()?; }
    drop(staged);
    drop(live);
    mark_native_finalized(directory)?;
    drop(journal_file);
    discard_finalized_native_journal(directory)
}

fn bound_file_base_identity(metadata: &fs::Metadata, bytes: &[u8]) -> FileBaseIdentity {
    FileBaseIdentity {
        sha256: sha256_bytes(bytes),
        byte_length: bytes.len() as u64,
        modified_at: metadata
            .modified()
            .ok()
            .map(DateTime::<Utc>::from)
            .map(|timestamp| timestamp.to_rfc3339()),
    }
}

/// Prepare the same transaction-store record used by file writes, then remove
/// the already-bound object. Regular-file bytes are retained as the undo
/// snapshot; directory removal retains the journal/marker but deliberately
/// does not pretend that a recursive tree can be restored from one file.
pub(crate) fn commit_bound_file_remove(
    transaction_store: &Path,
    target: &mut crate::flint::io::FlintBoundFile,
    recursive: bool,
) -> Result<(), BoundFilesystemCommitError> {
    let target_path = target.bound_path().to_path_buf();
    let existed = target.existed();
    if !existed {
        return Err(io::Error::new(io::ErrorKind::NotFound, "target does not exist").into());
    }
    let metadata = target.metadata().map_err(BoundFilesystemCommitError::Io)?;
    let original_bytes = if existed && !target.is_directory() && target.has_target_handle() {
        match target.read_contents() {
            Ok(bytes) => Some(bytes),
            // Deletion must not require read permission. The transaction still
            // records the removal marker when an unreadable target cannot be
            // snapshotted.
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => None,
            Err(error) => return Err(BoundFilesystemCommitError::Io(error)),
        }
    } else {
        None
    };
    let before = original_bytes
        .as_deref()
        .map(|original| bound_file_base_identity(&metadata, original));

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
    let backup_path = original_bytes
        .as_ref()
        .map(|_| directory.join("before.backup"));
    let staged_path = directory.join("removed.marker");
    if let (Some(original), Some(backup)) = (&original_bytes, &backup_path) {
        if let Err(error) = write_new_synced(backup, original) {
            let _ = fs::remove_dir_all(&directory);
            return Err(error.into());
        }
    }
    if let Err(error) = write_new_synced(&staged_path, if recursive { b"recursive" } else { b"single" }) {
        let _ = fs::remove_dir_all(&directory);
        return Err(error.into());
    }

    let mut journal = PatchTransactionJournal {
        schema_version: PATCH_TRANSACTION_SCHEMA_VERSION,
        transaction_id: transaction_id.clone(),
        state: "prepared".to_string(),
        created_at: Utc::now(),
        updated_at: Utc::now(),
        entries: vec![PatchTransactionEntry {
            target_path: target_path.clone(),
            backup_path,
            staged_path,
            staged_identity: None,
            original_identity: before,
            original_readonly: metadata.permissions().readonly(),
            original_unix_mode: unix_mode(&metadata),
            state: PatchTransactionEntryState::Prepared,
            committed_version: None,
        }],
        restored_paths: Vec::new(),
        unrestored_paths: Vec::new(),
        untouched_paths: Vec::new(),
    };
    if let Err(error) = persist_transaction_journal(&directory, &journal) {
        let _ = fs::remove_dir_all(&directory);
        return Err(error.into());
    }
    journal.state = "committing".to_string();
    journal.updated_at = Utc::now();
    if let Err(error) = persist_transaction_journal(&directory, &journal) {
        // No destructive operation has started. Discarding its intent is
        // sufficient; there is nothing irreversible to quarantine.
        let _ = fs::remove_dir_all(&directory);
        return Err(ToolLoopError::new("transaction_journal_failed", Some(&target_path), false)
            .detail("rawError", error.to_string()).into());
    }
    journal.entries[0].state = PatchTransactionEntryState::ReplacementStarted;
    journal.updated_at = Utc::now();
    if let Err(error) = persist_transaction_journal(&directory, &journal) {
        // A failed journal write occurs before the bound removal call.
        let _ = fs::remove_dir_all(&directory);
        return Err(ToolLoopError::new("transaction_journal_failed", Some(&target_path), false)
            .detail("rawError", error.to_string()).into());
    }

    let result = if recursive {
        target.remove_tree_bound()
    } else {
        target.remove_bound()
    };
    if let Err(error) = result {
        if recursive {
            quarantine_transaction(&directory, Some(&mut journal), "abortedIrreversible",
                &format!("Recursive removal failed: {error}; remaining directory contents were preserved"));
        } else {
            // A file with saved contents can be rolled back, including after
            // the deletion passed the kernel commit boundary but returned Err.
            let _ = rollback_transaction(&directory, &mut journal, &error.to_string());
        }
        return Err(BoundFilesystemCommitError::Io(error));
    }
    journal.entries[0].state = PatchTransactionEntryState::Committed;
    journal.state = "committed".to_string();
    journal.updated_at = Utc::now();
    if let Err(error) = persist_transaction_journal(&directory, &journal) {
        if recursive {
            let incident = quarantine_transaction(&directory, Some(&mut journal), "abortedIrreversible",
                &format!("Recursive removal finished, but recording completion failed: {error}"));
            return Err(ToolLoopError::new("transaction_journal_failed", Some(&target_path), false)
                .detail("recoveryArtifacts", incident.evidence_path).into());
        }
        return Err(rollback_transaction(&directory, &mut journal, &error.to_string()).into());
    }
    let _ = fs::remove_dir_all(&directory);
    Ok(())
}

use crate::flint::io::{FlintBoundFile as RenameBoundFile, RenameEntryWitness, RenameObjectWitness};

// A redirected rename spans two entries. Unlike a regular replacement
// journal, it retains the original source object under a unique sibling
// name, so a crash during source removal cannot be mistaken for an
// unrelated deletion. The destination is still atomically replaced.
const REDIRECT_RENAME_JOURNAL: &str = "redirected-rename.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RedirectedRenameJournal {
    schema: u32,
    transaction_id: String,
    phase: String,
    source: RenameEntryWitness,
    destination: RenameEntryWitness,
    tombstone: RenameEntryWitness,
    stage: RenameEntryWitness,
    rollback_stage: Option<RenameEntryWitness>,
}

impl RedirectedRenameJournal {
    fn persist(&self, directory: &Path) -> Result<(), ToolLoopError> {
        let bytes = serde_json::to_vec_pretty(self).map_err(|error|
            ToolLoopError::new("transaction_journal_failed", Some(directory), true)
                .detail("rawError", error.to_string()))?;
        atomic_write(&directory.join(REDIRECT_RENAME_JOURNAL), &bytes)
    }

    fn validate(&self, directory: &Path) -> io::Result<()> {
        let id = Uuid::parse_str(&self.transaction_id).map_err(io::Error::other)?;
        if self.schema != 1 || id.to_string() != self.transaction_id ||
            directory.file_name().and_then(|n| n.to_str()) != Some(self.transaction_id.as_str()) ||
            !matches!(self.phase.as_str(), "prepared" | "sourceStarted" | "sourceMoved" |
                "destinationStarted" | "committed" | "rollingBack" | "rolledBackVerified") {
            return Err(io::Error::other("invalid redirected rename journal"));
        }
        let same_entry = |a: &RenameEntryWitness, b: &RenameEntryWitness| a.path == b.path && a.parent == b.parent;
        let sibling = |entry: &RenameEntryWitness, suffix: &str| {
            entry.sibling(std::ffi::OsStr::new(&format!(".codedweller-{id}.{suffix}")))
        };
        let expected_tombstone = sibling(&self.source, "rename-source")?;
        let expected_stage = sibling(&self.destination, "rename-stage")?;
        let expected_rollback = sibling(&self.destination, "rename-restore")?;
        let source_id = crate::flint::host::normalize_standalone(&self.source.path.to_string_lossy());
        let destination_id = crate::flint::host::normalize_standalone(&self.destination.path.to_string_lossy());
        if source_id == destination_id ||
            !same_entry(&self.tombstone, &expected_tombstone) ||
            self.tombstone.object != self.source.object ||
            !same_entry(&self.stage, &expected_stage) ||
            self.stage.object.is_none() ||
            self.rollback_stage.as_ref().is_some_and(|r| !same_entry(r, &expected_rollback) || r.object.is_none()) ||
            self.source.parent.rsplit_once(':').map(|v| v.0) != self.destination.parent.rsplit_once(':').map(|v| v.0) {
            return Err(io::Error::other("redirected rename journal entry identities are inconsistent"));
        }
        Ok(())
    }
}

fn rename_bound_snapshot(entry: &RenameEntryWitness) -> io::Result<(RenameBoundFile, Option<RenameObjectWitness>)> {
    let mut bound = entry.bind()?;
    let (snapshot, _) = bound.rename_snapshot()?;
    Ok((bound, snapshot.object))
}

fn rename_object_matches(expected: &Option<RenameObjectWitness>, actual: &Option<RenameObjectWitness>, moved: bool) -> bool {
    match (expected, actual) {
        (None, None) => true,
        (Some(expected), Some(actual)) => if moved { expected.same_moved(actual) } else { expected == actual },
        _ => false,
    }
}

fn checked_rename_entry(entry: &RenameEntryWitness, moved: bool) -> io::Result<RenameBoundFile> {
    let (bound, actual) = rename_bound_snapshot(entry)?;
    if !rename_object_matches(&entry.object, &actual, moved) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!(
            "transaction entry changed: {}", entry.path.display())));
    }
    Ok(bound)
}

fn discard_rename_artifact(entry: &RenameEntryWitness) -> io::Result<()> {
    let (mut bound, actual) = rename_bound_snapshot(entry)?;
    if actual.is_none() { return Ok(()); }
    if !rename_object_matches(&entry.object, &actual, true) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "transaction artifact ownership changed"));
    }
    bound.remove_transaction_entry()
}

// Before restoring either user name, establish both entries' ownership,
// validate all surviving transaction artifacts, and check the backup.
// The no-replace source restore cannot overwrite a newly installed name.
fn recover_redirected_rename(directory: &Path, journal: &mut RedirectedRenameJournal) -> Result<(), ToolLoopError> {
    let err = |error: io::Error| ToolLoopError::new("partial_rollback", Some(directory), false)
        .detail("rawError", error.to_string())
        .detail("transactionRolledBack", false);
    journal.validate(directory).map_err(err)?;
    if journal.phase == "committed" || journal.phase == "rolledBackVerified" {
        // A committed transaction must not touch subsequently changed user
        // names. Only the exact transaction-owned artifacts may be discarded.
        discard_rename_artifact(&journal.tombstone).map_err(err)?;
        discard_rename_artifact(&journal.stage).map_err(err)?;
        if let Some(restore) = &journal.rollback_stage {
            discard_rename_artifact(restore).map_err(err)?;
        }
        fs::remove_dir_all(directory).map_err(err)?;
        return Ok(());
    }

    let (_, source_now) = rename_bound_snapshot(&journal.source).map_err(err)?;
    let (mut tomb, tomb_now) = rename_bound_snapshot(&journal.tombstone).map_err(err)?;
    let (mut destination, dest_now) = rename_bound_snapshot(&journal.destination).map_err(err)?;
    let (_, stage_now) = rename_bound_snapshot(&journal.stage).map_err(err)?;
    let source_original = rename_object_matches(&journal.source.object, &source_now, true) && tomb_now.is_none();
    let source_moved = journal.source.object.is_some() && source_now.is_none() &&
        rename_object_matches(&journal.source.object, &tomb_now, true);
    let destination_original = rename_object_matches(&journal.destination.object, &dest_now, false);
    let destination_replaced = rename_object_matches(&journal.stage.object, &dest_now, true);
    let destination_restored = journal.rollback_stage.as_ref().is_some_and(|restore|
        rename_object_matches(&restore.object, &dest_now, true));
    let stage_valid = stage_now.is_none() || rename_object_matches(&journal.stage.object, &stage_now, true);
    let restore_valid = if let Some(restore) = &journal.rollback_stage {
        let (_, actual) = rename_bound_snapshot(restore).map_err(err)?;
        actual.is_none() || rename_object_matches(&restore.object, &actual, true)
    } else { true };
    if (!source_original && !source_moved) ||
        (!destination_original && !destination_replaced && !destination_restored) ||
        !stage_valid || !restore_valid {
        return Err(err(io::Error::new(io::ErrorKind::PermissionDenied,
            "redirected rename recovery cannot prove both entry identities; live names preserved")));
    }
    let backup = if destination_replaced {
        match &journal.destination.object {
            Some(original) => {
                let bytes = fs::read(directory.join("destination.backup")).map_err(err)?;
                if bytes.len() as u64 != original.version.byte_length || sha256_bytes(&bytes) != original.sha256 {
                    return Err(err(io::Error::other("redirected rename destination backup failed integrity check")));
                }
                Some(bytes)
            }
            None => None,
        }
    } else { None };

    journal.phase = "rollingBack".to_string();
    journal.persist(directory)?;
    if destination_replaced {
        // Recheck the exact promoted destination after recording intent.
        let mut expected = journal.destination.clone();
        expected.object = journal.stage.object.clone();
        destination = checked_rename_entry(&expected, true).map_err(err)?;
        if let Some(bytes) = backup {
            let mut staged = if let Some(restore) = &journal.rollback_stage {
                checked_rename_entry(restore, true).map_err(err)?.into_transaction_stage().map_err(err)?
            } else {
                let name = format!(".codedweller-{}.rename-restore", journal.transaction_id);
                let mut staged = destination.create_staged_sibling(std::ffi::OsStr::new(&name)).map_err(err)?;
                let prep = (|| -> io::Result<RenameEntryWitness> {
                    staged.write_all_synced(&bytes)?;
                    let mut permissions = destination.metadata()?.permissions();
                    let original = journal.destination.object.as_ref().expect("backup has original");
                    permissions.set_readonly(original.readonly);
                    #[cfg(unix)]
                    if let Some(mode) = original.unix_mode {
                        use std::os::unix::fs::PermissionsExt;
                        permissions.set_mode(mode);
                    }
                    staged.set_permissions(permissions)?;
                    staged.rename_snapshot()
                })();
                let restore = match prep {
                    Ok(restore) => restore,
                    Err(error) => { let _ = staged.discard(); return Err(err(error)); }
                };
                journal.rollback_stage = Some(restore);
                if let Err(error) = journal.persist(directory) {
                    let _ = staged.discard();
                    journal.rollback_stage = None;
                    return Err(error);
                }
                staged
            };
            destination = checked_rename_entry(&expected, true).map_err(err)?;
            destination.promote_staged(&mut staged).map_err(err)?;
        } else {
            destination.remove_transaction_entry().map_err(err)?;
        }
    }
    // Windows POSIX disposition removes the directory entry when the
    // deleting handle closes. Do not verify a pending-delete name while
    // retaining that very handle, even if the unlink call succeeded.
    drop(destination);
    if source_moved {
        // No path can acquire the source object's authority merely by
        // reusing the source spelling while this transaction is interrupted.
        let mut absent = journal.source.clone();
        absent.object = None;
        let _ = checked_rename_entry(&absent, false).map_err(err)?;
        tomb = checked_rename_entry(&journal.tombstone, true).map_err(err)?;
        let name = journal.source.path.file_name().ok_or_else(|| err(io::Error::other("source name missing")))?;
        tomb.move_to_sibling_no_replace(name).map_err(err)?;
    }
    drop(tomb);
    // Both expected user entries must actually be restored.
    let (_, source_after) = rename_bound_snapshot(&journal.source).map_err(err)?;
    let (_, dest_after) = rename_bound_snapshot(&journal.destination).map_err(err)?;
    if !rename_object_matches(&journal.source.object, &source_after, true) ||
        !(rename_object_matches(&journal.destination.object, &dest_after, false) ||
            journal.rollback_stage.as_ref().is_some_and(|r| rename_object_matches(&r.object, &dest_after, true))) {
        return Err(err(io::Error::other("redirected rename rollback verification failed")));
    }
    discard_rename_artifact(&journal.stage).map_err(err)?;
    if let Some(restore) = &journal.rollback_stage { discard_rename_artifact(restore).map_err(err)?; }
    journal.phase = "rolledBackVerified".to_string();
    journal.persist(directory)?;
    fs::remove_dir_all(directory).map_err(|error|
        ToolLoopError::new("transaction_cleanup_failed", Some(directory), true)
            .detail("rawError", error.to_string()).detail("transactionRolledBack", true))?;
    Ok(())
}

pub(crate) fn commit_bound_redirected_rename(
    store: &Path, source: &mut RenameBoundFile, destination: &mut RenameBoundFile, truncate: bool,
) -> Result<(), ToolLoopError> {
    commit_bound_redirected_rename_inner(store, source, destination, truncate, None)
}

#[cfg(test)]
pub(crate) fn interrupt_bound_redirected_rename_for_test(
    store: &Path, source: &mut RenameBoundFile, destination: &mut RenameBoundFile, after: &str,
) -> Result<(), ToolLoopError> {
    assert!(matches!(after, "source" | "destination"));
    commit_bound_redirected_rename_inner(store, source, destination, true, Some(after))
}

fn commit_bound_redirected_rename_inner(
    store: &Path, source: &mut RenameBoundFile, destination: &mut RenameBoundFile,
    truncate: bool, interrupt_after: Option<&str>,
) -> Result<(), ToolLoopError> {
    let err = |error: io::Error| ToolLoopError::new("transaction_prepare_failed", None, true)
        .detail("rawError", error.to_string());
    let (source_before, source_bytes) = source.rename_snapshot().map_err(err)?;
    let (destination_before, destination_bytes) = destination.rename_snapshot().map_err(err)?;
    if source_before.object.as_ref().is_some_and(|o| o.readonly) ||
        destination_before.object.as_ref().is_some_and(|o| o.readonly) {
        return Err(err(io::Error::new(io::ErrorKind::PermissionDenied, "redirected rename cannot replace a read-only entry")));
    }
    let bytes = if truncate { Vec::new() } else { source_bytes.unwrap_or_default() };
    let id = Uuid::new_v4().to_string();
    let directory = store.join(&id);
    fs::create_dir_all(store).map_err(err)?;
    fs::create_dir(&directory).map_err(err)?;
    let stage_name = format!(".codedweller-{id}.rename-stage");
    let tomb_name = format!(".codedweller-{id}.rename-source");
    let mut tombstone = source_before.sibling(std::ffi::OsStr::new(&tomb_name)).map_err(err)?;
    let mut staged = match destination.create_staged_sibling(std::ffi::OsStr::new(&stage_name)) {
        Ok(staged) => staged,
        Err(error) => { let _ = fs::remove_dir_all(&directory); return Err(err(error)); }
    };
    let prepared = (|| -> Result<RedirectedRenameJournal, ToolLoopError> {
        let _ = checked_rename_entry(&tombstone, false).map_err(err)?;
        tombstone.object = source_before.object.clone();
        if let Some(bytes) = destination_bytes.as_ref() {
            write_new_synced(&directory.join("destination.backup"), bytes)?;
        }
        staged.write_all_synced(&bytes).map_err(err)?;
        if source.existed() {
            staged.set_permissions(source.metadata().map_err(err)?.permissions()).map_err(err)?;
        }
        let stage = staged.rename_snapshot().map_err(err)?;
        let journal = RedirectedRenameJournal {
            schema: 1, transaction_id: id.clone(), phase: "prepared".to_string(),
            source: source_before, destination: destination_before, tombstone, stage, rollback_stage: None,
        };
        journal.validate(&directory).map_err(err)?;
        journal.persist(&directory)?;
        Ok(journal)
    })();
    let mut journal = match prepared {
        Ok(journal) => journal,
        Err(error) => { let _ = staged.discard(); let _ = fs::remove_dir_all(&directory); return Err(error); }
    };
    let result = (|| -> Result<(), ToolLoopError> {
        // The complete two-entry journal is durable before either user name
        // changes. Rebind each exact parent and object, not the caller path.
        let mut actual_source = checked_rename_entry(&journal.source, false).map_err(err)?;
        let _ = checked_rename_entry(&journal.destination, false).map_err(err)?;
        let mut absent_tomb = journal.tombstone.clone();
        absent_tomb.object = None;
        let _ = checked_rename_entry(&absent_tomb, false).map_err(err)?;
        journal.phase = "sourceStarted".to_string();
        journal.persist(&directory)?;
        if actual_source.existed() {
            actual_source.move_to_sibling_no_replace(std::ffi::OsStr::new(&tomb_name)).map_err(err)?;
        }
        journal.phase = "sourceMoved".to_string();
        journal.persist(&directory)?;
        if interrupt_after == Some("source") {
            return Err(ToolLoopError::new("test_interrupted_redirected_rename", Some(&directory), true));
        }
        let mut absent = journal.source.clone();
        absent.object = None;
        let _ = checked_rename_entry(&absent, false).map_err(err)?;
        let _ = checked_rename_entry(&journal.tombstone, true).map_err(err)?;
        let mut actual_dest = checked_rename_entry(&journal.destination, false).map_err(err)?;
        let _ = checked_rename_entry(&journal.stage, false).map_err(err)?;
        journal.phase = "destinationStarted".to_string();
        journal.persist(&directory)?;
        if actual_dest.existed() {
            actual_dest.promote_staged(&mut staged).map_err(err)?;
        } else {
            actual_dest.promote_staged_no_replace(&mut staged).map_err(err)?;
        }
        *destination = actual_dest;
        if interrupt_after == Some("destination") {
            return Err(ToolLoopError::new("test_interrupted_redirected_rename", Some(&directory), true));
        }
        let mut expected = journal.destination.clone();
        expected.object = journal.stage.object.clone();
        let _ = checked_rename_entry(&expected, true).map_err(err)?;
        journal.phase = "committed".to_string();
        if let Err(error) = journal.persist(&directory) {
            journal.phase = "destinationStarted".to_string();
            return Err(error);
        }
        Ok(())
    })();
    if let Err(error) = result {
        if interrupt_after.is_some() && error.code == "test_interrupted_redirected_rename" {
            // Test the actual startup recovery with a durable incomplete
            // transaction, not a simulated rollback or a mock filesystem.
            return Err(error);
        }
        return match recover_redirected_rename(&directory, &mut journal) {
            Ok(()) => Err(ToolLoopError::new("write_conflict", None, true)
                .detail("rawError", error.to_string()).detail("transactionRolledBack", true)),
            Err(recovery) => {
                let rolled_back = recovery.details.get("transactionRolledBack").and_then(Value::as_bool) == Some(true);
                Err(recovery.detail("originalFailure", error.to_string())
                    .detail("transactionRolledBack", rolled_back)
                    .detail("recoveryArtifacts", directory.to_string_lossy()))
            },
        };
    }
    recover_redirected_rename(&directory, &mut journal).map_err(|error|
        error.detail("transactionCommitted", true).detail("recoveryArtifacts", directory.to_string_lossy()))
}


const LINKED_REDIRECTION_JOURNAL: &str = "linked-redirection.json";

/// One replacement object, multiple independently admitted directory
/// entries. Two transaction-owned anchor names retain both objects until
/// the commit decision is durable. Recovery restores the original object,
/// not separate copies of the original bytes.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LinkedRedirectionJournal {
    schema: u32,
    transaction_id: String,
    phase: String,
    entries: Vec<RenameEntryWitness>,
    original_anchor: RenameEntryWitness,
    replacement_anchor: RenameEntryWitness,
    security_fingerprint: String,
}

impl LinkedRedirectionJournal {
    fn persist(&self, directory: &Path) -> Result<(), ToolLoopError> {
        let bytes = serde_json::to_vec_pretty(self).map_err(|e|
            ToolLoopError::new("transaction_journal_failed", Some(directory), true).detail("rawError", e.to_string()))?;
        atomic_write(&directory.join(LINKED_REDIRECTION_JOURNAL), &bytes)
    }

    fn validate(&self, directory: &Path) -> io::Result<()> {
        let id = Uuid::parse_str(&self.transaction_id).map_err(io::Error::other)?;
        if self.schema != 1 || id.to_string() != self.transaction_id ||
            directory.file_name().and_then(|n| n.to_str()) != Some(self.transaction_id.as_str()) ||
            !matches!(self.phase.as_str(), "prepared" | "committing" | "committed" | "rollingBack" | "rolledBackVerified") ||
            self.entries.len() < 2 || self.security_fingerprint.len() != 64 ||
            !self.security_fingerprint.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(io::Error::other("invalid linked redirection journal"));
        }
        let first = &self.entries[0];
        let original = self.original_anchor.object.as_ref().ok_or_else(|| io::Error::other("original object proof missing"))?;
        let replacement = self.replacement_anchor.object.as_ref().ok_or_else(|| io::Error::other("replacement object proof missing"))?;
        let original_name = first.sibling(std::ffi::OsStr::new(&format!(".codedweller-{id}.link-original")))?;
        let replacement_name = first.sibling(std::ffi::OsStr::new(&format!(".codedweller-{id}.link-replacement")))?;
        if original.version.file_id == replacement.version.file_id ||
            original_name.path != self.original_anchor.path || original_name.parent != self.original_anchor.parent ||
            replacement_name.path != self.replacement_anchor.path || replacement_name.parent != self.replacement_anchor.parent ||
            self.entries.iter().any(|entry| entry.object.as_ref() != Some(original)) {
            return Err(io::Error::other("inconsistent linked redirection journal object identities"));
        }
        let mut names = self.entries.iter().chain([&self.original_anchor, &self.replacement_anchor])
            .map(|entry| crate::flint::host::normalize_standalone(&entry.path.to_string_lossy())).collect::<Vec<_>>();
        names.sort();
        if names.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(io::Error::other("duplicate linked redirection journal entry"));
        }
        Ok(())
    }
}

fn linked_snapshot(entry: &RenameEntryWitness) -> io::Result<(RenameBoundFile, Option<RenameObjectWitness>)> {
    let mut bound = entry.bind()?;
    let actual = bound.linked_snapshot()?.object;
    Ok((bound, actual))
}

fn discard_link_anchor(entry: &RenameEntryWitness) -> io::Result<()> {
    let (mut bound, actual) = linked_snapshot(entry)?;
    if actual.is_none() { return Ok(()); }
    if !rename_object_matches(&entry.object, &actual, true) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "linked transaction anchor ownership changed"));
    }
    bound.remove_transaction_entry()
}

struct LinkedPublicationState {
    original: RenameBoundFile,
    replacement: RenameBoundFile,
    names: Vec<(RenameBoundFile, bool)>,
}

fn inspect_linked_publication(journal: &LinkedRedirectionJournal) -> io::Result<LinkedPublicationState> {
    let (original, original_now) = linked_snapshot(&journal.original_anchor)?;
    let (replacement, replacement_now) = linked_snapshot(&journal.replacement_anchor)?;
    let conflict = || io::Error::new(io::ErrorKind::PermissionDenied,
        "linked transaction cannot prove the complete original and replacement alias sets");
    if original_now.is_some() && !rename_object_matches(&journal.original_anchor.object, &original_now, true) ||
        !rename_object_matches(&journal.replacement_anchor.object, &replacement_now, true) {
        return Err(conflict());
    }
    let mut names = Vec::with_capacity(journal.entries.len());
    for entry in &journal.entries {
        let (bound, actual) = linked_snapshot(entry)?;
        let is_replacement = rename_object_matches(&journal.replacement_anchor.object, &actual, true);
        if !is_replacement && !rename_object_matches(&journal.original_anchor.object, &actual, true) {
            return Err(conflict());
        }
        names.push((bound, is_replacement));
    }
    let changed = names.iter().filter(|(_, changed)| *changed).count();
    let old_count = (names.len() - changed) as u64 + u64::from(original_now.is_some());
    let new_count = changed as u64 + 1;
    if changed > 0 && original_now.is_none() ||
        replacement.hard_link_count()? != new_count ||
        if original_now.is_some() { original.hard_link_count()? != old_count }
        else { names[0].0.hard_link_count()? != old_count } {
        return Err(conflict());
    }
    let old = if original_now.is_some() { &original } else { &names[0].0 };
    if old.linked_security_fingerprint()? != journal.security_fingerprint ||
        replacement.linked_security_fingerprint()? != journal.security_fingerprint {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied,
            "linked transaction object security descriptor changed"));
    }
    // The verified, unique bound names plus anchor names must account
    // for every link to either file. A new unadmitted alias is a conflict,
    // including a link outside the workspace.
    Ok(LinkedPublicationState { original, replacement, names })
}

fn recover_linked_redirection(directory: &Path, journal: &mut LinkedRedirectionJournal) -> Result<(), ToolLoopError> {
    let err = |error: io::Error| ToolLoopError::new("partial_rollback", Some(directory), false)
        .detail("rawError", error.to_string()).detail("transactionRolledBack", false);
    journal.validate(directory).map_err(err)?;
    if !matches!(journal.phase.as_str(), "committed" | "rolledBackVerified") {
        let state = inspect_linked_publication(journal).map_err(err)?;
        drop(state);
        journal.phase = "rollingBack".to_string();
        journal.persist(directory)?;
        for index in (0..journal.entries.len()).rev() {
            // Recheck every name before each restoration. No restoration is
            // attempted if either set contains an external object or alias.
            let mut state = inspect_linked_publication(journal).map_err(err)?;
            if state.names[index].1 {
                state.names[index].0.rebind_hard_link(&state.original, true).map_err(err)?;
            }
        }
        let state = inspect_linked_publication(journal).map_err(err)?;
        if state.names.iter().any(|(_, changed)| *changed) {
            return Err(err(io::Error::other("linked transaction rollback did not restore every name")));
        }
        drop(state);
        journal.phase = "rolledBackVerified".to_string();
        journal.persist(directory)?;
    }
    // Terminal recovery never touches user names, even if another command
    // has changed them since the commit or verified rollback.
    discard_link_anchor(&journal.original_anchor).map_err(err)?;
    discard_link_anchor(&journal.replacement_anchor).map_err(err)?;
    fs::remove_dir_all(directory).map_err(err)?;
    Ok(())
}

pub(crate) fn commit_bound_linked_redirection(
    store: &Path, targets: &mut [RenameBoundFile], bytes: Vec<u8>,
) -> Result<(), ToolLoopError> {
    commit_bound_linked_redirection_inner(store, targets, bytes, None)
}

#[cfg(test)]
pub(crate) fn interrupt_bound_linked_redirection_for_test(
    store: &Path, targets: &mut [RenameBoundFile], bytes: Vec<u8>, after: usize,
) -> Result<(), ToolLoopError> {
    commit_bound_linked_redirection_inner(store, targets, bytes, Some(after))
}

fn commit_bound_linked_redirection_inner(
    store: &Path, targets: &mut [RenameBoundFile], bytes: Vec<u8>, interrupt_after: Option<usize>,
) -> Result<(), ToolLoopError> {
    let err = |error: io::Error| ToolLoopError::new("transaction_prepare_failed", None, true).detail("rawError", error.to_string());
    if targets.len() < 2 {
        return Err(err(io::Error::other("linked publication needs a complete alias set")));
    }
    let target_count = targets.len();
    let mut entries = Vec::with_capacity(target_count);
    for target in targets.iter_mut() {
        let proof = target.linked_snapshot().map_err(err)?;
        if target.hard_link_count().map_err(err)? != target_count as u64 ||
            proof.object.as_ref().is_none_or(|object| object.readonly) ||
            entries.first().is_some_and(|first: &RenameEntryWitness| first.object != proof.object) {
            return Err(err(io::Error::new(io::ErrorKind::PermissionDenied, "linked publication target set changed or is read-only")));
        }
        entries.push(proof);
    }
    // Require an authoritative, complete enumeration again before staging.
    let normal = |path: &Path| crate::flint::host::normalize_standalone(&path.to_string_lossy());
    let mut actual = targets[0].linked_names().map_err(err)?.iter().map(|p| normal(p)).collect::<Vec<_>>();
    actual.sort();
    let mut expected = entries.iter().map(|e| normal(&e.path)).collect::<Vec<_>>();
    expected.sort();
    if actual != expected || expected.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(err(io::Error::other("linked publication membership changed before staging")));
    }

    let security_fingerprint = targets[0].linked_security_fingerprint().map_err(err)?;
    let id = Uuid::new_v4().to_string();
    let directory = store.join(&id);
    fs::create_dir_all(store).map_err(err)?;
    fs::create_dir(&directory).map_err(err)?;
    let first = entries[0].clone();
    let original_name = format!(".codedweller-{id}.link-original");
    let replacement_name = format!(".codedweller-{id}.link-replacement");
    let original_anchor = first.sibling(std::ffi::OsStr::new(&original_name)).map_err(err)?;
    let mut staged = match targets[0].create_staged_sibling(std::ffi::OsStr::new(&replacement_name)) {
        Ok(stage) => stage,
        Err(error) => { let _ = fs::remove_dir_all(&directory); return Err(err(error)); }
    };
    let prepared = (|| -> Result<LinkedRedirectionJournal, ToolLoopError> {
        let (_, old) = linked_snapshot(&original_anchor).map_err(err)?;
        if old.is_some() { return Err(err(io::Error::other("linked transaction anchor already exists"))); }
        if staged.linked_security_fingerprint().map_err(err)? != security_fingerprint {
            return Err(err(io::Error::new(io::ErrorKind::PermissionDenied,
                "linked replacement would change the original security descriptor")));
        }
        staged.write_all_synced(&bytes).map_err(err)?;
        staged.set_permissions(targets[0].metadata().map_err(err)?.permissions()).map_err(err)?;
        let replacement_anchor = staged.rename_snapshot().map_err(err)?;
        let mut original_anchor = original_anchor;
        original_anchor.object = first.object.clone();
        let journal = LinkedRedirectionJournal {
            schema: 1, transaction_id: id, phase: "prepared".to_string(),
            entries, original_anchor, replacement_anchor, security_fingerprint,
        };
        journal.validate(&directory).map_err(err)?;
        journal.persist(&directory)?;
        Ok(journal)
    })();
    let mut journal = match prepared {
        Ok(journal) => journal,
        Err(error) => { let _ = staged.discard(); let _ = fs::remove_dir_all(&directory); return Err(error); }
    };
    // Keep the staged link itself as an anchor, rather than consuming it
    // during the first promotion.
    drop(staged);
    let result = (|| -> Result<(), ToolLoopError> {
        let state = inspect_linked_publication(&journal).map_err(err)?;
        let mut anchor = state.original;
        anchor.rebind_hard_link(&state.names[0].0, false).map_err(err)?;
        drop(anchor);
        journal.phase = "committing".to_string();
        journal.persist(&directory)?;
        for index in 0..targets.len() {
            let mut state = inspect_linked_publication(&journal).map_err(err)?;
            if state.names[index].1 {
                return Err(err(io::Error::other("unexpected promoted alias")));
            }
            state.names[index].0.rebind_hard_link(&state.replacement, true).map_err(err)?;
            if interrupt_after == Some(index + 1) {
                return Err(ToolLoopError::new("test_interrupted_linked_redirection", Some(&directory), true));
            }
        }
        let state = inspect_linked_publication(&journal).map_err(err)?;
        if state.names.iter().any(|(_, changed)| !*changed) {
            return Err(err(io::Error::other("linked publication did not replace every alias")));
        }
        for (target, (bound, _)) in targets.iter_mut().zip(state.names) { *target = bound; }
        journal.phase = "committed".to_string();
        if let Err(error) = journal.persist(&directory) {
            journal.phase = "committing".to_string();
            return Err(error);
        }
        Ok(())
    })();
    if let Err(error) = result {
        if interrupt_after.is_some() && error.code == "test_interrupted_linked_redirection" { return Err(error); }
        return match recover_linked_redirection(&directory, &mut journal) {
            Ok(()) => Err(ToolLoopError::new("write_conflict", None, true)
                .detail("rawError", error.to_string()).detail("transactionRolledBack", true)),
            Err(recovery) => Err(recovery.detail("originalFailure", error.to_string())
                .detail("transactionRolledBack", false).detail("recoveryArtifacts", directory.to_string_lossy())),
        };
    }
    recover_linked_redirection(&directory, &mut journal).map_err(|error|
        error.detail("transactionCommitted", true).detail("recoveryArtifacts", directory.to_string_lossy()))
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
    for entry in directories.flatten() {
        let directory = entry.path();
        if !directory.is_dir() { continue; }
        #[cfg(windows)]
        if directory.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(NATIVE_PLACEHOLDER_PREFIX)) {
            if let Err(error) = recover_native_placeholder(&directory) {
                // Keep the original evidence on conflict or a transient
                // sharing violation. No filename-only compensation.
                let mut incident = TransactionRecoveryIncident {
                    transaction_id: directory.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                    status: "recoveryDeferred".to_string(),
                    reason: error.to_string(),
                    evidence_path: directory.to_string_lossy().into_owned(),
                    target_paths: Vec::new(),
                    log_event_id: None,
                };
                record_transaction_incident_in_runtime_logs(&mut incident);
                let _ = fs::write(directory.join("incident.json"), serde_json::to_vec_pretty(&incident).unwrap_or_default());
            }
            continue;
        }
        let linked = directory.join(LINKED_REDIRECTION_JOURNAL);
        if linked.exists() {
            let mut journal = match fs::read(&linked).ok()
                .and_then(|bytes| serde_json::from_slice::<LinkedRedirectionJournal>(&bytes).ok()) {
                Some(journal) => journal,
                None => {
                    quarantine_transaction(&directory, None, "quarantined", "Invalid linked redirection journal");
                    continue;
                }
            };
            if let Err(error) = recover_linked_redirection(&directory, &mut journal) {
                let mut incident = TransactionRecoveryIncident {
                    transaction_id: journal.transaction_id.clone(),
                    status: "recoveryDeferred".to_string(),
                    reason: error.to_string(),
                    evidence_path: directory.to_string_lossy().into_owned(),
                    target_paths: journal.entries.iter().map(|e| e.path.to_string_lossy().into_owned()).collect(),
                    log_event_id: None,
                };
                record_transaction_incident_in_runtime_logs(&mut incident);
                let _ = fs::write(directory.join("incident.json"), serde_json::to_vec_pretty(&incident).unwrap_or_default());
            }
            continue;
        }
        let redirected = directory.join(REDIRECT_RENAME_JOURNAL);
        if redirected.exists() {
            let mut journal = match fs::read(&redirected).ok()
                .and_then(|bytes| serde_json::from_slice::<RedirectedRenameJournal>(&bytes).ok()) {
                Some(journal) => journal,
                None => {
                    quarantine_transaction(&directory, None, "quarantined", "Invalid redirected rename journal");
                    continue;
                }
            };
            if let Err(error) = recover_redirected_rename(&directory, &mut journal) {
                let incident = TransactionRecoveryIncident {
                    transaction_id: journal.transaction_id.clone(),
                    status: "recoveryDeferred".to_string(),
                    reason: error.to_string(),
                    evidence_path: directory.to_string_lossy().into_owned(),
                    target_paths: vec![journal.source.path.to_string_lossy().into_owned(),
                        journal.destination.path.to_string_lossy().into_owned()],
                    log_event_id: None,
                };
                let mut incident = incident;
                record_transaction_incident_in_runtime_logs(&mut incident);
                let _ = fs::write(directory.join("incident.json"), serde_json::to_vec_pretty(&incident).unwrap_or_default());
            }
            continue;
        }
        let journal_path = transaction_journal_path(&directory);
        let mut journal = match fs::read(&journal_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<PatchTransactionJournal>(&bytes).ok())
        {
            Some(journal) => journal,
            None => {
                quarantine_transaction(&directory, None, "quarantined",
                    "Missing or invalid transaction journal; preserved without touching the target");
                continue;
            }
        };
        if journal.schema_version != PATCH_TRANSACTION_SCHEMA_VERSION {
            // Preserve the original unknown-schema bytes untouched.
            quarantine_transaction(&directory, None, "quarantined",
                "Unsupported transaction journal schema; no target was touched");
            continue;
        }
        if matches!(journal.state.as_str(), "committed" | "rolledBackVerified") {
            let _ = fs::remove_dir_all(&directory);
            continue;
        }
        let intent = removal_intent(&directory, &journal);
        let recovery = if intent == Some("recursive directory removal") {
            if journal.entries.iter().any(|entry| entry.state != PatchTransactionEntryState::Prepared) {
                quarantine_transaction(&directory, Some(&mut journal), "abandonedIrreversible",
                    "Interrupted recursive directory removal; no further deletion was attempted");
                continue;
            } else {
                rollback_transaction(&directory, &mut journal, "removal never started")
            }
        } else {
            rollback_transaction(&directory, &mut journal, "application interrupted during staged commit")
        };
        if recovery.code == "partial_rollback" && journal.state == "partialRollback" && directory.is_dir() {
            // A reversible transaction still needs attention, but its journal
            // stays in the active store for the same startup retry as before.
            // The existing marker/event ID dedupes this log across restarts.
            let incident_path = directory.join("incident.json");
            let existing = fs::read(&incident_path).ok()
                .and_then(|bytes| serde_json::from_slice::<TransactionRecoveryIncident>(&bytes).ok())
                .filter(|incident| incident.transaction_id == journal.transaction_id);
            let mut incident = existing.unwrap_or_else(|| TransactionRecoveryIncident {
                transaction_id: journal.transaction_id.clone(),
                status: "recoveryDeferred".to_string(),
                reason: format!("Automatic rollback could not complete; this transaction remains available for retry. {}",
                    recovery.details.get("restorationErrors").unwrap_or(&Value::Null)),
                evidence_path: directory.to_string_lossy().into_owned(),
                target_paths: journal.unrestored_paths.iter()
                    .map(|path| path.to_string_lossy().into_owned()).collect(),
                log_event_id: None,
            });
            record_transaction_incident_in_runtime_logs(&mut incident);
            if let Err(error) = fs::write(&incident_path, serde_json::to_vec_pretty(&incident).unwrap_or_default()) {
                eprintln!("[transaction-recovery] could not save deferred recovery incident: {error}");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn resolve_inside_root(root: &Path, raw: &str) -> Result<PathBuf, ToolLoopError> {
    resolve_inside_root_with_additional(root, raw, &[])
}

/// Resolve read/validation paths with the execution owner's effective
/// additional writable-location capability set, resolved once per call by the
/// common workspace-capability resolver and passed in by the dispatcher.
/// Callers without a resolved capability set remain inside R.
pub(crate) fn resolve_inside_root_with_additional(
    root: &Path,
    raw: &str,
    additional_roots: &[String],
) -> Result<PathBuf, ToolLoopError> {
    let (resolution, root_identity) = resolve_candidate(root, raw);
    if !crate::path_safety::is_within(&resolution.comparison_identity, &root_identity)
        && !additional_roots.iter().any(|additional| {
            crate::path_safety::is_within(&resolution.comparison_identity, additional)
        })
    {
        return Err(ToolLoopError::new(
            "path_outside_project",
            Some(Path::new(&resolution.execution_path)),
            false,
        )
        .detail("canonicalTarget", resolution.comparison_identity.clone()));
    }
    Ok(resolution.execution_path)
}

struct RootedResolution {
    execution_path: PathBuf,
    comparison_identity: String,
}

/// Pure resolution of a target against a workspace root: no verdict, just the
/// execution path and both canonical identities. Callers apply their own
/// containment/authorization ladder.
fn resolve_candidate(root: &Path, raw: &str) -> (RootedResolution, String) {
    let candidate = if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        root.join(raw)
    };
    let target_resolution = crate::path_safety::resolve_with_execution_path(&candidate);
    let root_resolution = crate::path_safety::resolve_with_execution_path(root);
    (
        RootedResolution {
            execution_path: target_resolution.execution_path,
            comparison_identity: target_resolution.comparison_identity,
        },
        root_resolution.comparison_identity,
    )
}

/// Gate context for a mediated mutation: which tool is mutating, the trusted
/// source session it runs under, and (rarely) a one-shot outside-path
/// authorization stamped by the dispatcher after a permission-broker Allow.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MutationGateContext<'a> {
    pub tool_name: &'a str,
    pub source_session: &'a str,
    pub authorization: Option<&'a crate::tools::OutsidePathAuthorization>,
    /// The execution owner's effective additional writable-location capability
    /// set, resolved once per dispatch by the common workspace-capability
    /// resolver (`workspace_assignment::effective_additional_writable_scopes`).
    /// A Main session's own saved locations, or — for a delegated run sharing
    /// the parent's workspace — the parent's currently authorized locations.
    /// Empty means no additional roots: the gate then admits only the assigned
    /// workspace scope.
    pub additional_writable_roots: &'a [String],
    /// Independent protected workspaces remain inaccessible even when a
    /// writable ancestor is explicitly added to the owning session.
    pub protected_roots: &'a [String],
}

/// Resolve the target of a mediated mutation (`write_file`, `write_file_chunked`,
/// `edit_file`, `apply_patch`).
///
/// Same gate as [`resolve_inside_root`], plus the one outside-project escape
/// hatch this codebase allows: a one-shot, backend-stamped outside-path
/// authorization produced by a permission-broker Allow for an armed blocked
/// operation. The authorization rides trusted metadata only (`skip_deserializing`),
/// so no IPC/model payload can forge it. On denial, the error carries the
/// actionable payload (`retryable:false`, `actionable:true`,
/// `resolution:"ask_user"`, backend-derived `blockedOperationId`) and the
/// denial is recorded so the user's `ask_user` selection can arm exactly one
/// permission-broker attempt for it. Recording authorizes nothing.
#[cfg(test)]
pub(crate) fn resolve_for_mutation(
    root: &Path,
    raw: &str,
    tool_name: &str,
    metadata: &crate::tools::ToolExecutionMetadata,
) -> Result<PathBuf, ToolLoopError> {
    let source_session = crate::tools::tool_execution_source_session(metadata);
    let gate = MutationGateContext {
        tool_name,
        source_session: &source_session,
        authorization: metadata.outside_path_authorization.as_ref(),
        // Compatibility wrapper only. Production tool dispatch supplies an
        // authority-aware gate directly.
        additional_writable_roots: &[],
        protected_roots: &[],
    };
    resolve_for_mutation_with(root, raw, &gate)
}

pub(crate) fn resolve_for_mutation_with(
    root: &Path,
    raw: &str,
    gate: &MutationGateContext<'_>,
) -> Result<PathBuf, ToolLoopError> {
    let (resolution, root_identity) = resolve_candidate(root, raw);
    if gate.protected_roots.iter().any(|protected| {
        crate::path_safety::is_within(&resolution.comparison_identity, protected)
            || crate::path_safety::is_within(
                &resolution.comparison_identity,
                &crate::path_safety::resolve_for_containment(Path::new(protected)),
            )
    }) {
        return Err(outside_project_denial(
            gate.tool_name, "write", &resolution.comparison_identity,
            &root_identity, &project_root_id(root), gate.source_session,
            Path::new(&resolution.execution_path),
        ));
    }
    let workspace_root_id = project_root_id(root);
    if crate::path_safety::is_within(&resolution.comparison_identity, &root_identity)
        || gate
            .additional_writable_roots
            .iter()
            .any(|additional| crate::path_safety::is_within(&resolution.comparison_identity, additional))
    {
        return Ok(resolution.execution_path);
    }
    if let Some(authorization) = gate.authorization {
        let matches = authorization.tool == gate.tool_name
            && authorization.canonical_target == resolution.comparison_identity
            && authorization.workspace_root_id == workspace_root_id
            && authorization.source_session == gate.source_session;
        if matches {
            return Ok(resolution.execution_path);
        }
    }
    Err(outside_project_denial(
        gate.tool_name,
        "write",
        &resolution.comparison_identity,
        &root_identity,
        &workspace_root_id,
        gate.source_session,
        Path::new(&resolution.execution_path),
    ))
}

/// Record one denied outside-project mutation and render it in the single
/// actionable shape every mediated mutation returns, whatever tool performed
/// it.
///
/// Recording a denial authorizes nothing. The returned payload is what makes
/// the denial actionable: `retryable:false` stays (blindly repeating the same
/// call cannot help), while `actionable:true` + `resolution:"ask_user"` +
/// the backend-derived `blockedOperationId` tell the model there is exactly
/// one way forward — ask the user about *this* target, which arms *this*
/// operation and nothing else. Every field is derived here; no caller and no
/// model supplies any of them.
pub(crate) fn outside_project_denial(
    tool_name: &str,
    operation: &str,
    canonical_target: &str,
    canonical_root: &str,
    workspace_root_id: &str,
    source_session: &str,
    execution_path: &Path,
) -> ToolLoopError {
    let blocked_operation_id = crate::path_authority::record_denial(
        tool_name,
        operation,
        canonical_target,
        canonical_root,
        workspace_root_id,
        source_session,
    );
    ToolLoopError::new("path_outside_project", Some(execution_path), false)
        .detail("canonicalTarget", canonical_target.to_string())
        .detail("canonicalRoot", canonical_root.to_string())
        .detail("operation", operation.to_string())
        .detail("actionable", true)
        .detail("resolution", "ask_user")
        .detail("blockedOperationId", blocked_operation_id)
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
    tree_hash(root, None)
}

/// Fingerprint only the files a validation command actually depends on.
///
/// Staleness has to be scoped the same way `runWhen` scopes execution,
/// otherwise editing a README re-arms `cargo test`: the globs would decide
/// which commands *run* while a single whole-tree hash decided whether the
/// caller was *blocked*. `None` globs (an `always`/`manual` trigger, which
/// names no files) mean the command depends on the whole tree.
fn scoped_tree_hash(root: &Path, globs: Option<&[String]>) -> Result<String, ToolLoopError> {
    tree_hash(root, globs)
}

/// Above this size a file contributes its path and length instead of a content
/// hash. Large runtime artifacts — CUDA DLLs and vendored archives — can be
/// hundreds of megabytes and are read by no validation command,
/// so hashing their contents bought nothing and cost more than every command it
/// was guarding. A size change is still detected; a same-size content swap in a
/// half-gigabyte binary is not, which is the right trade for a file that cannot
/// change whether the project compiles or its tests pass.
const MAX_FINGERPRINT_CONTENT_BYTES: u64 = 8 * 1024 * 1024;

fn tree_hash(root: &Path, globs: Option<&[String]>) -> Result<String, ToolLoopError> {
    let mut entries = Vec::new();
    let filter_root = root.to_path_buf();
    let walker = WalkBuilder::new(root)
        .hidden(false)
        // Deliberately not gitignore-aware: an ignored `.env` or a dependency
        // lockfile changes what a build produces, so those must stay inside the
        // fingerprint (see the git-ignored-dependencies test).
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
                    // Local tool state, not project input. These churn while
                    // validation is running, which discarded stabilization
                    // passes and produced `validation_unstable_state` for
                    // reasons no source change caused.
                    | ".wrangler"
                    | ".serena"
                    | ".venv"
                    | "venv"
                    // Shipped runtime artifacts and vendored archives. Bundled
                    // at package time and read by no validation command, so
                    // they cannot change whether the project builds or passes.
                    | "binaries"
                    | "vendor"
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
        if let Some(globs) = globs {
            let relative_str = relative.to_string_lossy().replace('\\', "/");
            if !globs.iter().any(|glob| glob_matches(glob, &relative_str)) {
                continue;
            }
        }
        let size = entry.metadata().map(|metadata| metadata.len()).unwrap_or(0);
        if size > MAX_FINGERPRINT_CONTENT_BYTES {
            entries.push(format!("{}:{}:oversized", relative.to_string_lossy(), size));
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
    for name in [
        "protected-boundary-policy.json",
        "permissions.json",
        "additional-writable-locations.json",
    ] {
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

/// Fingerprint only policy inputs that can revoke or redirect an already
/// admitted external execution. `permissions.json` is intentionally excluded:
/// answering parallel prompts mutates additive standing grants/allow counters,
/// and that must not stale a sibling permit that is already authorized. Actual
/// permission revocation/tamper is carried by `execution_permission_revision`.
pub(crate) fn execution_authority_policy_fingerprint(
    paths: &crate::paths::CodeDwellerPaths,
) -> String {
    let mut inputs = Vec::new();
    for name in [
        "protected-boundary-policy.json",
        "additional-writable-locations.json",
    ] {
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
    /// Count of tool calls short-circuited before execution because they were
    /// an identical (same tool, same normalized arguments) repeat of a
    /// retryable failure with no relevant filesystem state change in between.
    #[serde(default)]
    pub duplicate_ineffective_retries_blocked: u64,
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
    // --- WS8 continuity-anchor telemetry (additive; existing readers of this
    // struct are unaffected by new fields with #[serde(default)]). Each field
    // below is measured directly at the point of the corresponding event —
    // none are inferred or estimated by subtracting other timers.
    /// The continuity tier captured for this run (see `ContinuityTier`),
    /// serialized as its lowercase name (e.g. "balanced"). Empty when no
    /// anchor-eligible run has occurred yet in this session.
    #[serde(default)]
    pub continuity_tier: String,
    #[serde(default)]
    pub anchor_count: u64,
    /// Count of each trigger reason ("call_count" | "context_pressure" |
    /// "pre_compact_force") that fired a gate this session.
    #[serde(default)]
    pub anchor_trigger_reasons: BTreeMap<String, u64>,
    #[serde(default)]
    pub anchor_synthesis_requests: u64,
    #[serde(default)]
    pub anchor_repair_requests: u64,
    #[serde(default)]
    pub anchor_rejected_count: u64,
    #[serde(default)]
    pub anchor_finalization_requests: u64,
    /// Not separately measured today (the gate/finalization model passes
    /// share the general model-wait timer rather than a dedicated one), so
    /// these stay `None`/absent rather than being estimated by subtraction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_model_wait_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_finalization_wait_ms: Option<u64>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MetricsState {
    metrics: ToolLoopEfficiencyMetrics,
    #[serde(default)]
    tool_tracking_observed: bool,
    #[serde(default)]
    validation_tracking_observed: bool,
    #[serde(default)]
    plan_tracking_observed: bool,
    #[serde(default)]
    anchor_tracking_observed: bool,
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
    /// Monotonic counter bumped whenever a mutating (non-read) tool call
    /// completes successfully. Used by the duplicate-ineffective-retry guard
    /// as a cheap proxy for "relevant filesystem/tool state changed since the
    /// last failure" — any successful mutation invalidates every outstanding
    /// duplicate-guard entry.
    #[serde(default)]
    write_generation: u64,
    /// Last retryable failure per (tool, normalized-args) key, so an
    /// unchanged repeat of the exact same failing call can be blocked before
    /// re-executing it. Keyed by `"{tool}:{args_hash}"`.
    #[serde(default)]
    duplicate_guard: HashMap<String, DuplicateGuardEntry>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DuplicateGuardEntry {
    error_code: String,
    write_generation_at_failure: u64,
}

fn duplicate_guard_key(tool: &str, args_hash: &str) -> String {
    format!("{tool}:{args_hash}")
}

/// Checked before a tool is executed. Returns the prior error code when this
/// exact (tool, normalized-args) pair already failed with a retryable error
/// and no mutating tool call has succeeded since — i.e. the retry can be
/// confidently predicted to fail identically. Returns `None` for a first
/// attempt, a changed-arguments retry, or a retry after relevant state
/// changed (a mutating success bumped the generation, or the prior failure
/// was not retryable and so was never recorded).
pub(crate) fn duplicate_ineffective_retry_check(
    paths: &crate::paths::CodeDwellerPaths,
    session_key: &str,
    tool: &str,
    args_hash: &str,
) -> Option<String> {
    let mut states = METRICS.lock().ok()?;
    let state = ensure_metrics_loaded(&mut states, paths, session_key);
    let key = duplicate_guard_key(tool, args_hash);
    let entry = state.duplicate_guard.get(&key)?;
    if entry.write_generation_at_failure == state.write_generation {
        state.metrics.duplicate_ineffective_retries_blocked += 1;
        let code = entry.error_code.clone();
        persist_metrics_state(paths, session_key, state);
        Some(code)
    } else {
        None
    }
}

/// Evaluates whether an error code represents a failure proven deterministic
/// under unchanged arguments (such as pure pre-execution schema/argument/contract
/// rejections). Returns `false` for transient categories (I/O, process, locks,
/// external dependencies, permissions) and unknown error codes.
pub(crate) fn is_deterministic_retry_failure(error_code: &str) -> bool {
    matches!(
        error_code,
        "expected_base_required"
            | "base_target_missing"
            | "flint-parse-rejected"
            | "run-command-semantic-repair-required"
            | "native-tool-semantic-repair-required"
    )
}

/// Records the outcome of a tool attempt for the duplicate-ineffective-retry
/// guard. `is_mutating` should be `true` for any tool call that is not a pure
/// read (see `protected_boundary::classify_action`'s `is_read`) — a
/// successful mutating call is treated as a relevant state change that clears
/// every outstanding duplicate-guard entry, since it invalidates any
/// assumption that "nothing changed" for a *different* pending retry too.
pub(crate) fn record_tool_attempt_outcome(
    paths: &crate::paths::CodeDwellerPaths,
    session_key: &str,
    tool: &str,
    args_hash: &str,
    is_mutating: bool,
    ok: bool,
    error_code: Option<&str>,
    retryable: bool,
) {
    if error_code == Some("duplicate_ineffective_retry") {
        // Prevent recursive/self-recording guard behavior: blocked retries
        // perform no real attempt and must not alter guard map or attempt state.
        return;
    }
    let Ok(mut states) = METRICS.lock() else { return; };
    let state = ensure_metrics_loaded(&mut states, paths, session_key);
    let key = duplicate_guard_key(tool, args_hash);
    if ok {
        state.duplicate_guard.remove(&key);
        if is_mutating {
            state.write_generation = state.write_generation.saturating_add(1);
            // A relevant state change occurred: any other pending duplicate
            // guard entries are no longer known to reproduce, so drop them
            // rather than keep stale generation numbers around forever.
            state.duplicate_guard.clear();
        }
    } else if retryable {
        if let Some(code) = error_code {
            if is_deterministic_retry_failure(code) {
                state.duplicate_guard.insert(
                    key,
                    DuplicateGuardEntry {
                        error_code: code.to_string(),
                        write_generation_at_failure: state.write_generation,
                    },
                );
            }
        }
    } else {
        // Non-retryable failure: nothing useful to guard (the model should
        // not blindly retry it anyway), and any stale entry for this exact
        // key is no longer meaningful.
        state.duplicate_guard.remove(&key);
    }
    persist_metrics_state(paths, session_key, state);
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

fn metrics_file_state(
    paths: &crate::paths::CodeDwellerPaths,
    session_key: &str,
) -> &'static str {
    match fs::read(metrics_path(paths, session_key)) {
        Ok(bytes) => {
            if serde_json::from_slice::<MetricsState>(&bytes).is_ok() {
                "present"
            } else {
                "corrupt"
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => "missing",
        Err(_) => "unavailable",
    }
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
        state.tool_tracking_observed = true;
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
        if repaired && ok {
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
        let state = states.entry(session_key.to_string()).or_default();
        state.tool_tracking_observed = true;
        state.metrics.cache_hits += 1;
    }
}

/// Test-only: read the internal tool-loop cache_hits counter for a session
/// key, so tests can prove it never leaks into the model prompt-cache /
/// KV-reuse figures (a different metric with a similar name).
#[cfg(test)]
pub(crate) fn tool_loop_cache_hits_for_test(session_key: &str) -> Option<u64> {
    METRICS
        .lock()
        .ok()
        .and_then(|states| states.get(session_key).map(|state| state.metrics.cache_hits))
}

fn record_duplicate_coalesced(session_key: &str) {
    if let Ok(mut states) = METRICS.lock() {
        let state = states.entry(session_key.to_string()).or_default();
        state.tool_tracking_observed = true;
        state.metrics.duplicate_requests_coalesced += 1;
    }
}

fn record_validation_run(
    paths: &crate::paths::CodeDwellerPaths,
    session_key: &str,
    cache_hit: bool,
) {
    if let Ok(mut states) = METRICS.lock() {
        let state = ensure_metrics_loaded(&mut states, paths, session_key);
        state.validation_tracking_observed = true;
        state.metrics.validation_runs += 1;
        if cache_hit {
            state.metrics.duplicate_validation_runs += 1;
        }
        persist_metrics_state(paths, session_key, state);
    }
}

pub(crate) fn record_plan_reopened(
    paths: &crate::paths::CodeDwellerPaths,
    session_key: &str,
) {
    if let Ok(mut states) = METRICS.lock() {
        let state = ensure_metrics_loaded(&mut states, paths, session_key);
        state.plan_tracking_observed = true;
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

/// WS8 continuity-anchor telemetry recorders. Each is called from the exact
/// call site in `inference.rs` where the corresponding event is already
/// emitted (gate fire, synthesis request, repair request, rejection,
/// commit/finalization request) so every number here reflects something that
/// actually happened, not an inference from other timers. All are additive to
/// `MetricsState`/`ToolLoopEfficiencyMetrics`, so existing Runtime Doctor
/// readers that don't know these fields remain unaffected.
pub(crate) fn record_anchor_tier(
    paths: &crate::paths::CodeDwellerPaths,
    session_key: &str,
    tier: &str,
) {
    if let Ok(mut states) = METRICS.lock() {
        let state = ensure_metrics_loaded(&mut states, paths, session_key);
        state.anchor_tracking_observed = true;
        state.metrics.continuity_tier = tier.to_string();
        persist_metrics_state(paths, session_key, state);
    }
}

pub(crate) fn record_anchor_gate_fired(
    paths: &crate::paths::CodeDwellerPaths,
    session_key: &str,
    trigger_reason: &str,
) {
    if let Ok(mut states) = METRICS.lock() {
        let state = ensure_metrics_loaded(&mut states, paths, session_key);
        state.anchor_tracking_observed = true;
        *state
            .metrics
            .anchor_trigger_reasons
            .entry(trigger_reason.to_string())
            .or_insert(0) += 1;
        state.metrics.anchor_synthesis_requests += 1;
        persist_metrics_state(paths, session_key, state);
    }
}

pub(crate) fn record_anchor_repair_requested(
    paths: &crate::paths::CodeDwellerPaths,
    session_key: &str,
) {
    if let Ok(mut states) = METRICS.lock() {
        let state = ensure_metrics_loaded(&mut states, paths, session_key);
        state.anchor_tracking_observed = true;
        state.metrics.anchor_repair_requests += 1;
        persist_metrics_state(paths, session_key, state);
    }
}

pub(crate) fn record_anchor_rejected(
    paths: &crate::paths::CodeDwellerPaths,
    session_key: &str,
) {
    if let Ok(mut states) = METRICS.lock() {
        let state = ensure_metrics_loaded(&mut states, paths, session_key);
        state.anchor_tracking_observed = true;
        state.metrics.anchor_rejected_count += 1;
        persist_metrics_state(paths, session_key, state);
    }
}

pub(crate) fn record_anchor_committed(
    paths: &crate::paths::CodeDwellerPaths,
    session_key: &str,
) {
    if let Ok(mut states) = METRICS.lock() {
        let state = ensure_metrics_loaded(&mut states, paths, session_key);
        state.anchor_tracking_observed = true;
        state.metrics.anchor_count += 1;
        persist_metrics_state(paths, session_key, state);
    }
}

pub(crate) fn record_anchor_finalization_requested(
    paths: &crate::paths::CodeDwellerPaths,
    session_key: &str,
) {
    if let Ok(mut states) = METRICS.lock() {
        let state = ensure_metrics_loaded(&mut states, paths, session_key);
        state.anchor_tracking_observed = true;
        state.metrics.anchor_finalization_requests += 1;
        persist_metrics_state(paths, session_key, state);
    }
}

/// Return only the timed, path-free Flint launch events for this one session.
/// Raw execution logs are protected because other events contain user file
/// paths, command arguments, and model/tool output. Runtime Doctor exposes
/// these numeric stage measurements without granting access to the log file.
#[cfg(test)]
fn flint_launch_timings_for_session(
    paths: &crate::paths::CodeDwellerPaths,
    session_key: &str,
) -> Vec<Value> {
    flint_launch_timing_projection(paths, session_key).0
}

/// Historical sessions must remain diagnosable after midnight. Report why a
/// bounded lookup had no evidence rather than presenting missing data as zero
/// latency. Never accept a path or a second session id from model arguments.
fn flint_launch_timing_projection(
    paths: &crate::paths::CodeDwellerPaths,
    session_key: &str,
) -> (Vec<Value>, Vec<Value>, &'static str) {
    if !session_key.starts_with("sess-") {
        return (Vec::new(), Vec::new(), "session_unavailable");
    }
    let mut result = Vec::new();
    let mut source_epochs = Vec::new();
    let mut files_seen = 0;
    let mut files_unreadable = 0;
    // Include the current day and six previous days. No arbitrary path, date,
    // or cross-session selector is accepted from the model.
    for days_ago in (0..7).rev() {
        let day = chrono::Local::now().date_naive() - chrono::Duration::days(days_ago);
        let path = paths.logs.join(format!("execution-{}.log", day.format("%Y-%m-%d")));
        let metadata = match std::fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => { files_unreadable += 1; continue; }
        };
        files_seen += 1;
        if metadata.len() > 16 * 1024 * 1024 {
            files_unreadable += 1;
            continue;
        }
        let contents = match std::fs::read_to_string(path) {
            Ok(contents) => contents,
            Err(_) => { files_unreadable += 1; continue; }
        };
        for line in contents.lines() {
            if line.contains(r#""workspaceSourceMutationEpoch""#) {
                if let Ok(event) = serde_json::from_str::<Value>(line) {
                    if event.get("type").and_then(Value::as_str) == Some("workspaceSourceMutationEpoch")
                        && event.get("sessionId").and_then(Value::as_str) == Some(session_key)
                    {
                        let phase = event.get("phase").and_then(Value::as_str);
                        let revision = event.get("sourceRevision").and_then(Value::as_u64);
                        if let (Some(phase @ ("opened" | "closed" | "dropped")), Some(revision)) = (phase, revision) {
                            source_epochs.push(serde_json::json!({
                                "phase": phase,
                                "sourceRevision": revision,
                                "workspaceId": event.get("workspaceId").and_then(Value::as_str)
                                    .filter(|id| id.starts_with("workspace-") && id.len() <= 128),
                                "at": event.get("timestamp").and_then(Value::as_str)
                                    .and_then(|time| chrono::DateTime::parse_from_rfc3339(time).ok())
                                    .map(|time| time.to_rfc3339()),
                            }));
                            if source_epochs.len() > 32 {
                                source_epochs.remove(0);
                            }
                        }
                    }
                }
                continue;
            }
            if !line.contains(r#""flintLaunchStageTiming""#) {
                continue;
            }
            let Ok(event) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if event.get("type").and_then(Value::as_str) != Some("flintLaunchStageTiming")
                || event.get("sessionId").and_then(Value::as_str) != Some(session_key)
            {
                continue;
            }
            let stages = event.get("stages").and_then(Value::as_array)
                .into_iter().flatten().take(24)
                .filter_map(|stage| {
                    let name = stage.get("stage")?.as_str()?;
                    // Never echo arbitrary fields from an on-disk event.
                    let recognized = matches!(name,
                        "git_scope_preflight" | "resource_admission" |
                        "durable_permit_and_capacity" | "workspace_lease" |
                        "git_authority" | "sandbox_account_and_ordinary_acl" |
                        "runtime_facade" | "runtime_facade_acl" |
                        "environment_and_permit_revalidation" | "cargo_target_wait" |
                        "git_metadata_authority" | "subprocess_until_started" |
                        "process_until_root_exit" | "post_exit_drain_and_cleanup" |
                        "process_and_output_drain" | "subprocess_before_start_or_failed" |
                        "cleanup_and_finalization" | "return_to_caller"
                    );
                    if !recognized {
                        return None;
                    }
                    Some(serde_json::json!({
                        "stage": name, "elapsedMs": stage.get("elapsedMs")?.as_u64()?
                    }))
                }).collect::<Vec<_>>();
            result.push(serde_json::json!({
                "totalMs": event.get("totalMs").and_then(Value::as_u64),
                "outcome": event.get("outcome").and_then(Value::as_str)
                    .filter(|name| matches!(*name, "returned_output" | "returned_early" | "process_error")),
                "at": event.get("timestamp").and_then(Value::as_str)
                    .and_then(|timestamp| chrono::DateTime::parse_from_rfc3339(timestamp).ok())
                    .map(|timestamp| timestamp.to_rfc3339()),
                "stages": stages,
            }));
            if result.len() > 12 {
                result.remove(0);
            }
        }
    }
    let status = if files_unreadable > 0 {
        "partial_unavailable_logs"
    } else if !result.is_empty() {
        "measured"
    } else if files_seen > 0 {
        "no_matching_records"
    } else {
        "no_retained_daily_logs"
    };
    (result, source_epochs, status)
}

pub(crate) fn runtime_doctor_report(
    paths: &crate::paths::CodeDwellerPaths,
    session_key: &str,
) -> Value {
    let disk_state = metrics_file_state(paths, session_key);
    let metrics = METRICS
        .lock()
        .ok()
        .map(|mut states| ensure_metrics_loaded(&mut states, paths, session_key).clone())
        .unwrap_or_else(|| read_metrics_state(paths, session_key));
    let tool_observed = metrics.tool_tracking_observed
        || metrics.metrics.tool_calls > 0
        || metrics.metrics.tool_attempts > 0
        || metrics.metrics.failed_attempts > 0
        || metrics.metrics.cache_hits > 0
        || metrics.metrics.duplicate_requests_coalesced > 0;
    let validation_observed = metrics.validation_tracking_observed
        || metrics.metrics.validation_runs > 0
        || metrics.metrics.duplicate_validation_runs > 0;
    let plan_observed = metrics.plan_tracking_observed || metrics.metrics.plan_reopen_count > 0;
    let anchor_observed = metrics.anchor_tracking_observed
        || metrics.metrics.anchor_count > 0
        || metrics.metrics.anchor_synthesis_requests > 0
        || metrics.metrics.anchor_repair_requests > 0
        || metrics.metrics.anchor_rejected_count > 0
        || metrics.metrics.anchor_finalization_requests > 0
        || !metrics.metrics.continuity_tier.is_empty();
    let any_observed = tool_observed
        || validation_observed
        || plan_observed
        || anchor_observed
        || metrics.model_wait_observed
        || metrics.permission_tracking_observed;
    let source_state = if any_observed && disk_state == "missing" {
        "memory"
    } else {
        disk_state
    };
    let availability = |observed: bool| -> (&'static str, &'static str) {
        if observed {
            ("measured", "observed")
        } else {
            match source_state {
                "missing" => ("unavailable", "missing"),
                "corrupt" => ("unavailable", "corrupt"),
                "unavailable" => ("unavailable", "unavailable"),
                _ => ("unavailable", "partial"),
            }
        }
    };
    let mut findings = Vec::new();
    if tool_observed {
        findings.push(format!(
            "This run recorded {} tool calls across {} tool-loop model rounds.",
            metrics.metrics.tool_calls, metrics.metrics.model_rounds
        ));
    } else {
        findings.push(
            "Tool-loop counters were not observed for this session; zero values are not treated as measured activity."
                .to_string(),
        );
    }
    if metrics.metrics.failed_attempts > 0 {
        findings.push(format!(
            "{} tool attempts failed.",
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
    let mut metric_coverage = BTreeMap::new();
    let mut set_metric = |name: &'static str, observed: bool| {
        let (status, coverage) = availability(observed);
        metric_status.insert(name, status);
        metric_coverage.insert(name, coverage);
    };
    for name in [
        "modelRounds",
        "toolCalls",
        "toolAttempts",
        "toolBatches",
        "cacheHits",
        "duplicateRequestsCoalesced",
        "failedAttempts",
        "repairedAttempts",
        "repairDepthMax",
        "editFailureRecoveryDepthMax",
        "toolCallsAfterDisplayedCompletion",
        "toolExecutionMs",
    ] {
        set_metric(name, tool_observed);
    }
    for name in ["validationRuns", "duplicateValidationRuns"] {
        set_metric(name, validation_observed);
    }
    set_metric("planReopenCount", plan_observed);
    for name in [
        "anchorCount",
        "anchorTriggerReasons",
        "anchorSynthesisRequests",
        "anchorRepairRequests",
        "anchorRejectedCount",
        "anchorFinalizationRequests",
    ] {
        set_metric(name, anchor_observed);
    }
    set_metric("permissionWaitMs", metrics.permission_tracking_observed);
    set_metric("modelWaitMs", metrics.model_wait_observed);
    set_metric("continuityTier", anchor_observed && !metrics.metrics.continuity_tier.is_empty());
    drop(set_metric);
    metric_status.insert("repeatedInputTokens", "unavailable");
    metric_status.insert("uniqueInputTokensEstimate", "unavailable");
    metric_coverage.insert("repeatedInputTokens", "unavailable");
    metric_coverage.insert("uniqueInputTokensEstimate", "unavailable");
    // Not separately instrumented from the shared model-wait timer today, so
    // reported as unavailable rather than estimated by subtraction.
    metric_status.insert("anchorModelWaitMs", "unavailable");
    metric_status.insert("anchorInputTokens", "unavailable");
    metric_status.insert("anchorOutputTokens", "unavailable");
    metric_status.insert("anchorFinalizationWaitMs", "unavailable");
    metric_coverage.insert("anchorModelWaitMs", "unavailable");
    metric_coverage.insert("anchorInputTokens", "unavailable");
    metric_coverage.insert("anchorOutputTokens", "unavailable");
    metric_coverage.insert("anchorFinalizationWaitMs", "unavailable");
    if !metrics.model_wait_observed {
        findings.push("Model wait timing is unavailable for this session; Runtime Doctor cannot conclude the run is healthy.".to_string());
    }
    if !metrics.permission_tracking_observed {
        findings.push("Permission wait timing was not observed for this session; a zero value is not treated as measured permission wait.".to_string());
    }
    if source_state == "missing" {
        findings.push("Runtime Doctor has no persisted metrics record for this session.".to_string());
    } else if source_state == "corrupt" {
        findings.push("The persisted Runtime Doctor metrics record is unreadable; counters are unavailable unless this process observed them directly.".to_string());
    }
    findings.push("Repeated and unique input token metrics are unavailable because no authoritative per-round token-accounting source is recorded.".to_string());
    if metrics.metrics.anchor_count > 0 {
        findings.push(format!(
            "{} continuity anchor(s) committed this session ({} synthesis requests, {} repair requests, {} rejected).",
            metrics.metrics.anchor_count,
            metrics.metrics.anchor_synthesis_requests,
            metrics.metrics.anchor_repair_requests,
            metrics.metrics.anchor_rejected_count,
        ));
    }
    let (flint_launch_timings, source_mutation_epochs, flint_launch_timing_status) =
        flint_launch_timing_projection(paths, session_key);
    json!({
        "flintLaunchTimings": flint_launch_timings,
        "workspaceSourceMutationEpochs": source_mutation_epochs,
        "flintLaunchTimingStatus": flint_launch_timing_status,
        "toolLoopEfficiency": metrics.metrics,
        "metricStatus": metric_status,
        "metricCoverage": metric_coverage,
        "metricsSource": { "state": source_state },
        "overallStatus": "incomplete",
        "findings": findings,
        "meanings": {
            "authoritativeContextUsed": "current model-facing context occupancy",
            "sessionProcessedTokens": "cumulative model work; repeated payloads remain counted",
            "toolLoopEfficiency": "progress, repetition, successful linked repair attempts, cache, and accumulated latency diagnostics"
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

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ValidationFailureCause {
    PreparationBlocked,
    PermissionDenied,
    Cancelled,
    ResourceInterrupted,
    CommandFailure,
    ValidationFailure,
    /// The validation command was refused before any process existed
    /// (shell wrapper, mutating subcommand, formatting policy).
    CommandPreflightRejected,
    /// The process never launched: unresolvable executable, OS spawn error,
    /// or a launcher-path failure. No exit code semantics exist.
    ProcessLaunchFailure,
    /// The execution backend cannot run validation right now (containment
    /// unavailable, capability transition pending, process ownership).
    ExecutionBackendUnavailable,
    /// A durable validation identity changed while the request was queued;
    /// the resolved plan must be re-resolved, not executed.
    StaleValidationIdentity,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ValidationWorkerIdentity {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    background_writes: Option<crate::worker_execution::background_writes::Snapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    execution_owner_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workspace_incarnation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    assignment_revision: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    execution_assignment_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effective_root: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    environment_identity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    permission_state_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backend_policy_revision: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    worker_run_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    capability_lease_revision: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bound_target: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    worker_result_revision: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    worker_result_candidate: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    candidate_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    candidate_baseline: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    candidate_head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    environment_policy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    environment_state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    environment_generation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    preparation_revision: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    capture_quality: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fallout_disposition: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backend_profile: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    preparation_failure_cause: Option<ValidationFailureCause>,
    // Defaulted to `false` (conservative): a record that omits the flag can
    // never read as reuse-safe.
    #[serde(default)]
    reuse_safe: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    reuse_disabled_reasons: Vec<String>,
}

impl ValidationWorkerIdentity {
    /// Legacy default for persisted evidence that predates identity binding.
    /// Deliberately NOT a trusted non-worker identity: identity unknown means
    /// the recorded pass cannot be reused and a fresh validation is required.
    /// `backend_profile` stays `None` so a legacy record can never claim the
    /// current backend profile either.
    fn legacy_unknown() -> Self {
        Self {
            background_writes: None,
            execution_owner_session_id: None,
            workspace_id: None,
            workspace_incarnation: None,
            assignment_revision: None,
            execution_assignment_fingerprint: None,
            effective_root: None,
            environment_identity: None,
            permission_state_fingerprint: None,
            backend_policy_revision: None,
            worker_run_session_id: None,
            capability_lease_revision: None,
            bound_target: None,
            worker_result_revision: None,
            worker_result_candidate: None,
            candidate_revision: None,
            candidate_baseline: None,
            candidate_head: None,
            environment_policy: None,
            environment_state: None,
            environment_generation: None,
            preparation_revision: None,
            capture_quality: None,
            fallout_disposition: None,
            backend_profile: None,
            preparation_failure_cause: None,
            reuse_safe: false,
            reuse_disabled_reasons: vec![
                "validation identity was not recorded by the Code Dweller version that wrote this evidence; a fresh validation is required".to_string(),
            ],
        }
    }

    fn non_worker() -> Self {
        Self {
            background_writes: None,
            execution_owner_session_id: None,
            workspace_id: None,
            workspace_incarnation: None,
            assignment_revision: None,
            execution_assignment_fingerprint: None,
            effective_root: None,
            environment_identity: None,
            permission_state_fingerprint: None,
            backend_policy_revision: None,
            worker_run_session_id: None,
            capability_lease_revision: None,
            bound_target: None,
            worker_result_revision: None,
            worker_result_candidate: None,
            candidate_revision: None,
            candidate_baseline: None,
            candidate_head: None,
            environment_policy: None,
            environment_state: None,
            environment_generation: None,
            preparation_revision: None,
            capture_quality: None,
            fallout_disposition: None,
            backend_profile: Some(current_validation_backend_profile()),
            preparation_failure_cause: None,
            reuse_safe: true,
            reuse_disabled_reasons: Vec::new(),
        }
    }

    fn cache_material(&self) -> Value {
        json!({
            "backgroundWrites": &self.background_writes,
            "executionOwnerSessionId": &self.execution_owner_session_id,
            "workspaceId": &self.workspace_id,
            "workspaceIncarnation": &self.workspace_incarnation,
            "assignmentRevision": self.assignment_revision,
            "executionAssignmentFingerprint": &self.execution_assignment_fingerprint,
            "effectiveRoot": &self.effective_root,
            "environmentIdentity": &self.environment_identity,
            "permissionStateFingerprint": &self.permission_state_fingerprint,
            "backendPolicyRevision": self.backend_policy_revision,
            "workerRunSessionId": &self.worker_run_session_id,
            "capabilityLeaseRevision": self.capability_lease_revision,
            "boundTarget": &self.bound_target,
            "workerResultRevision": self.worker_result_revision,
            "workerResultCandidate": &self.worker_result_candidate,
            "candidateRevision": &self.candidate_revision,
            "candidateBaseline": &self.candidate_baseline,
            "candidateHead": &self.candidate_head,
            "environmentPolicy": &self.environment_policy,
            "environmentState": &self.environment_state,
            "environmentGeneration": &self.environment_generation,
            "preparationRevision": self.preparation_revision,
            "captureQuality": &self.capture_quality,
            "falloutDisposition": &self.fallout_disposition,
            "backendProfile": &self.backend_profile,
            "preparationFailureCause": self.preparation_failure_cause,
        })
    }

    fn reuse_fingerprint(&self) -> Option<String> {
        if !self.reuse_safe {
            return None;
        }
        serde_json::to_vec(&self.cache_material())
            .ok()
            .map(|encoded| sha256_bytes(&encoded))
    }

    fn background_writes_settled(&self) -> bool {
        self.background_writes.as_ref().is_some_and(|writes| !writes.active)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum ValidationReuseDisabledReason {
    RequiredIdentityUnknown,
    UnfingerprintableExternalState,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct ValidationReuseSafety {
    reusable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    disabled_reason: Option<ValidationReuseDisabledReason>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    reuse_disabled_reasons: Vec<String>,
}

impl Default for ValidationWorkerIdentity {
    fn default() -> Self {
        Self::legacy_unknown()
    }
}

impl Default for ValidationReuseSafety {
    fn default() -> Self {
        Self::disabled(
            ValidationReuseDisabledReason::RequiredIdentityUnknown,
            vec!["validation reuse safety was not recorded".to_string()],
        )
    }
}

impl ValidationReuseSafety {
    fn reusable() -> Self {
        Self {
            reusable: true,
            disabled_reason: None,
            reuse_disabled_reasons: Vec::new(),
        }
    }

    fn disabled(
        disabled_reason: ValidationReuseDisabledReason,
        mut reuse_disabled_reasons: Vec<String>,
    ) -> Self {
        reuse_disabled_reasons.sort();
        reuse_disabled_reasons.dedup();
        Self {
            reusable: false,
            disabled_reason: Some(disabled_reason),
            reuse_disabled_reasons,
        }
    }

    fn is_reusable(&self) -> bool {
        self.reusable && self.disabled_reason.is_none()
    }
}

fn validation_reuse_safety(
    worker_identity: &ValidationWorkerIdentity,
    semantics: &crate::flint::CommandSemantics,
) -> ValidationReuseSafety {
    if !worker_identity.reuse_safe {
        let mut reasons = worker_identity.reuse_disabled_reasons.clone();
        if reasons.is_empty() {
            reasons.push("required validation identity is unknown".to_string());
        }
        return ValidationReuseSafety::disabled(
            ValidationReuseDisabledReason::RequiredIdentityUnknown,
            reasons,
        );
    }

    let mut reasons = Vec::new();
    if semantics.network || semantics.remote_read || semantics.remote_search {
        reasons.push(
            "validation command depends on network or remote state that Code Dweller cannot fingerprint"
                .to_string(),
        );
    }
    if semantics.external_irreversible {
        reasons.push(
            "validation command can make an external irreversible change that Code Dweller cannot fingerprint"
                .to_string(),
        );
    }
    if semantics.host_persistence || semantics.os_destructive {
        reasons.push(
            "validation command can change host state outside the fingerprinted repository and environment"
                .to_string(),
        );
    }
    if semantics.residual_effects {
        reasons.push(
            "validation command has unresolved residual effects, so relevant mutable external state is not fingerprintable"
                .to_string(),
        );
    }
    if semantics.arbitrary_code_evaluation {
        reasons.push(
            "validation command performs arbitrary code evaluation whose external dependencies are not bounded"
                .to_string(),
        );
    }
    if semantics.completeness == crate::flint::Completeness::Opaque
        && !semantics.residual_effects
        && !semantics.arbitrary_code_evaluation
    {
        reasons.push(
            "validation command semantics are opaque, so relevant external state cannot be fingerprinted"
                .to_string(),
        );
    }

    if reasons.is_empty() {
        ValidationReuseSafety::reusable()
    } else {
        ValidationReuseSafety::disabled(
            ValidationReuseDisabledReason::UnfingerprintableExternalState,
            reasons,
        )
    }
}

fn validation_reuse_safety_for_command(
    worker_identity: &ValidationWorkerIdentity,
    command: &ValidationCommand,
    cwd: &Path,
) -> ValidationReuseSafety {
    let semantics = crate::flint::analyze_argv_semantics(&command.argv, cwd);
    validation_reuse_safety(worker_identity, &semantics)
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
    // Defaulted to a legacy/unknown identity: evidence written before
    // identity binding existed loads conservatively (reuse_safe = false)
    // instead of failing to deserialize — and instead of masquerading as a
    // trusted non-worker identity.
    #[serde(default)]
    worker_identity: ValidationWorkerIdentity,
    #[serde(default)]
    reuse_safety: ValidationReuseSafety,
    stdout_truncated: bool,
    stderr_truncated: bool,
    termination: ProcessTerminationEvidence,
    /// Wall-clock bounds of the command execution itself, recorded once when
    /// the process ran. A cache hit keeps the original values: reuse must not
    /// fabricate a new execution time for an attempt that did not run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    finished_at: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_cause: Option<ValidationFailureCause>,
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
    // Same legacy default as RawValidationCommandEvidence: missing identity
    // loads as unknown/unreuseable, never as a trusted identity.
    #[serde(default)]
    worker_identity: ValidationWorkerIdentity,
    #[serde(default)]
    reuse_safety: ValidationReuseSafety,
    #[serde(default)]
    pub stdout_truncated: bool,
    #[serde(default)]
    pub stderr_truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub termination: Option<ProcessTerminationEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProcessTerminationEvidence {
    pub requested: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    validation_identity_fingerprint: Option<String>,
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
    /// Per-mandatory-command scoped tree fingerprint, recorded only for
    /// commands that actually ran and passed. A command stays current while
    /// the files it depends on are unchanged, so an edit only re-arms the
    /// commands whose `runWhen` globs cover it. Defaulted so state files
    /// written before scoped staleness existed still load.
    #[serde(default)]
    validated_scope_fingerprints: BTreeMap<String, String>,
    status: String,
    reason: String,
    manifest_fingerprint: String,
    effective_policy_fingerprint: String,
    environment_fingerprint: String,
    #[serde(default)]
    environment_binding_fingerprint: String,
    /// Exact worker/target/result/environment/backend identity under which the
    /// reusable scoped pass was established. Older state intentionally loads
    /// as `None`, which must force a fresh pass rather than inherit P9.2 truth.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    validation_identity_fingerprint: Option<String>,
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
    match serde_json::from_slice::<DurableValidationState>(&bytes) {
        Ok(state) => Ok(Some(state)),
        Err(error) => {
            // Validation state is cache/evidence, never authoritative source
            // data. An unreadable or schema-incompatible record is quarantined
            // for inspection and replaced by a tombstone state marked
            // `stale`. Persisting a parse error here used to brick every
            // mutation against the workspace — the identical
            // `validation_state_invalid` (retryable, yet unrepaired by any
            // retry) rode on every write. The tombstone keeps the P9.3
            // invariant intact (the retired evidence never silently
            // disappears or reads as current) while the next validation run
            // rebuilds fresh state.
            let quarantined = quarantine_validation_state(&path);
            eprintln!(
                "[validation] durable validation state was unreadable and has been {}: {} (rawError: {error})",
                if quarantined { "quarantined" } else { "left in place (quarantine rename failed)" },
                path.display()
            );
            let tombstone = DurableValidationState {
                version: 1,
                workspace: project_root_id(root),
                workspace_root: root.to_string_lossy().to_string(),
                lineage_id: format!("lineage:{}", Uuid::new_v4()),
                lineage_origin_fingerprint: String::new(),
                mutation_count: 0,
                repository_fingerprint: String::new(),
                validated_repository_fingerprint: None,
                validated_scope_fingerprints: BTreeMap::new(),
                status: "stale".to_string(),
                reason: format!(
                    "durable validation evidence was unreadable and has been quarantined; fresh validation required (rawError: {error})"
                ),
                manifest_fingerprint: String::new(),
                effective_policy_fingerprint: String::new(),
                environment_fingerprint: String::new(),
                environment_binding_fingerprint: String::new(),
                validation_identity_fingerprint: None,
                commands: Vec::new(),
                baselines: BTreeMap::new(),
                updated_at: Utc::now().to_rfc3339(),
            };
            if persist_validation_state(paths, root, &tombstone).is_ok() {
                return Ok(Some(tombstone));
            }
            // The tombstone could not be written either (e.g. the same disk
            // fault that corrupted the record); absence reads as stale.
            Ok(None)
        }
    }
}

/// Move an unreadable validation-state record aside (same directory, marked
/// name) so it stays inspectable but can no longer break the gate. Best
/// effort: failing to rename leaves the file in place, and every subsequent
/// read repeats the quarantine attempt.
fn quarantine_validation_state(path: &Path) -> bool {
    let stamp = Utc::now().format("%Y%m%d-%H%M%S%3f");
    let marked = path.with_extension(format!("json.invalid-{stamp}"));
    fs::rename(path, marked).is_ok()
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

// ---- P9.3: bounded run-facing validation evidence projection ----

/// User-facing validation evidence state (P9.3). Derived only from the durable
/// validation state plus the run's current backend-owned identity — never from
/// frontend inference, and absence of evidence never reads as success.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ValidationEvidenceStateProjection {
    NotRun,
    Passed,
    Failed,
    Blocked,
    Unsettled,
    /// Evidence exists but cannot be bound to the run's identity (legacy state
    /// predating identity binding). Never rendered as a current claim.
    Unavailable,
    /// Prior evidence no longer applies: the bound identity drifted or the
    /// durable state was explicitly marked stale.
    Stale,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ValidationEvidenceCommandSummary {
    pub id: String,
    pub label: String,
    pub outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure_cause: Option<String>,
    pub exit_code: Option<i32>,
    pub cache_hit: bool,
    /// Original attempt identity for a cache hit — reused evidence must stay
    /// visibly reused, never look like a fresh run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reused_from_attempt: Option<String>,
    /// Wall-clock bounds of the ORIGINAL execution (preserved across reuse).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_started_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_finished_at: Option<String>,
    pub duration_ms: u64,
    /// Pre/post repository tree fingerprints of the observed state.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repository_fingerprint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub post_repository_fingerprint: Option<String>,
    /// Environment preparation revision, when the backend could derive one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preparation_revision: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub explanation: Option<String>,
}

/// Bounded, candidate/result-bound validation evidence for one run (P9.3).
/// Provenance mirrors the P9.2 identity material: result revision, candidate,
/// environment, and backend profile — plus whether that identity still matches
/// the run's current durable state.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ValidationEvidenceFacetProjection {
    pub state: ValidationEvidenceStateProjection,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Whether the recorded evidence is still bound to the run's CURRENT
    /// worker/target/result/environment/backend identity. Absent when there is
    /// no evidence to be current or stale.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_result_revision: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidate_baseline: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidate_head: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment_policy: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment_generation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backend_profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub validated_repository_fingerprint: Option<String>,
    /// Newest-last bounded command evidence (no stdout/stderr payloads).
    pub commands: Vec<ValidationEvidenceCommandSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

/// Build the run-facing validation evidence projection. `candidate_roots` are
/// the workspace roots the run's validation could be keyed under (routed root
/// first, then the bound session root); the first root with durable state wins.
/// With no candidate roots there is no known workspace and no claim is made.
pub(crate) fn run_validation_evidence_projection(
    paths: &crate::paths::CodeDwellerPaths,
    candidate_roots: &[std::path::PathBuf],
    session_key: &str,
) -> Result<Option<ValidationEvidenceFacetProjection>, ToolLoopError> {
    let mut durable: Option<(DurableValidationState, PathBuf)> = None;
    for root in candidate_roots {
        if let Some(state) = read_validation_state(paths, root)? {
            durable = Some((state, root.clone()));
            break;
        }
    }
    let Some((state, evidence_root)) = durable else {
        if candidate_roots.is_empty() {
            return Ok(None);
        }
        return Ok(Some(ValidationEvidenceFacetProjection {
            state: ValidationEvidenceStateProjection::NotRun,
            reason: Some("no durable validation state exists for this workspace".to_string()),
            current: None,
            worker_result_revision: None,
            candidate_baseline: None,
            candidate_head: None,
            environment_policy: None,
            environment_generation: None,
            backend_profile: None,
            validated_repository_fingerprint: None,
            commands: Vec::new(),
            updated_at: None,
        }));
    };

    let stored_fingerprint = state.validation_identity_fingerprint.clone();
    let current_fingerprint = resolve_validation_identity_for_root(paths, session_key, &evidence_root).reuse_fingerprint();
    let current = match (&stored_fingerprint, &current_fingerprint) {
        (Some(stored), Some(current)) => Some(stored == current),
        // Evidence exists but cannot be tied to the current identity: it must
        // never project as a current claim (P9.2).
        (Some(_), None) | (None, Some(_)) if !state.commands.is_empty() => Some(false),
        (None, None) if !state.commands.is_empty() => Some(false),
        _ => None,
    };
    let evidence_current = matches!(current, Some(true));

    // Provenance from the most recent recorded command that carries identity
    // material. This is transport of P9.2 truth, not a new identity.
    let mut worker_result_revision = None;
    let mut candidate_baseline = None;
    let mut candidate_head = None;
    let mut environment_policy = None;
    let mut environment_generation = None;
    let mut backend_profile = None;
    for command in state.commands.iter().rev() {
        let identity = &command.worker_identity;
        worker_result_revision = worker_result_revision.or(identity.worker_result_revision);
        candidate_baseline = candidate_baseline.or(identity.candidate_baseline.clone());
        candidate_head = candidate_head.or(identity.candidate_head.clone());
        environment_policy = environment_policy.or(identity.environment_policy.clone());
        environment_generation = environment_generation.or(identity.environment_generation.clone());
        backend_profile = backend_profile.or_else(|| {
            identity
                .backend_profile
                .as_ref()
                .and_then(|profile| profile.get("kind"))
                .and_then(Value::as_str)
                .map(ToString::to_string)
        });
        if worker_result_revision.is_some()
            && candidate_head.is_some()
            && environment_generation.is_some()
            && backend_profile.is_some()
        {
            break;
        }
    }

    let commands = state
        .commands
        .iter()
        .rev()
        .take(6)
        .rev()
        .map(|command| ValidationEvidenceCommandSummary {
            id: command.id.clone(),
            label: command.label.clone(),
            outcome: serialized_enum_name(&command.outcome).unwrap_or_else(|| "unknown".to_string()),
            failure_cause: command
                .failure_cause
                .as_ref()
                .and_then(serialized_enum_name),
            exit_code: command.exit_code,
            cache_hit: command.cache.hit,
            reused_from_attempt: command.cache.source_attempt_id.clone(),
            original_started_at: command.started_at.clone(),
            original_finished_at: command.finished_at.clone(),
            duration_ms: command.duration_ms,
            repository_fingerprint: Some(command.repository_fingerprint.clone()),
            post_repository_fingerprint: Some(command.post_repository_fingerprint.clone()),
            preparation_revision: command.worker_identity.preparation_revision,
            explanation: command
                .explanation
                .as_ref()
                .map(|text| text.chars().take(240).collect()),
        })
        .collect();

    let projection_state = match state.status.as_str() {
        "passed" if evidence_current => ValidationEvidenceStateProjection::Passed,
        "failed" if evidence_current => ValidationEvidenceStateProjection::Failed,
        "unsettled" => ValidationEvidenceStateProjection::Unsettled,
        "blocked" => ValidationEvidenceStateProjection::Blocked,
        "stale" => ValidationEvidenceStateProjection::Stale,
        // Identity-unbound or drifted evidence can never be presented as a
        // current pass/fail claim for this run.
        "passed" | "failed" if stored_fingerprint.is_none() => {
            ValidationEvidenceStateProjection::Unavailable
        }
        _ => ValidationEvidenceStateProjection::Stale,
    };

    Ok(Some(ValidationEvidenceFacetProjection {
        state: projection_state,
        reason: Some(state.reason.chars().take(240).collect()),
        current,
        worker_result_revision,
        candidate_baseline,
        candidate_head,
        environment_policy,
        environment_generation,
        backend_profile,
        validated_repository_fingerprint: state.validated_repository_fingerprint.clone(),
        commands,
        updated_at: Some(state.updated_at),
    }))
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

fn validation_scope_reuse_allowed(
    prior_manifest_fingerprint: &str,
    manifest_fingerprint: &str,
    prior_policy_fingerprint: &str,
    policy_fingerprint: &str,
    prior_environment_binding: &str,
    current_environment_binding: &str,
    prior_validation_identity_fingerprint: Option<&str>,
    current_validation_identity_fingerprint: Option<&str>,
    reuse_safety: &ValidationReuseSafety,
) -> bool {
    reuse_safety.is_reusable()
        && prior_manifest_fingerprint == manifest_fingerprint
        && prior_policy_fingerprint == policy_fingerprint
        && prior_environment_binding == current_environment_binding
        && matches!(
            (
                prior_validation_identity_fingerprint,
                current_validation_identity_fingerprint,
            ),
            (Some(prior), Some(current)) if prior == current
        )
}



/// The file globs a command's evidence depends on, or `None` when it depends
/// on the whole tree. An `always` trigger names no files, so it can only mean
/// the whole tree; a command with no glob-bearing trigger at all is treated the
/// same way rather than being handed a scope that can never go stale.
fn command_scope_globs(command: &ValidationCommand) -> Option<Vec<String>> {
    let mut globs = Vec::new();
    for trigger in &command.run_when {
        match trigger {
            ValidationTrigger::Always => return None,
            ValidationTrigger::Manual => {}
            ValidationTrigger::FilesMatch { globs: patterns } => {
                globs.extend(patterns.iter().cloned())
            }
        }
    }
    (!globs.is_empty()).then_some(globs)
}

fn command_scope_fingerprint(
    root: &Path,
    command: &ValidationCommand,
) -> Result<String, ToolLoopError> {
    scoped_tree_hash(root, command_scope_globs(command).as_deref())
}



/// Conservative fallback after a mutation committed but post-mutation
/// validation bookkeeping failed: durably mark validation stale/unknown so no
/// later pass can silently claim the pre-mutation evidence is still current.
/// Best effort — when even this fails (e.g. the same disk fault that broke
/// the bookkeeping), the failure is logged for diagnosis.
pub(crate) fn mark_validation_stale_after_bookkeeping_failure(
    paths: &crate::paths::CodeDwellerPaths,
    root: &Path,
    mutation: &str,
    error: &ToolLoopError,
) {
    eprintln!(
        "[validation] mutation '{mutation}' committed but validation bookkeeping failed ({}); marking durable validation stale/unknown",
        error
    );
    invalidate_workspace_cache(&project_root_id(root));
    // With the corrupt-cache quarantine, an unreadable state reads as
    // `None` here, and absence already IS stale — fresh validation rebuilds.
    if let Ok(Some(mut state)) = read_validation_state(paths, root) {
        state.validated_repository_fingerprint = None;
        state.validated_scope_fingerprints.clear();
        state.status = "stale".to_string();
        state.reason = format!(
            "post-mutation validation bookkeeping failed during {mutation}; prior evidence cannot be trusted"
        );
        state.updated_at = Utc::now().to_rfc3339();
        let _ = persist_validation_state(paths, root, &state);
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
        validated_scope_fingerprints: BTreeMap::new(),
        status: "stale".to_string(),
        reason: String::new(),
        manifest_fingerprint: manifest_fingerprint.clone(),
        effective_policy_fingerprint: policy_fingerprint.clone(),
        environment_fingerprint: String::new(),
        environment_binding_fingerprint: String::new(),
        validation_identity_fingerprint: None,
        commands: Vec::new(),
        baselines: BTreeMap::new(),
        updated_at: Utc::now().to_rfc3339(),
    });
    // Drop only the commands this mutation actually reached. Recomputing each
    // scope against the stored fingerprint decides that without needing a
    // changed-file list, and keeps a Rust-only edit from re-arming the
    // frontend build (and vice versa).
    let mut invalidated = Vec::new();
    if let Ok(manifest) = load_validation_manifest(root) {
        for command in manifest.commands.iter().filter(|command| command.mandatory) {
            let Some(recorded) = state.validated_scope_fingerprints.get(&command.id) else {
                continue;
            };
            if command_scope_fingerprint(root, command)?.as_str() != recorded.as_str() {
                state.validated_scope_fingerprints.remove(&command.id);
                invalidated.push(command.id.clone());
            }
        }
    } else {
        // No readable manifest means no scopes can be judged; fall back to
        // invalidating everything rather than holding stale evidence current.
        invalidated.extend(state.validated_scope_fingerprints.keys().cloned());
        state.validated_scope_fingerprints.clear();
    }
    state.mutation_count = state.mutation_count.saturating_add(1);
    state.repository_fingerprint = repository_fingerprint;
    if invalidated.is_empty() {
        state.reason =
            format!("repository mutation left every mandatory validation scope intact: {mutation}");
    } else {
        state.validated_repository_fingerprint = None;
        state.status = "stale".to_string();
        state.reason = format!(
            "repository mutation invalidated prior validation for {}: {mutation}",
            invalidated.join(", ")
        );
    }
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
            .detail("executable", executable)
            .detail(
                "failureCause",
                json!(ValidationFailureCause::CommandPreflightRejected),
            ));
    }
    // No executable allowlist. One lived here - 27 hardcoded names - and it
    // made a Rails, PHP, Elixir, Zig, or Bazel project unable to declare any
    // validation command at all, blocked `python -m pytest` as a "mutation",
    // and rejected every npm-installed tool on Windows because those are .cmd
    // shims and only .exe was trimmed. It also stopped nothing: `bun run` and
    // `cargo test` were both on it, and those execute package.json scripts and
    // build.rs, which can do anything a denied binary could.
    //
    // The real defenses are the permission prompt, which shows the operator the
    // exact command before it runs, and the shell-wrapper rule above, which is
    // what keeps that prompt honest - a command cannot hide its work inside a
    // quoted string. A list of program names cannot know a project better than
    // the person who wrote its manifest.
    let subcommand = command.argv.get(1).map(|value| value.as_str()).unwrap_or("");
    let mutation_subcommand = match executable_name {
        "bun" | "npm" | "pnpm" | "yarn" => matches!(
            subcommand,
            "add" | "install" | "remove" | "uninstall" | "publish" | "link" | "unlink"
        ),
        "cargo" => matches!(subcommand, "install" | "publish" | "yank" | "login" | "owner"),
        // `-m` runs a module (`python -m pytest`), `-c` runs a literal
        // program. Neither mutates anything by itself, and `-m` is how
        // Python test suites are normally invoked.
        "python" | "python3" => false,
        "node" | "deno" => matches!(subcommand, "-e" | "--eval"),
        _ => false,
    };
    if mutation_subcommand {
        return Err(ToolLoopError::new("validation_command_not_read_only", None, false)
            .detail("commandId", command.id.clone())
            .detail("argv", json!(command.argv))
            .detail(
                "failureCause",
                json!(ValidationFailureCause::CommandPreflightRejected),
            ));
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
                .detail("formattingPolicy", json!(policy))
                .detail(
                    "failureCause",
                    json!(ValidationFailureCause::CommandPreflightRejected),
                ));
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
    additional_roots: &[String],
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
            .map(|value| resolve_inside_root_with_additional(root, value, additional_roots))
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
    resolve_strict_executable(executable, root)
        .ok()
        .map(|path| fs::canonicalize(&path).unwrap_or(path))
}

fn environment_binding_fingerprint(root: &Path, commands: &[&ValidationCommand]) -> String {
    let mut inputs = vec![
        format!("os:{}", std::env::consts::OS),
        format!("arch:{}", std::env::consts::ARCH),
        format!("path:{}", crate::mcp::effective_path()),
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

#[cfg(test)]
fn read_bounded_stream(
    mut reader: impl Read,
) -> std::io::Result<BoundedCapture> {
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

#[derive(Debug)]
struct ProcessRunResult {
    success: bool,
    exit_code: Option<i32>,
    stdout: BoundedCapture,
    stderr: BoundedCapture,
    termination: ProcessTerminationEvidence,
}

#[cfg(test)]
#[derive(Debug)]
enum ValidationWaitOutcome {
    Exited(std::process::ExitStatus),
}

/// Historical real-user execution lane. After F3-005 closed the pre-lease
/// compatibility bypass, no production route reaches this: an owner without an
/// authoritative execution assignment is typed-refused before spawn. It is kept
/// for tests that assert the legacy lane's bounded-capture/timeout semantics.
#[cfg(test)]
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
    ProcessTreeGuard::configure_std_command(
        &mut command,
        crate::windows_spawn::no_window_creation_flags() | 0x00000200,
    );
    let mut child = command.spawn().map_err(|error| {
        let cause = if error.kind() == io::ErrorKind::PermissionDenied {
            ValidationFailureCause::PermissionDenied
        } else {
            ValidationFailureCause::ProcessLaunchFailure
        };
        ToolLoopError::new("validation_spawn_failed", Some(cwd), true)
            .detail("executable", executable)
            .detail("argv", json!(argv))
            .detail("failureCause", json!(cause))
            .detail("rawError", error.to_string())
    })?;
    let process_id = child.id();
    let mut tree_guard = ProcessTreeGuard::assign_std(&child).map_err(|error| {
        let _ = ProcessTreeGuard::terminate_unowned(process_id);
        let _ = child.kill();
        let _ = child.wait();
        ToolLoopError::new("validation_process_tree_unavailable", Some(cwd), true)
            .detail("processId", process_id)
            .detail(
                "failureCause",
                json!(ValidationFailureCause::ExecutionBackendUnavailable),
            )
            .detail("rawError", error.to_string())
    })?;
    let stdout = match child.stdout.take() {
        Some(stdout) => stdout,
        None => {
            let _ = tree_guard.terminate();
            let _ = child.kill();
            let _ = child.wait();
            return Err(ToolLoopError::new("validation_capture_failed", Some(cwd), true)
                .detail("stream", "stdout")
                .detail("failureCause", json!(ValidationFailureCause::Unknown)));
        }
    };
    let stderr = match child.stderr.take() {
        Some(stderr) => stderr,
        None => {
            let _ = tree_guard.terminate();
            let _ = child.kill();
            let _ = child.wait();
            return Err(ToolLoopError::new("validation_capture_failed", Some(cwd), true)
                .detail("stream", "stderr")
                .detail("failureCause", json!(ValidationFailureCause::Unknown)));
        }
    };
    let stdout_reader = std::thread::spawn(move || read_bounded_stream(stdout));
    let stderr_reader = std::thread::spawn(move || read_bounded_stream(stderr));
    let child = std::sync::Arc::new(Mutex::new(child));
    let wait_child = child.clone();
    let mut wait_task = tokio::task::spawn_blocking(move || -> std::io::Result<ValidationWaitOutcome> {
        loop {
            let status = wait_child
                .lock()
                .map_err(|_| std::io::Error::other("validation child lock poisoned"))?
                .try_wait()?;
            if let Some(status) = status {
                return Ok(ValidationWaitOutcome::Exited(status));
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    });
    let mut termination = ProcessTerminationEvidence {
        requested: false,
        reason: None,
        process_id: Some(process_id),
        tree_termination_attempted: false,
        tree_termination_succeeded: false,
        child_reaped: false,
        exit_code: None,
        raw_error: None,
    };
    let status = match tokio::time::timeout(timeout, &mut wait_task).await {
        Ok(joined) => match joined
            .map_err(|error| ToolLoopError::new("validation_wait_failed", Some(cwd), true)
                .detail("rawError", error.to_string()))?
            .map_err(|error| ToolLoopError::new("validation_wait_failed", Some(cwd), true)
                .detail("rawError", error.to_string()))?
        {
            ValidationWaitOutcome::Exited(status) => status,
        },
        Err(_) => {
            termination.requested = true;
            termination.reason = Some("timeout".to_string());
            termination.tree_termination_attempted = true;
            match tree_guard.terminate_with_code(124) {
                Ok(()) => termination.tree_termination_succeeded = true,
                Err(error) => {
                    termination.raw_error = Some(error.to_string());
                    let _ = ProcessTreeGuard::terminate_unowned(process_id);
                    let _ = child
                        .lock()
                        .map_err(|_| {
                            ToolLoopError::new("validation_termination_failed", Some(cwd), true)
                        })?
                        .kill();
                }
            }
            let joined = tokio::time::timeout(Duration::from_secs(10), &mut wait_task)
                .await
                .map_err(|_| {
                    ToolLoopError::new("validation_termination_failed", Some(cwd), true)
                        .detail("processId", process_id)
                        .detail("termination", json!(termination))
                })?;
            match joined
                .map_err(|error| ToolLoopError::new("validation_wait_failed", Some(cwd), true)
                    .detail("rawError", error.to_string()))?
                .map_err(|error| ToolLoopError::new("validation_wait_failed", Some(cwd), true)
                    .detail("rawError", error.to_string()))?
            {
                ValidationWaitOutcome::Exited(status) => status,
            }
        }
    };
    termination.child_reaped = true;
    termination.exit_code = status.code();
    let mut normal_tree_cleanup_error = None;
    if !termination.requested {
        match tree_guard.terminate() {
            Ok(()) => {},
            Err(error) => {
                normal_tree_cleanup_error = Some(error.to_string());
                let _ = ProcessTreeGuard::terminate_unowned(process_id);
            }
        }
    }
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
    if let Some(error) = normal_tree_cleanup_error {
        return Err(ToolLoopError::new("validation_process_tree_unavailable", Some(cwd), true)
            .detail("processId", process_id)
            .detail("rawError", error));
    }
    Ok(ProcessRunResult {
        success: status.success() && !termination.requested,
        exit_code: status.code(),
        stdout,
        stderr,
        termination,
    })
}

/// Bound one already-captured stream to the same head/tail shape the ordinary
/// validation launcher produces, so worker evidence cannot grow unboundedly.
fn bounded_capture_from_str(text: &str) -> BoundedCapture {
    const HEAD_BYTES: usize = MAX_VALIDATION_OUTPUT_BYTES / 2;
    const TAIL_BYTES: usize = MAX_VALIDATION_OUTPUT_BYTES - HEAD_BYTES;
    let bytes = text.as_bytes();
    if bytes.len() <= MAX_VALIDATION_OUTPUT_BYTES {
        return BoundedCapture {
            text: text.to_string(),
            truncated: false,
        };
    }
    let total = bytes.len();
    let omitted = total - HEAD_BYTES - TAIL_BYTES;
    let mut combined = bytes[..HEAD_BYTES].to_vec();
    combined.extend_from_slice(format!("\n... {omitted} bytes omitted ...\n").as_bytes());
    combined.extend_from_slice(&bytes[total - TAIL_BYTES..]);
    BoundedCapture {
        text: String::from_utf8_lossy(&combined).to_string(),
        truncated: true,
    }
}

/// The strict launcher requires an absolute executable path. Resolve a bare
/// command name against the same effective PATH the Flint host uses, and a
/// relative path against the validation cwd.
fn resolve_strict_executable(executable: &str, cwd: &Path) -> Result<PathBuf, ToolLoopError> {
    let candidate = Path::new(executable);
    let resolved = if candidate.is_absolute() {
        candidate.is_file().then(|| candidate.to_path_buf())
    } else if executable.contains('/') || executable.contains('\\') {
        let joined = cwd.join(candidate);
        joined.is_file().then_some(joined)
    } else {
        crate::mcp::find_binary_matching(
            executable,
            &crate::mcp::effective_path(),
            |path| {
                std::fs::metadata(path)
                    .map(|metadata| metadata.is_file())
                    .unwrap_or(false)
            },
        )
    };
    resolved.ok_or_else(|| {
        ToolLoopError::new("validation_executable_not_found", Some(cwd), true)
            .detail("executable", executable.to_string())
            .detail("failureCause", json!(ValidationFailureCause::ProcessLaunchFailure))
    })
}

fn strict_spawn_failure_cause(
    error: &crate::agent_subprocess::AgentSubprocessError,
) -> ValidationFailureCause {
    match error {
        crate::agent_subprocess::AgentSubprocessError::OsSpawn { code: 5, .. } => {
            ValidationFailureCause::PermissionDenied
        }
        crate::agent_subprocess::AgentSubprocessError::OsSpawn { .. } => {
            ValidationFailureCause::ProcessLaunchFailure
        }
        crate::agent_subprocess::AgentSubprocessError::Runtime(_) => {
            ValidationFailureCause::Unknown
        }
    }
}

/// The containment posture the permission system authorized for one owner's
/// in-flight validation.
///
/// The dispatcher resolves containment *before* permission resolution and
/// authorizes a concrete posture; the launch seam must execute exactly that
/// posture instead of re-deciding containment after approval — re-deciding
/// would silently downgrade (or silently contain) the execution the user
/// actually authorized. The entry is keyed by the authoritative execution
/// owner, the same identity that scopes the permit, assignment and capability
/// lease. Callers that never authorized a posture — direct callers and tests —
/// have no entry here and resolve from the durable Containment setting.
static AUTHORIZED_VALIDATION_CONTAINMENT: LazyLock<Mutex<HashMap<String, ContainmentSlot>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Debug, Clone, Copy)]
struct ContainmentSlot {
    mode: crate::execution_containment::ContainmentMode,
    depth: usize,
}

/// Scoped publication of the authorized containment posture for one owner.
/// Nesting is depth-counted so concurrent/recursive validation for the same
/// owner cannot clear an outer authorization early.
pub(crate) struct AuthorizedContainmentGuard {
    owner: String,
}

impl AuthorizedContainmentGuard {
    pub(crate) fn install(
        owner: &str,
        mode: crate::execution_containment::ContainmentMode,
    ) -> Self {
        let mut slots = AUTHORIZED_VALIDATION_CONTAINMENT.lock().unwrap();
        let slot = slots.entry(owner.to_string()).or_insert(ContainmentSlot {
            mode,
            depth: 0,
        });
        slot.mode = mode;
        slot.depth = slot.depth.saturating_add(1);
        Self {
            owner: owner.to_string(),
        }
    }
}

impl Drop for AuthorizedContainmentGuard {
    fn drop(&mut self) {
        let mut slots = AUTHORIZED_VALIDATION_CONTAINMENT.lock().unwrap();
        if let Some(slot) = slots.get_mut(&self.owner) {
            slot.depth = slot.depth.saturating_sub(1);
            if slot.depth == 0 {
                slots.remove(&self.owner);
            }
        }
    }
}

/// Run `work` with `mode` published as the containment posture the permission
/// system authorized for `owner`. `None` publishes nothing, which is what a
/// caller that has not resolved containment wants.
pub(crate) async fn with_authorized_containment<T>(
    owner: &str,
    mode: Option<crate::execution_containment::ContainmentMode>,
    work: impl std::future::Future<Output = T>,
) -> T {
    let guard = mode.map(|mode| AuthorizedContainmentGuard::install(owner, mode));
    let output = work.await;
    drop(guard);
    output
}

fn authorized_validation_containment(
    owner: &str,
) -> Option<crate::execution_containment::ContainmentMode> {
    AUTHORIZED_VALIDATION_CONTAINMENT
        .lock()
        .unwrap()
        .get(owner)
        .map(|slot| slot.mode)
}

fn resolve_validation_containment_mode(
    paths: &crate::paths::CodeDwellerPaths,
    session_key: &str,
    cwd: &Path,
) -> Result<crate::execution_containment::ContainmentMode, ToolLoopError> {
    if let Some(mode) = authorized_validation_containment(session_key) {
        return Ok(mode);
    }
    let resolution = crate::execution_containment::resolve_containment(paths, Some(session_key));
    if let Some(detail) = resolution.unavailable_detail() {
        return Err(ToolLoopError::new(
            "validation_execution_backend_unavailable",
            Some(cwd),
            true,
        )
        .detail(
            "rawError",
            crate::execution_containment::LateContainmentFailure::new(detail).to_error(),
        )
        .detail(
            "failureCause",
            json!(ValidationFailureCause::ExecutionBackendUnavailable),
        ));
    }
    Ok(resolution.mode)
}

/// One validation launch through the authoritative worker execution boundary
/// Validation external processes use the same assignment-based execution
/// chain as Flint: Main, shared children, and private children all issue and
/// revalidate a permit for their authoritative workspace assignment before a
/// strict suspended launch. Only explicit historical unassigned compatibility
/// sessions can reach the ordinary launcher.
async fn run_validation_process(
    paths: &crate::paths::CodeDwellerPaths,
    session_key: &str,
    attempt_id: Option<&str>,
    executable: &str,
    process_args: &[String],
    cwd: &Path,
    timeout: Duration,
) -> Result<ProcessRunResult, ToolLoopError> {
    let mut command_material = BTreeMap::new();
    command_material.insert("argv".to_string(), json!([executable, process_args]));
    command_material.insert("cwd".to_string(), json!(cwd.to_string_lossy()));
    let command_fingerprint = normalized_args_hash(&command_material);
    let mut permission_identity = BTreeMap::new();
    permission_identity.insert("sourceSessionId".to_string(), json!(session_key));
    permission_identity.insert(
        "attemptId".to_string(),
        attempt_id.map(|value| json!(value)).unwrap_or(Value::Null),
    );
    permission_identity.insert(
        "commandFingerprint".to_string(),
        json!(command_fingerprint),
    );
    let permission_fingerprint = normalized_args_hash(&permission_identity);

    // Capacity waiting is a blocking host concern. Keep it off the async
    // runtime thread, and give validation the durable run-lifecycle cancel
    // signal that ordinary Flint execution gets through its output sink.
    let assignment_owned = match crate::workspace_assignment::resolve_execution_assignment(paths, session_key) {
        Ok(_) => true,
        Err(crate::workspace_assignment::WorkspaceAssignmentError::UnassignedOwner { .. }) => false,
        Err(error) => {
            return Err(ToolLoopError::new("validation_execution_assignment_failed", Some(cwd), true)
                .detail("rawError", format!("{error:?}"))
                .detail("failureCause", json!(ValidationFailureCause::ExecutionBackendUnavailable)))
        }
    };
    let resource_monitor = if assignment_owned {
        let resource_mode = if crate::flint_host::proven_read_only_resource_inspection(
            Path::new(executable), process_args, cwd,
        ) {
            crate::worker_execution::ResourceAdmissionMode::ReadOnlyInspection
        } else {
            crate::worker_execution::ResourceAdmissionMode::PotentialGrowth
        };
        let lifecycle_cancel = crate::worker_execution::worker_lifecycle_cancel_check(
            paths.clone(),
            session_key.to_string(),
        );
        Some(
            crate::worker_execution::WorkerResourceMonitor::new(
                paths.clone(),
                session_key.to_string(),
                Some(lifecycle_cancel),
                resource_mode,
            )
            .map_err(|error| {
                ToolLoopError::new("validation_worker_resource_admission_failed", Some(cwd), true)
                    .detail("rawError", error)
                    .detail("failureCause", json!(ValidationFailureCause::ResourceInterrupted))
            })?,
        )
    } else {
        None
    };
    let capacity_cancel = resource_monitor.as_ref().map(|monitor| monitor.cancel_check());
    // Resolve the authorized posture BEFORE launch preparation. Host execution
    // must never create/reconcile workspace capability SIDs just to discover
    // later that Containment was off.
    let containment_mode = resolve_validation_containment_mode(paths, session_key, cwd)?;
    let paths_for_admission = paths.clone();
    let session_for_admission = session_key.to_string();
    let permission_for_admission = permission_fingerprint.clone();
    let command_for_admission = command_fingerprint.clone();
    let launch = tokio::task::spawn_blocking(move || {
        crate::worker_execution::prepare_worker_execution_launch_with_cancel_and_containment(
            &paths_for_admission,
            &session_for_admission,
            crate::worker_execution::WorkerExecutionRoute::Validation,
            &permission_for_admission,
            &command_for_admission,
            containment_mode,
            capacity_cancel,
            // Validation runs (including Bun tests) are also subject to the
            // post-queue source-only re-admission check.
            true,
        )
    })
    .await
    .map_err(|error| {
        ToolLoopError::new("validation_worker_permit_join_failed", Some(cwd), true)
            .detail("rawError", error.to_string())
            .detail("failureCause", json!(ValidationFailureCause::Unknown))
    })?
    .map_err(|error| {
        let cause = if resource_monitor
            .as_ref()
            .and_then(|monitor| monitor.resource_interruption_reason())
            .is_some()
        {
            ValidationFailureCause::ResourceInterrupted
        } else {
            worker_launch_block_cause(&error)
        };
        ToolLoopError::new("validation_worker_permit_failed", Some(cwd), true)
            .detail("rawError", error)
            .detail("failureCause", json!(cause))
    })?;
    // F3-005: launch preparation must produce a strict launch. `None` means no
    // authoritative execution assignment was available for this owner; it is a
    // typed refusal and must never fall back to `run_process_bounded`, which
    // spawns through `std::process::Command` as the real user outside the F3
    // dedicated-user backend.
    let mut launch = launch.ok_or_else(|| {
        ToolLoopError::new("validation_worker_permit_failed", Some(cwd), true)
            .detail(
                "rawError",
                "execution_assignment_unavailable: no strict worker execution launch; \
                 legacy real-user execution is not permitted",
            )
            .detail("failureCause", json!(ValidationFailureCause::ExecutionBackendUnavailable))
    })?;

    let owner_id = launch.owner_id.clone();
    let program = match resolve_strict_executable(executable, cwd) {
        Ok(program) => program,
        Err(error) => {
            // The permit chain already left the owner inside the spawn
            // boundary. An unresolvable executable is a launch failure before
            // any process existed and must reach the same terminal state the
            // flint path records — never a leaked `Launching` owner, and no
            // fabricated process evidence.
            crate::worker_execution::finalize_worker_execution_after_spawn(
                paths,
                &owner_id,
                &format!(
                    "worker validation executable could not be resolved; launch failed before process creation: {error:?}"
                ),
            )
            .map_err(|finalization_error| {
                ToolLoopError::new("validation_worker_finalization_failed", Some(cwd), true)
                    .detail("rawError", finalization_error)
            })?;
            return Err(error);
        }
    };
    if let Err(error) =
        crate::flint_host::validate_rustup_read_only_invocation(&program, process_args)
    {
        crate::worker_execution::finalize_execution_owner(
            paths,
            &owner_id,
            launch.owner_revision,
            crate::worker_execution::ExecutionFinalizationKind::RejectedBeforeLaunch,
            &error,
        )
        .map_err(|finalization_error| {
            ToolLoopError::new("validation_worker_finalization_failed", Some(cwd), true)
                .detail("rawError", finalization_error)
        })?;
        return Err(
            ToolLoopError::new("validation_tool_environment_unavailable", Some(cwd), true)
                .detail("rawError", error),
        );
    }
    if crate::flint_host::is_git_executable(&program) {
        if let Err(error) =
            crate::flint_host::validate_git_exact_checkout_invocation(process_args)
        {
            crate::worker_execution::finalize_execution_owner(
                paths,
                &owner_id,
                launch.owner_revision,
                crate::worker_execution::ExecutionFinalizationKind::RejectedBeforeLaunch,
                &error,
            )
            .map_err(|finalization_error| {
                ToolLoopError::new("validation_worker_finalization_failed", Some(cwd), true)
                    .detail("rawError", finalization_error)
            })?;
            return Err(
                ToolLoopError::new("validation_tool_environment_unavailable", Some(cwd), true)
                    .detail("rawError", error),
            );
        }
    }
    let mutation_domain = crate::worker_workspace::workspace_mutation_domain_for_session_without_fallback(
        paths,
        session_key,
    )
    .map_err(|error| {
        ToolLoopError::new("validation_mutation_domain_failed", Some(cwd), true)
            .detail("rawError", error)
            .detail("failureCause", json!(ValidationFailureCause::ExecutionBackendUnavailable))
    })?
    .ok_or_else(|| {
        ToolLoopError::new("validation_mutation_domain_failed", Some(cwd), true)
            .detail("rawError", "assigned validation owner has no workspace mutation domain")
            .detail("failureCause", json!(ValidationFailureCause::ExecutionBackendUnavailable))
    })?;
    let mutation_cancel = resource_monitor.as_ref().map(|monitor| monitor.cancel_check());
    let mutation_domain_for_wait = mutation_domain.clone();
    let mutation_lease = tokio::task::spawn_blocking(move || {
        crate::worker_workspace::acquire_workspace_mutation_lease_for_domain_with_cancel(
            &mutation_domain_for_wait,
            mutation_cancel,
        )
    })
    .await
    .map_err(|error| {
        ToolLoopError::new("validation_mutation_wait_join_failed", Some(cwd), true)
            .detail("rawError", error.to_string())
            .detail("failureCause", json!(ValidationFailureCause::Unknown))
    })?
    .map_err(|error| {
        let _ = crate::worker_execution::finalize_execution_owner(
            paths,
            &owner_id,
            launch.owner_revision,
            crate::worker_execution::ExecutionFinalizationKind::CancelledBeforeLaunch,
            &format!("validation mutation-domain wait ended before launch: {error}"),
        );
        ToolLoopError::new("validation_mutation_wait_cancelled", Some(cwd), true)
            .detail("rawError", error)
            .detail("failureCause", json!(ValidationFailureCause::Cancelled))
    })?;
    let post_wait_check = crate::worker_execution::revalidate_or_refresh_launching_source_revision(
        paths,
        &owner_id,
        launch.owner_revision,
        &permission_fingerprint,
        &command_fingerprint,
    );
    if let Err(error) = &post_wait_check {
        crate::worker_execution::finalize_execution_owner(
            paths,
            &owner_id,
            launch.owner_revision,
            crate::worker_execution::ExecutionFinalizationKind::RejectedBeforeLaunch,
            &format!("validation permit became stale after mutation-domain wait: {error}"),
        )
        .map_err(|finalization_error| {
            ToolLoopError::new("validation_worker_finalization_failed", Some(cwd), true)
                .detail("rawError", finalization_error)
        })?;
        let cause = worker_launch_block_cause(error);
        return Err(ToolLoopError::new("validation_execution_permit_stale", Some(cwd), true)
            .detail("rawError", error.clone())
            .detail("failureCause", json!(cause)));
    }
    if let Ok(refreshed) = post_wait_check {
        launch.owner_revision = refreshed.revision;
        launch.permit_id = refreshed.permit.permit_id;
    }
    // PATH is deliberately absent from the strict-child allowlist and must be
    // supplied explicitly by the caller. Use the same machine+user PATH the
    // host resolves tool executables against — one documented variable, not a
    // wholesale parent-environment inheritance.
    let effective_path = crate::mcp::effective_path();
    let mut spawn_env = vec![("PATH".to_string(), effective_path)];
    let program_for_spawn = program.clone();
    let mut args_for_spawn = process_args.to_vec();
    let cwd_for_spawn = cwd.to_path_buf();
    let process_cancel = resource_monitor.as_ref().map(|monitor| monitor.cancel_check());
    // CONTAINMENT: the dedicated-user backend is used only when the
    // Containment setting resolved to `Contained` for this owner. With
    // containment OFF (or waived by `uncontained_execution` authority) the
    // validation process runs under the normal logged-in host account and
    // nothing in the sandbox account / shared-toolchain ACL system is
    // provisioned, inspected, reconciled or repaired here. (The facade + final
    // revalidation applied on the Flint route also apply here via the shared
    // spawn seam.)
    //
    // When containment IS requested, no silent downgrade exists: ANY
    // provisioning/logon/token failure is reported with the typed
    // `containment_unavailable` code — a containment failure, never a
    // permission denial and never a post-approval veto that silently drops
    // the action after the permission system said yes.
    // Containment executes exactly what the permission engine authorized for
    // this owner. `execute_call` resolves containment BEFORE permission
    // resolution and `validate_project` publishes the authorized posture here,
    // so the launch never re-decides containment after approval — doing so
    // would silently downgrade (or silently contain) the execution the user
    // actually authorized. A caller that authorized no posture — direct
    // callers and tests — resolves from the durable Containment setting, and a
    // containment failure there is reported as a late containment failure for
    // permission resolution instead of silently downgrading to the host.
    let contained =
        containment_mode == crate::execution_containment::ContainmentMode::Contained;
    // Containment-machinery failures below are provably pre-process and are
    // returned to permission resolution for `uncontained_execution` instead of
    // terminating an already-authorized action. The proof is dropped at the
    // spawn seam so a host retry can never run the command twice.
    let pre_process = crate::flint_host::pre_process_proof();
    #[cfg(windows)]
    let validation_dedicated_user = if !contained {
        None
    } else {
        match crate::flint_host::provision_dedicated_user_for_launch(
            paths,
            session_key,
            &owner_id,
            launch.owner_revision,
        ) {
            Ok(dedicated) => dedicated,
            Err(error) => {
                // No silent downgrade: validation uses the same canonical
                // dedicated-user provisioning + stable ordinary-workspace
                // access acquisition seam as assigned Flint. If that seam
                // cannot prove authority, validation is rejected before
                // process creation and reported as a containment failure.
                let evidence = crate::flint_host::containment_unavailable_before_process(
                    &pre_process,
                    format!("validation dedicated-user backend: {error}"),
                );
                crate::worker_execution::finalize_execution_owner(
                    paths,
                    &owner_id,
                    launch.owner_revision,
                    crate::worker_execution::ExecutionFinalizationKind::RejectedBeforeLaunch,
                    &evidence,
                )
                .map_err(|finalization_error| {
                    ToolLoopError::new("validation_worker_finalization_failed", Some(cwd), true)
                        .detail("rawError", finalization_error)
                })?;
                return Err(ToolLoopError::new("validation_execution_backend_unavailable", Some(cwd), true)
                    .detail("rawError", evidence)
                    .detail("failureCause", json!(ValidationFailureCause::ExecutionBackendUnavailable)));
            }
        }
    };
    #[cfg(not(windows))]
    let validation_dedicated_user: Option<crate::agent_subprocess::DedicatedUserLaunch> = None;
    #[cfg(not(windows))]
    let _ = validation_dedicated_user;

    // Validation is the same dedicated execution backend as assigned Flint,
    // so it gets the same disposable runtime facade — but only when this launch
    // is contained. A host launch keeps the real user's TEMP/HOME/AppData and
    // touches no containment state.
    let facade = if !contained {
        None
    } else {
        match crate::runtime_facade::create_execution_facade(
            &paths.data_root,
            &owner_id,
            &launch.workspace_id,
            &launch.workspace_incarnation,
        ) {
            Ok(facade) => Some(facade),
            Err(error) => {
                let evidence = crate::flint_host::containment_unavailable_before_process(
                    &pre_process,
                    format!("validation runtime facade unavailable: {error}"),
                );
                crate::worker_execution::finalize_execution_owner(
                    paths,
                    &owner_id,
                    launch.owner_revision,
                    crate::worker_execution::ExecutionFinalizationKind::RejectedBeforeLaunch,
                    &evidence,
                )
                .map_err(|finalization_error| {
                    ToolLoopError::new("validation_worker_finalization_failed", Some(cwd), true)
                        .detail("rawError", finalization_error)
                })?;
                return Err(
                    ToolLoopError::new("validation_execution_backend_unavailable", Some(cwd), true)
                        .detail("rawError", evidence)
                        .detail("failureCause", json!(ValidationFailureCause::ExecutionBackendUnavailable)),
                );
            }
        }
    };
    #[cfg(windows)]
    let facade_access = match (facade.as_ref(), validation_dedicated_user.as_ref()) {
        (Some(facade_ref), Some(dedicated)) => {
            match crate::flint_host::grant_runtime_facade_access(
                paths,
                session_key,
                &launch,
                dedicated,
                facade_ref,
            ) {
                Ok(lease) => Some(lease),
                Err(error) => {
                    let facade_cleanup = crate::flint_host::remove_execution_facade_opt(&facade);
                    let evidence = crate::flint_host::containment_unavailable_before_process(
                        &pre_process,
                        format!(
                            "validation runtime facade authority unavailable: {error}; facadeCleanup={facade_cleanup:?}"
                        ),
                    );
                    crate::worker_execution::finalize_execution_owner(
                        paths,
                        &owner_id,
                        launch.owner_revision,
                        crate::worker_execution::ExecutionFinalizationKind::RejectedBeforeLaunch,
                        &evidence,
                    )
                    .map_err(|finalization_error| {
                        ToolLoopError::new("validation_worker_finalization_failed", Some(cwd), true)
                            .detail("rawError", finalization_error)
                    })?;
                    return Err(
                        ToolLoopError::new("validation_execution_backend_unavailable", Some(cwd), true)
                            .detail("rawError", evidence)
                            .detail("failureCause", json!(ValidationFailureCause::ExecutionBackendUnavailable)),
                    );
                }
            }
        }
        (Some(_), None) => {
            let _ = crate::flint_host::remove_execution_facade_opt(&facade);
            crate::worker_execution::finalize_execution_owner(
                paths,
                &owner_id,
                launch.owner_revision,
                crate::worker_execution::ExecutionFinalizationKind::RejectedBeforeLaunch,
                "validation runtime facade authority requires the dedicated-user backend",
            )
            .map_err(|finalization_error| {
                ToolLoopError::new("validation_worker_finalization_failed", Some(cwd), true)
                    .detail("rawError", finalization_error)
            })?;
            return Err(
                ToolLoopError::new("validation_execution_backend_unavailable", Some(cwd), true)
                    .detail("rawError", "dedicated-user runtime facade authority unavailable")
                    .detail("failureCause", json!(ValidationFailureCause::ExecutionBackendUnavailable)),
            );
        }
        (None, _) => None,
    };
    #[cfg(not(windows))]
    let facade_access: Option<()> = None;

    // ACL projection/provisioning can take time. Revalidate after those
    // authority mutations, then open the source epoch only after this last
    // permit check so validation cannot invalidate its own captured permit.
    if let Err(error) = crate::worker_execution::revalidate_launching_execution(
        paths,
        &owner_id,
        &permission_fingerprint,
        &command_fingerprint,
    ) {
        let access_cleanup = crate::flint_host::release_runtime_facade_access_opt(paths, facade_access);
        let facade_cleanup = crate::flint_host::remove_execution_facade_opt(&facade);
        let evidence = format!(
            "validation permit became stale during dedicated-user/facade authority setup: {error}; accessCleanup={access_cleanup:?}; facadeCleanup={facade_cleanup:?}"
        );
        crate::worker_execution::finalize_execution_owner(
            paths,
            &owner_id,
            launch.owner_revision,
            crate::worker_execution::ExecutionFinalizationKind::RejectedBeforeLaunch,
            &evidence,
        )
        .map_err(|finalization_error| {
            ToolLoopError::new("validation_worker_finalization_failed", Some(cwd), true)
                .detail("rawError", finalization_error)
        })?;
        let cause = worker_launch_block_cause(&error);
        return Err(
            ToolLoopError::new("validation_execution_permit_stale", Some(cwd), true)
                .detail("rawError", error)
                .detail("failureCause", json!(cause)),
        );
    }
    // Runtime-facade and shared-toolchain environment projection are containment
    // machinery: a host launch keeps the normal logged-in environment and never
    // touches the sandbox toolchain ledger, so an unrelated broken shared
    // toolchain entry cannot block it.
    spawn_env = match facade.as_ref() {
        Some(facade) => crate::runtime_facade::apply_facade_env(spawn_env, facade),
        None => spawn_env,
    };
    #[cfg(windows)]
    if contained {
        spawn_env = match crate::sandbox_account::apply_sandbox_shared_toolchain_env(
            &paths.data_root,
            cwd,
            &program,
            &mut args_for_spawn,
            spawn_env,
        ) {
            Ok(envs) => envs,
            Err(error) => {
                let access_cleanup =
                    crate::flint_host::release_runtime_facade_access_opt(paths, facade_access);
                let facade_cleanup = crate::flint_host::remove_execution_facade_opt(&facade);
                let evidence = crate::flint_host::containment_unavailable_before_process(
                    &pre_process,
                    format!(
                        "validation shared toolchain environment projection failed: {error}; accessCleanup={access_cleanup:?}; facadeCleanup={facade_cleanup:?}"
                    ),
                );
                crate::worker_execution::finalize_execution_owner(
                    paths,
                    &owner_id,
                    launch.owner_revision,
                    crate::worker_execution::ExecutionFinalizationKind::RejectedBeforeLaunch,
                    &evidence,
                )
                .map_err(|finalization_error| {
                    ToolLoopError::new(
                        "validation_worker_finalization_failed",
                        Some(cwd),
                        true,
                    )
                    .detail("rawError", finalization_error)
                })?;
                return Err(
                    ToolLoopError::new(
                        "validation_execution_backend_unavailable",
                        Some(cwd),
                        true,
                    )
                    .detail("rawError", evidence)
                    .detail(
                        "failureCause",
                        json!(ValidationFailureCause::ExecutionBackendUnavailable),
                    ),
                );
            }
        };
    }
    let validation_git_safe_root = match crate::runtime_facade::git_safe_directory_root(
        std::path::Path::new(&launch.effective_root),
    ) {
        Ok(root) => root,
        Err(error) => {
            let access_cleanup = crate::flint_host::release_runtime_facade_access_opt(paths, facade_access);
            let facade_cleanup = crate::flint_host::remove_execution_facade_opt(&facade);
            let evidence = format!(
                "validation Git safe-directory resolution failed: {error}; accessCleanup={access_cleanup:?}; facadeCleanup={facade_cleanup:?}"
            );
            crate::worker_execution::finalize_execution_owner(
                paths,
                &owner_id,
                launch.owner_revision,
                crate::worker_execution::ExecutionFinalizationKind::RejectedBeforeLaunch,
                &evidence,
            )
            .map_err(|finalization_error| {
                ToolLoopError::new("validation_worker_finalization_failed", Some(cwd), true)
                    .detail("rawError", finalization_error)
            })?;
            return Err(
                ToolLoopError::new("validation_tool_environment_unavailable", Some(cwd), true)
                    .detail("rawError", error.to_string()),
            );
        }
    };
    spawn_env = match crate::runtime_facade::apply_git_compat_env(
        spawn_env,
        &validation_git_safe_root,
    ) {
        Ok(envs) => envs,
        Err(error) => {
            let access_cleanup = crate::flint_host::release_runtime_facade_access_opt(paths, facade_access);
            let facade_cleanup = crate::flint_host::remove_execution_facade_opt(&facade);
            let evidence = format!(
                "validation Git compatibility environment projection failed: {error}; accessCleanup={access_cleanup:?}; facadeCleanup={facade_cleanup:?}"
            );
            crate::worker_execution::finalize_execution_owner(
                paths,
                &owner_id,
                launch.owner_revision,
                crate::worker_execution::ExecutionFinalizationKind::RejectedBeforeLaunch,
                &evidence,
            )
            .map_err(|finalization_error| {
                ToolLoopError::new("validation_worker_finalization_failed", Some(cwd), true)
                    .detail("rawError", finalization_error)
            })?;
            return Err(
                ToolLoopError::new("validation_tool_environment_unavailable", Some(cwd), true)
                    .detail("rawError", error.to_string()),
            );
        }
    };
    // Validation can run explicitly read-only probes such as Git status or
    // compiler --version. Only a proven source-effect-free executable may
    // skip the epoch; unknown and script-capable executables remain mutating.
    let requires_source_epoch =
        crate::flint_host::external_invocation_requires_source_mutation_epoch(
            &program, process_args, cwd,
        );
    let source_mutation_epoch = if requires_source_epoch {
        Some(match crate::workspace_assignment::begin_source_mutation_epoch_for_owner(paths, session_key) {
            Ok(epoch) => epoch,
            Err(error) => {
                let access_cleanup = crate::flint_host::release_runtime_facade_access_opt(paths, facade_access);
                let facade_cleanup = crate::flint_host::remove_execution_facade_opt(&facade);
                crate::worker_execution::finalize_execution_owner(
                    paths,
                    &owner_id,
                    launch.owner_revision,
                    crate::worker_execution::ExecutionFinalizationKind::RejectedBeforeLaunch,
                    &format!(
                        "validation source mutation epoch could not be opened: {error:?}; accessCleanup={access_cleanup:?}; facadeCleanup={facade_cleanup:?}"
                    ),
                )
                .map_err(|finalization_error| {
                    ToolLoopError::new("validation_worker_finalization_failed", Some(cwd), true)
                        .detail("rawError", finalization_error)
                })?;
                return Err(
                    ToolLoopError::new("validation_source_candidate_failed", Some(cwd), true)
                        .detail("rawError", format!("{error:?}"))
                        .detail(
                            "failureCause",
                            json!(ValidationFailureCause::ExecutionBackendUnavailable),
                        ),
                );
            }
        })
    } else {
        None
    };
    let pre_resume_authority_check = crate::flint_host::pre_resume_authority_check(
        paths,
        &owner_id,
        &permission_fingerprint,
        &command_fingerprint,
        source_mutation_epoch.as_ref().map(|epoch| epoch.opened_revision()),
        None,
        contained,
    );
    let identity_sink = crate::worker_execution::execution_launch_identity_sink(
        paths.clone(),
        launch.owner_id.clone(),
        launch.owner_revision,
    );
    // The spawn seam consumes the pre-process proof: from here on a process
    // may exist, so no failure can be retried on the host. This is the
    // structural guarantee that one authorized action can never run twice.
    drop(pre_process);
    struct CancelValidationOnDrop(std::sync::Arc<std::sync::atomic::AtomicBool>);
    impl Drop for CancelValidationOnDrop {
        fn drop(&mut self) { self.0.store(true, std::sync::atomic::Ordering::SeqCst); }
    }
    let abandoned = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let _cancel_on_drop = CancelValidationOnDrop(abandoned.clone());
    let prior_cancel = process_cancel;
    let process_cancel: Option<crate::agent_subprocess::CancelCheck> = Some(std::sync::Arc::new(move ||
        abandoned.load(std::sync::atomic::Ordering::SeqCst) || prior_cancel.as_ref().is_some_and(|cancel| cancel())));
    let task_paths = paths.clone();
    let task_owner = owner_id.clone();
    let task_session = session_key.to_string();
    let error_cwd = cwd.to_path_buf();
    let spawned = tokio::task::spawn_blocking(move || {
        // These guards must outlive the process even when the awaiting request is aborted.
        let _mutation_lease = mutation_lease;
        let mut source_mutation_epoch = source_mutation_epoch;
        let mut git_metadata = false;
        #[cfg(windows)]
        let mut ancestor_metadata = None;
        let native = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if contained && program_for_spawn.file_stem().is_some_and(|name| name.eq_ignore_ascii_case("git")) {
                crate::flint_host::validate_git_invocation(&args_for_spawn, false)
                    .map_err(crate::agent_subprocess::AgentSubprocessError::Runtime)?;
                crate::flint_host::preflight_git_target_scope(&task_paths, &task_session, &cwd_for_spawn, &args_for_spawn, None)
                    .map_err(crate::agent_subprocess::AgentSubprocessError::Runtime)?;
                git_metadata = crate::worker_execution::acquire_private_git_metadata_access(&task_paths, &task_session, &launch, &args_for_spawn)
                    .map_err(crate::agent_subprocess::AgentSubprocessError::Runtime)?;
                #[cfg(windows)]
                if let Some(dedicated) = validation_dedicated_user.as_ref() {
                    let mut roots = vec![cwd_for_spawn.clone()];
                    if let Some(identity) = crate::worker_execution::load_worker_containment_identity(&task_paths, &task_session)
                        .map_err(crate::agent_subprocess::AgentSubprocessError::Runtime)? {
                        if let Some(metadata) = identity.private_git_metadata {
                            roots.extend(metadata.read_paths.iter().chain(&metadata.write_paths).map(|path| PathBuf::from(&path.path)));
                        }
                    }
                    ancestor_metadata = Some(crate::sandbox_account::ancestor_metadata::Guard::acquire(&task_paths, &task_owner, dedicated, &roots)
                        .map_err(crate::agent_subprocess::AgentSubprocessError::Runtime)?);
                }
                let root = crate::host_git::repository_root(&cwd_for_spawn).map_err(crate::agent_subprocess::AgentSubprocessError::Runtime)?;
                let root = crate::paths::strip_windows_verbatim_prefix(root).to_string_lossy().replace('\\', "/");
                args_for_spawn.splice(0..0, ["-c".into(), format!("safe.directory={root}")]);
            }
            let runner_authority = launch.runner_authority_binding()
                .map_err(crate::agent_subprocess::AgentSubprocessError::Runtime)?;
            crate::agent_subprocess::spawn_agent_program_strict_blocking_with_sink_identity_and_dedicated_user(
                program_for_spawn, args_for_spawn, cwd_for_spawn, spawn_env,
                Box::new(std::io::empty()), Some(timeout), None,
                launch.workspace_sid.as_deref(), launch.source_workspace_sid.as_deref(),
                Some(launch.job_object_identity), Some(identity_sink), None, process_cancel,
                {
                    #[cfg(windows)] { validation_dedicated_user }
                    #[cfg(not(windows))] { None }
                }, Some(runner_authority), Some(pre_resume_authority_check))
        }));
        let panicked = native.is_err();
        let native = native.unwrap_or_else(|_| Err(crate::agent_subprocess::AgentSubprocessError::Runtime(
            "validation launcher panicked; owned process-tree guards were dropped".into())));
        let git_cleanup = if git_metadata { crate::worker_execution::release_private_git_metadata_access(&task_paths, &task_session) } else { Ok(()) };
        #[cfg(windows)]
        let ancestor_cleanup = ancestor_metadata.as_mut().map(|guard| guard.close()).transpose().map(|_| ());
        #[cfg(not(windows))]
        let ancestor_cleanup: Result<(), String> = Ok(());
        let access_cleanup = crate::flint_host::release_runtime_facade_access_opt(&task_paths, facade_access);
        let facade_cleanup = if access_cleanup.is_ok() {
            crate::flint_host::remove_execution_facade_opt(&facade)
        } else { Ok(()) };
        let close_epoch = source_mutation_epoch.as_mut().map(|epoch| epoch.close()).transpose();
        let interruption = resource_monitor.as_ref().and_then(|monitor| monitor.resource_interruption_reason());
        let evidence = format!("validation owned tree reached terminal supervision: exit={:?}; panic={panicked}; accessCleanup={access_cleanup:?}; facadeCleanup={facade_cleanup:?}; sourceEpochClose={close_epoch:?}; interruption={interruption:?}", native.as_ref().ok().and_then(|output| output.exit_code));
        crate::worker_execution::finalize_worker_execution_after_spawn(&task_paths, &task_owner, &evidence)
            .map_err(|error| ToolLoopError::new("validation_worker_finalization_failed", Some(&error_cwd), true).detail("rawError", error))?;
        for cleanup in [access_cleanup, facade_cleanup, git_cleanup, ancestor_cleanup, close_epoch.map(|_| ()).map_err(|error| format!("{error:?}"))] {
            cleanup.map_err(|error| ToolLoopError::new("validation_worker_finalization_failed", Some(&error_cwd), true)
                .detail("rawError", error).detail("failureCause", json!(ValidationFailureCause::ExecutionBackendUnavailable)))?;
        }
        crate::worker_execution::retire_settled_execution_owner_best_effort(&task_paths, &task_owner);
        if panicked {
            return Err(ToolLoopError::new("validation_strict_join_failed", Some(&error_cwd), true)
                .detail("failureCause", json!(ValidationFailureCause::Unknown)));
        }
        let output = native.map_err(|error| ToolLoopError::new("validation_strict_spawn_failed", Some(&error_cwd), true)
            .detail("rawError", error.to_string()).detail("failureCause", json!(strict_spawn_failure_cause(&error))))?;
        Ok((output, interruption))
    }).await;
    let (output, resource_interruption) = spawned.map_err(|error|
        ToolLoopError::new("validation_strict_join_failed", Some(cwd), true)
            .detail("rawError", error.to_string()).detail("failureCause", json!(ValidationFailureCause::Unknown)))??;

    // The strict launcher terminates the owned tree itself: timeout exits
    // 124, cancellation exits 137, and a failed termination surfaces as Err
    // instead of a terminal output — so reaching here with either code means
    // the tree termination and reaping succeeded.
    let timed_out = output.exit_code == Some(124);
    let cancelled = output.exit_code == Some(137);
    let termination = ProcessTerminationEvidence {
        requested: timed_out || cancelled,
        reason: if timed_out {
            Some("timeout".to_string())
        } else if let Some(reason) = resource_interruption.clone() {
            Some(format!("resource_limit: {reason}"))
        } else if cancelled {
            Some("cancelled".to_string())
        } else {
            None
        },
        process_id: None,
        tree_termination_attempted: timed_out || cancelled,
        tree_termination_succeeded: timed_out || cancelled,
        child_reaped: true,
        exit_code: output.exit_code,
        raw_error: None,
    };
    Ok(ProcessRunResult {
        success: output.exit_code == Some(0),
        exit_code: output.exit_code,
        stdout: bounded_capture_from_str(&output.stdout),
        stderr: bounded_capture_from_str(&output.stderr),
        termination,
    })
}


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
    let state_changed = raw.pre_repository_fingerprint != raw.post_repository_fingerprint
        || raw.pre_environment_fingerprint != raw.post_environment_fingerprint;
    let failure_cause = if raw.termination.requested {
        let reason = raw.termination.reason.as_deref().unwrap_or_default().to_ascii_lowercase();
        if reason.contains("cancel") {
            Some(ValidationFailureCause::Cancelled)
        } else if reason.contains("timeout")
            || reason.contains("resource")
            || reason.contains("limit")
            || reason.contains("quota")
        {
            Some(ValidationFailureCause::ResourceInterrupted)
        } else if reason.contains("permission") || reason.contains("denied") {
            Some(ValidationFailureCause::PermissionDenied)
        } else {
            Some(ValidationFailureCause::Unknown)
        }
    } else if state_changed {
        Some(ValidationFailureCause::ValidationFailure)
    } else if raw.success {
        None
    } else {
        Some(ValidationFailureCause::CommandFailure)
    };
    let mut outcome = if raw.termination.requested {
        explanation = Some("Validation execution was interrupted; process-tree termination evidence is attached.".to_string());
        VerificationOutcomeStatus::Blocked
    } else if state_changed {
        explanation = Some(
            "The validation command changed source or environment identity while it ran; the evidence is bound to the recorded pre/post states and does not verify an unchanged candidate."
                .to_string(),
        );
        VerificationOutcomeStatus::Blocked
    } else if raw.success {
        VerificationOutcomeStatus::Passed
    } else {
        VerificationOutcomeStatus::Failed
    };
    if raw.reuse_safety.is_reusable()
        && !request.capture_baseline
        && !raw.success
        && !raw.termination.requested
    {
        if let Some(baseline) = baseline {
            let current_identity_fingerprint = raw.worker_identity.reuse_fingerprint();
            if baseline.environment_fingerprint == raw.pre_environment_fingerprint
                && baseline.failure_fingerprint == failure_fingerprint
                && baseline.lineage_id == lineage_id
                && baseline.validation_identity_fingerprint.is_some()
                && baseline.validation_identity_fingerprint == current_identity_fingerprint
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
        failure_cause,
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
        worker_identity: raw.worker_identity,
        reuse_safety: raw.reuse_safety,
        stdout_truncated: raw.stdout_truncated,
        stderr_truncated: raw.stderr_truncated,
        termination: Some(raw.termination),
        started_at: raw.started_at,
        finished_at: raw.finished_at,
    }
}

fn serialized_enum_name<T: Serialize>(value: &T) -> Option<String> {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(ToString::to_string))
}

fn preparation_failure_cause(
    environment: &crate::worker_environment::EnvironmentRecord,
) -> Option<ValidationFailureCause> {
    use crate::worker_environment::{EnvironmentState, PreparationFailureKind};

    match environment.state {
        EnvironmentState::Prepared => None,
        EnvironmentState::Cancelled => Some(ValidationFailureCause::Cancelled),
        EnvironmentState::Planning | EnvironmentState::Blocked => {
            Some(ValidationFailureCause::PreparationBlocked)
        }
        EnvironmentState::Failed => match environment.failure_kind {
            Some(PreparationFailureKind::PermissionDenied) => {
                Some(ValidationFailureCause::PermissionDenied)
            }
            Some(PreparationFailureKind::Cancelled) => Some(ValidationFailureCause::Cancelled),
            Some(PreparationFailureKind::DiskFull | PreparationFailureKind::InsufficientFreeSpace) => {
                Some(ValidationFailureCause::ResourceInterrupted)
            }
            Some(
                PreparationFailureKind::CopyFailed
                | PreparationFailureKind::UnstableCapture
                | PreparationFailureKind::Collision
                | PreparationFailureKind::VerificationFailed,
            )
            | None => Some(ValidationFailureCause::PreparationBlocked),
        },
    }
}

fn matching_preparation_revision(
    paths: &crate::paths::CodeDwellerPaths,
    run_id: &str,
    generation_id: &str,
) -> Result<Option<u32>, String> {
    let environment_dir = crate::worker_workspace::meta_dir(paths, run_id).join("environment");
    let entries = match fs::read_dir(&environment_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!(
                "read environment preparation directory {}: {error}",
                environment_dir.display()
            ));
        }
    };

    let mut revision = None;
    for entry in entries {
        let entry = entry.map_err(|error| format!("read environment preparation entry: {error}"))?;
        let name = entry.file_name().to_string_lossy().to_string();
        let Some(number) = name
            .strip_prefix("preparation-attempt-")
            .and_then(|rest| rest.strip_suffix(".journal.json"))
        else {
            continue;
        };
        let filename_attempt = number
            .parse::<u32>()
            .map_err(|error| format!("invalid preparation journal name {name}: {error}"))?;
        let body = fs::read(entry.path())
            .map_err(|error| format!("read preparation journal {name}: {error}"))?;
        let journal: Value = serde_json::from_slice(&body)
            .map_err(|error| format!("decode preparation journal {name}: {error}"))?;
        let attempt = journal
            .get("attempt")
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
            .ok_or_else(|| format!("preparation journal {name} has no valid attempt"))?;
        if attempt != filename_attempt {
            return Err(format!(
                "preparation journal {name} attempt {attempt} does not match its filename"
            ));
        }
        if journal.get("runId").and_then(Value::as_str) != Some(run_id) {
            continue;
        }
        if journal.get("generationId").and_then(Value::as_str) != Some(generation_id) {
            continue;
        }
        if journal.get("publicationComplete").and_then(Value::as_bool) != Some(true)
            || journal.get("partialGeneration").and_then(Value::as_bool) == Some(true)
        {
            continue;
        }
        revision = Some(revision.map_or(attempt, |current: u32| current.max(attempt)));
    }
    Ok(revision)
}

fn current_validation_backend_profile() -> Value {
    json!({
        "kind": "direct_argv_process_tree",
        "route": "validation",
        "processTreeOwned": true,
        "workerWriteBoundary": false,
        "networkEnforced": false,
    })
}

/// Backend profile recorded for a validation that launches through the strict
/// worker execution boundary (C2). Claimed only for sessions that resolve to
/// an isolated worker from durable state; `prepare_worker_execution_launch`
/// then fails closed for such a session if the containment identity is
/// missing, so recorded evidence can never pair this profile with an ordinary
/// parent-token launch.
fn strict_validation_backend_profile() -> Value {
    json!({
        "kind": "strict_workspace_restricted_token",
        "route": "validation",
        "processTreeOwned": true,
        "workerWriteBoundary": true,
        "networkEnforced": false,
    })
}

fn resolve_validation_identity_for_root(
    paths: &crate::paths::CodeDwellerPaths,
    session_key: &str,
    root: &Path,
) -> ValidationWorkerIdentity {
    let mut identity = resolve_validation_worker_identity(paths, session_key);
    let write_snapshot = crate::worker_execution::background_writes::snapshot(paths, root);
    // A lingering write window disables validation reuse. Before accepting
    // that restriction, retry evidence-based recovery automatically; a live
    // process or unverifiable record still keeps the restriction intact.
    let write_snapshot = if write_snapshot.as_ref().is_ok_and(|snapshot| snapshot.active) {
        if let Err(error) = crate::worker_execution::recheck_stale_execution_records(paths) {
            eprintln!("[tool-loop] automatic background-write recovery remains unresolved: {error}");
        }
        crate::worker_execution::background_writes::snapshot(paths, root)
    } else {
        write_snapshot
    };
    match write_snapshot {
        Ok(snapshot) => {
            if snapshot.active {
                identity.reuse_safe = false;
                identity.reuse_disabled_reasons.push(
                    "overlapping or unbounded background writes are active; validation evidence is unsettled".into(),
                );
            }
            identity.background_writes = Some(snapshot);
        }
        Err(error) => {
            identity.reuse_safe = false;
            identity.reuse_disabled_reasons.push(format!(
                "background write evidence is unavailable; validation evidence is unsettled: {error}",
            ));
        }
    }
    identity
}

fn resolve_validation_worker_identity(
    paths: &crate::paths::CodeDwellerPaths,
    session_key: &str,
) -> ValidationWorkerIdentity {
    if session_key == "unscoped" {
        return ValidationWorkerIdentity::non_worker();
    }

    let assignment = match crate::workspace_assignment::resolve_execution_assignment(paths, session_key) {
        Ok(assignment) => assignment,
        Err(crate::workspace_assignment::WorkspaceAssignmentError::UnassignedOwner { .. }) => {
            let durable_session = crate::sessions::read_session_workspace_state(paths, session_key)
                .ok()
                .flatten()
                .is_some();
            let durable_run = crate::sessions::read_agent_run(paths, session_key)
                .ok()
                .flatten()
                .is_some();
            if durable_session || durable_run {
                let mut identity = ValidationWorkerIdentity::non_worker();
                identity.execution_owner_session_id = Some(session_key.to_string());
                identity.reuse_safe = false;
                identity.reuse_disabled_reasons = vec![
                    "durable execution owner has no authoritative workspace assignment; validation reuse is disabled for this compatibility state"
                        .to_string(),
                ];
                return identity;
            }
            return ValidationWorkerIdentity::non_worker();
        }
        Err(error) => {
            let mut identity = ValidationWorkerIdentity::non_worker();
            identity.execution_owner_session_id = Some(session_key.to_string());
            identity.reuse_safe = false;
            identity.reuse_disabled_reasons = vec![format!(
                "execution assignment could not be resolved from durable state: {error:?}"
            )];
            return identity;
        }
    };

    let mut identity = ValidationWorkerIdentity::non_worker();
    identity.execution_owner_session_id = Some(session_key.to_string());
    identity.workspace_id = Some(assignment.workspace.workspace_id.clone());
    identity.workspace_incarnation = Some(assignment.workspace.incarnation.clone());
    identity.assignment_revision = Some(assignment.assignment_revision);
    identity.effective_root = Some(assignment.effective_root.clone());
    identity.environment_identity = Some(assignment.environment_identity.clone());
    identity.environment_generation = assignment.environment_generation.clone();
    identity.permission_state_fingerprint = Some(assignment.permission_state_fingerprint.clone());
    identity.backend_policy_revision = Some(assignment.backend_policy_revision);
    identity.backend_profile = Some(strict_validation_backend_profile());
    identity.execution_assignment_fingerprint = serde_json::to_vec(&assignment)
        .ok()
        .map(|encoded| sha256_bytes(&encoded));
    identity.reuse_safe = false;
    let mut reasons = Vec::new();
    if identity.execution_assignment_fingerprint.is_none() {
        reasons.push("execution assignment could not be fingerprinted".to_string());
    }

    match crate::worker_environment::load_workspace_environment_record(paths, &assignment.workspace) {
        Ok(Some(environment)) => {
            identity.environment_policy = serialized_enum_name(&environment.policy);
            identity.environment_state = serialized_enum_name(&environment.state);
            identity.capture_quality = serialized_enum_name(&environment.capture_consistency);
            identity.preparation_failure_cause = preparation_failure_cause(&environment);
            if identity.environment_generation != environment.generation_id {
                reasons.push("workspace environment generation changed while validation identity was resolving".to_string());
            }
            identity.environment_generation = environment.generation_id.clone();
            if assignment.placement == crate::workspace_assignment::WorkspacePlacement::PrivateChild
                && matches!(
                    environment.policy,
                    crate::worker_environment::EnvironmentPolicy::AutomaticBounded
                )
            {
                if !matches!(
                    environment.state,
                    crate::worker_environment::EnvironmentState::Prepared
                ) {
                    reasons.push("private workspace environment is not prepared".to_string());
                } else {
                    match environment.generation_id.as_deref() {
                        Some(generation_id) => match matching_preparation_revision(
                            paths,
                            session_key,
                            generation_id,
                        ) {
                            Ok(Some(revision)) => identity.preparation_revision = Some(revision),
                            Ok(None) => reasons.push(
                                "prepared private environment has no matching durable preparation revision"
                                    .to_string(),
                            ),
                            Err(error) => reasons.push(format!(
                                "preparation revision could not be resolved: {error}"
                            )),
                        },
                        None => reasons.push("prepared private environment generation is unknown".to_string()),
                    }
                    if !matches!(
                        environment.capture_consistency,
                        crate::worker_environment::CaptureConsistency::Coordinated
                    ) {
                        reasons.push(
                            "private environment capture quality is not coordinated".to_string(),
                        );
                    }
                }
            }
        }
        Ok(None) => {
            if assignment.placement == crate::workspace_assignment::WorkspacePlacement::PrivateChild {
                reasons.push("private workspace environment identity is unknown".to_string());
            } else {
                identity.environment_state = Some("in_place_workspace".to_string());
            }
        }
        Err(error) => reasons.push(format!(
            "workspace environment identity could not be resolved: {error}"
        )),
    }

    let run = match crate::sessions::read_agent_run(paths, session_key) {
        Ok(run) => run,
        Err(error) => {
            reasons.push(format!("delegated execution owner could not be read: {error:?}"));
            None
        }
    };

    if assignment.owner_kind == crate::workspace_assignment::AssignmentOwnerKind::DelegatedRun {
        identity.worker_run_session_id = Some(session_key.to_string());
        if run.is_none() {
            reasons.push("delegated execution assignment has no durable run record".to_string());
        }
    } else if run.is_some() {
        reasons.push("Main execution assignment unexpectedly resolves to a delegated run record".to_string());
    }

    if let Some(run) = run.as_ref() {
        if run.capability_transition.is_some() {
            reasons.push("capability transition is pending".to_string());
        }
        match run.capability_lease.as_ref() {
            Some(lease) => {
                identity.capability_lease_revision = Some(lease.revision);
                if assignment.capability_revision != Some(lease.revision) {
                    reasons.push("workspace assignment capability revision does not match the run".to_string());
                }
            }
            None => reasons.push("capability lease revision is unknown".to_string()),
        }
        match run.target_binding.as_ref() {
            Some(target) => match serde_json::to_value(target) {
                Ok(value) => identity.bound_target = Some(value),
                Err(error) => reasons.push(format!("bound target could not be encoded: {error}")),
            },
            None => reasons.push("bound target identity is unknown".to_string()),
        }

        let result_revision = match run.status {
            crate::sessions::RunStatus::ReadyForReview | crate::sessions::RunStatus::Completed => {
                if run.review_result_revision.is_none() {
                    reasons.push("review Worker Result revision is unknown".to_string());
                }
                run.review_result_revision
            }
            crate::sessions::RunStatus::TakenOver => {
                if run.takeover_result_revision.is_none() {
                    reasons.push("takeover Worker Result revision is unknown".to_string());
                }
                run.takeover_result_revision
            }
            _ => None,
        };
        identity.worker_result_revision = result_revision;

        if result_revision.is_none() {
            if assignment.placement == crate::workspace_assignment::WorkspacePlacement::PrivateChild {
                match crate::worker_workspace::resolve_worker_execution_context(paths, session_key) {
                    Ok(Some(context)) => {
                        identity.candidate_baseline = Some(context.candidate_baseline.clone());
                        identity.candidate_head = context.candidate_head.clone();
                        identity.candidate_revision = context
                            .candidate_head
                            .as_ref()
                            .map(|head| format!("git:{}:{head}", context.candidate_baseline));
                        if identity.candidate_head.is_none() {
                            reasons.push("durable private candidate head is unknown".to_string());
                        }
                    }
                    Ok(None) => reasons.push("durable private candidate identity is unknown".to_string()),
                    Err(error) => reasons.push(format!(
                        "private candidate identity could not be resolved: {error}"
                    )),
                }
            } else {
                identity.candidate_revision = Some(format!(
                    "workspace:{}:{}:assignment:{}",
                    assignment.workspace.workspace_id,
                    assignment.workspace.incarnation,
                    assignment.assignment_revision
                ));
            }
        }

        if let Some(revision) = result_revision {
            match crate::worker_results::WorkerResultStore::load_metadata(paths, session_key, revision) {
                Ok(result) => {
                    identity.candidate_revision = Some(format!("worker-result:{revision}"));
                    identity.worker_result_candidate = result.git_source_delta.as_ref().map(|delta| {
                        json!({
                            "baselineCommitOid": delta.baseline_commit_oid,
                            "baselineTreeOid": delta.baseline_tree_oid,
                            "candidateCommitOid": delta.candidate_commit_oid,
                            "candidateTreeOid": delta.candidate_tree_oid,
                            "candidateRef": delta.candidate_ref,
                        })
                    });
                    if let Some(delta) = result.git_source_delta.as_ref() {
                        identity.candidate_baseline = Some(delta.baseline_commit_oid.clone());
                        identity.candidate_head = Some(delta.candidate_commit_oid.clone());
                    }
                    if identity.capability_lease_revision != Some(result.capability_lease_revision) {
                        reasons.push("Worker Result capability lease revision does not match the run".to_string());
                    }
                    if let Some(target) = run.target_binding.as_ref() {
                        if result.target.effective_workspace_root != target.effective_workspace_root
                            || result.target.repository_root != target.repository_root
                            || result.target.selected_relative_scope != target.selected_relative_scope
                            || result.target.project_id != target.project_id
                        {
                            reasons.push("Worker Result target does not match the bound run target".to_string());
                        }
                    }
                }
                Err(error) => reasons.push(format!("Worker Result revision could not be loaded: {error}")),
            }
            match crate::worker_results::WorkerResultStore::load_disposition_metadata(
                paths,
                session_key,
                revision,
            ) {
                Ok(disposition) => {
                    identity.fallout_disposition = serialized_enum_name(&disposition.fallout);
                    if matches!(
                        disposition.fallout,
                        crate::worker_results::WorkerResultFalloutDisposition::Unresolved
                    ) {
                        reasons.push("Worker Result command fallout is unresolved".to_string());
                    }
                }
                Err(error) => reasons.push(format!(
                    "Worker Result disposition could not be loaded: {error}"
                )),
            }
        }
    } else {
        identity.candidate_revision = Some(format!(
            "workspace:{}:{}:assignment:{}",
            assignment.workspace.workspace_id,
            assignment.workspace.incarnation,
            assignment.assignment_revision
        ));
    }

    reasons.sort();
    reasons.dedup();
    identity.reuse_safe = reasons.is_empty();
    identity.reuse_disabled_reasons = reasons;
    identity
}

fn validation_flight_key(key: &ToolCacheKey, reuse_safety: &ValidationReuseSafety) -> String {
    let stable = format!("{}|{}", key.project_root_id, cache_key_hash(key));
    if reuse_safety.is_reusable() {
        stable
    } else {
        format!("{stable}|no-reuse:{}", Uuid::new_v4())
    }
}

/// Queue-point revalidation (P9.2): a queued validation may execute only under
/// the identity it was admitted with. The comparison uses the backend-owned
/// identity material itself plus the resolved reuse verdict — no field is
/// guessed, and absence stays absence: a field unknown at admission and still
/// unknown revalidates, while any field becoming known (or stopping) is drift.
/// On drift the resolved plan is void: the command re-issues after
/// re-resolution instead of labelling successor state with predecessor
/// evidence.
fn ensure_validation_identity_unchanged(
    committed: &ValidationWorkerIdentity,
    fresh: &ValidationWorkerIdentity,
) -> Result<(), ToolLoopError> {
    if validation_identities_match(committed, fresh) {
        return Ok(());
    }
    Err(ToolLoopError::new("validation_identity_stale_while_queued", None, true)
        .detail(
            "failureCause",
            json!(ValidationFailureCause::StaleValidationIdentity),
        )
        .detail("workerValidationIdentity", committed.cache_material())
        .detail("freshWorkerValidationIdentity", fresh.cache_material()))
}

fn validation_identities_match(
    left: &ValidationWorkerIdentity,
    right: &ValidationWorkerIdentity,
) -> bool {
    left.cache_material() == right.cache_material()
        && left.reuse_safe == right.reuse_safe
        && left.reuse_disabled_reasons == right.reuse_disabled_reasons
}

/// Classify a durable worker launch block by what the block evidence
/// establishes. A stale queued permit is identity drift; lifecycle cancellation
/// stays cancellation; resource admission/monitoring evidence is resource
/// interruption; and an unavailable containment/backend prerequisite or a
/// pending capability transition is execution unavailability. This layer runs
/// after permission authorization, so an unclassified admission/runtime error
/// must not be fabricated as a permission denial.
/// Nothing here infers a command failure, a validation failure, or an
/// environment relocation problem.
fn worker_launch_block_cause(block: &str) -> ValidationFailureCause {
    if block.contains("cancelled while waiting for execution capacity")
        || block.contains("run lifecycle status")
    {
        ValidationFailureCause::Cancelled
    } else if block.contains("became stale while queued") {
        ValidationFailureCause::StaleValidationIdentity
    } else if block.contains("resource admission")
        || block.contains("free-space reserve")
        || block.contains("storage growth")
        || block.contains("managed workspace admission")
    {
        ValidationFailureCause::ResourceInterrupted
    } else if block.contains("execution_assignment_unavailable")
        || block.contains("strict execution containment is unavailable")
        || block.contains("no durable per-workspace containment identity")
        || block.contains("containment identity disappeared")
        || block.contains("capability transition is pending")
        || block.contains("requires a durable capability lease")
        || block.contains("requires a durable run target")
        || block.contains("requires an isolated worker workspace")
        || block.contains("requires the run's private worker workspace")
    {
        ValidationFailureCause::ExecutionBackendUnavailable
    } else {
        ValidationFailureCause::Unknown
    }
}

fn validation_request_hash(
    argv: &[String],
    cwd: &Path,
    worker_identity: &ValidationWorkerIdentity,
) -> String {
    let mut args_map = BTreeMap::from([
        ("argv".to_string(), json!(argv)),
        ("cwd".to_string(), json!(cwd)),
    ]);
    args_map.insert(
        "workerValidationIdentity".to_string(),
        worker_identity.cache_material(),
    );
    normalized_args_hash(&args_map)
}

async fn run_validation_command(
    paths: &crate::paths::CodeDwellerPaths,
    root: &Path,
    manifest: &ProjectValidationManifest,
    command: &ValidationCommand,
    environment_commands: &[&ValidationCommand],
    policy_fingerprint: &str,
    session_key: &str,
    attempt_id: Option<String>,
) -> Result<RawValidationCommandEvidence, ToolLoopError> {
    validate_command_policy(command, manifest)?;
    // The effective workspace-capability set for this validation owner,
    // resolved once per command through the common resolver. An unresolvable
    // assignment yields no additional roots (fail closed for the capability,
    // never for the assigned workspace scope itself).
    let additional_roots =
        crate::workspace_assignment::effective_additional_writable_scopes_for_session(paths, session_key);
    let cwd = resolve_inside_root_with_additional(
        root,
        command.cwd.as_deref().unwrap_or("."),
        &additional_roots,
    )?;
    let pre_repository_fingerprint = repository_tree_hash(root)?;
    let pre_environment_fingerprint = environment_binding_fingerprint(root, environment_commands);
    let worker_identity = resolve_validation_identity_for_root(paths, session_key, root);
    let reuse_safety = validation_reuse_safety_for_command(&worker_identity, command, &cwd);
    let key = ToolCacheKey {
        tool: "validate_project".to_string(),
        normalized_args_sha256: validation_request_hash(&command.argv, &cwd, &worker_identity),
        project_root_id: project_root_id(root),
        repository_tree_hash: Some(pre_repository_fingerprint.clone()),
        file_hashes: BTreeMap::new(),
        runtime_kind: Some("direct_argv".to_string()),
        environment_fingerprint: Some(pre_environment_fingerprint.clone()),
        effective_policy_fingerprint: Some(policy_fingerprint.to_string()),
        tool_schema_version: 5,
    };
    // The in-flight map key carries the readable project root id so callers
    // (and tests) can scope entries to one workspace without reversing the hash.
    let key_sha256 = validation_flight_key(&key, &reuse_safety);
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
    // The queue/admission point. Between resolving the identity and holding
    // this flight's gate, the durable facts the validation contract binds to —
    // lease, target, candidate/result revision, environment, backend — may
    // have moved. Re-read them before doing anything with the resolved plan:
    // executing under a drifted identity would attach predecessor evidence to
    // successor state.
    let fresh_identity = resolve_validation_identity_for_root(paths, session_key, root);
    if let Err(stale) = ensure_validation_identity_unchanged(&worker_identity, &fresh_identity) {
        if let Ok(mut outcome) = flight.outcome.lock() {
            *outcome = Some(Err(stale.clone()));
        }
        drop(gate_guard);
        participant.release().await;
        return Err(stale);
    }
    if reuse_safety.is_reusable() {
        if let Some((cached, mut metadata)) = cache_lookup(&key, session_key) {
            if worker_identity.worker_run_session_id.is_some() {
                metadata.invalidation_basis.push("workerValidationIdentity".to_string());
            }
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
        record_validation_run(paths, session_key, true);
        raw.cache = metadata;
        raw.reuse_safety = reuse_safety.clone();
        if let Ok(mut outcome) = flight.outcome.lock() {
            *outcome = Some(Ok(raw.clone()));
        }
        drop(gate_guard);
        participant.release().await;
        return Ok(raw);
        }
    }

    let executable = command.argv.first().cloned().unwrap_or_default();
    let process_args = command.argv.iter().skip(1).cloned().collect::<Vec<_>>();
    let started = Instant::now();
    let execution_started_at = Utc::now().to_rfc3339();
    let timeout = Duration::from_millis(command.timeout_ms.unwrap_or(120_000).clamp(100, 3_600_000));
    let process = match run_validation_process(
        paths,
        session_key,
        attempt_id.as_deref(),
        &executable,
        &process_args,
        &cwd,
        timeout,
    )
    .await
    {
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
            invalidation_basis: {
                let mut basis = cache_invalidation_basis(&key);
                if worker_identity.worker_run_session_id.is_some() {
                    basis.push("workerValidationIdentity".to_string());
                }
                basis
            },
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
        worker_identity: worker_identity.clone(),
        reuse_safety: reuse_safety.clone(),
        stdout_truncated: process.stdout.truncated,
        stderr_truncated: process.stderr.truncated,
        termination: process.termination,
        started_at: Some(execution_started_at),
        finished_at: Some(Utc::now().to_rfc3339()),
    };
    let stable = raw.pre_repository_fingerprint == raw.post_repository_fingerprint
        && raw.pre_environment_fingerprint == raw.post_environment_fingerprint;
    if reuse_safety.is_reusable() && stable && !raw.termination.requested {
        let uncached = serde_json::to_value(&raw).unwrap_or(Value::Null);
        raw.cache = cache_store(&key, &uncached, attempt_id);
        if worker_identity.worker_run_session_id.is_some() {
            raw.cache.invalidation_basis.push("workerValidationIdentity".to_string());
        }
    }
    record_validation_run(paths, session_key, false);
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
    mut request: ValidateProjectRequest,
    session_key: &str,
    attempt_id: Option<String>,
) -> Result<Value, ToolLoopError> {
    let repository_fingerprint = repository_tree_hash(root)?;
    let workspace = project_root_id(root);
    let manifest_fingerprint = validation_manifest_fingerprint(root)?.unwrap_or_default();
    let policy_fingerprint = effective_policy_fingerprint(paths);
    let validation_identity_at_start = resolve_validation_identity_for_root(paths, session_key, root);
    let validation_identity_fingerprint_at_start =
        validation_identity_at_start.reuse_fingerprint();
    let mut durable = read_validation_state(paths, root)?.unwrap_or_else(|| DurableValidationState {
        version: 1,
        workspace: workspace.clone(),
        workspace_root: root.to_string_lossy().to_string(),
        lineage_id: format!("lineage:{}", Uuid::new_v4()),
        lineage_origin_fingerprint: repository_fingerprint.clone(),
        mutation_count: 0,
        repository_fingerprint: repository_fingerprint.clone(),
        validated_repository_fingerprint: None,
        validated_scope_fingerprints: BTreeMap::new(),
        status: "blocked".to_string(),
        reason: "validation has not completed".to_string(),
        manifest_fingerprint: manifest_fingerprint.clone(),
        effective_policy_fingerprint: policy_fingerprint.clone(),
        environment_fingerprint: String::new(),
        environment_binding_fingerprint: String::new(),
        validation_identity_fingerprint: None,
        commands: Vec::new(),
        baselines: BTreeMap::new(),
        updated_at: Utc::now().to_rfc3339(),
    });
    // Baseline capture is a modifier on "validate this project", not the
    // request itself. Baselines must describe the state before the lineage was
    // edited, so an already-mutated lineage cannot produce one — but refusing
    // the whole validation over an unhonourable modifier only taught the caller
    // by failing it, costing a permission prompt and a round trip to learn a
    // precondition. Drop the modifier, run the validation that was asked for,
    // and say so in the result. Skipping capture records no baselines, so no
    // failure gets excused as pre-existing: the downgrade is strictly stricter
    // than honouring it.
    let baseline_skipped = if request.capture_baseline && durable.mutation_count > 0 {
        request.capture_baseline = false;
        Some(format!(
            "baseline capture skipped: baseline evidence must describe the state before this lineage was edited, and lineage {} already carries {} mutation(s); validated the current state instead",
            durable.lineage_id, durable.mutation_count
        ))
    } else {
        None
    };
    // Snapshot the fingerprints the recorded evidence was produced under,
    // before this run overwrites them. Reusing a prior pass is only sound when
    // the manifest, the effective policy, and the validator binaries are all
    // unchanged too — a repository scope that has not moved says nothing about
    // a validator that has.
    let prior_manifest_fingerprint = durable.manifest_fingerprint.clone();
    let prior_policy_fingerprint = durable.effective_policy_fingerprint.clone();
    let prior_environment_binding = durable.environment_binding_fingerprint.clone();
    let prior_validation_identity_fingerprint = durable.validation_identity_fingerprint.clone();
    durable.repository_fingerprint = repository_fingerprint.clone();
    durable.validated_repository_fingerprint = None;
    durable.status = "blocked".to_string();
    durable.reason = "validation started but has not produced complete mandatory evidence".to_string();
    durable.manifest_fingerprint = manifest_fingerprint.clone();
    durable.effective_policy_fingerprint = policy_fingerprint.clone();
    // Once a new validation pass begins, no prior identity may remain marked
    // current through a crash/interruption. We already snapped it above for
    // this pass's reuse decision; publication of a new current identity occurs
    // only after the pass proves the identity stayed stable end to end.
    durable.validation_identity_fingerprint = None;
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
    let requested_ids = request.command_ids.iter().cloned().collect::<HashSet<_>>();
    let known_ids = manifest.commands.iter().map(|command| command.id.clone()).collect::<HashSet<_>>();
    let unknown = requested_ids.difference(&known_ids).cloned().collect::<Vec<_>>();
    if !unknown.is_empty() {
        return Err(ToolLoopError::new("validation_command_unknown", None, false)
            .detail("commandIds", json!(unknown)));
    }
    // `mandatory` states that a command must PASS before completion, not that
    // it must RUN on every request. Treating the two as the same thing made
    // every call an unconditional full sweep: `command_applies` was consulted
    // only for optional commands, so `runWhen` globs and `include_full_suite`
    // were dead for every mandatory one, and a Rust-only edit still paid for
    // the frontend build and both full suites.
    //
    // A mandatory command is selected when its own dependency scope has moved
    // since it last passed. That reuses the fingerprint the completion gate
    // already reads, so the two cannot disagree; it ignores caller-supplied
    // `changedFiles`, which is model-authored and unverifiable; and a command
    // that never ran has no recorded fingerprint, so it always runs. There is
    // no way to skip into a green state.
    let manifest_mandatory = manifest
        .commands
        .iter()
        .filter(|command| command.mandatory)
        .collect::<Vec<_>>();
    let current_environment_binding = environment_binding_fingerprint(root, &manifest_mandatory);
    let validation_additional_roots =
        crate::workspace_assignment::effective_additional_writable_scopes_for_session(paths, session_key);
    let mandatory_reuse_safety = manifest_mandatory
        .iter()
        .map(|command| {
            let cwd = resolve_inside_root_with_additional(
                root,
                command.cwd.as_deref().unwrap_or("."),
                &validation_additional_roots,
            )?;
            Ok::<_, ToolLoopError>((
                command.id.clone(),
                validation_reuse_safety_for_command(
                    &validation_identity_at_start,
                    command,
                    &cwd,
                ),
            ))
        })
        .collect::<Result<BTreeMap<_, _>, ToolLoopError>>()?;
    let mandatory_reuse_safe = mandatory_reuse_safety.values().all(ValidationReuseSafety::is_reusable);
    // Prior evidence is reusable only if everything it was conditioned on still
    // holds. If the manifest, policy, or validator binaries moved, every
    // recorded pass is void and every mandatory command runs again.
    let mut already_current = Vec::new();
    let mut selected = Vec::new();
    for command in &manifest.commands {
        let applies = if command.mandatory {
            let expected = command_scope_fingerprint(root, command)?;
            let reuse_safety = mandatory_reuse_safety
                .get(&command.id)
                .expect("every mandatory manifest command has a reuse decision");
            let current = validation_scope_reuse_allowed(
                &prior_manifest_fingerprint,
                &manifest_fingerprint,
                &prior_policy_fingerprint,
                &policy_fingerprint,
                &prior_environment_binding,
                &current_environment_binding,
                prior_validation_identity_fingerprint.as_deref(),
                validation_identity_fingerprint_at_start.as_deref(),
                reuse_safety,
            )
                && durable.validated_scope_fingerprints.get(&command.id) == Some(&expected);
            if current {
                already_current.push(command.id.clone());
            }
            !current
        } else {
            command_applies(command, &request)
        };
        if applies || request.command_ids.iter().any(|id| id == &command.id) {
            selected.push(command);
        }
    }
    // Reuse narrows a run; it never empties one. A `validate_project` call is a
    // request for fresh evidence, so a report in which nothing executed must not
    // come back "passed" — that would let a caller believe it verified when it
    // ran nothing, and would leave a stale pass standing over a validator that
    // has since broken. When no scope moved, the mandatory set runs in full.
    if selected.is_empty() {
        already_current.clear();
        selected.extend(manifest.commands.iter().filter(|command| command.mandatory));
    }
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
                "reason": if already_current.contains(&command.id) {
                    "already_current_for_this_scope"
                } else if command.scope == ValidationScope::FullSuite && !request.include_full_suite {
                    "full_suite_not_requested"
                } else {
                    "trigger_not_matched"
                }
            }));
        }
    }

    // One pass. The three-attempt retry existed to prove no file moved while a
    // command ran, but nothing can move one: the agent runs a command and waits
    // for it, and the tool caches that used to churn here are no longer inside
    // the fingerprint. So the check re-read the tree to confirm nothing had
    // happened, three times, and on the third discarded every command's
    // evidence and returned an unretryable error for a condition that is by
    // definition transient.
    //
    // If something does move — you editing in your own editor mid-run — it is
    // reported, and the pass is simply not recorded as verifying this state.
    // The results still come back; the bookkeeping entry that would have been
    // wrong is the only thing withheld, and the next call sees the new state
    // anyway because the fingerprint reads the filesystem.
    let pass_repository = repository_tree_hash(root)?;
    let pass_environment = environment_binding_fingerprint(root, &selected);
    let mut commands = Vec::new();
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
            Err(mut error) => {
                // An error that reaches this point with no established cause
                // is an internal/unknown failure, not a command failure: the
                // command may never have launched, so exit semantics do not
                // exist for it.
                if !error.details.contains_key("failureCause") {
                    error
                        .details
                        .insert("failureCause".to_string(), json!(ValidationFailureCause::Unknown));
                }
                durable.status = "blocked".to_string();
                durable.reason = format!("mandatory validation command {} could not complete: {error}", command.id);
                durable.commands = commands;
                durable.updated_at = Utc::now().to_rfc3339();
                let _ = persist_validation_state(paths, root, &durable);
                return Err(error);
            }
        };
        let key = baseline_key(command, &raw.pre_environment_fingerprint);
        let baseline = if raw.reuse_safety.is_reusable() {
            durable.baselines.get(&key).cloned()
        } else {
            // A legacy baseline may have been recorded before the command's
            // semantic envelope was known. Do not retain it as an apparent
            // reusable claim for a command whose current decision is no-reuse.
            durable.baselines.remove(&key);
            None
        };
        commands.push(classify_validation_evidence(
            command,
            &request,
            baseline.as_ref(),
            &durable.lineage_id,
            raw,
        ));
    }
    let final_repository_fingerprint = repository_tree_hash(root)?;
    let environment = environment_binding_fingerprint(root, &selected);
    let final_validation_identity = resolve_validation_identity_for_root(paths, session_key, root);
    let validation_identity_settled = validation_identities_match(
        &validation_identity_at_start,
        &final_validation_identity,
    ) && commands.iter().all(|result| {
        validation_identities_match(&validation_identity_at_start, &result.worker_identity)
    });
    let workspace_settled = final_repository_fingerprint == pass_repository
        && environment == pass_environment
        && validation_identity_at_start.background_writes_settled()
        && final_validation_identity.background_writes_settled()
        && validation_identity_settled;

    if request.capture_baseline {
        for result in &commands {
            if result.reuse_safety.is_reusable()
                && matches!(result.outcome, VerificationOutcomeStatus::Failed)
            {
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
                        validation_identity_fingerprint:
                            result.worker_identity.reuse_fingerprint(),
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
    } else if commands.is_empty() {
        "blocked"
    } else if !workspace_settled {
        // The results are real and are returned; what is withheld is the claim
        // that they describe the state now on disk, because something moved
        // while they ran. Not an error: nothing is lost and a rerun is free to
        // succeed once the workspace is still.
        "unsettled"
    } else if !mandatory_failures.is_empty() {
        "failed"
    } else {
        "passed"
    };
    let final_environment_binding = environment_binding_fingerprint(root, &mandatory_commands);
    let final_manifest_fingerprint = validation_manifest_fingerprint(root)?.unwrap_or_default();
    durable.repository_fingerprint = final_repository_fingerprint.clone();
    durable.manifest_fingerprint = final_manifest_fingerprint.clone();
    durable.environment_fingerprint = environment.clone();
    durable.environment_binding_fingerprint = final_environment_binding.clone();
    durable.validation_identity_fingerprint = if validation_identity_settled && mandatory_reuse_safe {
        final_validation_identity.reuse_fingerprint()
    } else {
        None
    };
    durable.status = status.to_string();
    durable.reason = match status {
        "passed" if mandatory_reuse_safe => "all configured mandatory validation commands produced current evidence for one stable state".to_string(),
        "passed" => "all configured mandatory validation commands produced current evidence for one stable state; reusable validation evidence was withheld because a command depends on un-fingerprintable mutable external state".to_string(),
        "failed" => "one or more mandatory validation commands failed".to_string(),
        "unsettled" if !final_validation_identity.background_writes_settled() =>
            "commands completed, but overlapping or unbounded background writes are active or unverified; results do not certify the current workspace".to_string(),
        "unsettled" => if validation_identity_settled {
            "commands completed, but the workspace changed while they ran, so their results are not recorded as verifying the current state".to_string()
        } else {
            "commands completed, but the validation identity changed while they ran, so their results are not recorded as verifying the successor state".to_string()
        },
        _ if request.capture_baseline => "baseline evidence captured; baseline capture is not completion approval".to_string(),
        _ => "no validation command produced completion evidence".to_string(),
    };
    durable.validated_repository_fingerprint =
        (status == "passed" && mandatory_reuse_safe).then(|| final_repository_fingerprint.clone());
    if !validation_identity_settled {
        // A lease/target/result/environment/backend identity change invalidates
        // every scoped pass, including commands skipped earlier in this run.
        // Source-scope independence cannot make evidence portable across a
        // different execution identity.
        durable.validated_scope_fingerprints.clear();
    }
    // Record a scope fingerprint per mandatory command that actually ran and
    // passed. Commands that were skipped this run keep whatever entry they
    // already held — that is the point of scoping, since their files may not
    // have moved — while failures leave no entry and stay blocking.
    for result in commands.iter().filter(|result| result.mandatory) {
        // An unsettled workspace records nothing: a scope fingerprint is a
        // claim that this evidence describes these exact files, and that is
        // the one claim a mid-run change makes untrue.
        if !workspace_settled {
            durable.validated_scope_fingerprints.remove(&result.id);
            continue;
        }
        if !result.reuse_safety.is_reusable() {
            durable.validated_scope_fingerprints.remove(&result.id);
            continue;
        }
        let Some(command) = mandatory_commands
            .iter()
            .copied()
            .find(|command| command.id == result.id)
        else {
            continue;
        };
        if matches!(result.outcome, VerificationOutcomeStatus::Passed) {
            durable
                .validated_scope_fingerprints
                .insert(command.id.clone(), command_scope_fingerprint(root, command)?);
        } else {
            durable.validated_scope_fingerprints.remove(&command.id);
        }
    }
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
        "baselineSkippedReason": baseline_skipped,
        "workspaceSettled": workspace_settled,
        "validationIdentitySettled": validation_identity_settled,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_doctor_exposes_session_only_path_free_flint_phase_timings() {
        let root = temp_root();
        let paths = crate::paths::CodeDwellerPaths::for_data_root(root.clone());
        fs::create_dir_all(&paths.logs).unwrap();
        let event = |session: &str| serde_json::json!({
            "type": "flintLaunchStageTiming",
            "sessionId": session,
            "timestamp": "2026-10-09T03:43:31-04:00",
            "totalMs": 70781,
            "outcome": "returned_output",
            "command": "SECRET_CMD",
            "workspaceRoot": "SECRET_PATH",
            "stages": [
                {"stage": "durable_permit_and_capacity", "elapsedMs": 22331, "secret": "SECRET_STAGE"},
                {"stage": "ATTACKER_CONTROLLED", "elapsedMs": 1234}
            ]
        });
        fs::write(
            crate::execution_stream::current_daily_log_path(&paths),
            format!("{}\n{}\n{}\n{}\n",
                event("sess-requester"),
                event("sess-other"),
                serde_json::json!({
                    "type": "workspaceSourceMutationEpoch",
                    "sessionId": "sess-requester",
                    "workspaceId": "workspace-abcd",
                    "phase": "opened",
                    "sourceRevision": 12,
                    "command": "SECRET_CMD",
                    "secret": "SECRET_EPOCH",
                }),
                serde_json::json!({
                    "type": "workspaceSourceMutationEpoch",
                    "sessionId": "sess-other",
                    "workspaceId": "workspace-other",
                    "phase": "closed",
                    "sourceRevision": 14,
                    "secret": "OTHER_SECRET",
                }),
            ),
        ).unwrap();
        let view = flint_launch_timings_for_session(&paths, "sess-requester");
        let (all_timings, source_epochs, status) =
            flint_launch_timing_projection(&paths, "sess-requester");
        assert_eq!(status, "measured");
        assert_eq!(all_timings, view);
        assert_eq!(view.len(), 1);
        assert_eq!(view[0]["totalMs"], 70781);
        assert_eq!(view[0]["stages"][0]["elapsedMs"], 22331);
        assert_eq!(view[0]["stages"].as_array().unwrap().len(), 1);
        let rendered = serde_json::to_string(&view).unwrap();
        assert!(!rendered.contains("SECRET"));
        assert!(!rendered.contains("ATTACKER_CONTROLLED"));
        assert!(!rendered.contains("sess-other"));
        assert_eq!(source_epochs.len(), 1);
        assert_eq!(source_epochs[0]["sourceRevision"], 12);
        assert_eq!(source_epochs[0]["phase"], "opened");
        let epoch_text = serde_json::to_string(&source_epochs).unwrap();
        assert!(!epoch_text.contains("SECRET"));
        assert!(!epoch_text.contains("sess-other"));
        assert!(flint_launch_timings_for_session(&paths, "unscoped").is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn runtime_doctor_reads_recent_historical_session_without_exposing_other_sessions() {
        let root = temp_root();
        let paths = crate::paths::CodeDwellerPaths::for_data_root(root.clone());
        fs::create_dir_all(&paths.logs).unwrap();
        let previous_day = chrono::Local::now().date_naive() - chrono::Duration::days(1);
        let previous_log = paths.logs.join(format!("execution-{}.log", previous_day.format("%Y-%m-%d")));
        fs::write(&previous_log, format!(
            "{}\n{}\n",
            serde_json::json!({"type":"flintLaunchStageTiming","sessionId":"sess-older","totalMs":70781,"outcome":"returned_output","command":"SECRET_OLDER","stages":[{"stage":"git_authority","elapsedMs":7123}]}),
            serde_json::json!({"type":"flintLaunchStageTiming","sessionId":"sess-other","totalMs":12345,"outcome":"returned_output","command":"SECRET_OTHER","stages":[{"stage":"git_authority","elapsedMs":12000}]})
        )).unwrap();
        let (timings, _, status) = flint_launch_timing_projection(&paths, "sess-older");
        assert_eq!(status, "measured");
        assert_eq!(timings.len(), 1);
        assert_eq!(timings[0]["stages"][0]["elapsedMs"], 7123);
        let output = serde_json::to_string(&timings).unwrap();
        assert!(!output.contains("SECRET"));
        assert!(!output.contains("sess-other"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn runtime_doctor_differentiates_missing_logs_from_no_matching_launch() {
        let root = temp_root();
        let paths = crate::paths::CodeDwellerPaths::for_data_root(root.clone());
        fs::create_dir_all(&paths.logs).unwrap();
        let (_, _, missing) = flint_launch_timing_projection(&paths, "sess-missing");
        assert_eq!(missing, "no_retained_daily_logs");
        fs::write(crate::execution_stream::current_daily_log_path(&paths),
            r#"{"type":"unrelated","sessionId":"sess-missing"}"#).unwrap();
        let (_, _, no_match) = flint_launch_timing_projection(&paths, "sess-missing");
        assert_eq!(no_match, "no_matching_records");
        fs::remove_dir_all(root).unwrap();
    }

    fn temp_root() -> PathBuf {
        let root = std::env::temp_dir().join(format!("codedweller-tool-loop-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn execution_authority_fingerprint_ignores_additive_permission_store_changes() {
        let root = temp_root();
        let workspace = root.join("workspace");
        fs::create_dir_all(&workspace).unwrap();
        let paths = test_paths(&root, &workspace);

        let before = execution_authority_policy_fingerprint(&paths);
        fs::write(paths.config.join("permissions.json"), br#"{"sequence":1}"#).unwrap();
        assert_eq!(
            execution_authority_policy_fingerprint(&paths),
            before,
            "standing grants/allow counters must not stale already-admitted execution"
        );

        fs::write(
            paths.config.join("protected-boundary-policy.json"),
            br#"{"revision":2}"#,
        )
        .unwrap();
        assert_ne!(
            execution_authority_policy_fingerprint(&paths),
            before,
            "true protected-policy changes remain part of execution authority"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn replace_staged_replaces_existing_destination() {
        let root = temp_root();
        let staged = root.join("replacement.staged");
        let target = root.join("target.txt");
        fs::write(&staged, b"replacement").unwrap();
        fs::write(&target, b"original").unwrap();

        replace_staged(&staged, &target).unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"replacement");
        assert!(!staged.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn replace_staged_supports_long_windows_paths() {
        let root = tempfile::tempdir().unwrap();
        let parent = root.path().join(format!("codedweller-tool-loop-{}", Uuid::new_v4()))
            .join("extra-long-test-parent-to-cross-the-classic-windows-path-limit")
            .join("data").join("cache").join("tool-loop").join("validation");
        fs::create_dir_all(&parent).unwrap();
        let destination = parent.join(format!("{}.json", "a".repeat(64)));
        let staged = temp_path_for(&destination);
        assert!(staged.as_os_str().len() > 260, "fixture must exceed MAX_PATH");
        fs::write(&staged, b"staged").unwrap();
        fs::write(&destination, b"old").unwrap();
        replace_staged(&staged, &destination).unwrap();
        assert_eq!(fs::read(&destination).unwrap(), b"staged");
        assert!(!staged.exists());
    }

    /// A workspace root on a different volume than the transaction store, or
    /// `None` when this machine only has one volume.
    fn cross_volume_root() -> Option<PathBuf> {
        let store_volume = std::env::temp_dir().components().next()?.as_os_str().to_owned();
        let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        if manifest.components().next()?.as_os_str() == store_volume {
            return None;
        }
        let root = manifest
            .join("target")
            .join(format!("codedweller-crossvol-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        Some(root)
    }

    fn test_paths(base: &Path, root: &Path) -> crate::paths::CodeDwellerPaths {
        let paths = crate::paths::CodeDwellerPaths::from_roots(
            base.join("data"),
            "test".into(),
            root.to_path_buf(),
        );
        paths.ensure_directories().unwrap();
        #[cfg(windows)]
        if crate::sandbox_account::canonical_launch_state_available_for_test() {
            crate::sandbox_account::mirror_canonical_launch_state_for_test(&paths.data_root)
                .expect("mirror canonical sandbox launch binding into validation fixture");
        }
        paths
    }

    /// Copy only the canonical account binding and DPAPI credential into a
    /// disposable fixture, then bind that copy to a fresh fixture identity.
    ///
    /// The account SID, generations, and encrypted credential remain the
    /// canonical provisioned values; only the test installation identity is
    /// changed. Shared-toolchain ACL reconciliation is bypassed through a
    /// data-root-scoped test sentinel because these tests do not own or test
    /// physical toolchain ACLs.
    #[cfg(windows)]
    fn prepare_fixture_local_canonical_launch_state(target_data_root: &Path) {
        let source = crate::sandbox_account::canonical_test_sandbox_root()
            .expect("strict validation fixture requires a canonical sandbox root");
        let source_record = crate::sandbox_account::load_sandbox_record(&source)
            .expect("read canonical sandbox record for strict validation fixture")
            .expect("canonical sandbox record is required for strict validation fixture");
        let _source_credential = crate::sandbox_account::load_sandbox_credential(
            &source,
            &source_record,
        )
        .expect("canonical sandbox credential is required for strict validation fixture");

        fs::create_dir_all(target_data_root).unwrap();
        fs::copy(
            source.join("installation-id"),
            target_data_root.join("installation-id"),
        )
        .expect("copy canonical installation identity into strict validation fixture");
        fs::copy(
            crate::sandbox_account::sandbox_record_path(&source),
            crate::sandbox_account::sandbox_record_path(target_data_root),
        )
        .expect("copy canonical sandbox record into strict validation fixture");
        fs::copy(
            crate::sandbox_account::sandbox_credential_path(&source),
            crate::sandbox_account::sandbox_credential_path(target_data_root),
        )
        .expect("copy canonical sandbox credential into strict validation fixture");

        let fixture_installation_id = Uuid::new_v4().to_string();
        fs::write(
            target_data_root.join("installation-id"),
            format!("{fixture_installation_id}\n"),
        )
        .expect("bind strict validation fixture to a unique installation identity");
        for path in [
            crate::sandbox_account::sandbox_record_path(target_data_root),
            crate::sandbox_account::sandbox_credential_path(target_data_root),
        ] {
            let bytes = fs::read(&path).expect("read copied strict validation binding");
            let mut document: Value =
                serde_json::from_slice(&bytes).expect("decode copied strict validation binding");
            document["installationId"] = json!(fixture_installation_id);
            fs::write(
                &path,
                serde_json::to_vec_pretty(&document)
                    .expect("encode copied strict validation binding"),
            )
            .expect("persist fixture-local strict validation binding");
        }

        let fixture_record = crate::sandbox_account::load_sandbox_record(target_data_root)
            .expect("read fixture-local sandbox record")
            .expect("fixture-local sandbox record is required");
        assert_eq!(fixture_record.account_sid, source_record.account_sid);
        assert_eq!(fixture_record.account_generation, source_record.account_generation);
        crate::sandbox_account::load_sandbox_credential(target_data_root, &fixture_record)
            .expect("fixture-local copied credential must remain bound and decryptable");
        let bypass =
            crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(
                target_data_root,
            );
        fs::write(&bypass, b"test-only\n")
            .expect("enable fixture-local shared-toolchain reconciliation bypass");
        crate::sandbox_account::ensure_provisioned_for_canonical_launch(target_data_root)
            .expect("strict validation fixture must validate the copied launch binding");
    }

    #[cfg(windows)]
    #[test]
    fn strict_validation_fixture_bypasses_shared_toolchain_acl_reconciliation() {
        let fixture = tempfile::tempdir().unwrap();
        let data_root = fixture.path().join("data");

        prepare_fixture_local_canonical_launch_state(&data_root);

        let bypass = crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(
            &data_root,
        );
        assert!(bypass.is_file());
        let local_ledger = data_root
            .join("sandbox-shared-toolchain-access.json");
        assert!(
            !local_ledger.exists(),
            "strict validation fixture must not create a fixture ledger or touch physical ACLs"
        );
    }

    #[cfg(windows)]
    #[test]
    fn validation_fingerprint_and_launch_use_the_same_fresh_path() {
        if std::env::var_os("CDW_TEST_VALIDATION_DISCOVERY_CHILD").is_some() {
            let root = tempfile::tempdir().unwrap();
            let launch = resolve_strict_executable("whoami.exe", root.path()).unwrap().canonicalize().unwrap();
            assert_eq!(resolve_validation_executable(root.path(), "whoami.exe"), Some(launch),
                "a registry-discovered executable must be fingerprinted instead of recorded as missing");
            return;
        }
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        crate::windows_spawn::mark_no_window(&mut child);
        let output = child.args(["--exact", "tool_loop::tests::validation_fingerprint_and_launch_use_the_same_fresh_path", "--nocapture"])
            .env("PATH", "").env("CDW_TEST_VALIDATION_DISCOVERY_CHILD", "1").output().unwrap();
        assert!(output.status.success(), "{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    }

    /// F3: validation launches only for an authoritative execution owner, and
    /// Main, shared, and private owners all use the same strict
    /// assigned-workspace backend. Validation selection, cache, and evidence
    /// tests therefore validate as a bound Main session on their own root.
    fn bound_main_validation_owner(
        paths: &crate::paths::CodeDwellerPaths,
        root: &Path,
    ) -> String {
        let session = format!("sess-validation-main-{}", Uuid::new_v4().simple());
        crate::sessions::ensure_session(paths, &session, "Main").unwrap();
        crate::sessions::set_session_workspace_root_raw(
            paths,
            &session,
            Some(root.to_string_lossy().to_string()),
        )
        .unwrap();
        crate::workspace_assignment::bind_session_for_project_operation(
            paths,
            &session,
            None,
            crate::workspace_assignment::ProjectOperation::MainTurn,
        )
        .unwrap()
        .expect("a foreground Main turn on a selected root binds its workspace");
        session
    }

    #[test]
    fn validation_write_windows_disable_reuse_and_bind_complete_intervals() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("workspace");
        fs::create_dir_all(&root).unwrap();
        let paths = crate::paths::CodeDwellerPaths::for_data_root(temp.path().join("data"));
        let before = resolve_validation_identity_for_root(&paths, "unscoped", &root);
        assert!(before.reuse_fingerprint().is_some());
        crate::worker_execution::background_writes::begin(
            &paths, "service", crate::worker_execution::background_writes::Scope::Unbounded,
        ).unwrap();
        let during = resolve_validation_identity_for_root(&paths, "unscoped", &root);
        assert!(during.reuse_fingerprint().is_none());
        assert!(during.reuse_disabled_reasons.iter().any(|reason| reason.contains("background")));
        crate::worker_execution::background_writes::finish(&paths, "service").unwrap();
        let after = resolve_validation_identity_for_root(&paths, "unscoped", &root);
        assert!(after.reuse_fingerprint().is_some());
        assert!(!validation_identities_match(&before, &after));
    }

    #[test]
    fn validation_write_evidence_corruption_prevents_reusable_identity() {
        let temp = tempfile::tempdir().unwrap();
        let paths = crate::paths::CodeDwellerPaths::for_data_root(temp.path().join("data"));
        let directory = crate::worker_execution::execution_owners_root(&paths).join("write-windows");
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("ledger.json"), b"broken").unwrap();
        let identity = resolve_validation_identity_for_root(&paths, "unscoped", temp.path());
        assert!(identity.reuse_fingerprint().is_none());
        assert!(identity.reuse_disabled_reasons.iter().any(|reason| reason.contains("background")));
    }

    fn validation_identity_for_test(generation: &str, reuse_safe: bool) -> ValidationWorkerIdentity {
        ValidationWorkerIdentity {
            background_writes: None,
            execution_owner_session_id: Some("worker-1".to_string()),
            workspace_id: Some("ws-worker-1".to_string()),
            workspace_incarnation: Some("inc-worker-1".to_string()),
            assignment_revision: Some(5),
            execution_assignment_fingerprint: Some("a".repeat(64)),
            effective_root: Some("E:/project".to_string()),
            environment_identity: Some("ws-worker-1:inc-worker-1".to_string()),
            permission_state_fingerprint: Some("b".repeat(64)),
            backend_policy_revision: Some(1),
            worker_run_session_id: Some("worker-1".to_string()),
            capability_lease_revision: Some(7),
            bound_target: Some(json!({
                "effectiveWorkspaceRoot": "E:/project",
                "repositoryRoot": "E:/project",
                "selectedRelativeScope": null,
                "projectId": "project-1",
            })),
            worker_result_revision: Some(3),
            worker_result_candidate: Some(json!({
                "baselineCommitOid": "baseline-a",
                "baselineTreeOid": "baseline-tree-a",
                "candidateCommitOid": "candidate-a",
                "candidateTreeOid": "candidate-tree-a",
                "candidateRef": "refs/codedweller/worker-1/head",
            })),
            candidate_revision: Some("worker-result:3".to_string()),
            candidate_baseline: Some("baseline-a".to_string()),
            candidate_head: Some("candidate-a".to_string()),
            environment_policy: Some("automatic_bounded".to_string()),
            environment_state: Some("prepared".to_string()),
            environment_generation: Some(generation.to_string()),
            preparation_revision: Some(11),
            capture_quality: Some("coordinated".to_string()),
            fallout_disposition: Some("none".to_string()),
            backend_profile: Some(json!({
                "kind": "strict_workspace_restricted_token",
                "route": "validation",
                "processTreeOwned": true,
                "workerWriteBoundary": true,
                "networkEnforced": false,
            })),
            preparation_failure_cause: None,
            reuse_safe,
            reuse_disabled_reasons: if reuse_safe {
                Vec::new()
            } else {
                vec!["preparation revision is unknown".to_string()]
            },
        }
    }

    #[cfg(windows)]
    #[test]
    fn resolve_inside_root_handles_windows_verbatim_and_unprefixed_equivalence() {
        let tmp = temp_root();
        let root = tmp.join("project");
        fs::create_dir_all(&root).unwrap();

        let root_str = root.to_string_lossy();
        let verbatim_root_str = format!(r"\\?\{root_str}");
        let verbatim_root = PathBuf::from(&verbatim_root_str);

        // 1. Unprefixed candidate relative/absolute against verbatim root
        let raw_unprefixed = root.join("file.md").to_string_lossy().to_string();
        let res1 = resolve_inside_root(&verbatim_root, &raw_unprefixed);
        assert!(res1.is_ok(), "unprefixed candidate under verbatim root must succeed");

        // 2. Verbatim candidate against unprefixed root
        let raw_verbatim = format!(r"\\?\{raw_unprefixed}");
        let res2 = resolve_inside_root(&root, &raw_verbatim);
        assert!(res2.is_ok(), "verbatim candidate under unprefixed root must succeed");

        // 3. Sibling prefix must be rejected
        let sibling_raw = format!("{root_str}_evil\\file.md");
        let res_sibling = resolve_inside_root(&root, &sibling_raw);
        assert!(res_sibling.is_err(), "sibling directory prefix must be rejected");

        // 4. Parent traversal escape must be rejected
        let escape_raw = format!("{root_str}\\..\\escape.md");
        let res_escape = resolve_inside_root(&root, &escape_raw);
        assert!(res_escape.is_err(), "parent traversal escape must be rejected");

        // 5. Non-existing file under contained parent
        let res_nonexistent = resolve_inside_root(&root, "new_sub/new_file.txt");
        assert!(res_nonexistent.is_ok(), "non-existent path under contained parent must succeed");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[cfg(windows)]
    #[test]
    fn resolve_inside_root_returns_the_junction_target_identity_it_approved() {
        let tmp = temp_root();
        let root = tmp.join("project");
        let nested = root.join("a").join("b");
        fs::create_dir_all(&nested).unwrap();
        let junction = root.join("link");
        let mut command = std::process::Command::new("cmd");
        crate::windows_spawn::mark_no_window(&mut command);
        let status = command
            .args([
                "/c",
                "mklink",
                "/J",
                junction.to_string_lossy().as_ref(),
                nested.to_string_lossy().as_ref(),
            ])
            .status()
            .unwrap();
        assert!(status.success(), "test junction must be created");

        let nested_file = nested.join("file.md");
        fs::write(&nested_file, "inside").unwrap();
        let candidate = junction.join("file.md");
        let resolved =
            resolve_inside_root(&root, candidate.to_string_lossy().as_ref()).unwrap();
        assert_eq!(
            resolved,
            nested_file.canonicalize().unwrap(),
            "execution path must be the same filesystem-resolved path approved for containment"
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn resolve_inside_root_rejects_sibling_prefix() {
        let tmp = temp_root();
        let root = tmp.join("project");
        fs::create_dir_all(&root).unwrap();
        let sibling = tmp.join("project_evil").join("file.md");
        assert!(resolve_inside_root(&root, sibling.to_string_lossy().as_ref()).is_err());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn resolve_inside_root_rejects_parent_traversal() {
        let tmp = temp_root();
        let root = tmp.join("project");
        fs::create_dir_all(&root).unwrap();
        assert!(resolve_inside_root(&root, "../escape.md").is_err());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn resolve_inside_root_allows_nonexistent_contained_descendant() {
        let tmp = temp_root();
        let root = tmp.join("project");
        fs::create_dir_all(&root).unwrap();
        let resolved = resolve_inside_root(&root, "new_sub/new_file.txt").unwrap();
        assert_eq!(
            resolved,
            root.canonicalize()
                .unwrap()
                .join("new_sub")
                .join("new_file.txt")
        );
        let _ = fs::remove_dir_all(&tmp);
    }

    /// Seed a pass that is current for `owner`'s validation identity.
    fn seed_current_validation_pass(
        paths: &crate::paths::CodeDwellerPaths,
        root: &Path,
        owner: &str,
    ) {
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
            validated_scope_fingerprints: load_validation_manifest(root)
                .map(|manifest| {
                    manifest
                        .commands
                        .iter()
                        .filter(|command| command.mandatory)
                        .map(|command| {
                            (
                                command.id.clone(),
                                command_scope_fingerprint(root, command).unwrap(),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default(),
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
            validation_identity_fingerprint:
                resolve_validation_identity_for_root(paths, owner, root).reuse_fingerprint(),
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

    /// A stray LF in a CRLF file used to lock the native editor out of that
    /// file for good, pushing every later edit into raw shell. The edit now
    /// applies and repairs the strays, reporting what it repaired.
    #[test]
    fn mixed_line_endings_are_repaired_to_the_dominant_ending() {
        let root = temp_root();
        let path = root.join("sample.txt");
        // CRLF dominant, with two strays of the damage this repairs.
        fs::write(&path, b"alpha\r\nbeta\r\nstray\ngamma\r\nlast\n").unwrap();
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
        let normalized = results.files[0].line_ending_normalized.unwrap();
        assert_eq!(normalized.from, LineEnding::Mixed);
        assert_eq!(normalized.to, LineEnding::Crlf);
        assert_eq!(normalized.normalized_lines, 2);
        // The edit landed and every stray is gone, so the next edit is not
        // pushed out of the native path all over again.
        let written = fs::read(&path).unwrap();
        assert_eq!(written, b"alpha\r\nBETA\r\nstray\r\ngamma\r\nlast\r\n");
        assert_eq!(plan_line_ending(std::str::from_utf8(&written).unwrap()).detected, LineEnding::Crlf);
        let _ = fs::remove_dir_all(root);
    }

    /// An LF-dominant file with stray CRLFs resolves the other way — the
    /// repair follows the file, not a hardcoded platform default.
    #[test]
    fn mixed_line_endings_follow_the_dominant_ending_when_lf_wins() {
        let root = temp_root();
        let path = root.join("sample.txt");
        fs::write(&path, b"alpha\nbeta\nstray\r\ngamma\n").unwrap();
        let patch = FilePatch {
            path: "sample.txt".to_string(),
            expected_base: None,
            hunks: vec![PatchHunk {
                old_text: "alpha\n".to_string(),
                new_text: "ALPHA\n".to_string(),
                occurrence: None,
            }],
        };
        let transaction_store = root.join("transactions");
        let results = apply_file_patches(&root, &transaction_store, vec![patch]).unwrap();
        assert_eq!(results.files[0].line_ending, LineEnding::Lf);
        assert_eq!(results.files[0].line_ending_normalized.unwrap().to, LineEnding::Lf);
        assert_eq!(fs::read(&path).unwrap(), b"ALPHA\nbeta\nstray\ngamma\n");
        let _ = fs::remove_dir_all(root);
    }

    /// Clean files must not be reported as repaired.
    #[test]
    fn consistent_line_endings_report_no_normalization() {
        let root = temp_root();
        let path = root.join("sample.txt");
        fs::write(&path, b"alpha\r\nbeta\r\n").unwrap();
        let patch = FilePatch {
            path: "sample.txt".to_string(),
            expected_base: None,
            hunks: vec![PatchHunk {
                old_text: "alpha\n".to_string(),
                new_text: "ALPHA\n".to_string(),
                occurrence: None,
            }],
        };
        let transaction_store = root.join("transactions");
        let results = apply_file_patches(&root, &transaction_store, vec![patch]).unwrap();
        assert!(results.files[0].line_ending_normalized.is_none());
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
    fn base_tokens_are_opaque_session_and_path_bound_and_preserve_stale_checks() {
        let root = temp_root();
        let first = root.join("first.txt");
        let second = root.join("second.txt");
        fs::write(&first, "before\n").unwrap();
        fs::write(&second, "other\n").unwrap();

        let identity = file_identity(&first).unwrap();
        let token = issue_file_base_token("sess-a", &first, &identity);
        assert!(token.starts_with("base:"));
        assert!(!token.contains(&identity.sha256));

        assert_eq!(
            resolve_file_base_token("sess-a", &first, &token).unwrap(),
            identity
        );
        assert_eq!(
            resolve_model_file_base_token(
                "sess-a",
                &first,
                "{{secret:tok-model-redacted-base}}"
            )
            .unwrap(),
            identity,
            "a model's secret-placeholder rewrite must recover the host-issued read binding"
        );
        assert_eq!(
            resolve_model_file_base_token("sess-a", &first, "base:not-a-real-token")
                .unwrap_err()
                .code,
            "invalid_base_token",
            "a real-looking but invalid base token must remain strict"
        );
        assert_eq!(
            resolve_file_base_token("sess-b", &first, &token)
                .unwrap_err()
                .code,
            "invalid_base_token"
        );
        assert_eq!(
            resolve_file_base_token("sess-a", &second, &token)
                .unwrap_err()
                .code,
            "invalid_base_token"
        );

        fs::write(&first, "changed externally\n").unwrap();
        let actual = file_identity(&first).unwrap();
        let expected = resolve_file_base_token("sess-a", &first, &token).unwrap();
        assert_eq!(
            check_expected_base(&first, &actual, Some(&expected))
                .unwrap_err()
                .code,
            "stale_base"
        );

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
    fn patch_commits_when_transaction_store_is_on_another_volume() {
        let Some(root) = cross_volume_root() else {
            return;
        };
        let store = temp_root().join("transactions");
        let path = root.join("sample.txt");
        fs::write(&path, "one\n").unwrap();
        let patch = FilePatch {
            path: "sample.txt".to_string(),
            expected_base: None,
            hunks: vec![PatchHunk { old_text: "one".into(), new_text: "ONE".into(), occurrence: None }],
        };
        apply_file_patches(&root, &store, vec![patch]).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "ONE\n");
        let leftovers = fs::read_dir(&root)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().contains("codedweller-"))
            .count();
        assert_eq!(leftovers, 0, "staging artifacts were left beside the target");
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
        assert!(directory.join("journal.json").exists());
        assert!(error.details["restorationErrors"]
            .as_object()
            .unwrap()
            .values()
            .any(|value| value.as_str().is_some_and(|message| message.contains("ambiguous"))));
        // The legacy irreversible deletion marker is recognized without a
        // schema migration. A partial directory never goes through rollback.
        let removal_directory = root.join("transactions").join("legacy-remove");
        fs::create_dir_all(&removal_directory).unwrap();
        let live_tree = root.join("live-tree");
        fs::create_dir_all(&live_tree).unwrap();
        fs::write(live_tree.join("remaining.txt"), b"keep").unwrap();
        fs::write(removal_directory.join("removed.marker"), b"recursive").unwrap();
        let mut legacy_removal = PatchTransactionJournal {
            schema_version: PATCH_TRANSACTION_SCHEMA_VERSION,
            transaction_id: "legacy-remove".into(),
            state: "committing".into(),
            created_at: now,
            updated_at: now,
            entries: vec![PatchTransactionEntry {
                target_path: live_tree.clone(),
                backup_path: None,
                staged_path: removal_directory.join("removed.marker"),
                staged_identity: None,
                original_identity: None,
                original_readonly: false,
                original_unix_mode: None,
                state: PatchTransactionEntryState::ReplacementStarted,
                committed_version: None,
            }],
            restored_paths: Vec::new(),
            unrestored_paths: Vec::new(),
            untouched_paths: Vec::new(),
        };
        let error = rollback_transaction(&removal_directory, &mut legacy_removal, "interrupted");
        assert_eq!(error.code, "irreversible_delete_abandoned");
        assert_eq!(fs::read(live_tree.join("remaining.txt")).unwrap(), b"keep");
        assert!(root.join("transaction-quarantine").join("legacy-remove").join("incident.json").exists());

        // The same recovery in the production cache layout must also be
        // available by its exact event ID in the existing Runtime Logs index.
        let paths = crate::paths::CodeDwellerPaths::for_data_root(root.join("app-data"));
        paths.ensure_directories().unwrap();
        let logged_directory = paths.cache.join("tool-loop/transactions/linked-delete");
        fs::create_dir_all(&logged_directory).unwrap();
        fs::write(logged_directory.join("removed.marker"), b"recursive").unwrap();
        let mut logged_removal = PatchTransactionJournal {
            transaction_id: "linked-delete".into(),
            entries: vec![PatchTransactionEntry {
                target_path: live_tree.clone(),
                staged_path: logged_directory.join("removed.marker"),
                ..legacy_removal.entries[0].clone()
            }],
            ..legacy_removal.clone()
        };
        let incident = quarantine_transaction(&logged_directory, Some(&mut logged_removal),
            "abandonedIrreversible", "interrupted recursive deletion");
        let event_id = incident.log_event_id.expect("incident must be logged");
        let detail = crate::logs_index::get_log_event_detail_for_paths(&paths, &event_id)
            .unwrap().expect("the exact incident is retrievable from Runtime Logs");
        assert_eq!(detail.event.event_type, "transactionRecoveryIncident");
        assert_eq!(detail.event.event_id, event_id);
        assert_eq!(detail.safe_event_fields["payload"]["reason"], "interrupted recursive deletion");
        assert_eq!(fs::read(live_tree.join("remaining.txt")).unwrap(), b"keep");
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
        assert_eq!(result.termination.reason.as_deref(), Some("timeout"));
        assert!(result.termination.tree_termination_succeeded);
        assert!(result.termination.child_reaped);
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert!(!marker.exists(), "descendant continued after timeout");
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn verbose_validation_finishes_and_preserves_descendant_work() {
        let root = temp_root();
        let marker = root.join("output-descendant-survived.txt");
        let started = root.join("output-descendant-started.txt");
        let child_script = root.join("output-child.ps1");
        let parent_script = root.join("output-parent.ps1");
        let child_path = child_script.to_string_lossy().replace('\'', "''");
        let started_path = started.to_string_lossy().replace('\'', "''");
        let marker_path = marker.to_string_lossy().replace('\'', "''");
        fs::write(
            &child_script,
            format!(
                "Set-Content -LiteralPath '{started_path}' -Value started\nSet-Content -LiteralPath '{marker_path}' -Value survived\n"
            ),
        )
        .unwrap();
        fs::write(
            &parent_script,
            format!(
                "[Console]::Out.Write(('x' * 100000))\n[Console]::Error.Write(('e' * 100000))\n$child = Start-Process -FilePath 'powershell.exe' -ArgumentList @('-NoProfile','-ExecutionPolicy','Bypass','-File','{child_path}') -PassThru -Wait -WindowStyle Hidden\nexit $child.ExitCode\n"
            ),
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
            Duration::from_secs(30),
        )
        .await
        .unwrap();
        assert!(result.stdout.truncated && result.stderr.truncated);
        assert!(result.stdout.text.len() < MAX_VALIDATION_OUTPUT_BYTES + 100);
        assert!(result.stderr.text.len() < MAX_VALIDATION_OUTPUT_BYTES + 100);
        assert!(started.exists());
        assert!(result.success);
        assert_eq!(result.exit_code, Some(0));
        assert!(!result.termination.requested);
        assert_eq!(result.termination.reason, None);
        assert!(result.termination.child_reaped);
        assert!(marker.exists(), "descendant completed after output overflow");
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn verbose_validation_preserves_real_failure_exit() {
        let root = temp_root();
        let result = run_process_bounded("powershell.exe", &[
            "-NoProfile".into(), "-Command".into(),
            "[Console]::Out.Write(('x' * 100000)); exit 7".into(),
        ], &root, Duration::from_secs(30)).await.unwrap();
        assert!(result.stdout.truncated);
        assert!(!result.success);
        assert_eq!(result.exit_code, Some(7));
        assert!(!result.termination.requested);
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn c16_immediate_descendant_is_owned_before_assignment_window() {
        let root = temp_root();
        let started = root.join("immediate-descendant-started.txt");
        let release = root.join("immediate-descendant-release.txt");
        let escaped = root.join("immediate-descendant-escaped.txt");
        let child_script = root.join("immediate-child.ps1");
        let parent_script = root.join("immediate-parent.ps1");
        let child_path = child_script.to_string_lossy().replace('\'', "''");
        let started_path = started.to_string_lossy().replace('\'', "''");
        let release_path = release.to_string_lossy().replace('\'', "''");
        let escaped_path = escaped.to_string_lossy().replace('\'', "''");
        // The descendant writes `escaped` only once the test releases it after
        // termination, so the survival check does not race its own sleep. The
        // timeout leaves room for two PowerShell startups under full-suite load.
        fs::write(
            &child_script,
            format!(
                "Set-Content -LiteralPath '{started_path}' -Value started\nwhile (-not (Test-Path -LiteralPath '{release_path}')) {{ Start-Sleep -Milliseconds 50 }}\nSet-Content -LiteralPath '{escaped_path}' -Value escaped\nStart-Sleep -Seconds 30\n"
            ),
        )
        .unwrap();
        fs::write(
            &parent_script,
            format!(
                "$null = Start-Process -FilePath 'powershell.exe' -ArgumentList @('-NoProfile','-ExecutionPolicy','Bypass','-File','{child_path}') -PassThru -WindowStyle Hidden\nwhile (-not (Test-Path -LiteralPath '{started_path}')) {{ Start-Sleep -Milliseconds 5 }}\nStart-Sleep -Seconds 60\n"
            ),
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
            Duration::from_secs(10),
        )
        .await
        .unwrap();
        assert!(started.exists(), "the immediate descendant must run before timeout");
        assert!(result.termination.requested);
        assert_eq!(result.termination.reason.as_deref(), Some("timeout"));
        assert!(result.termination.tree_termination_succeeded);
        assert!(result.termination.child_reaped);
        fs::write(&release, "release").unwrap();
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(
            !escaped.exists(),
            "an immediately spawned descendant escaped the owned process tree"
        );
        let _ = fs::remove_dir_all(root);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn validation_waiters_share_blocked_outcome_without_rerun_or_coalesced_metric() {
        #[cfg(windows)]
        if !dedicated_user_backend_available_for_test() {
            eprintln!("F3SKIP validation_waiters: no provisioned sandbox account in this environment");
            return;
        }
        let base = temp_root();
        let root = base.join("project");
        fs::create_dir_all(&root).unwrap();
        let script = root.join("blocked-validation.test.js");
        fs::write(&script, "await Bun.sleep(30_000);\n").unwrap();
        let command = ValidationCommand {
            id: "blocked-shared".into(),
            label: "blocked shared".into(),
            argv: vec!["bun".into(), "test".into()],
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
        let paths = test_paths(&base, &root);
        // This regression is about in-flight sharing for one reuse-safe
        // authoritative owner; unknown identities never coalesce.
        let session = bound_main_validation_owner(&paths, &root);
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
    fn validation_worker_identity_changes_request_and_coalescing_key() {
        let cwd = PathBuf::from("E:/project");
        let argv = vec!["cargo".to_string(), "test".to_string()];
        let first_identity = validation_identity_for_test("generation-a", true);
        let first_request = validation_request_hash(&argv, &cwd, &first_identity);
        let first_key = ToolCacheKey {
            tool: "validate_project".into(),
            normalized_args_sha256: first_request.clone(),
            project_root_id: "root".into(),
            repository_tree_hash: Some("tree".into()),
            file_hashes: BTreeMap::new(),
            runtime_kind: Some("direct_argv".into()),
            environment_fingerprint: Some("environment".into()),
            effective_policy_fingerprint: Some("policy".into()),
            tool_schema_version: 5,
        };

        let mut variants = Vec::new();
        let mut changed = first_identity.clone();
        changed.worker_run_session_id = Some("worker-2".into());
        variants.push(changed);
        let mut changed = first_identity.clone();
        changed.capability_lease_revision = Some(8);
        variants.push(changed);
        let mut changed = first_identity.clone();
        changed.bound_target = Some(json!({"effectiveWorkspaceRoot":"E:/other"}));
        variants.push(changed);
        let mut changed = first_identity.clone();
        changed.worker_result_revision = Some(4);
        variants.push(changed);
        let mut changed = first_identity.clone();
        changed.candidate_revision = Some("worker-result:4".into());
        variants.push(changed);
        let mut changed = first_identity.clone();
        changed.worker_result_candidate = Some(json!({"candidateTreeOid":"other-tree"}));
        variants.push(changed);
        variants.push(validation_identity_for_test("generation-b", true));
        let mut changed = first_identity.clone();
        changed.preparation_revision = Some(12);
        variants.push(changed);
        let mut changed = first_identity.clone();
        changed.capture_quality = Some("best_effort".into());
        variants.push(changed);
        let mut changed = first_identity.clone();
        changed.fallout_disposition = Some("resolved".into());
        variants.push(changed);
        let mut changed = first_identity.clone();
        changed.backend_profile = Some(json!({"kind":"different-backend"}));
        variants.push(changed);

        for changed in variants {
            let changed_request = validation_request_hash(&argv, &cwd, &changed);
            assert_ne!(first_request, changed_request);
            let changed_key = ToolCacheKey {
                normalized_args_sha256: changed_request,
                ..first_key.clone()
            };
            assert_ne!(cache_key_hash(&first_key), cache_key_hash(&changed_key));
            assert_ne!(
                validation_flight_key(&first_key, &ValidationReuseSafety::reusable()),
                validation_flight_key(&changed_key, &ValidationReuseSafety::reusable())
            );
        }
    }

    #[test]
    fn validation_unknown_worker_identity_disables_reuse_and_coalescing() {
        let identity = validation_identity_for_test("generation-a", false);
        assert!(!identity.reuse_safe);
        assert!(!identity.reuse_disabled_reasons.is_empty());

        let key = ToolCacheKey {
            tool: "validate_project".into(),
            normalized_args_sha256: validation_request_hash(
                &["cargo".to_string(), "test".to_string()],
                Path::new("E:/project"),
                &identity,
            ),
            project_root_id: "root".into(),
            repository_tree_hash: Some("tree".into()),
            file_hashes: BTreeMap::new(),
            runtime_kind: Some("direct_argv".into()),
            environment_fingerprint: Some("environment".into()),
            effective_policy_fingerprint: Some("policy".into()),
            tool_schema_version: 5,
        };
        let reuse_safety = validation_reuse_safety(&identity, &crate::flint::CommandSemantics::default());
        assert_ne!(
            validation_flight_key(&key, &reuse_safety),
            validation_flight_key(&key, &reuse_safety),
            "unknown worker identity must never share one in-flight validation"
        );
    }

    /// Local deterministic probe argv that also starts under the strict
    /// assigned-workspace token. `git` cannot (it opens `/dev/null` read-write
    /// at startup) and neither can the rustup `cargo` proxy (`bcrypt.dll`
    /// initialization fails, 0xC0000142); both are write-restricted denials on
    /// machine-global devices, the same class as the PowerShell CLR limitation.
    /// A small binary also keeps validator fingerprinting cheap.
    const STRICT_LOCAL_PROBE: [&str; 1] = ["hostname"];

    fn p92_echo_command(id: &str) -> ValidationCommand {
        ValidationCommand {
            id: id.into(),
            label: id.into(),
            argv: STRICT_LOCAL_PROBE.map(String::from).to_vec(),
            cwd: None,
            scope: ValidationScope::Workspace,
            mandatory: true,
            run_when: vec![ValidationTrigger::Always],
            timeout_ms: None,
        }
    }

    fn p92_manifest(command: &ValidationCommand) -> ProjectValidationManifest {
        ProjectValidationManifest {
            version: 1,
            package_manager: Some(PackageManager::Bun),
            rust: None,
            commands: vec![command.clone()],
        }
    }

    fn validation_command_for_argv(id: &str, argv: Vec<String>) -> ValidationCommand {
        ValidationCommand {
            id: id.into(),
            label: id.into(),
            argv,
            cwd: None,
            scope: ValidationScope::Workspace,
            mandatory: true,
            run_when: vec![ValidationTrigger::Always],
            timeout_ms: Some(5_000),
        }
    }

    fn local_bare_git_remote(base: &Path) -> PathBuf {
        let remote = base.join("remote.git");
        let status = std::process::Command::new("git")
            .args(["init", "--bare", "--quiet"])
            .arg(&remote)
            .status()
            .expect("git must be available for the local remote fixture");
        assert!(status.success(), "local bare git remote must initialize");
        remote
    }

    #[tokio::test]
    async fn network_validation_executes_without_cache_or_stable_flight_reuse() {
        #[cfg(windows)]
        if !dedicated_user_backend_available_for_test() {
            eprintln!("F3SKIP network_validation: no provisioned sandbox account in this environment");
            return;
        }
        let base = temp_root();
        let root = base.join("project");
        fs::create_dir_all(&root).unwrap();
        let remote = local_bare_git_remote(&base);
        let command = validation_command_for_argv(
            "remote",
            vec![
                "git".into(),
                "ls-remote".into(),
                remote.to_string_lossy().to_string(),
            ],
        );
        let manifest = p92_manifest(&command);
        let paths = test_paths(&base, &root);
        let owner = bound_main_validation_owner(&paths, &root);
        let environment_commands = vec![&command];

        let (first, second) = tokio::join!(
            run_validation_command(
                &paths,
                &root,
                &manifest,
                &command,
                &environment_commands,
                "network-reuse-policy",
                &owner,
                Some("network-attempt-one".into()),
            ),
            run_validation_command(
                &paths,
                &root,
                &manifest,
                &command,
                &environment_commands,
                "network-reuse-policy",
                &owner,
                Some("network-attempt-two".into()),
            )
        );
        // F3: both requests contend for one workspace mutation domain. The one
        // that waits launches after the other, or is refused because the other
        // execution advanced the source candidate while its permit was queued.
        // Either way it never receives the other request's evidence.
        let launched = [first, second]
            .into_iter()
            .filter_map(|outcome| match outcome {
                Ok(raw) => Some(raw),
                Err(error) => {
                    assert_eq!(
                        error.details.get("failureCause"),
                        Some(&json!(ValidationFailureCause::StaleValidationIdentity)),
                        "a contending request may only be refused as stale: {error:?}"
                    );
                    None
                }
            })
            .collect::<Vec<_>>();
        assert!(!launched.is_empty(), "one contending request must launch");
        assert!(launched.iter().all(|raw| !raw.cache.hit));
        if let [one, two] = launched.as_slice() {
            assert_ne!(
                one.evidence_id, two.evidence_id,
                "remote-state validation must not share a stable in-flight result"
            );
        }
        let safety = serde_json::to_value(&launched[0]).unwrap()["reuseSafety"].clone();
        assert_eq!(safety["reusable"], json!(false));
        assert_eq!(
            safety["disabledReason"],
            json!("unfingerprintable_external_state")
        );
        assert!(safety["reuseDisabledReasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|reason| reason.as_str().unwrap().contains("network")));
        let _ = fs::remove_dir_all(base);
    }

    #[tokio::test]
    async fn the_same_remote_dependent_validation_never_reuses_local_identity() {
        #[cfg(windows)]
        if !dedicated_user_backend_available_for_test() {
            eprintln!("F3SKIP remote_dependent_validation: no provisioned sandbox account in this environment");
            return;
        }
        let base = temp_root();
        let root = base.join("project");
        fs::create_dir_all(&root).unwrap();
        let remote = local_bare_git_remote(&base);
        let command = validation_command_for_argv(
            "remote-sequential",
            vec![
                "git".into(),
                "ls-remote".into(),
                remote.to_string_lossy().to_string(),
            ],
        );
        let manifest = p92_manifest(&command);
        let paths = test_paths(&base, &root);
        let owner = bound_main_validation_owner(&paths, &root);
        let environment_commands = vec![&command];

        let first = run_validation_command(
            &paths,
            &root,
            &manifest,
            &command,
            &environment_commands,
            "network-sequential-policy",
            &owner,
            Some("remote-sequential-one".into()),
        )
        .await
        .unwrap();
        let second = run_validation_command(
            &paths,
            &root,
            &manifest,
            &command,
            &environment_commands,
            "network-sequential-policy",
            &owner,
            Some("remote-sequential-two".into()),
        )
        .await
        .unwrap();

        assert!(!first.cache.hit);
        assert!(!second.cache.hit);
        assert_ne!(first.evidence_id, second.evidence_id);
        let _ = fs::remove_dir_all(base);
    }

    #[tokio::test]
    async fn local_deterministic_validation_remains_cacheable() {
        #[cfg(windows)]
        if !dedicated_user_backend_available_for_test() {
            eprintln!("F3SKIP local_deterministic_validation: no provisioned sandbox account in this environment");
            return;
        }
        let base = temp_root();
        let root = base.join("project");
        fs::create_dir_all(&root).unwrap();
        let command = validation_command_for_argv(
            "local-deterministic",
            STRICT_LOCAL_PROBE.map(String::from).to_vec(),
        );
        let manifest = p92_manifest(&command);
        let paths = test_paths(&base, &root);
        let owner = bound_main_validation_owner(&paths, &root);
        let environment_commands = vec![&command];

        let first = run_validation_command(
            &paths,
            &root,
            &manifest,
            &command,
            &environment_commands,
            "local-policy",
            &owner,
            Some("local-attempt-one".into()),
        )
        .await
        .unwrap();
        let second = run_validation_command(
            &paths,
            &root,
            &manifest,
            &command,
            &environment_commands,
            "local-policy",
            &owner,
            Some("local-attempt-two".into()),
        )
        .await
        .unwrap();

        assert!(first.success, "the probe must actually run under the assigned backend: {first:?}");
        assert!(!first.cache.hit);
        assert!(second.cache.hit, "a local deterministic validator remains reusable");
        assert_eq!(first.evidence_id, second.evidence_id);
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn residual_or_opaque_validation_semantics_disable_reuse_but_known_local_processes_do_not() {
        let cwd = Path::new("E:/p92-semantics");
        let residual = validation_command_for_argv(
            "residual",
            vec!["python".into(), "script.py".into()],
        );
        let residual_safety = validation_reuse_safety_for_command(
            &ValidationWorkerIdentity::non_worker(),
            &residual,
            cwd,
        );
        assert_eq!(
            residual_safety.disabled_reason,
            Some(ValidationReuseDisabledReason::UnfingerprintableExternalState)
        );
        assert!(residual_safety
            .reuse_disabled_reasons
            .iter()
            .any(|reason| reason.contains("residual")));

        let opaque = validation_command_for_argv(
            "opaque",
            vec!["unknown-validator".into(), "--check".into()],
        );
        let opaque_safety = validation_reuse_safety_for_command(
            &ValidationWorkerIdentity::non_worker(),
            &opaque,
            cwd,
        );
        assert_eq!(
            opaque_safety.disabled_reason,
            Some(ValidationReuseDisabledReason::UnfingerprintableExternalState)
        );

        let local = validation_command_for_argv(
            "local",
            vec!["git".into(), "--version".into()],
        );
        assert!(validation_reuse_safety_for_command(
            &ValidationWorkerIdentity::non_worker(),
            &local,
            cwd,
        )
        .reusable);
    }

    #[tokio::test]
    async fn durable_scoped_reuse_obeys_command_reuse_safety() {
        #[cfg(windows)]
        if !dedicated_user_backend_available_for_test() {
            eprintln!("F3SKIP durable_scoped_reuse: no provisioned sandbox account in this environment");
            return;
        }
        let base = temp_root();
        let root = base.join("project");
        fs::create_dir_all(root.join(".codedweller")).unwrap();
        fs::create_dir_all(root.join("evaluated-scope")).unwrap();
        fs::create_dir_all(root.join("local-scope")).unwrap();
        fs::write(root.join("evaluated-scope").join("input.txt"), "evaluated\n").unwrap();
        fs::write(root.join("local-scope").join("input.txt"), "local\n").unwrap();
        // A command whose reuse safety is disabled (arbitrary code evaluation)
        // that still passes under the strict assigned token; a remote-state
        // `git` probe cannot start there.
        fs::write(
            root.join(VALIDATION_MANIFEST_PATH),
            serde_json::to_vec(&json!({
                "version": 1,
                "commands": [
                    {
                        "id": "evaluated",
                        "label": "evaluated",
                        "argv": ["bun", "-e", "0"],
                        "scope": "package",
                        "mandatory": true,
                        "runWhen": [{"kind": "files_match", "globs": ["evaluated-scope/**"]}]
                    },
                    {
                        "id": "local",
                        "label": "local",
                        "argv": STRICT_LOCAL_PROBE,
                        "scope": "package",
                        "mandatory": true,
                        "runWhen": [{"kind": "files_match", "globs": ["local-scope/**"]}]
                    }
                ]
            }))
            .unwrap(),
        )
        .unwrap();
        let paths = test_paths(&base, &root);
        let owner = bound_main_validation_owner(&paths, &root);
        let request = || ValidateProjectRequest {
            changed_files: Vec::new(),
            include_full_suite: false,
            command_ids: Vec::new(),
            capture_baseline: false,
        };

        let first = validate_project(&paths, &root, request(), &owner, None)
            .await
            .unwrap();
        assert_eq!(first["status"], json!("passed"));
        fs::write(root.join("local-scope").join("input.txt"), "local changed\n").unwrap();
        invalidate_validation_after_mutation(&paths, &root, "local_scope_edit").unwrap();

        let second = validate_project(&paths, &root, request(), &owner, None)
            .await
            .unwrap();
        assert!(second["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|command| command["id"] == json!("evaluated")));
        assert!(!second["skipped"]
            .as_array()
            .unwrap()
            .iter()
            .any(|command| command["commandId"] == json!("evaluated")
                && command["reason"] == json!("already_current_for_this_scope")));
        let _ = fs::remove_dir_all(base);
    }

    #[tokio::test]
    async fn baseline_reuse_obeys_command_reuse_safety() {
        #[cfg(windows)]
        if !dedicated_user_backend_available_for_test() {
            eprintln!("F3SKIP baseline_reuse: no provisioned sandbox account in this environment");
            return;
        }
        let base = temp_root();
        let root = base.join("project");
        fs::create_dir_all(&root).unwrap();
        let command = validation_command_for_argv(
            "remote-failure",
            vec!["git".into(), "ls-remote".into()],
        );
        let manifest = p92_manifest(&command);
        let paths = test_paths(&base, &root);
        let owner = bound_main_validation_owner(&paths, &root);
        let environment_commands = vec![&command];
        let raw = run_validation_command(
            &paths,
            &root,
            &manifest,
            &command,
            &environment_commands,
            "baseline-network-policy",
            &owner,
            Some("baseline-network-attempt".into()),
        )
        .await
        .unwrap();
        assert!(!raw.success);
        let baseline = BaselineRecord {
            evidence_id: "remote-baseline".into(),
            failure_fingerprint: validation_failure_fingerprint(
                raw.exit_code,
                &raw.stdout,
                &raw.stderr,
            ),
            environment_fingerprint: raw.pre_environment_fingerprint.clone(),
            validation_identity_fingerprint: raw.worker_identity.reuse_fingerprint(),
            repository_fingerprint: raw.pre_repository_fingerprint.clone(),
            lineage_id: "lineage:remote".into(),
            captured_at: Utc::now().to_rfc3339(),
        };
        let result = classify_validation_evidence(
            &command,
            &ValidateProjectRequest {
                changed_files: Vec::new(),
                include_full_suite: false,
                command_ids: Vec::new(),
                capture_baseline: false,
            },
            Some(&baseline),
            "lineage:remote",
            raw,
        );
        assert!(matches!(result.outcome, VerificationOutcomeStatus::Failed));
        assert!(result.baseline_evidence_id.is_none());
        let _ = fs::remove_dir_all(base);
    }

    fn validation_cache_key_for_identity(identity: &ValidationWorkerIdentity) -> ToolCacheKey {
        ToolCacheKey {
            tool: "validate_project".into(),
            normalized_args_sha256: validation_request_hash(
                &["cargo".to_string(), "test".to_string()],
                Path::new("E:/project"),
                identity,
            ),
            project_root_id: "p92-separation-root".into(),
            repository_tree_hash: Some("tree".into()),
            file_hashes: BTreeMap::new(),
            runtime_kind: Some("direct_argv".into()),
            environment_fingerprint: Some("environment".into()),
            effective_policy_fingerprint: Some("policy".into()),
            tool_schema_version: 5,
        }
    }

    /// Positive control plus separation proof, exercised through the real tool
    /// cache rather than hash arithmetic: evidence stored under one complete
    /// validation identity is only ever returned to that same identity. Every
    /// required reuse-identity field — worker/run, capability lease, bound
    /// target (including selected scope), Worker Result revision, candidate
    /// identity, environment generation, preparation revision, capture
    /// quality, fallout disposition, and execution backend profile — must
    /// separate reuse on its own.
    #[test]
    fn validation_cache_reuse_separates_every_required_identity() {
        let base_identity = validation_identity_for_test("generation-a", true);
        let base_key = validation_cache_key_for_identity(&base_identity);
        let payload = json!({"evidenceId": "p92-separation"});
        cache_store(&base_key, &payload, Some("attempt-src".to_string()));

        let (hit, metadata) = cache_lookup(&base_key, "unscoped")
            .expect("the identical complete identity must reuse its own evidence");
        assert!(metadata.hit);
        assert_eq!(metadata.source_attempt_id.as_deref(), Some("attempt-src"));
        assert_eq!(hit, payload);

        let mut variants: Vec<(&str, ValidationWorkerIdentity)> = Vec::new();
        let mut changed = base_identity.clone();
        changed.worker_run_session_id = Some("worker-2".into());
        variants.push(("worker_run_session_id", changed));
        let mut changed = base_identity.clone();
        changed.capability_lease_revision = Some(8);
        variants.push(("capability_lease_revision", changed));
        let mut changed = base_identity.clone();
        changed.bound_target = Some(json!({
            "effectiveWorkspaceRoot": "E:/project",
            "repositoryRoot": "E:/project",
            "selectedRelativeScope": "packages/app",
            "projectId": "project-1",
        }));
        variants.push(("bound_target selected scope", changed));
        let mut changed = base_identity.clone();
        changed.worker_result_revision = Some(4);
        variants.push(("worker_result_revision", changed));
        let mut changed = base_identity.clone();
        changed.candidate_revision = Some("worker-result:4".into());
        variants.push(("candidate_revision", changed));
        variants.push(("environment_generation", validation_identity_for_test("generation-b", true)));
        let mut changed = base_identity.clone();
        changed.preparation_revision = Some(12);
        variants.push(("preparation_revision", changed));
        let mut changed = base_identity.clone();
        changed.capture_quality = Some("best_effort".into());
        variants.push(("capture_quality", changed));
        let mut changed = base_identity.clone();
        changed.fallout_disposition = Some("unresolved".into());
        variants.push(("fallout_disposition", changed));
        let mut changed = base_identity.clone();
        changed.backend_profile = Some(json!({"kind": "direct_argv_process_tree"}));
        variants.push(("backend_profile", changed));

        for (field, changed) in variants {
            let changed_key = validation_cache_key_for_identity(&changed);
            assert!(
                cache_lookup(&changed_key, "unscoped").is_none(),
                "a change in {field} must never reuse another validation identity's evidence"
            );
        }
        invalidate_workspace_cache("p92-separation-root");
    }

    /// F3-005 regression: a persisted pre-lease delegated run (a durable run
    /// record with no capability lease, target, or candidate) has no
    /// authoritative execution assignment. It must be typed-refused before any
    /// process spawn — it may not execute validation through the historical
    /// real-user lane — and it must never fabricate a reusable cache identity.
    #[tokio::test]
    async fn validation_with_unknown_worker_identity_is_refused_and_never_caches() {
        let base = temp_root();
        let root = base.join("project");
        fs::create_dir_all(&root).unwrap();
        let paths = test_paths(&base, &root);
        let parent = format!("sess-p92-ghost-{}", Uuid::new_v4().simple());
        crate::sessions::ensure_session(&paths, &parent, "Parent").unwrap();
        crate::sessions::set_session_workspace_root_raw(
            &paths,
            &parent,
            Some(root.to_string_lossy().to_string()),
        )
        .unwrap();
        let run = crate::sessions::create_legacy_run_session_fixture(&paths, &parent, "CODING", "no authority")
            .unwrap();
        let run_id = run.session_id().to_string();

        let identity = resolve_validation_worker_identity(&paths, &run_id);
        assert!(
            !identity.reuse_safe,
            "a run with no durable lease/target identity must not claim reuse safety"
        );
        assert!(!identity.reuse_disabled_reasons.is_empty());

        let command = p92_echo_command("ghost");
        let manifest = p92_manifest(&command);
        let environment_commands = vec![&command];
        // The pre-lease delegated run must NOT execute: the historical
        // real-user lane (`run_process_bounded`) is closed, so every attempt is
        // a typed refusal naming the missing authoritative assignment. Nothing
        // executes, so nothing is ever cached under this unknown identity.
        for attempt in ["first", "second"] {
            let error = run_validation_command(
                &paths,
                &root,
                &manifest,
                &command,
                &environment_commands,
                "policy",
                &run_id,
                None,
            )
            .await
            .unwrap_err();
            let rendered = format!("{error:?}");
            assert!(
                rendered.contains("validation_worker_permit_failed"),
                "{attempt} attempt must be a typed permit refusal: {rendered}"
            );
            assert!(
                rendered.contains("execution_assignment_unavailable"),
                "{attempt} attempt must name the missing assignment: {rendered}"
            );
            assert_eq!(
                error.details.get("failureCause"),
                Some(&json!(ValidationFailureCause::ExecutionBackendUnavailable)),
                "{attempt} attempt must classify as an unavailable execution backend: {rendered}"
            );
        }
        assert!(
            cache_lookup(&validation_cache_key_for_identity(&identity), &run_id).is_none(),
            "a refused unknown-identity validation must never be cached"
        );
        let _ = fs::remove_dir_all(base);
    }

    /// A cache hit is evidence that an EXISTING attempt applies. The hit must
    /// carry an explicit reuse indication and preserve the original attempt's
    /// identity — evidence id, execution timestamps, termination evidence, and
    /// the attempt that produced it — rather than rebranding it as a fresh
    /// execution of the current request.
    #[tokio::test]
    async fn validation_cache_hit_keeps_the_original_attempt_evidence() {
        #[cfg(windows)]
        if !dedicated_user_backend_available_for_test() {
            eprintln!("F3SKIP cache_hit_evidence: no provisioned sandbox account in this environment");
            return;
        }
        let base = temp_root();
        let root = base.join("project");
        fs::create_dir_all(&root).unwrap();
        let paths = test_paths(&base, &root);
        let owner = bound_main_validation_owner(&paths, &root);
        let command = p92_echo_command("provenance");
        let manifest = p92_manifest(&command);
        let environment_commands = vec![&command];

        let first = run_validation_command(
            &paths,
            &root,
            &manifest,
            &command,
            &environment_commands,
            "policy",
            &owner,
            Some("attempt-j1".into()),
        )
        .await
        .unwrap();
        assert!(!first.cache.hit);
        let first_json = serde_json::to_value(&first).unwrap();
        let original_started = first_json["startedAt"]
            .as_str()
            .expect("fresh execution evidence must carry a start timestamp")
            .to_string();
        let original_finished = first_json["finishedAt"]
            .as_str()
            .expect("fresh execution evidence must carry a finish timestamp")
            .to_string();

        let second = run_validation_command(
            &paths,
            &root,
            &manifest,
            &command,
            &environment_commands,
            "policy",
            &owner,
            Some("attempt-j2".into()),
        )
        .await
        .unwrap();
        assert!(second.cache.hit, "the identical identity must be a cache hit");
        assert_eq!(second.evidence_id, first.evidence_id);
        assert_eq!(
            second.cache.source_attempt_id.as_deref(),
            Some("attempt-j1"),
            "the hit must retain the attempt that produced the evidence"
        );
        assert_eq!(
            second.cache.created_at, first.cache.created_at,
            "the hit must retain the original evidence creation time"
        );
        let second_json = serde_json::to_value(&second).unwrap();
        assert_eq!(
            second_json["startedAt"], first_json["startedAt"],
            "a cache hit must not fabricate a new execution start timestamp"
        );
        assert_eq!(
            second_json["finishedAt"], first_json["finishedAt"],
            "a cache hit must not fabricate a new execution finish timestamp"
        );
        assert_eq!(
            second_json["termination"], first_json["termination"],
            "the original termination evidence must survive the hit verbatim"
        );
        assert_eq!(original_started.is_empty(), false);
        assert_eq!(original_finished.is_empty(), false);
        let _ = fs::remove_dir_all(base);
    }

    /// A validation that cannot launch a process is not a command failure and
    /// not a validation failure: nothing ran, so no exit code semantics exist.
    #[cfg(windows)]
    #[tokio::test]
    async fn validation_launch_failures_are_distinct_from_command_failures() {
        let base = temp_root();
        let root = base.join("project");
        fs::create_dir_all(&root).unwrap();
        let paths = test_paths(&base, &root);
        let owner = bound_main_validation_owner(&paths, &root);
        let command = ValidationCommand {
            id: "missing-launcher".into(),
            label: "missing launcher".into(),
            argv: vec!["p92-definitely-missing-program".into()],
            cwd: None,
            scope: ValidationScope::Workspace,
            mandatory: true,
            run_when: vec![ValidationTrigger::Always],
            timeout_ms: None,
        };
        let manifest = p92_manifest(&command);
        let environment_commands = vec![&command];
        let error = run_validation_command(
            &paths,
            &root,
            &manifest,
            &command,
            &environment_commands,
            "policy",
            &owner,
            None,
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, "validation_executable_not_found");
        assert_eq!(
            error.details.get("failureCause"),
            Some(&json!(ValidationFailureCause::ProcessLaunchFailure)),
            "a program that never launched must not be reported as a command failure"
        );
        let _ = fs::remove_dir_all(base);
    }

    /// A manifest/policy preflight rejection happens before any process and
    /// before any queue: it is its own cause, distinct from launch failure,
    /// permission denial, and command failure.
    #[tokio::test]
    async fn validation_preflight_rejections_carry_a_typed_cause() {
        let base = temp_root();
        let root = base.join("project");
        fs::create_dir_all(&root).unwrap();
        let paths = test_paths(&base, &root);
        let command = ValidationCommand {
            id: "shell-wrapped".into(),
            label: "shell wrapped".into(),
            argv: vec!["cmd".into(), "/c".into(), "echo".into(), "hi".into()],
            cwd: None,
            scope: ValidationScope::Workspace,
            mandatory: true,
            run_when: vec![ValidationTrigger::Always],
            timeout_ms: None,
        };
        let manifest = p92_manifest(&command);
        let environment_commands = vec![&command];
        let error = run_validation_command(
            &paths,
            &root,
            &manifest,
            &command,
            &environment_commands,
            "policy",
            "unscoped",
            None,
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, "validation_shell_wrapper_denied");
        assert_eq!(
            error.details.get("failureCause"),
            Some(&json!(ValidationFailureCause::CommandPreflightRejected)),
            "preflight rejection is neither a launch failure nor a permission denial"
        );
        let _ = fs::remove_dir_all(base);
    }

    /// Worker launch blocks arrive as authority text from the durable
    /// execution boundary. Each established cause keeps its own typed value:
    /// a stale queued permit is a stale identity, an unavailable containment
    /// backend is execution unavailability, and only an authority refusal is
    /// a permission denial.
    #[test]
    fn worker_launch_blocks_project_into_distinct_causes() {
        let stale = worker_launch_block_cause(
            "execution permit became stale while queued; recapture authority before spawning",
        );
        let backend = worker_launch_block_cause(
            "strict worker execution is unavailable: this worker has no durable per-workspace containment identity",
        );
        let transitioning = worker_launch_block_cause(
            "execution admission is blocked while a capability transition is pending",
        );
        let authority = worker_launch_block_cause(
            "execution admission requires a durable capability lease; legacy authority is not inferred",
        );
        let internal = worker_launch_block_cause(
            "read delegated run for execution admission: session record checksum mismatch",
        );
        let cancelled_while_waiting = worker_launch_block_cause(
            "cancelled while waiting for execution capacity",
        );
        let lifecycle_cancelled = worker_launch_block_cause(
            "execution admission is blocked by run lifecycle status stopped",
        );
        let resource_interrupted = worker_launch_block_cause(
            "worker execution resource admission blocked: storage growth reached the monitored pause threshold",
        );
        assert_eq!(
            serde_json::to_value(stale).unwrap(),
            json!("stale_validation_identity")
        );
        assert_eq!(
            serde_json::to_value(backend).unwrap(),
            json!("execution_backend_unavailable")
        );
        assert_eq!(
            serde_json::to_value(transitioning).unwrap(),
            json!("execution_backend_unavailable")
        );
        assert_eq!(
            serde_json::to_value(authority).unwrap(),
            json!("execution_backend_unavailable"),
            "missing durable execution authority is not a user permission denial"
        );
        assert_eq!(
            serde_json::to_value(internal).unwrap(),
            json!("unknown"),
            "an unclassified worker-execution failure must not be fabricated as permission denial"
        );
        assert_eq!(
            serde_json::to_value(cancelled_while_waiting).unwrap(),
            json!("cancelled")
        );
        assert_eq!(
            serde_json::to_value(lifecycle_cancelled).unwrap(),
            json!("cancelled")
        );
        assert_eq!(
            serde_json::to_value(resource_interrupted).unwrap(),
            json!("resource_interrupted")
        );
    }

    #[test]
    fn validation_identity_revalidation_detects_reason_only_drift() {
        let mut committed = validation_identity_for_test("generation-a", false);
        committed.reuse_disabled_reasons = vec![
            "capability transition is pending".to_string(),
            "worker environment is not prepared".to_string(),
        ];
        let mut fresh = committed.clone();
        fresh.reuse_disabled_reasons = vec!["worker environment is not prepared".to_string()];

        assert_eq!(committed.cache_material(), fresh.cache_material());
        assert!(!committed.reuse_safe && !fresh.reuse_safe);
        let error = ensure_validation_identity_unchanged(&committed, &fresh)
            .expect_err("reason-only durable identity drift must stale the queued validation");
        assert_eq!(
            error.details.get("failureCause"),
            Some(&json!(ValidationFailureCause::StaleValidationIdentity))
        );
    }

    /// OS spawn errors are launch failures; only an explicit OS permission
    /// refusal is a permission denial; an error with no established cause
    /// stays unknown rather than being relabelled as a command failure.
    #[test]
    fn strict_spawn_errors_keep_launch_and_permission_causes_distinct() {
        let denied = strict_spawn_failure_cause(&crate::agent_subprocess::AgentSubprocessError::OsSpawn {
            code: 5,
            cause: "access denied".into(),
        });
        let launch = strict_spawn_failure_cause(&crate::agent_subprocess::AgentSubprocessError::OsSpawn {
            code: 2,
            cause: "file not found".into(),
        });
        let unestablished =
            strict_spawn_failure_cause(&crate::agent_subprocess::AgentSubprocessError::Runtime(
                "containment verification failed".into(),
            ));
        assert_eq!(serde_json::to_value(denied).unwrap(), json!("permission_denied"));
        assert_eq!(
            serde_json::to_value(launch).unwrap(),
            json!("process_launch_failure"),
            "an OS spawn error that is not a permission refusal is a launch failure"
        );
        assert_eq!(
            serde_json::to_value(unestablished).unwrap(),
            json!("unknown"),
            "an unestablished spawn error must stay unknown, not become a command failure"
        );
    }

    /// The period between a queued validation and its launch must not trust
    /// the identity resolved at request time. When the durable identity —
    /// candidate, result revision, lease, target, environment, backend — has
    /// moved, the queued plan is stale: the revalidation must refuse it with a
    /// typed, retryable stale outcome that carries both identities, instead of
    /// executing and labelling successor state with predecessor evidence.
    #[tokio::test]
    async fn validation_identity_drift_after_queueing_returns_a_typed_stale_outcome() {
        let (temp, paths, run_id, _checkout) = strict_validation_worker_fixture("p92drift");
        let committed = resolve_validation_worker_identity(&paths, &run_id);

        // Advance a durable identity fact the validation contract reads: the
        // environment generation in the worker meta. The resolver must see the
        // successor state, and the queued identity must no longer match it.
        let mut meta = crate::worker_workspace::load_meta(&paths, &run_id)
            .unwrap()
            .expect("an isolated worker fixture has workspace meta");
        match meta.environment.as_mut() {
            Some(environment) => {
                environment.generation_id = Some(format!(
                    "{}-drifted",
                    environment.generation_id.clone().unwrap_or_default()
                ));
            }
            None => {
                meta.environment =
                    Some(crate::worker_environment::EnvironmentRecord {
                        state: crate::worker_environment::EnvironmentState::Prepared,
                        policy: crate::worker_environment::EnvironmentPolicy::AutomaticBounded,
                        plan_ref: None,
                        blockers: Vec::new(),
                        blocker_details: Vec::new(),
                        estimated_bytes: 0,
                        capture_consistency:
                            crate::worker_environment::CaptureConsistency::Coordinated,
                        generation_id: Some("p92-drift-generation".into()),
                        failure_kind: None,
                        updated_at: crate::worker_workspace::now_stamp_public(),
                    });
            }
        }
        crate::worker_workspace::save_meta(&paths, &meta).unwrap();

        let fresh = resolve_validation_worker_identity(&paths, &run_id);
        assert_ne!(
            committed.cache_material(),
            fresh.cache_material(),
            "the durable drift must be visible to the identity resolver"
        );
        let error = ensure_validation_identity_unchanged(&committed, &fresh).unwrap_err();
        assert_eq!(
            error.details.get("failureCause"),
            Some(&json!(ValidationFailureCause::StaleValidationIdentity))
        );
        assert!(
            error.retryable,
            "a stale queued validation is recoverable by re-resolving and re-issuing"
        );
        assert_eq!(
            error.details.get("freshWorkerValidationIdentity"),
            Some(&fresh.cache_material()),
            "the stale outcome must report the real fresh identity, not a synthesized one"
        );

        // Positive control: an unchanged durable identity revalidates cleanly.
        let fresh_again = resolve_validation_worker_identity(&paths, &run_id);
        ensure_validation_identity_unchanged(&fresh, &fresh_again)
            .expect("an unchanged identity must pass queue-point revalidation");
        drop(temp);
    }

    /// Timeout, cancellation, and a nonzero command exit stay distinct: an
    /// owned-tree timeout is a resource interruption, a cancellation is its
    /// own cause, and a command that ran and exited nonzero is a command
    /// failure carrying its exit code — never a launch or permission problem.
    #[test]
    fn validation_termination_and_exit_causes_stay_distinct() {
        let command = p92_echo_command("causes");
        let request = ValidateProjectRequest {
            changed_files: Vec::new(),
            include_full_suite: false,
            command_ids: Vec::new(),
            capture_baseline: false,
        };
        let cache = CacheMetadata {
            hit: false,
            source_attempt_id: None,
            created_at: None,
            key_sha256: "key".into(),
            invalidation_basis: Vec::new(),
            workspace: "workspace".into(),
            repository_fingerprint: Some("repository".into()),
            tool_schema_version: 5,
            effective_policy_fingerprint: Some("policy".into()),
            request_parameters_sha256: "args".into(),
        };
        let termination = |reason: Option<&str>| ProcessTerminationEvidence {
            requested: reason.is_some(),
            reason: reason.map(ToString::to_string),
            process_id: Some(4242),
            tree_termination_attempted: reason.is_some(),
            tree_termination_succeeded: reason.is_some(),
            child_reaped: true,
            exit_code: Some(137),
            raw_error: None,
        };
        let base_raw = |success: bool,
                        exit: Option<i32>,
                        termination: ProcessTerminationEvidence| RawValidationCommandEvidence {
            evidence_id: "cause-evidence".into(),
            success,
            exit_code: exit,
            stdout: String::new(),
            stderr: String::new(),
            duration_ms: 5,
            cache: cache.clone(),
            executable: "bun".into(),
            argv: command.argv.clone(),
            cwd: ".".into(),
            source_manifest: "manifest".into(),
            risk_classification: "verification".into(),
            pre_repository_fingerprint: "repository".into(),
            post_repository_fingerprint: "repository".into(),
            pre_environment_fingerprint: "environment".into(),
            post_environment_fingerprint: "environment".into(),
            worker_identity: ValidationWorkerIdentity::non_worker(),
            reuse_safety: ValidationReuseSafety::reusable(),
            stdout_truncated: false,
            stderr_truncated: false,
            termination,
            started_at: None,
            finished_at: None,
        };

        let timed_out =
            classify_validation_evidence(&command, &request, None, "lineage", base_raw(false, None, termination(Some("timeout"))));
        assert_eq!(
            serde_json::to_value(timed_out.outcome).unwrap(),
            json!("blocked")
        );
        assert_eq!(
            serde_json::to_value(timed_out.failure_cause.clone()).unwrap(),
            json!("resource_interrupted")
        );
        let cancelled =
            classify_validation_evidence(&command, &request, None, "lineage", base_raw(false, None, termination(Some("cancelled"))));
        assert_eq!(
            serde_json::to_value(cancelled.outcome).unwrap(),
            json!("blocked")
        );
        assert_eq!(
            serde_json::to_value(cancelled.failure_cause.clone()).unwrap(),
            json!("cancelled")
        );
        let exited = classify_validation_evidence(
            &command,
            &request,
            None,
            "lineage",
            base_raw(false, Some(3), termination(None)),
        );
        assert_eq!(
            serde_json::to_value(exited.outcome).unwrap(),
            json!("failed")
        );
        assert_eq!(exited.exit_code, Some(3));
        assert_eq!(
            serde_json::to_value(exited.failure_cause.clone()).unwrap(),
            json!("command_failure"),
            "a command that ran and exited nonzero must stay distinct from higher-level validation failure"
        );
    }

    #[test]
    fn validation_identity_uses_current_fallout_without_rehashing_retained_bytes() {
        let (temp, paths, run_id, _checkout) = strict_validation_worker_fixture("p92-fallout");
        let run = crate::sessions::read_agent_run(&paths, &run_id)
            .unwrap()
            .expect("strict worker fixture is a delegated run");
        let lease = run.capability_lease.as_ref().unwrap();
        let target = run.target_binding.as_ref().unwrap();

        let source = temp.path().join("retained-report.md");
        std::fs::write(&source, b"retained report bytes").unwrap();
        let published = crate::worker_results::WorkerResultStore::publish(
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
                evidence_references: vec!["p92-fallout".to_string()],
                fallout_disposition:
                    crate::worker_results::WorkerResultFalloutDisposition::Unresolved,
            },
            &[crate::worker_results::WorkerResultRetainedInput {
                logical_destination: "the_cave/report.md".to_string(),
                source_path: source,
                provenance: crate::worker_results::WorkerResultRetainedProvenance::ObservedFilesystem,
                conflict_policy: crate::worker_results::WorkerResultConflictPolicy::RefuseOverwrite,
            }],
        )
        .unwrap();
        let retained_path = crate::worker_results::WorkerResultStore::retained_path(
            &paths,
            &run_id,
            1,
            &published.retained_entries[0].retained_reference,
        )
        .unwrap();
        crate::sessions::complete_run_turn(
            &paths,
            &run_id,
            "req-1",
            Some(1),
            crate::sessions::PersistedMessage::agent_turn("ans-1", "assistant", "done"),
            None,
        )
        .unwrap();

        let disposition = crate::worker_results::WorkerResultStore::load_disposition_metadata(
            &paths, &run_id, 1,
        )
        .unwrap();
        crate::worker_results::WorkerResultStore::update_disposition(
            &paths,
            &run_id,
            1,
            disposition.disposition_revision,
            crate::worker_results::WorkerResultDispositionUpdate {
                review: disposition.review,
                git: disposition.git,
                retained: disposition.retained,
                fallout: crate::worker_results::WorkerResultFalloutDisposition::Resolved,
            },
        )
        .unwrap();

        // The validation identity is metadata/provenance. Corrupting retained
        // payload bytes must remain a full Worker Result integrity failure, but
        // it must not make identity resolution hash the payload or hide the
        // current mutable fallout disposition.
        std::fs::write(&retained_path, b"tampered after disposition update").unwrap();
        let identity = resolve_validation_worker_identity(&paths, &run_id);
        assert_eq!(identity.fallout_disposition.as_deref(), Some("resolved"));
        assert!(
            identity
                .reuse_disabled_reasons
                .iter()
                .all(|reason| !reason.contains("Worker Result revision could not be loaded")),
            "metadata-only validation identity must not fail because retained payload bytes changed"
        );
    }

    /// A validation command that mutates the workspace is evidence for the
    /// observed pre-state and the observed post-state. It must never be
    /// labeled a clean pass for the candidate, must never enter the cache, and
    /// a follow-up request must execute fresh rather than be served the
    /// mutation run from cache.
    #[tokio::test]
    async fn a_mutating_validation_command_is_never_served_from_cache() {
        #[cfg(windows)]
        if !dedicated_user_backend_available_for_test() {
            eprintln!("F3SKIP mutating_validation_cache: no provisioned sandbox account in this environment");
            return;
        }
        let base = temp_root();
        let root = base.join("project");
        fs::create_dir_all(root.join(".codedweller")).unwrap();
        fs::write(
            root.join(VALIDATION_MANIFEST_PATH),
            serde_json::to_vec(&json!({
                "version": 1,
                "commands": [{
                    "id": "writer", "label": "writer",
                    "argv": ["bun", "-e", "require('fs').writeFileSync('p92-mutated.txt', 'x')"],
                    "scope": "workspace", "mandatory": true,
                    "runWhen": [{"kind": "always"}]
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        let paths = test_paths(&base, &root);
        let owner = bound_main_validation_owner(&paths, &root);
        let request = || ValidateProjectRequest {
            changed_files: Vec::new(),
            include_full_suite: false,
            command_ids: Vec::new(),
            capture_baseline: false,
        };

        let first = validate_project(&paths, &root, request(), &owner, None)
            .await
            .unwrap();
        assert_eq!(first["status"], json!("unsettled"));
        assert_eq!(first["commands"][0]["outcome"], json!("blocked"));
        assert_ne!(
            first["commands"][0]["repositoryFingerprint"],
            first["commands"][0]["postRepositoryFingerprint"],
            "the pre/post states of a mutating validation must both be recorded"
        );
        let state = read_validation_state(&paths, &root).unwrap().unwrap();
        assert!(
            state.validated_repository_fingerprint.is_none(),
            "a mutating run must not label the old candidate cleanly validated"
        );

        let second = validate_project(&paths, &root, request(), &owner, None)
            .await
            .unwrap();
        assert_eq!(
            second["commands"][0]["cache"]["hit"],
            json!(false),
            "mutating validation evidence must never be served from cache"
        );
        assert_ne!(
            second["commands"][0]["evidenceId"], first["commands"][0]["evidenceId"],
            "the follow-up request must execute fresh evidence, not reuse the mutation run"
        );
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn matching_preparation_revision_requires_the_published_generation() {
        let base = temp_root();
        let root = base.join("project");
        fs::create_dir_all(&root).unwrap();
        let paths = test_paths(&base, &root);
        let run_id = "worker-preparation-revision";
        let environment_dir = crate::worker_workspace::meta_dir(&paths, run_id).join("environment");
        fs::create_dir_all(&environment_dir).unwrap();

        let write_journal = |attempt: u32, generation: &str, published: bool, partial: bool| {
            fs::write(
                environment_dir.join(format!("preparation-attempt-{attempt}.journal.json")),
                serde_json::to_vec(&json!({
                    "attempt": attempt,
                    "runId": run_id,
                    "generationId": generation,
                    "publicationComplete": published,
                    "partialGeneration": partial,
                }))
                .unwrap(),
            )
            .unwrap();
        };
        write_journal(1, "generation-a", true, false);
        write_journal(2, "generation-b", true, false);
        write_journal(3, "generation-a", false, false);
        write_journal(4, "generation-a", true, true);

        assert_eq!(
            matching_preparation_revision(&paths, run_id, "generation-a").unwrap(),
            Some(1)
        );
        assert_eq!(
            matching_preparation_revision(&paths, run_id, "generation-b").unwrap(),
            Some(2)
        );
        assert_eq!(
            matching_preparation_revision(&paths, run_id, "generation-missing").unwrap(),
            None
        );
        let _ = fs::remove_dir_all(base);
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
            tool_schema_version: 4,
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
            worker_identity: ValidationWorkerIdentity::non_worker(),
            reuse_safety: ValidationReuseSafety::reusable(),
            stdout_truncated: false,
            stderr_truncated: false,
            termination: ProcessTerminationEvidence {
                requested: false,
                reason: None,
                process_id: None,
                tree_termination_attempted: false,
                tree_termination_succeeded: false,
                child_reaped: true,
                exit_code: Some(1),
                raw_error: None,
            },
            started_at: None,
            finished_at: None,
        };
        let baseline = BaselineRecord {
            evidence_id: "baseline-evidence".into(),
            failure_fingerprint: validation_failure_fingerprint(Some(1), "same failure", ""),
            environment_fingerprint: "environment".into(),
            validation_identity_fingerprint:
                ValidationWorkerIdentity::non_worker().reuse_fingerprint(),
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
        let mut different_identity_raw = raw.clone();
        different_identity_raw.worker_identity = validation_identity_for_test("generation-b", true);
        let mut interrupted_raw = raw.clone();
        interrupted_raw.termination.requested = true;
        interrupted_raw.termination.reason = Some("timeout".into());
        let captured = classify_validation_evidence(&command, &capture, Some(&baseline), "lineage", raw.clone());
        let reused = classify_validation_evidence(&command, &normal, Some(&baseline), "lineage", raw);
        let interrupted =
            classify_validation_evidence(&command, &normal, Some(&baseline), "lineage", interrupted_raw);
        let different_identity = classify_validation_evidence(
            &command,
            &normal,
            Some(&baseline),
            "lineage",
            different_identity_raw,
        );
        assert!(matches!(captured.outcome, VerificationOutcomeStatus::Failed));
        assert!(matches!(reused.outcome, VerificationOutcomeStatus::PreExistingFailure));
        assert_eq!(captured.failure_cause, Some(ValidationFailureCause::CommandFailure));
        assert_eq!(reused.failure_cause, Some(ValidationFailureCause::CommandFailure));
        assert!(matches!(interrupted.outcome, VerificationOutcomeStatus::Blocked));
        assert_eq!(
            interrupted.failure_cause,
            Some(ValidationFailureCause::ResourceInterrupted)
        );
        assert_eq!(captured.evidence_id, reused.evidence_id);
        assert_eq!(reused.baseline_evidence_id.as_deref(), Some("baseline-evidence"));
        assert!(
            matches!(different_identity.outcome, VerificationOutcomeStatus::Failed),
            "baseline evidence from another validation identity must not excuse this failure"
        );
        assert!(different_identity.baseline_evidence_id.is_none());
    }

    #[test]
    fn scoped_validation_reuse_requires_the_same_complete_identity() {
        let common = (
            "manifest",
            "policy",
            "environment",
        );
        assert!(validation_scope_reuse_allowed(
            common.0,
            common.0,
            common.1,
            common.1,
            common.2,
            common.2,
            Some("identity-a"),
            Some("identity-a"),
            &ValidationReuseSafety::reusable(),
        ));
        assert!(
            !validation_scope_reuse_allowed(
                common.0,
                common.0,
                common.1,
                common.1,
                common.2,
                common.2,
                Some("identity-a"),
                Some("identity-b"),
                &ValidationReuseSafety::reusable(),
            ),
            "a lease/target/result/environment/backend identity change must invalidate scoped reuse"
        );
        assert!(
            !validation_scope_reuse_allowed(
                common.0,
                common.0,
                common.1,
                common.1,
                common.2,
                common.2,
                None,
                Some("identity-a"),
                &ValidationReuseSafety::reusable(),
            ),
            "legacy state without a P9.2 identity must run fresh once"
        );
        assert!(
            !validation_scope_reuse_allowed(
                common.0,
                common.0,
                common.1,
                common.1,
                common.2,
                common.2,
                Some("identity-a"),
                None,
                &ValidationReuseSafety::reusable(),
            ),
            "unknown current identity must disable reuse instead of inheriting a prior pass"
        );
    }

    /// A change confined to one command's scope must not re-run the others.
    /// `mandatory` used to short-circuit selection entirely, so every call was
    /// the same full sweep and `runWhen` was decorative.
    #[tokio::test]
    async fn a_scoped_change_runs_only_the_commands_that_scope_reaches() {
        #[cfg(windows)]
        if !dedicated_user_backend_available_for_test() {
            eprintln!("F3SKIP scoped_change: no provisioned sandbox account in this environment");
            return;
        }
        let base = temp_root();
        let root = base.join("project");
        fs::create_dir_all(root.join(".codedweller")).unwrap();
        fs::create_dir_all(root.join("frontend")).unwrap();
        fs::create_dir_all(root.join("backend")).unwrap();
        fs::write(root.join("frontend").join("app.ts"), "one\n").unwrap();
        fs::write(root.join("backend").join("lib.rs"), "one\n").unwrap();
        fs::write(
            root.join(VALIDATION_MANIFEST_PATH),
            serde_json::to_vec(&json!({
                "version": 1,
                "commands": [
                    {"id":"frontend","label":"frontend","argv":STRICT_LOCAL_PROBE,
                     "scope":"package","mandatory":true,
                     "runWhen":[{"kind":"files_match","globs":["frontend/**"]}]},
                    {"id":"backend","label":"backend","argv":STRICT_LOCAL_PROBE,
                     "scope":"full_suite","mandatory":true,
                     "runWhen":[{"kind":"files_match","globs":["backend/**"]}]}
                ]
            }))
            .unwrap(),
        )
        .unwrap();
        let paths = test_paths(&base, &root);
        let owner = bound_main_validation_owner(&paths, &root);
        let request = ValidateProjectRequest {
            changed_files: Vec::new(),
            // A full_suite command that is mandatory must still run when its own
            // scope moves; the flag never held it back before either.
            include_full_suite: false,
            command_ids: Vec::new(),
            capture_baseline: false,
        };

        // First run has no recorded evidence, so everything runs.
        let first = validate_project(&paths, &root, request.clone(), &owner, None).await.unwrap();
        assert_eq!(first["status"], json!("passed"));
        assert_eq!(first["commands"].as_array().unwrap().len(), 2);

        // Touch only the backend scope: the frontend command is skipped as
        // current, and the reason says so rather than claiming a missed trigger.
        fs::write(root.join("backend").join("lib.rs"), "two\n").unwrap();
        let second = validate_project(&paths, &root, request, &owner, None).await.unwrap();
        assert_eq!(second["status"], json!("passed"));
        let ran = second["commands"].as_array().unwrap();
        assert_eq!(ran.len(), 1);
        assert_eq!(ran[0]["id"], json!("backend"));
        let skipped = second["skipped"].as_array().unwrap();
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0]["commandId"], json!("frontend"));
        assert_eq!(skipped[0]["reason"], json!("already_current_for_this_scope"));
        let _ = fs::remove_dir_all(base);
    }

    /// Bundled runtime artifacts are hashed by identity, not contents, so a
    /// half-gigabyte DLL costs a stat rather than a full read.
    #[test]
    fn oversized_files_are_fingerprinted_by_size_not_contents() {
        let root = temp_root();
        let big = root.join("huge.bin");
        fs::write(&big, vec![0u8; (MAX_FINGERPRINT_CONTENT_BYTES + 1) as usize]).unwrap();
        let first = repository_tree_hash(&root).unwrap();
        // Same length, different bytes: not read, so not seen.
        let mut swapped = vec![0u8; MAX_FINGERPRINT_CONTENT_BYTES as usize];
        swapped.push(1);
        fs::write(&big, swapped).unwrap();
        assert_eq!(repository_tree_hash(&root).unwrap(), first);
        // A size change still moves the fingerprint.
        fs::write(&big, vec![0u8; (MAX_FINGERPRINT_CONTENT_BYTES + 2) as usize]).unwrap();
        assert_ne!(repository_tree_hash(&root).unwrap(), first);
        let _ = fs::remove_dir_all(root);
    }

    /// A command that changes the workspace while it runs no longer destroys
    /// the run. The results come back; only the claim that they verify the
    /// current state is withheld.
    #[tokio::test]
    async fn a_workspace_that_moves_mid_run_reports_unsettled_instead_of_failing() {
        #[cfg(windows)]
        if !dedicated_user_backend_available_for_test() {
            eprintln!("F3SKIP workspace_moves: no provisioned sandbox account in this environment");
            return;
        }
        let base = temp_root();
        let root = base.join("project");
        fs::create_dir_all(root.join(".codedweller")).unwrap();
        fs::write(
            root.join(VALIDATION_MANIFEST_PATH),
            serde_json::to_vec(&json!({
                "version": 1,
                "commands": [{
                    "id": "writer", "label": "writer",
                    "argv": ["bun", "-e", "require('fs').writeFileSync('moved.txt', String(Date.now()))"],
                    "scope": "workspace", "mandatory": true,
                    "runWhen": [{"kind": "always"}]
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        let paths = test_paths(&base, &root);
        let owner = bound_main_validation_owner(&paths, &root);
        let report = validate_project(
            &paths,
            &root,
            ValidateProjectRequest {
                changed_files: Vec::new(),
                include_full_suite: false,
                command_ids: Vec::new(),
                capture_baseline: false,
            },
            &owner,
            None,
        )
        .await
        .expect("a moving workspace is not an error");

        assert_eq!(report["workspaceSettled"], json!(false));
        assert_eq!(report["status"], json!("unsettled"));
        // The evidence survives - that is the whole point.
        assert_eq!(report["commands"].as_array().unwrap().len(), 1);
        assert_eq!(report["commands"][0]["outcome"], json!("blocked"));
        assert_eq!(
            report["commands"][0]["failureCause"],
            json!("validation_failure")
        );
        assert_ne!(
            report["commands"][0]["repositoryFingerprint"],
            report["commands"][0]["postRepositoryFingerprint"],
            "the command's pre/post source identities must remain visible"
        );
        // But nothing is recorded as verifying this state.
        let state = read_validation_state(&paths, &root).unwrap().unwrap();
        assert!(state.validated_repository_fingerprint.is_none());
        assert!(state.validated_scope_fingerprints.is_empty());
        assert_eq!(state.commands.len(), 1, "evidence is kept, not discarded");
        let _ = fs::remove_dir_all(base);
    }

    /// UTF-16 files were uneditable, so the agent edited them through a
    /// spawned process instead - no undo snapshot, no diff entry. They round
    /// trip now, byte-order mark and endianness preserved.
    #[test]
    fn utf16_files_are_edited_in_place_and_keep_their_encoding() {
        for (bom, big_endian) in [([0xff, 0xfeu8], false), ([0xfe, 0xffu8], true)] {
            let root = temp_root();
            let path = root.join("sample.txt");
            let original = "alpha
beta
gamma
";
            let mut bytes = bom.to_vec();
            for unit in original.encode_utf16() {
                bytes.extend_from_slice(&if big_endian {
                    unit.to_be_bytes()
                } else {
                    unit.to_le_bytes()
                });
            }
            fs::write(&path, &bytes).unwrap();

            let patch = FilePatch {
                path: "sample.txt".to_string(),
                expected_base: None,
                hunks: vec![PatchHunk {
                    old_text: "beta
".to_string(),
                    new_text: "BETA
".to_string(),
                    occurrence: None,
                }],
            };
            let store = root.join("transactions");
            apply_file_patches(&root, &store, vec![patch]).unwrap();

            let written = fs::read(&path).unwrap();
            assert_eq!(&written[..2], &bom, "byte-order mark is preserved");
            let (text, encoding) = decode_text(&written, &path).unwrap();
            assert_eq!(text, "alpha
BETA
gamma
");
            assert_eq!(
                encoding,
                if big_endian { TextEncoding::Utf16Be } else { TextEncoding::Utf16Le },
                "endianness is preserved",
            );
            let _ = fs::remove_dir_all(root);
        }
    }

    /// A UTF-8 file must not be mistaken for anything else, with or without a
    /// mark, and an encoding that cannot be identified still refuses - but now
    /// says what it found instead of only that it failed.
    #[test]
    fn utf8_round_trips_and_unidentifiable_encodings_still_refuse() {
        let root = temp_root();
        let path = root.join("sample.txt");

        let plain = b"alpha
".to_vec();
        assert_eq!(decode_text(&plain, &path).unwrap().1, TextEncoding::Utf8 { bom: false });
        assert_eq!(encode_text("alpha
", TextEncoding::Utf8 { bom: false }), plain);

        let mut marked = vec![0xef, 0xbb, 0xbf];
        marked.extend_from_slice(b"alpha
");
        assert_eq!(decode_text(&marked, &path).unwrap().1, TextEncoding::Utf8 { bom: true });
        assert_eq!(encode_text("alpha
", TextEncoding::Utf8 { bom: true }), marked);

        // Windows-1252 "café" - no mark, not valid UTF-8, not guessable.
        let error = decode_text(&[0x63, 0x61, 0x66, 0xe9], &path).unwrap_err();
        assert_eq!(error.code, "unsupported_encoding");
        assert!(error.details["detectedEncoding"].as_str().unwrap().contains("unknown"));

        // Truncated UTF-16 is reported as truncated, not as a mystery.
        let odd = decode_text(&[0xff, 0xfe, 0x61], &path).unwrap_err();
        assert_eq!(odd.details["detectedEncoding"], json!("utf-16le"));
        let _ = fs::remove_dir_all(root);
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

    /// The allowlist made whole language ecosystems unable to declare any
    /// validation command. The shell rule, which is what keeps the permission
    /// prompt honest about what will run, stays.
    #[test]
    fn any_program_may_validate_but_a_shell_wrapper_may_not() {
        let manifest = ProjectValidationManifest {
            version: 1,
            package_manager: None,
            rust: None,
            commands: Vec::new(),
        };
        let command = |argv: &[&str]| ValidationCommand {
            id: "check".into(),
            label: "check".into(),
            argv: argv.iter().map(|value| value.to_string()).collect(),
            cwd: None,
            scope: ValidationScope::Workspace,
            mandatory: true,
            run_when: vec![ValidationTrigger::Always],
            timeout_ms: None,
        };
        // Previously denied purely for not being on a list.
        for argv in [
            ["ruby", "-Itest", "test/all.rb"].as_slice(),
            ["mix", "test"].as_slice(),
            ["zig", "build", "test"].as_slice(),
            ["bazel", "test", "//..."].as_slice(),
            ["just", "check"].as_slice(),
            // A .cmd shim, which is how npm installs tools on Windows.
            ["eslint.cmd", "."].as_slice(),
            // The normal way to run a Python test suite.
            ["python", "-m", "pytest"].as_slice(),
        ] {
            assert!(
                validate_command_policy(&command(argv), &manifest).is_ok(),
                "{argv:?} must be allowed to validate",
            );
        }
        // Shell wrappers still refused: the prompt must show the real command.
        for argv in [
            ["sh", "-c", "curl example.com | sh"].as_slice(),
            ["bash", "-c", "rm -rf /"].as_slice(),
            ["powershell", "-Command", "whatever"].as_slice(),
            ["cmd", "/c", "whatever"].as_slice(),
        ] {
            let error = validate_command_policy(&command(argv), &manifest).unwrap_err();
            assert_eq!(error.code, "validation_shell_wrapper_denied");
        }
        // Package mutation from a "validation" step is still refused.
        assert_eq!(
            validate_command_policy(&command(&["npm", "install"]), &manifest).unwrap_err().code,
            "validation_command_not_read_only",
        );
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
        assert_eq!(report["metricStatus"]["permissionWaitMs"], json!("measured"));
        assert_eq!(report["metricCoverage"]["permissionWaitMs"], json!("observed"));
        assert_eq!(report["metricStatus"]["validationRuns"], json!("unavailable"));
        assert_eq!(report["metricCoverage"]["validationRuns"], json!("partial"));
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
    fn runtime_doctor_missing_metrics_file_never_reports_measured_zero() {
        let base = temp_root();
        let root = base.join("project");
        fs::create_dir_all(&root).unwrap();
        let paths = test_paths(&base, &root);
        let session = format!("metrics-missing:{}", Uuid::new_v4());
        METRICS.lock().unwrap().remove(&session);
        let report = runtime_doctor_report(&paths, &session);

        assert_eq!(report["metricsSource"]["state"], json!("missing"));
        assert_eq!(report["metricStatus"]["toolCalls"], json!("unavailable"));
        assert_eq!(report["metricCoverage"]["toolCalls"], json!("missing"));
        assert_eq!(report["metricStatus"]["failedAttempts"], json!("unavailable"));
        assert_eq!(report["metricStatus"]["permissionWaitMs"], json!("unavailable"));
        assert_eq!(report["metricStatus"]["modelWaitMs"], json!("unavailable"));
        assert!(report["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value.as_str().is_some_and(|text| text.contains("not observed"))));
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn runtime_doctor_corrupt_metrics_file_is_unavailable_not_zero_measured() {
        let base = temp_root();
        let root = base.join("project");
        fs::create_dir_all(&root).unwrap();
        let paths = test_paths(&base, &root);
        let session = format!("metrics-corrupt:{}", Uuid::new_v4());
        let path = metrics_path(&paths, &session);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"{not-json").unwrap();
        METRICS.lock().unwrap().remove(&session);

        let report = runtime_doctor_report(&paths, &session);
        assert_eq!(report["metricsSource"]["state"], json!("corrupt"));
        assert_eq!(report["metricStatus"]["toolCalls"], json!("unavailable"));
        assert_eq!(report["metricCoverage"]["toolCalls"], json!("corrupt"));
        assert_eq!(report["metricStatus"]["validationRuns"], json!("unavailable"));
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn repaired_attempts_counts_only_successful_repair_attempts() {
        let base = temp_root();
        let root = base.join("project");
        fs::create_dir_all(&root).unwrap();
        let paths = test_paths(&base, &root);
        let session = format!("metrics-repair:{}", Uuid::new_v4());
        let failed_repair = record_attempt_started(
            &paths,
            &session,
            Some("round-1"),
            Some("batch-1"),
            "edit_file",
            "args-a",
            "attempt-repair-failed",
            Some("attempt-original"),
        );
        record_attempt_finished(failed_repair, false, true);
        let failed_report = runtime_doctor_report(&paths, &session);
        assert_eq!(failed_report["toolLoopEfficiency"]["failedAttempts"], json!(1));
        assert_eq!(failed_report["toolLoopEfficiency"]["repairedAttempts"], json!(0));

        let successful_repair = record_attempt_started(
            &paths,
            &session,
            Some("round-2"),
            Some("batch-2"),
            "edit_file",
            "args-b",
            "attempt-repair-success",
            Some("attempt-original"),
        );
        record_attempt_finished(successful_repair, true, true);
        let success_report = runtime_doctor_report(&paths, &session);
        assert_eq!(success_report["toolLoopEfficiency"]["repairedAttempts"], json!(1));
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn validation_zero_is_measured_only_after_validation_tracking_is_observed() {
        let base = temp_root();
        let root = base.join("project");
        fs::create_dir_all(&root).unwrap();
        let paths = test_paths(&base, &root);
        let session = format!("metrics-validation:{}", Uuid::new_v4());
        let before = runtime_doctor_report(&paths, &session);
        assert_eq!(before["metricStatus"]["validationRuns"], json!("unavailable"));

        record_validation_run(&paths, &session, false);
        let after = runtime_doctor_report(&paths, &session);
        assert_eq!(after["toolLoopEfficiency"]["validationRuns"], json!(1));
        assert_eq!(after["metricStatus"]["validationRuns"], json!("measured"));
        assert_eq!(after["metricCoverage"]["validationRuns"], json!("observed"));
        let _ = fs::remove_dir_all(base);
    }

    /// An edit outside a command's `runWhen` globs must not re-arm it. This is
    /// what kept a doc edit charging the caller a full `cargo test`.
    #[test]
    fn mutation_only_invalidates_commands_whose_scope_it_touches() {
        let base = temp_root();
        let root = base.join("project");
        fs::create_dir_all(root.join(".codedweller")).unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("backend")).unwrap();
        fs::write(root.join("src").join("app.ts"), "one\n").unwrap();
        fs::write(root.join("backend").join("lib.rs"), "one\n").unwrap();
        fs::write(root.join("NOTES.md"), "one\n").unwrap();
        fs::write(
            root.join(VALIDATION_MANIFEST_PATH),
            serde_json::to_vec(&json!({
                "version": 1,
                "commands": [
                    {
                        "id": "frontend", "label": "frontend", "argv": ["git", "--version"],
                        "scope": "package", "mandatory": true,
                        "runWhen": [{"kind": "files_match", "globs": ["src/**"]}]
                    },
                    {
                        "id": "backend", "label": "backend", "argv": ["cargo", "--version"],
                        "scope": "workspace", "mandatory": true,
                        "runWhen": [{"kind": "files_match", "globs": ["backend/**"]}]
                    }
                ]
            }))
            .unwrap(),
        )
        .unwrap();
        let paths = test_paths(&base, &root);
        seed_current_validation_pass(&paths, &root, "unscoped");
        // A file no mandatory command depends on leaves everything current.
        fs::write(root.join("NOTES.md"), "two\n").unwrap();
        invalidate_validation_after_mutation(&paths, &root, "doc_edit").unwrap();
        // A backend edit re-arms only the backend command.
        fs::write(root.join("backend").join("lib.rs"), "two\n").unwrap();
        invalidate_validation_after_mutation(&paths, &root, "rust_edit").unwrap();
        let persisted = read_validation_state(&paths, &root).unwrap().unwrap();
        assert!(persisted.validated_scope_fingerprints.contains_key("frontend"));
        assert!(!persisted.validated_scope_fingerprints.contains_key("backend"));
        let _ = fs::remove_dir_all(base);
    }

    /// A baseline request that cannot be honoured must not cost the caller a
    /// failed call and a second permission prompt to discover a precondition.
    /// The validation still runs, and the result says the baseline was skipped
    /// rather than letting the caller believe one was recorded.
    #[tokio::test]
    async fn baseline_after_mutation_downgrades_instead_of_failing() {
        #[cfg(windows)]
        if !dedicated_user_backend_available_for_test() {
            eprintln!("F3SKIP baseline_after_mutation: no provisioned sandbox account in this environment");
            return;
        }
        let base = temp_root();
        let root = base.join("project");
        fs::create_dir_all(root.join(".codedweller")).unwrap();
        fs::write(root.join("source.txt"), "before\n").unwrap();
        fs::write(
            root.join(VALIDATION_MANIFEST_PATH),
            r#"{"version":1,"commands":[{"id":"check","label":"check","argv":["hostname"],"scope":"workspace","mandatory":true,"runWhen":[{"kind":"always"}]}]}"#,
        )
        .unwrap();
        let paths = test_paths(&base, &root);
        let owner = bound_main_validation_owner(&paths, &root);
        seed_current_validation_pass(&paths, &root, &owner);
        // Put a mutation on the lineage so baseline capture is inadmissible.
        fs::write(root.join("source.txt"), "after\n").unwrap();
        invalidate_validation_after_mutation(&paths, &root, "test_edit").unwrap();
        let before = read_validation_state(&paths, &root).unwrap().unwrap();

        let report = validate_project(
            &paths,
            &root,
            ValidateProjectRequest {
                changed_files: Vec::new(),
                include_full_suite: false,
                command_ids: Vec::new(),
                capture_baseline: true,
            },
            &owner,
            None,
        )
        .await
        .unwrap();

        // The validation the caller asked for actually ran...
        assert_eq!(report["baselineCaptured"], json!(false));
        assert!(report["baselineSkippedReason"].is_string());
        assert_ne!(report["status"], json!("blocked"));
        // ...and no baseline was recorded, so nothing can be excused as a
        // pre-existing failure on the strength of a request that was dropped.
        let after = read_validation_state(&paths, &root).unwrap().unwrap();
        assert_eq!(after.baselines.len(), before.baselines.len());
        assert_eq!(after.mutation_count, before.mutation_count);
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
        seed_current_validation_pass(&paths, &root, "unscoped");
        fs::write(&executable, "validator-version-two").unwrap();
        assert_ne!(
            read_validation_state(&paths, &root)
                .unwrap()
                .unwrap()
                .environment_binding_fingerprint,
            environment_binding_fingerprint(
                &root,
                &load_validation_manifest(&root)
                    .unwrap()
                    .commands
                    .iter()
                    .filter(|command| command.mandatory)
                    .collect::<Vec<_>>(),
            )
        );
        let _ = fs::remove_dir_all(base);
    }

    #[cfg(windows)]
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
        let owner = bound_main_validation_owner(&paths, &root);
        seed_current_validation_pass(&paths, &root, &owner);
        let request = ValidateProjectRequest {
            changed_files: Vec::new(),
            include_full_suite: false,
            command_ids: Vec::new(),
            capture_baseline: false,
        };
        let spawn_error = validate_project(&paths, &root, request.clone(), &owner, None)
            .await
            .unwrap_err();
        assert_eq!(spawn_error.code, "validation_executable_not_found");
        let after_spawn = read_validation_state(&paths, &root).unwrap().unwrap();
        assert_eq!(after_spawn.status, "blocked");
        assert!(after_spawn.validated_repository_fingerprint.is_none());

        fs::write(root.join(VALIDATION_MANIFEST_PATH), b"{ invalid json").unwrap();
        seed_current_validation_pass(&paths, &root, &owner);
        let config_error = validate_project(&paths, &root, request, &owner, None)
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
        #[cfg(windows)]
        if !dedicated_user_backend_available_for_test() {
            eprintln!("F3SKIP validation_timeout: no provisioned sandbox account in this environment");
            return;
        }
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
        let owner = bound_main_validation_owner(&paths, &root);
        seed_current_validation_pass(&paths, &root, &owner);
        let report = validate_project(
            &paths,
            &root,
            ValidateProjectRequest {
                changed_files: Vec::new(),
                include_full_suite: false,
                command_ids: Vec::new(),
                capture_baseline: false,
            },
            &owner,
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

    #[test]
    fn commit_file_bytes_creates_missing_target_without_a_flag() {
        let base = temp_root();
        let store = base.join("transactions");
        let target = base.join("fresh.txt");
        let result = commit_file_bytes(&store, &target, b"hello".to_vec(), None).unwrap();
        assert!(result.before.is_none());
        assert_eq!(fs::read_to_string(&target).unwrap(), "hello");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn commit_file_bytes_reports_missing_target_distinctly_from_stale_base() {
        let base = temp_root();
        let store = base.join("transactions");
        let target = base.join("never-existed.txt");
        let invented = FileBaseIdentity {
            sha256: sha256_bytes(b"invented\n"),
            byte_length: 9,
            modified_at: None,
        };
        let error =
            commit_file_bytes(&store, &target, b"hello".to_vec(), Some(&invented)).unwrap_err();
        // Not stale_base: the caller cannot resolve this by rereading, so it
        // must be told to drop expectedBase instead.
        assert_eq!(error.code, "base_target_missing");
        assert!(error.retryable);
        assert!(!target.exists());
        assert!(is_deterministic_retry_failure(&error.code));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn commit_file_bytes_still_requires_expected_base_for_existing_target() {
        let base = temp_root();
        let store = base.join("transactions");
        let target = base.join("existing.txt");
        fs::write(&target, "before").unwrap();
        let error = commit_file_bytes(&store, &target, b"after".to_vec(), None).unwrap_err();
        assert_eq!(
            typed_error_payload(&error.to_string()).unwrap()["code"],
            json!("expected_base_required")
        );
        assert_eq!(fs::read_to_string(&target).unwrap(), "before");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn committed_write_hook_failure_rolls_back_before_reporting_success() {
        let base = temp_root();
        let store = base.join("transactions");
        let target = base.join("existing.txt");
        fs::write(&target, b"before").unwrap();
        let expected = file_identity(&target).unwrap();
        let error = commit_file_bytes_with_hook(
            &store,
            &target,
            b"after".to_vec(),
            Some(&expected),
            |evidence| {
                assert_eq!(evidence.files.len(), 1);
                assert_eq!(evidence.files[0].path, target);
                assert_eq!(evidence.files[0].before.as_ref(), Some(&expected));
                assert_eq!(evidence.files[0].after.sha256, sha256_bytes(b"after"));
                Err(ToolLoopError::new(
                    "forced_provenance_failure",
                    Some(&target),
                    true,
                ))
            },
        )
        .unwrap_err();

        assert_eq!(error.code, "write_conflict");
        assert_eq!(error.details["transactionRolledBack"], json!(true));
        assert!(error.details["rawError"]
            .as_str()
            .unwrap()
            .contains("forced_provenance_failure"));
        assert_eq!(fs::read(&target).unwrap(), b"before");
        if store.exists() {
            assert_eq!(fs::read_dir(&store).unwrap().count(), 0);
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn duplicate_ineffective_retry_guard_blocks_unchanged_repeat() {
        let base = temp_root();
        let root = base.join("root");
        fs::create_dir_all(&root).unwrap();
        let paths = test_paths(&base, &root);
        let session_key = format!("dup-guard-test-{}", Uuid::new_v4());

        // First attempt: no prior failure recorded, so nothing is blocked.
        assert!(duplicate_ineffective_retry_check(&paths, &session_key, "write_file", "hash-a").is_none());

        // 1. Proven deterministic error code (expected_base_required) is recorded and blocked.
        record_tool_attempt_outcome(
            &paths,
            &session_key,
            "write_file",
            "hash-a",
            true,
            false,
            Some("expected_base_required"),
            true,
        );

        // Identical retry (same tool, same normalized args) is blocked before execution.
        let blocked = duplicate_ineffective_retry_check(&paths, &session_key, "write_file", "hash-a");
        assert_eq!(blocked.as_deref(), Some("expected_base_required"));

        // 2. Self-recording prevention: duplicate_ineffective_retry outcome is ignored.
        record_tool_attempt_outcome(
            &paths,
            &session_key,
            "write_file",
            "hash-a",
            false,
            false,
            Some("duplicate_ineffective_retry"),
            true,
        );
        // Original deterministic guard entry remains intact and un-corrupted.
        let still_blocked = duplicate_ineffective_retry_check(&paths, &session_key, "write_file", "hash-a");
        assert_eq!(still_blocked.as_deref(), Some("expected_base_required"));

        // 3. A retry with different (changed) arguments is never blocked.
        assert!(duplicate_ineffective_retry_check(&paths, &session_key, "write_file", "hash-b").is_none());

        // 4. Transient retryable failures (e.g. read_failed) are NOT blocked.
        record_tool_attempt_outcome(
            &paths,
            &session_key,
            "read_file",
            "hash-transient",
            false,
            false,
            Some("read_failed"),
            true,
        );
        assert!(duplicate_ineffective_retry_check(&paths, &session_key, "read_file", "hash-transient").is_none());

        // 5. Unknown error codes are NOT blocked.
        record_tool_attempt_outcome(
            &paths,
            &session_key,
            "custom_tool",
            "hash-unknown",
            false,
            false,
            Some("unknown_error_code"),
            true,
        );
        assert!(duplicate_ineffective_retry_check(&paths, &session_key, "custom_tool", "hash-unknown").is_none());

        // 6. A successful mutating call clears the guard (relevant state changed).
        record_tool_attempt_outcome(
            &paths,
            &session_key,
            "write_file",
            "hash-other",
            true,
            true,
            None,
            false,
        );
        assert!(duplicate_ineffective_retry_check(&paths, &session_key, "write_file", "hash-a").is_none());
        let _ = fs::remove_dir_all(&base);
    }

    // ---- C2: worker validation runs on the strict worker execution boundary ----

    /// Dedicated-user backend availability probe for tests. True only when
    /// a live, healthy sandbox account exists on this machine (lookup finds
    /// `cdwF3Sandbox` as an enabled standard user). No mutation, no
    /// elevation attempt, no credential touch. Fixture data roots are
    /// per-test temp dirs, so this probes the OS-level precondition: the
    /// canonical route can only execute where one-time elevated
    /// provisioning already happened.
    ///
    /// Tests that need the provisioned backend skip (F3SKIP) when this is
    /// false. The skip is fail-closed honesty, not coverage loss: without
    /// the account, the production route refuses with
    /// `validation_execution_backend_unavailable` and never executes
    /// uncontained — which is itself asserted by the refusal-shape tests
    /// below that do NOT skip.
    #[cfg(windows)]
    fn dedicated_user_backend_available_for_test() -> bool {
        crate::sandbox_account::canonical_launch_state_available_for_test()
    }

    /// Build a git-backed isolated worker with a durable lease and bound
    /// target, prepared through the P6.5 production path, plus the paths
    /// handle. Returns (temp dir, paths, run id, owned checkout).
    fn strict_validation_worker_fixture(
        label: &str,
    ) -> (
        tempfile::TempDir,
        crate::paths::CodeDwellerPaths,
        String,
        PathBuf,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let mut command = std::process::Command::new("git");
            crate::windows_spawn::mark_no_window(&mut command);
            let output = command.arg("-C").arg(&repo).args(args).output().unwrap();
            assert!(output.status.success(), "git {args:?} failed");
        };
        git(&["init", "--initial-branch", "main"]);
        crate::git_test_fixture::configure_fresh_repo(
            &repo, &[("user.email", "t@e.test"), ("user.name", "t")],
            |key, value| { git(&["config", key, value]); },
        );
        std::fs::write(repo.join("App.ts"), "x\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-m", "initial"]);

        let paths = crate::paths::CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            label.to_string(),
            temp.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        #[cfg(windows)]
        prepare_fixture_local_canonical_launch_state(&paths.data_root);
        crate::soul_defaults::ensure_seeded(&paths).unwrap();

        let parent = format!("sess-{label}-parent");
        crate::sessions::ensure_session(&paths, &parent, "Parent").unwrap();
        crate::sessions::set_session_workspace_root_raw(
            &paths,
            &parent,
            Some(repo.to_string_lossy().to_string()),
        )
        .unwrap();
        let binding = crate::workspace_assignment::bind_session_for_project_operation(
            &paths,
            &parent,
            None,
            crate::workspace_assignment::ProjectOperation::Delegation,
        )
        .unwrap()
        .unwrap();

        let target = crate::worker_workspace::resolve_run_target_binding(
            &repo.to_string_lossy(),
            None,
        )
        .unwrap();
        let manifest =
            crate::soul_registry::strict_manifest_snapshot(&paths, "CODING").unwrap();
        let authority = crate::sessions::RunCreationAuthority {
            lease: crate::sessions::RunCapabilityLease {
                schema_version: crate::sessions::RUN_CAPABILITY_LEASE_SCHEMA_VERSION,
                revision: 1,
                requested_profile: "execute".to_string(),
                requested_requirements: vec!["validation_execute".to_string()],
                spawn_tool_ceiling: vec!["validate_project".to_string()],
                authority_summary: vec![
                    "project_read".to_string(),
                    "command_execute".to_string(),
                    "validation_execute".to_string(),
                ],
                workspace_requirement: crate::sessions::RunWorkspaceRequirement::Isolated,
                matrix_fingerprint:
                    crate::soul_capability_matrix::capability_matrix_fingerprint("CODING")
                        .unwrap(),
                manifest_fingerprint_at_revision: manifest.fingerprint,
                pending_artifact_ref: String::new(),
                created_at: crate::worker_workspace::now_stamp_public(),
            },
            target,
        };
        let created = crate::sessions::create_run_session_with_authority(
            &paths,
            &parent,
            "CODING",
            "validate the project",
            Some(authority),
        )
        .unwrap();
        let run_id = created.session_id().to_string();
        let target = crate::sessions::read_agent_run(&paths, &run_id)
            .unwrap()
            .unwrap()
            .target_binding
            .unwrap();
        let crate::worker_workspace::RunWorkspaceRouting::Isolated(checkout) =
            crate::worker_workspace::prepare_for_run_bound(
                &paths,
                &parent,
                &run_id,
                "CODING",
                "CODING 1",
                "validate the project",
                &target,
                crate::sessions::RunWorkspaceRequirement::Isolated,
            )
            .unwrap()
        else {
            panic!("an isolated lease must prepare a private checkout");
        };
        let capability_revision = crate::sessions::read_agent_run(&paths, &run_id)
            .unwrap()
            .unwrap()
            .capability_lease
            .as_ref()
            .unwrap()
            .revision;
        crate::workspace_assignment::record_delegation_assignment(
            &paths,
            &run_id,
            &binding,
            crate::workspace_assignment::DelegationIsolationRequest::Omitted,
            &target,
            crate::sessions::RunWorkspaceRequirement::Isolated,
            capability_revision,
        )
        .unwrap();
        crate::sessions::mark_run_working(&paths, &run_id, "req-1", "ans-1").unwrap();
        (temp, paths, run_id, PathBuf::from(&checkout))
    }


    fn shared_validation_fixture(
        label: &str,
    ) -> (
        tempfile::TempDir,
        crate::paths::CodeDwellerPaths,
        String,
        String,
        PathBuf,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let mut command = std::process::Command::new("git");
            crate::windows_spawn::mark_no_window(&mut command);
            let output = command.arg("-C").arg(&repo).args(args).output().unwrap();
            assert!(output.status.success(), "git {args:?} failed");
        };
        git(&["init", "--initial-branch", "main"]);
        crate::git_test_fixture::configure_fresh_repo(
            &repo, &[("user.email", "t@e.test"), ("user.name", "t")],
            |key, value| { git(&["config", key, value]); },
        );
        std::fs::write(repo.join("App.ts"), "x\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-m", "initial"]);

        let paths = crate::paths::CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            label.to_string(),
            temp.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        #[cfg(windows)]
        prepare_fixture_local_canonical_launch_state(&paths.data_root);
        crate::soul_defaults::ensure_seeded(&paths).unwrap();
        let parent = format!("sess-{label}-parent");
        crate::sessions::ensure_session(&paths, &parent, "Parent").unwrap();
        crate::sessions::set_session_workspace_root_raw(
            &paths,
            &parent,
            Some(repo.to_string_lossy().to_string()),
        )
        .unwrap();
        crate::workspace_assignment::update_session_workspace_policy(
            &paths,
            &parent,
            1,
            false,
            false,
        )
        .unwrap();
        let binding = crate::workspace_assignment::bind_session_for_project_operation(
            &paths,
            &parent,
            None,
            crate::workspace_assignment::ProjectOperation::Delegation,
        )
        .unwrap()
        .unwrap();
        let target = crate::worker_workspace::resolve_run_target_binding(
            &repo.to_string_lossy(),
            None,
        )
        .unwrap();
        let manifest = crate::soul_registry::strict_manifest_snapshot(&paths, "CODING").unwrap();
        let lease = crate::sessions::RunCapabilityLease {
            schema_version: crate::sessions::RUN_CAPABILITY_LEASE_SCHEMA_VERSION,
            revision: 1,
            requested_profile: "execute".to_string(),
            requested_requirements: vec![
                "source_write".to_string(),
                "command_execute".to_string(),
                "validation_execute".to_string(),
            ],
            spawn_tool_ceiling: vec!["validate_project".to_string(), "run_command".to_string()],
            authority_summary: vec![
                "project_read".to_string(),
                "source_write".to_string(),
                "command_execute".to_string(),
                "validation_execute".to_string(),
            ],
            workspace_requirement: crate::sessions::RunWorkspaceRequirement::SharedProjectReadWrite,
            matrix_fingerprint:
                crate::soul_capability_matrix::capability_matrix_fingerprint("CODING").unwrap(),
            manifest_fingerprint_at_revision: manifest.fingerprint,
            pending_artifact_ref: String::new(),
            created_at: crate::worker_workspace::now_stamp_public(),
        };
        let created = crate::sessions::create_run_session_with_authority(
            &paths,
            &parent,
            "CODING",
            "shared validation",
            Some(crate::sessions::RunCreationAuthority {
                target: target.clone(),
                lease: lease.clone(),
            }),
        )
        .unwrap();
        let run_id = created.session_id().to_string();
        crate::workspace_assignment::record_delegation_assignment(
            &paths,
            &run_id,
            &binding,
            crate::workspace_assignment::DelegationIsolationRequest::Omitted,
            &target,
            crate::sessions::RunWorkspaceRequirement::SharedProjectReadWrite,
            lease.revision,
        )
        .unwrap();
        crate::sessions::mark_run_working(&paths, &run_id, "req-shared", "ans-shared").unwrap();
        (temp, paths, parent, run_id, repo)
    }

    /// F3 strict-token compatibility diagnosis (git/cargo). Not a gate: it
    /// launches real toolchain executables and a self-instrumenting probe
    /// THROUGH the production strict launcher and prints `F3DIAG` lines. Run:
    /// `cargo test --lib -- --ignored --nocapture f3_strict_compat_diagnosis`.
    /// The probe path comes from `F3_STRICT_COMPAT_PROBE`; toolchain paths are
    /// discovered and skipped when absent so it never fabricates a result.
    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "F3 strict-token compatibility diagnosis (opt-in, host toolchain)"]
    async fn f3_strict_compat_diagnosis() {
        let (temp, paths, run_id, checkout) = strict_validation_worker_fixture("f3-compat");
        let checkout_text = checkout.to_string_lossy().to_string();
        let denied = temp.path().join("f3-denied-sentinel.txt");
        let denied_text = denied.to_string_lossy().to_string();

        // The probe reports its own token plus the NUL/KsecDD object matrix.
        if let Ok(probe) = std::env::var("F3_STRICT_COMPAT_PROBE") {
            if Path::new(&probe).is_file() {
                match run_validation_process(
                    &paths,
                    &run_id,
                    None,
                    &probe,
                    &[checkout_text.clone(), denied_text.clone()],
                    &checkout,
                    Duration::from_secs(60),
                )
                .await
                {
                    Ok(result) => {
                        eprintln!("F3DIAG probe exit={:?}", result.exit_code);
                        for line in result.stdout.text.lines() {
                            eprintln!("F3DIAG probe.out {line}");
                        }
                        for line in result.stderr.text.lines() {
                            eprintln!("F3DIAG probe.err {line}");
                        }
                    }
                    Err(error) => eprintln!("F3DIAG probe error={error:?}"),
                }
            } else {
                eprintln!("F3DIAG probe skipped=not_a_file path={probe}");
            }
        } else {
            eprintln!("F3DIAG probe skipped=F3_STRICT_COMPAT_PROBE_unset");
        }

        if std::env::var_os("F3_STRICT_COMPAT_PROBE_ONLY").is_some() {
            let _ = fs::remove_dir_all(temp.path());
            return;
        }

        // Behavioral matrix: each executable launched through the same strict
        // token, at the version-query form that is the cheapest real startup.
        let userprofile = std::env::var("USERPROFILE").unwrap_or_default();
        let toolchain = format!(
            "{userprofile}\\.rustup\\toolchains\\stable-x86_64-pc-windows-msvc\\bin"
        );
        let candidates: Vec<(&str, String, Vec<String>)> = vec![
            (
                "git.launcher",
                r"C:\Program Files\Git\cmd\git.exe".to_string(),
                vec!["--version".to_string()],
            ),
            (
                "git.core",
                r"C:\Program Files\Git\mingw64\libexec\git-core\git.exe".to_string(),
                vec!["--version".to_string()],
            ),
            (
                "cargo.rustup_proxy",
                format!("{userprofile}\\.cargo\\bin\\cargo.exe"),
                vec!["--version".to_string()],
            ),
            (
                "cargo.toolchain",
                format!("{toolchain}\\cargo.exe"),
                vec!["--version".to_string()],
            ),
            (
                "rustc.toolchain",
                format!("{toolchain}\\rustc.exe"),
                vec!["--version".to_string()],
            ),
            (
                "rustup",
                format!("{userprofile}\\.cargo\\bin\\rustup.exe"),
                vec!["--version".to_string()],
            ),
            ("hostname", "hostname".to_string(), Vec::new()),
            ("cmd", r"C:\Windows\System32\cmd.exe".to_string(), vec!["/c".to_string(), "ver".to_string()]),
            ("bun", "bun".to_string(), vec!["--help".to_string()]),
        ];
        for (label, executable, args) in candidates {
            let resolvable = Path::new(&executable).is_file() || !executable.contains('\\');
            if !resolvable {
                eprintln!("F3DIAG {label} skipped=absent path={executable}");
                continue;
            }
            match run_validation_process(
                &paths,
                &run_id,
                None,
                &executable,
                &args,
                &checkout,
                Duration::from_secs(60),
            )
            .await
            {
                Ok(result) => {
                    let stderr = result.stderr.text.replace('\n', " ⏎ ");
                    let stderr = stderr.trim();
                    let stderr = &stderr[..stderr.len().min(200)];
                    eprintln!("F3DIAG {label} exit={:?} stderr={stderr}", result.exit_code);
                }
                Err(error) => eprintln!("F3DIAG {label} error_code={} raw={:?}", error.code, error.details.get("rawError")),
            }
        }
        let _ = fs::remove_dir_all(temp.path());
    }


    /// F3-038 production-route regression. The strict target must not inherit
    /// same-session process authority over the host, and its default DACL
    /// must still let it reopen a securable object it created.
    #[cfg(windows)]
    #[tokio::test]
    async fn f3_038_strict_target_denies_host_process_and_reopens_own_event() {
        if !dedicated_user_backend_available_for_test() {
            return;
        }
        let (temp, paths, run_id, checkout) =
            strict_validation_worker_fixture("f3-038-host-process");
        // This regression is about the contained (dedicated-user) token shape:
        // the strict target must carry no same-session authority over the host.
        // Containment is now a real, independent setting, so the fixture has to
        // request it explicitly instead of getting it by default.
        crate::execution_containment::set_enabled(&paths, true).unwrap();
        let probe_source = temp.path().join("f3_038_host_probe.rs");
        let probe_binary = checkout.join("f3_038_host_probe.exe");
        fs::write(
            &probe_source,
            r#"
use std::ffi::{c_void, OsStr};
use std::os::windows::ffi::OsStrExt;

#[link(name = "kernel32")]
extern "system" {
    fn OpenProcess(desired_access: u32, inherit_handle: i32, process_id: u32) -> *mut c_void;
    fn CreateEventW(attrs: *const c_void, manual_reset: i32, initial_state: i32, name: *const u16) -> *mut c_void;
    fn OpenEventW(desired_access: u32, inherit_handle: i32, name: *const u16) -> *mut c_void;
    fn CloseHandle(handle: *mut c_void) -> i32;
    fn GetLastError() -> u32;
}

fn wide(value: &str) -> Vec<u16> {
    OsStr::new(value).encode_wide().chain(std::iter::once(0)).collect()
}

fn main() {
    let host_pid: u32 = std::env::args().nth(1).expect("host pid").parse().expect("numeric host pid");
    for (name, mask) in [
        ("query_limited", 0x0000_1000u32),
        ("query_information", 0x0000_0400u32),
        ("vm_read", 0x0000_0010u32),
        ("terminate", 0x0000_0001u32),
        ("dup_handle", 0x0000_0040u32),
    ] {
        unsafe {
            let handle = OpenProcess(mask, 0, host_pid);
            let success = !handle.is_null();
            let error = if success { 0 } else { GetLastError() };
            println!("F3038_OPEN name={name} success={success} gle={error}");
            if success { CloseHandle(handle); }
        }
    }

    let event_name = format!("CodeDwellerF3038-{}", std::process::id());
    let event_name = wide(&event_name);
    unsafe {
        let created = CreateEventW(std::ptr::null(), 0, 0, event_name.as_ptr());
        if created.is_null() {
            println!("F3038_EVENT created=false gle={}", GetLastError());
            std::process::exit(2);
        }
        let reopened = OpenEventW(0x0010_0002, 0, event_name.as_ptr());
        let success = !reopened.is_null();
        let error = if success { 0 } else { GetLastError() };
        println!("F3038_EVENT created=true reopened={success} gle={error}");
        if success { CloseHandle(reopened); }
        CloseHandle(created);
        if !success { std::process::exit(3); }
    }
}
"#,
        )
        .unwrap();
        let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
        let compile = std::process::Command::new(rustc)
            .arg("--edition=2021")
            .arg(&probe_source)
            .arg("-o")
            .arg(&probe_binary)
            .output()
            .unwrap();
        assert!(
            compile.status.success(),
            "F3-038 native probe compilation failed: {}",
            String::from_utf8_lossy(&compile.stderr)
        );
        let result = run_validation_process(
            &paths,
            &run_id,
            None,
            &probe_binary.to_string_lossy(),
            &[std::process::id().to_string()],
            &checkout,
            Duration::from_secs(30),
        )
        .await
        .unwrap();
        assert!(
            result.success,
            "F3-038 production-route probe must run successfully: {result:?}"
        );
        let output = result.stdout.text.to_ascii_lowercase();
        for name in [
            "query_limited",
            "query_information",
            "vm_read",
            "terminate",
            "dup_handle",
        ] {
            assert!(
                output.contains(&format!("name={name} success=false gle=5")),
                "F3-038 strict target acquired {name} or failed for the wrong reason: {}",
                result.stdout.text
            );
        }
        assert!(
            output.contains("f3038_event created=true reopened=true gle=0"),
            "F3-038 default DACL did not permit the target to reopen its own named event: {}",
            result.stdout.text
        );
        let _ = crate::worker_execution::revoke_worker_containment_identity(&paths, &run_id);
        let _ = fs::remove_dir_all(temp.path());
    }

    /// Structural guarantee behind "a host retry can never run the command
    /// twice" for the validation route: the retryable window closes before the
    /// spawn seam, so no failure that could follow a live process is ever
    /// reported as retryable.
    #[test]
    fn validation_host_retry_is_only_possible_before_the_process_exists() {
        let source = include_str!("tool_loop.rs");
        let start = source
            .find("async fn run_validation_process(")
            .expect("the validation launch seam exists");
        let end = source[start..]
            .find("fn classify_validation_evidence(")
            .map(|offset| start + offset)
            .expect("the validation launch seam terminates");
        let body = &source[start..end];
        let drop_proof = body
            .find("drop(pre_process);")
            .expect("the pre-process proof is dropped at the spawn seam");
        let spawn = body
            .find("spawn_agent_program_strict_blocking_with_sink_identity_and_dedicated_user(")
            .expect("the spawn seam exists");
        assert!(
            drop_proof < spawn,
            "the retryable window must close before any process can exist"
        );
        assert!(
            !body[spawn..].contains("containment_unavailable_before_process("),
            "no failure after the process may exist can be retried on the host"
        );
    }

    /// Post-preflight race on the validation route: containment was authorized
    /// as available, then the containment backend breaks before the process
    /// exists. Validation must participate in the same
    /// containment-preflight → actual-permission-resolution flow as
    /// `run_command`: allow/preapproval retries on the host, an explicit
    /// approval retries on the host, a denial stops — and the retry can never
    /// run the command twice.
    #[cfg(windows)]
    #[tokio::test]
    async fn late_containment_failure_on_validation_returns_to_permission_resolution() {
        use crate::execution_containment::{
            plan_late_containment, LateContainmentFailure, LateContainmentPlan,
            UncontainedAuthorization,
        };
        if !dedicated_user_backend_available_for_test() {
            eprintln!(
                "F3SKIP late_containment_validation: no provisioned sandbox account in this environment"
            );
            return;
        }
        let (_temp, paths, run_id, checkout) =
            strict_validation_worker_fixture("late-containment-validation");
        crate::execution_containment::set_enabled(&paths, true).unwrap();
        assert!(
            crate::execution_containment::preflight(&paths, &run_id).is_ok(),
            "this regression needs a containment backend that was healthy at preflight"
        );
        // …then the containment backend breaks AFTER preflight: the record is
        // unreadable and the DPAPI credential is gone, so no launch-time
        // reconciliation can repair it without elevation.
        std::fs::write(
            crate::sandbox_account::sandbox_record_path(&paths.data_root),
            b"{ broken after preflight",
        )
        .unwrap();
        std::fs::write(
            crate::sandbox_account::sandbox_credential_path(&paths.data_root),
            b"not a dpapi blob",
        )
        .unwrap();

        // Production publishes the posture the permission engine authorized —
        // here `Contained`, because preflight said containment was available.
        // The launch therefore takes the contained lane and its containment
        // machinery fails after preflight, before any process exists.
        let error = with_authorized_containment(
            &run_id,
            Some(crate::execution_containment::ContainmentMode::Contained),
            run_validation_process(
                &paths,
                &run_id,
                None,
                r"C:\Windows\System32\cmd.exe",
                &["/c".to_string(), "ver".to_string()],
                &checkout,
                Duration::from_secs(30),
            ),
        )
        .await
        .unwrap_err();
        let rendered = format!("{error:?}");
        let failure = LateContainmentFailure::from_error(&rendered)
            .unwrap_or_else(|| panic!("containment failure must be provably pre-process: {rendered}"));

        // A caller with no published posture must not silently downgrade
        // either: the same failure is reported, never a quiet host run.
        let direct = run_validation_process(
            &paths,
            &run_id,
            None,
            r"C:\Windows\System32\cmd.exe",
            &["/c".to_string(), "ver".to_string()],
            &checkout,
            Duration::from_secs(30),
        )
        .await
        .unwrap_err();
        assert!(
            LateContainmentFailure::from_error(&format!("{direct:?}")).is_some(),
            "an uncontained downgrade must never be silent: {direct:?}"
        );

        // allow/preapproval and explicit approval both authorize the host retry…
        for authorization in [
            UncontainedAuthorization::AlreadyAuthorized,
            UncontainedAuthorization::Approved,
        ] {
            assert!(matches!(
                plan_late_containment(&failure, authorization),
                LateContainmentPlan::RetryOnHost { .. }
            ));
        }
        // …and a denial stops the action.
        assert!(matches!(
            plan_late_containment(&failure, UncontainedAuthorization::Denied),
            LateContainmentPlan::Stop { .. }
        ));

        // The contained process is proven not to have started, so the
        // authorized host retry runs the validation exactly once.
        let result = with_authorized_containment(
            &run_id,
            Some(crate::execution_containment::ContainmentMode::Host),
            run_validation_process(
                &paths,
                &run_id,
                None,
                r"C:\Windows\System32\cmd.exe",
                &["/c".to_string(), "ver".to_string()],
                &checkout,
                Duration::from_secs(30),
            ),
        )
        .await
        .unwrap();
        assert!(
            result.success,
            "the authorized host retry must run the validation: {result:?}"
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "production validation launch after an atomic executable update under an existing RX grant"]
    async fn validation_repairs_stale_executable_inheritance() {
        let (temp, paths, run_id, checkout) = strict_validation_worker_fixture("validation-stale-executable");
        fs::remove_file(crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(&paths.data_root)).unwrap();
        let tools = temp.path().join("tools");
        let staging = temp.path().join("staging");
        fs::create_dir_all(&tools).unwrap();
        fs::create_dir_all(&staging).unwrap();
        let update = staging.join("identity.exe");
        fs::copy(PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/whoami.exe"), &update).unwrap();
        crate::sandbox_account::establish_test_shared_toolchain_path(&paths.data_root, &tools).unwrap();
        let executable = tools.join("identity.exe");
        fs::rename(update, &executable).unwrap();
        let account = crate::sandbox_account::load_sandbox_record(&paths.data_root).unwrap().unwrap();
        let before = crate::agent_subprocess::inspect_sandbox_shared_read_execute_checked(&account.account_sid, &executable.to_string_lossy());
        let result = with_authorized_containment(&run_id, Some(crate::execution_containment::ContainmentMode::Contained),
            run_validation_process(&paths, &run_id, None, &executable.to_string_lossy(), &["/user".into()], &checkout, Duration::from_secs(30))).await;
        let after = crate::agent_subprocess::inspect_sandbox_shared_read_execute_checked(&account.account_sid, &executable.to_string_lossy());
        crate::sandbox_account::release_test_shared_toolchain_path(&paths.data_root, &tools).unwrap();
        assert_eq!(before.unwrap(), crate::agent_subprocess::SandboxOrdinaryAccessPreflight::Absent);
        assert_eq!(after.unwrap(), crate::agent_subprocess::SandboxOrdinaryAccessPreflight::SufficientExisting);
        let result = result.unwrap();
        assert!(result.success, "{result:?}");
        assert!(result.stdout.text.to_ascii_lowercase().contains(&account.account_sid.to_ascii_lowercase()));
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "disposable delegated host/contained boundary characterization; host mode has no OS filesystem sandbox"]
    async fn delegated_host_boundary_diagnosis() {
        for private in [false, true] {
            let (temp, paths, run_id, checkout) = if private {
                strict_validation_worker_fixture("private-host-boundary")
            } else {
                let (temp, paths, _parent, child, root) = shared_validation_fixture("shared-host-boundary");
                (temp, paths, child, root)
            };
            let sentinel = temp.path().join("outside-workspace.txt");
            fs::write(checkout.join("boundary.ts"), format!("await Bun.write({}, 'boundary-probe');", serde_json::to_string(&sentinel).unwrap())).unwrap();
            for mode in [crate::execution_containment::ContainmentMode::Host, crate::execution_containment::ContainmentMode::Contained] {
                let result = with_authorized_containment(&run_id, Some(mode), run_validation_process(
                    &paths, &run_id, None, "bun",
                    &["boundary.ts".into()],
                    &checkout, Duration::from_secs(15))).await.unwrap();
                let wrote = sentinel.is_file();
                if wrote { fs::remove_file(&sentinel).unwrap(); }
                assert_eq!(wrote, mode == crate::execution_containment::ContainmentMode::Host, "{result:?}");
                eprintln!("COMPAT BOUNDARY private={private} mode={mode:?} outsideWrite={wrote} exit={:?}", result.exit_code);
            }
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "requires an inherited RUSTUP_TOOLCHAIN naming an installed nondefault toolchain"]
    async fn validation_honors_inherited_rustup_selection() {
        let selected = std::env::var("RUSTUP_TOOLCHAIN").unwrap();
        let (_temp, paths, run_id, checkout) = strict_validation_worker_fixture("validation-rust-version");
        fs::remove_file(crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(&paths.data_root)).unwrap();
        let rustup = crate::mcp::find_binary("rustup", &crate::mcp::effective_path()).unwrap();
        let mut reference = std::process::Command::new(rustup);
        crate::windows_spawn::mark_no_window(&mut reference);
        let reference = reference.args(["run", &selected, "cargo", "--version"]).output().unwrap();
        assert!(reference.status.success());
        let result = with_authorized_containment(&run_id, Some(crate::execution_containment::ContainmentMode::Contained),
            run_validation_process(&paths, &run_id, None, "cargo", &["--version".into()], &checkout, Duration::from_secs(30))).await.unwrap();
        assert!(result.success, "{result:?}");
        assert_eq!(result.stdout.text.trim(), String::from_utf8_lossy(&reference.stdout).trim());
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "requires installed CODE_DWELLER_TEST_RUST_TOOLCHAIN and no inherited RUSTUP_TOOLCHAIN"]
    async fn validation_standard_project_toolchain_files_select_installed_version() {
        assert!(std::env::var_os("RUSTUP_TOOLCHAIN").is_none());
        let selected = std::env::var("CODE_DWELLER_TEST_RUST_TOOLCHAIN").unwrap();
        let (_temp, paths, run_id, checkout) = strict_validation_worker_fixture("validation-project-rust-version");
        fs::remove_file(crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(&paths.data_root)).unwrap();
        let rustup = crate::mcp::find_binary("rustup", &crate::mcp::effective_path()).unwrap();
        let nested = checkout.join("nested");
        fs::create_dir_all(&nested).unwrap();
        for (name, contents) in [
            ("rust-toolchain.toml", format!("[toolchain]\nchannel = \"{selected}\"\nprofile = \"minimal\"\n")),
            ("rust-toolchain", format!("{selected}\n")),
        ] {
            fs::write(checkout.join(name), contents).unwrap();
            for program in ["cargo", "rustc"] {
                let mut reference = std::process::Command::new(&rustup);
                crate::windows_spawn::mark_no_window(&mut reference);
                let reference = reference.args(["run", &selected, program, "--version"]).output().unwrap();
                assert!(reference.status.success());
                for cwd in [&checkout, &nested] {
                    let result = with_authorized_containment(&run_id, Some(crate::execution_containment::ContainmentMode::Contained),
                        run_validation_process(&paths, &run_id, None, program, &["--version".into()], cwd, Duration::from_secs(30))).await.unwrap();
                    assert!(result.success, "{name} / {program}: {result:?}");
                    assert_eq!(result.stdout.text.trim(), String::from_utf8_lossy(&reference.stdout).trim(), "{name} / {program} / {cwd:?}");
                }
            }
            fs::remove_file(checkout.join(name)).unwrap();
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "actual validation-future cancellation and durable owner cleanup"]
    async fn aborting_validation_reaps_and_finalizes_its_native_owner() {
        let (_temp, paths, run_id, checkout) = strict_validation_worker_fixture("validation-abort");
        let task_paths = paths.clone();
        let task_run = run_id.clone();
        let task_cwd = checkout.clone();
        let task = tokio::spawn(async move {
            with_authorized_containment(&task_run, Some(crate::execution_containment::ContainmentMode::Host),
                run_validation_process(&task_paths, &task_run, None, "bun", &[
                    "-e".into(), "const fs=require('fs');fs.writeFileSync('abort-ready','ready');setInterval(()=>fs.writeFileSync('abort-ticks',String(Date.now())),50);setTimeout(()=>process.exit(0),6000)".into()
                ], &task_cwd, Duration::from_secs(8))).await
        });
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !checkout.join("abort-ready").exists() && tokio::time::Instant::now() < deadline {
            if task.is_finished() { break; }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let ready = checkout.join("abort-ready").exists();
        task.abort();
        let _ = task.await;
        assert!(ready, "the actual native validator must have reached its fixture before cancellation");
        let settled = || {
            let root = crate::worker_execution::execution_owners_root(&paths);
            let entries = fs::read_dir(root).unwrap();
            entries.flatten().filter(|entry| entry.path().extension().is_some_and(|extension| extension == "json"))
                .all(|entry| {
                    let id = entry.path().file_stem().unwrap().to_string_lossy().into_owned();
                    crate::worker_execution::load_execution_owner(&paths, &id).is_ok_and(|owner|
                        matches!(owner.state, crate::worker_execution::ExecutionOwnershipState::Finalized { .. }))
                })
        };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while !settled() && tokio::time::Instant::now() < deadline { tokio::time::sleep(Duration::from_millis(25)).await; }
        let finalized_after_cancel = settled();
        if !finalized_after_cancel {
            // The red case's fixture exits itself; retain/reconcile ownership before deleting its workspace.
            tokio::time::sleep(Duration::from_secs(7)).await;
            crate::worker_execution::recover_all_execution_owners_after_restart(&paths).unwrap();
        }
        assert!(finalized_after_cancel, "dropping a validation future left its native process/owner active");
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "actual contained delegated validation Git in a private worktree"]
    async fn validation_git_uses_the_private_worktree_metadata_authority() {
        let (_temp, paths, run_id, checkout) = strict_validation_worker_fixture("validation-private-git");
        fs::remove_file(crate::sandbox_account::test_shared_toolchain_reconciliation_bypass_file(&paths.data_root)).unwrap();
        let result = with_authorized_containment(&run_id, Some(crate::execution_containment::ContainmentMode::Contained),
            run_validation_process(&paths, &run_id, None, "git", &["status".into(), "--porcelain=v1".into()], &checkout, Duration::from_secs(30))).await.unwrap();
        assert!(result.success, "contained delegated Git validation failed: {result:?}");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn worker_validation_uses_the_strict_boundary_owned_writes_succeed() {
        // Dedicated-user backend gate: without a provisioned sandbox
        // account (one-time UAC `NetUserAdd` not done in this environment)
        // the canonical route refuses fail-closed. Skip rather than assert
        // containment behavior that needs the provisioned backend.
        if !dedicated_user_backend_available_for_test() {
            eprintln!("F3SKIP worker_validation_uses_the_strict_boundary: no provisioned sandbox account in this environment");
            return;
        }
        let (temp, paths, run_id, checkout) = strict_validation_worker_fixture("strict-val-ok");
        assert!(
            crate::worker_execution::check_worker_command_allowed(&paths, &run_id).is_ok(),
            "a prepared contained worker must pass the command gate"
        );

        let result = run_validation_process(
            &paths,
            &run_id,
            None,
            r"C:\Windows\System32\cmd.exe",
            &["/C".to_string(), "echo owned > owned-ok.txt".to_string()],
            &checkout,
            Duration::from_secs(30),
        )
        .await
        .unwrap();
        assert!(result.success, "owned workspace validation write must succeed: {result:?}");
        assert!(result.termination.requested == false);
        assert_eq!(fs::read_to_string(checkout.join("owned-ok.txt")).unwrap().trim(), "owned");
        let _ = fs::remove_dir_all(temp.path());
    }


    #[cfg(windows)]
    #[tokio::test]
    async fn main_and_shared_child_validation_execute_in_the_same_assigned_r_with_distinct_owners() {
        if !dedicated_user_backend_available_for_test() {
            eprintln!("F3SKIP main_shared_validation: no provisioned sandbox account in this environment");
            return;
        }
        let (temp, paths, parent, child, repo) = shared_validation_fixture("strict-val-shared");
        let main_assignment = crate::workspace_assignment::resolve_execution_assignment(&paths, &parent).unwrap();
        let child_assignment = crate::workspace_assignment::resolve_execution_assignment(&paths, &child).unwrap();
        assert_eq!(main_assignment.workspace, child_assignment.workspace);
        assert_ne!(main_assignment.process_owner, child_assignment.process_owner);

        let main = with_authorized_containment(
            &parent,
            Some(crate::execution_containment::ContainmentMode::Contained),
            run_validation_process(
                &paths,
                &parent,
                None,
                r"C:\Windows\System32\cmd.exe",
                &["/C".to_string(), "echo main > main-validation.txt".to_string()],
                &repo,
                Duration::from_secs(30),
            ),
        )
        .await
        .unwrap();
        assert!(main.success, "assigned Main validation must execute through strict containment: {main:?}");
        assert_eq!(fs::read_to_string(repo.join("main-validation.txt")).unwrap().trim(), "main");

        let shared = with_authorized_containment(
            &child,
            Some(crate::execution_containment::ContainmentMode::Contained),
            run_validation_process(
                &paths,
                &child,
                None,
                r"C:\Windows\System32\cmd.exe",
                &["/C".to_string(), "echo child > shared-validation.txt".to_string()],
                &repo,
                Duration::from_secs(30),
            ),
        )
        .await
        .unwrap();
        assert!(shared.success, "shared-child validation must execute in R through its own strict owner: {shared:?}");
        assert_eq!(fs::read_to_string(repo.join("shared-validation.txt")).unwrap().trim(), "child");

        let main_identity = crate::worker_execution::load_worker_containment_identity(&paths, &parent)
            .unwrap()
            .unwrap();
        let child_identity = crate::worker_execution::load_worker_containment_identity(&paths, &child)
            .unwrap()
            .unwrap();
        assert_ne!(main_identity.workspace_sid, child_identity.workspace_sid);
        assert_eq!(main_identity.workspace_id, child_identity.workspace_id);
        let _ = crate::worker_execution::revoke_worker_containment_identity(&paths, &child);
        let _ = crate::worker_execution::revoke_worker_containment_identity(&paths, &parent);
        drop(temp);
    }


    #[cfg(windows)]
    #[tokio::test]
    async fn shared_r_and_private_wi_validation_cannot_cross_write_workspace_boundaries() {
        if !dedicated_user_backend_available_for_test() {
            eprintln!("F3SKIP cross_workspace_validation: no provisioned sandbox account in this environment");
            return;
        }
        let (temp, paths, parent, shared, repo) = shared_validation_fixture("strict-val-cross-workspace");
        let binding = crate::workspace_assignment::bind_session_for_project_operation(
            &paths,
            &parent,
            None,
            crate::workspace_assignment::ProjectOperation::Delegation,
        )
        .unwrap()
        .unwrap();
        let target = crate::worker_workspace::resolve_run_target_binding(
            &repo.to_string_lossy(),
            None,
        )
        .unwrap();
        let manifest = crate::soul_registry::strict_manifest_snapshot(&paths, "CODING").unwrap();
        let private_lease = crate::sessions::RunCapabilityLease {
            schema_version: crate::sessions::RUN_CAPABILITY_LEASE_SCHEMA_VERSION,
            revision: 1,
            requested_profile: "execute".to_string(),
            requested_requirements: vec![
                "source_write".to_string(),
                "command_execute".to_string(),
                "validation_execute".to_string(),
            ],
            spawn_tool_ceiling: vec!["validate_project".to_string(), "run_command".to_string()],
            authority_summary: vec![
                "project_read".to_string(),
                "source_write".to_string(),
                "command_execute".to_string(),
                "validation_execute".to_string(),
            ],
            workspace_requirement: crate::sessions::RunWorkspaceRequirement::Isolated,
            matrix_fingerprint:
                crate::soul_capability_matrix::capability_matrix_fingerprint("CODING").unwrap(),
            manifest_fingerprint_at_revision: manifest.fingerprint,
            pending_artifact_ref: String::new(),
            created_at: crate::worker_workspace::now_stamp_public(),
        };
        let private = crate::sessions::create_run_session_with_authority(
            &paths,
            &parent,
            "CODING",
            "private validation boundary",
            Some(crate::sessions::RunCreationAuthority {
                target: target.clone(),
                lease: private_lease.clone(),
            }),
        )
        .unwrap()
        .session_id()
        .to_string();
        let private_record = crate::sessions::read_agent_run(&paths, &private).unwrap().unwrap();
        let private_target = private_record.target_binding.clone().unwrap();
        let crate::worker_workspace::RunWorkspaceRouting::Isolated(private_checkout) =
            crate::worker_workspace::prepare_for_run_bound(
                &paths,
                &parent,
                &private,
                "CODING",
                private_record.display_name.as_str(),
                "private validation boundary",
                &private_target,
                crate::sessions::RunWorkspaceRequirement::Isolated,
            )
            .unwrap()
        else {
            panic!("private child must receive Wi");
        };
        crate::workspace_assignment::record_delegation_assignment(
            &paths,
            &private,
            &binding,
            crate::workspace_assignment::DelegationIsolationRequest::Omitted,
            &private_target,
            crate::sessions::RunWorkspaceRequirement::Isolated,
            private_lease.revision,
        )
        .unwrap();
        crate::sessions::mark_run_working(&paths, &private, "req-private", "ans-private").unwrap();
        let private_checkout = PathBuf::from(private_checkout);

        let private_owned = private_checkout.join("private-owned.txt");
        let private_owned_result = run_validation_process(
            &paths,
            &private,
            None,
            r"C:\Windows\System32\cmd.exe",
            &[
                "/C".to_string(),
                "echo private > private-owned.txt".to_string(),
            ],
            &private_checkout,
            Duration::from_secs(30),
        )
        .await
        .unwrap();
        assert!(
            private_owned_result.success,
            "private Wi owner must write its own workspace: {private_owned_result:?}"
        );
        assert_eq!(
            fs::read_to_string(&private_owned).unwrap().trim(),
            "private"
        );

        let shared_to_private = private_checkout.join("shared-must-not-write.txt");
        let shared_result = run_validation_process(
            &paths,
            &shared,
            None,
            r"C:\Windows\System32\cmd.exe",
            &[
                "/C".to_string(),
                format!("echo nope > \"{}\"", shared_to_private.display()),
            ],
            &repo,
            Duration::from_secs(30),
        )
        .await
        .unwrap();
        assert!(
            !shared_result.success,
            "shared R owner must not write distinct Wi: {shared_result:?}"
        );
        assert!(!shared_to_private.exists());

        let private_to_r = repo.join("private-must-not-write.txt");
        let private_result = run_validation_process(
            &paths,
            &private,
            None,
            r"C:\Windows\System32\cmd.exe",
            &[
                "/C".to_string(),
                format!("echo nope > \"{}\"", private_to_r.display()),
            ],
            &private_checkout,
            Duration::from_secs(30),
        )
        .await
        .unwrap();
        assert!(
            !private_result.success,
            "private Wi owner must not write parent R: {private_result:?}"
        );
        assert!(!private_to_r.exists());

        let _ = crate::worker_execution::revoke_worker_containment_identity(&paths, &shared);
        let _ = crate::worker_execution::revoke_worker_containment_identity(&paths, &private);
        let _ = crate::worker_execution::revoke_worker_containment_identity(&paths, &parent);
        let _ = fs::remove_dir_all(temp.path());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn worker_validation_cannot_write_outside_the_worker_boundary() {
        if !dedicated_user_backend_available_for_test() {
            eprintln!("F3SKIP worker_boundary_validation: no provisioned sandbox account in this environment");
            return;
        }
        let (temp, paths, run_id, checkout) = strict_validation_worker_fixture("strict-val-no");
        // A sentinel OUTSIDE the owned workspace: under the parent token this
        // write would succeed; under the strict worker profile it must fail.
        let outside = temp.path().join("outside-sentinel.txt");
        let redirect = format!("echo nope > {}", outside.display());
        let result = with_authorized_containment(
            &run_id,
            Some(crate::execution_containment::ContainmentMode::Contained),
            run_validation_process(
                &paths,
                &run_id,
                None,
                r"C:\Windows\System32\cmd.exe",
                &["/C".to_string(), redirect],
                &checkout,
                Duration::from_secs(30),
            ),
        )
        .await
        .unwrap();
        assert!(
            !result.success,
            "a parent-token launcher would have written the sentinel: {result:?}"
        );
        assert!(
            !outside.exists(),
            "the worker validation boundary must not allow writes outside the owned workspace"
        );
        let _ = fs::remove_dir_all(temp.path());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn explicitly_unscoped_validation_is_typed_refused_before_spawn() {
        let temp = tempfile::tempdir().unwrap();
        let paths = crate::paths::CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "plain-validation".to_string(),
            temp.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        let cwd = temp.path().join("plain");
        fs::create_dir_all(&cwd).unwrap();
        let marker = cwd.join("must-not-run.txt");
        let error = run_validation_process(
            &paths,
            "unscoped",
            None,
            r"C:\Windows\System32\cmd.exe",
            &["/C".to_string(), "echo nope > must-not-run.txt".to_string()],
            &cwd,
            Duration::from_secs(30),
        )
        .await
        .unwrap_err();
        let rendered = format!("{error:?}");
        assert!(rendered.contains("validation_worker_permit_failed"), "{rendered}");
        assert!(rendered.contains("execution_assignment_unavailable"), "{rendered}");
        assert_eq!(
            error.details.get("failureCause"),
            Some(&json!(ValidationFailureCause::ExecutionBackendUnavailable)),
            "no-context validation must classify as an unavailable execution backend: {rendered}"
        );
        assert!(!marker.exists(), "no-context validation must not spawn a process");
        let _ = fs::remove_dir_all(temp.path());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn unknown_validation_owner_is_typed_refused_before_spawn() {
        let temp = tempfile::tempdir().unwrap();
        let paths = crate::paths::CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "unknown-validation".to_string(),
            temp.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        let cwd = temp.path().join("plain");
        fs::create_dir_all(&cwd).unwrap();
        let marker = cwd.join("must-not-run.txt");
        let error = run_validation_process(
            &paths,
            "sess-unknown-validation-owner",
            None,
            r"C:\Windows\System32\cmd.exe",
            &["/C".to_string(), "echo nope > must-not-run.txt".to_string()],
            &cwd,
            Duration::from_secs(30),
        )
        .await
        .unwrap_err();
        assert!(format!("{error:?}").contains("execution_assignment_unavailable"), "{error:?}");
        assert_eq!(
            error.details.get("failureCause"),
            Some(&json!(ValidationFailureCause::ExecutionBackendUnavailable)),
            "unknown execution ownership must classify as an unavailable execution backend: {error:?}"
        );
        assert!(!marker.exists(), "unknown execution ownership must fail before process creation");
    }

    /// F3-005 regression: a persisted pre-lease delegated run (a durable run
    /// record with no capability lease) must not fall through to the historical
    /// real-user subprocess lane. It is typed-refused before any process is
    /// spawned, so `run_process_bounded` is never reached for that owner.
    #[cfg(windows)]
    #[tokio::test]
    async fn pre_lease_delegated_run_is_refused_before_the_real_user_lane() {
        let temp = tempfile::tempdir().unwrap();
        let paths = crate::paths::CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "pre-lease-validation".to_string(),
            temp.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        let cwd = temp.path().join("project");
        fs::create_dir_all(&cwd).unwrap();
        let parent = "sess-f3-005-pre-lease-parent";
        crate::sessions::ensure_session(&paths, &parent, "Parent").unwrap();
        crate::sessions::set_session_workspace_root_raw(
            &paths,
            &parent,
            Some(cwd.to_string_lossy().to_string()),
        )
        .unwrap();
        let run = crate::sessions::create_legacy_run_session_fixture(
            &paths,
            &parent,
            "CODING",
            "F3-005 pre-lease validation",
        )
        .unwrap();
        let run_id = run.session_id().to_string();
        assert!(
            crate::sessions::read_agent_run(&paths, &run_id)
                .unwrap()
                .expect("the pre-lease run must be persisted")
                .capability_lease
                .is_none(),
            "the fixture must be a pre-lease delegated run"
        );

        let marker = cwd.join("must-not-run.txt");
        let error = run_validation_process(
            &paths,
            &run_id,
            None,
            r"C:\Windows\System32\cmd.exe",
            &["/C".to_string(), "echo nope > must-not-run.txt".to_string()],
            &cwd,
            Duration::from_secs(30),
        )
        .await
        .unwrap_err();
        let rendered = format!("{error:?}");
        assert!(
            rendered.contains("validation_worker_permit_failed"),
            "the refusal must be a typed permit failure: {rendered}"
        );
        assert!(
            rendered.contains("execution_assignment_unavailable"),
            "the refusal must name the missing assignment: {rendered}"
        );
        assert_eq!(
            error.details.get("failureCause"),
            Some(&json!(ValidationFailureCause::ExecutionBackendUnavailable)),
            "the refusal must classify as an unavailable execution backend: {rendered}"
        );
        assert!(
            !marker.exists(),
            "a pre-lease delegated run must never reach the real-user process lane"
        );
        drop(temp);
    }

    /// F3 reconciles the owner's containment identity from its authoritative
    /// assignment before every strict launch. A missing identity is therefore
    /// re-provisioned for the current workspace incarnation and the process
    /// still runs under the strict boundary, never the parent token. An
    /// identity record that cannot be verified fails closed before spawning.
    #[cfg(windows)]
    #[tokio::test]
    async fn worker_validation_reprovisions_a_missing_identity_but_fails_closed_on_an_unverifiable_one() {
        if !dedicated_user_backend_available_for_test() {
            eprintln!("F3SKIP reprovision_validation: no provisioned sandbox account in this environment");
            return;
        }
        let (temp, paths, run_id, checkout) = strict_validation_worker_fixture("strict-val-lost");
        crate::worker_execution::revoke_worker_containment_identity(&paths, &run_id).unwrap();

        let owned = with_authorized_containment(
            &run_id,
            Some(crate::execution_containment::ContainmentMode::Contained),
            run_validation_process(
                &paths,
                &run_id,
                None,
                r"C:\Windows\System32\cmd.exe",
                &["/C".to_string(), "echo owned > reprovisioned.txt".to_string()],
                &checkout,
                Duration::from_secs(30),
            ),
        )
        .await
        .unwrap();
        assert!(owned.success, "a re-provisioned identity must admit owned writes: {owned:?}");
        assert_eq!(
            fs::read_to_string(checkout.join("reprovisioned.txt")).unwrap().trim(),
            "owned"
        );
        let assignment =
            crate::workspace_assignment::resolve_execution_assignment(&paths, &run_id).unwrap();
        let identity = crate::worker_execution::load_worker_containment_identity(&paths, &run_id)
            .unwrap()
            .expect("the launch must re-provision the missing identity");
        assert_eq!(identity.workspace_id.as_deref(), Some(assignment.workspace.workspace_id.as_str()));
        assert_eq!(
            identity.workspace_incarnation.as_deref(),
            Some(assignment.workspace.incarnation.as_str())
        );

        let outside = temp.path().join("reprovisioned-outside-sentinel.txt");
        let escaped = with_authorized_containment(
            &run_id,
            Some(crate::execution_containment::ContainmentMode::Contained),
            run_validation_process(
                &paths,
                &run_id,
                None,
                r"C:\Windows\System32\cmd.exe",
                &["/C".to_string(), format!("echo nope > {}", outside.display())],
                &checkout,
                Duration::from_secs(30),
            ),
        )
        .await
        .unwrap();
        assert!(
            !escaped.success && !outside.exists(),
            "a re-provisioned identity must keep the strict boundary: {escaped:?}"
        );

        fs::write(
            paths
                .data_root
                .join("worker-containment")
                .join(format!("{run_id}.json")),
            b"{ not a containment identity",
        )
        .unwrap();
        let error = with_authorized_containment(
            &run_id,
            Some(crate::execution_containment::ContainmentMode::Contained),
            run_validation_process(
                &paths,
                &run_id,
                None,
                r"C:\Windows\System32\cmd.exe",
                &["/C".to_string(), "echo nope > lost.txt".to_string()],
                &checkout,
                Duration::from_secs(30),
            ),
        )
        .await
        .unwrap_err();
        assert!(
            format!("{error:?}").contains("validation_worker_permit_failed"),
            "{error:?}"
        );
        assert!(
            !checkout.join("lost.txt").exists(),
            "a failed permit must not spawn anything"
        );
        drop(temp);
    }

    /// C2 finalization regression: a validation executable that cannot be
    /// resolved must not leak a durable execution owner stuck in `Launching`.
    /// The owner must reach the terminal launch-failed state with no process
    /// evidence, and the original resolution error must still reach
    /// validation.
    #[cfg(windows)]
    #[tokio::test]
    async fn worker_validation_executable_resolution_failure_does_not_leak_a_launching_owner() {
        let (temp, paths, run_id, checkout) =
            strict_validation_worker_fixture("strict-val-resolve");
        let error = run_validation_process(
            &paths,
            &run_id,
            None,
            "definitely-not-a-validation-executable-7q3z",
            &[],
            &checkout,
            Duration::from_secs(30),
        )
        .await
        .unwrap_err();
        assert!(
            format!("{error:?}").contains("validation_executable_not_found"),
            "the original resolution error must reach validation: {error:?}"
        );

        // The permit chain created exactly one durable execution owner; it
        // must be terminally finalized as a launch failure before process
        // creation, with no fabricated process evidence.
        let owners_dir = paths.data_root.join("worker-executions");
        let mut owners = Vec::new();
        for entry in fs::read_dir(&owners_dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|ext| ext == "json") {
                owners.push(
                    serde_json::from_slice::<serde_json::Value>(&fs::read(&path).unwrap())
                        .unwrap(),
                );
            }
        }
        assert_eq!(owners.len(), 1, "one permit produced one durable owner");
        let owner = &owners[0];
        assert_eq!(owner["state"]["phase"], "finalized", "{owner}");
        assert_eq!(
            owner["state"]["detail"]["kind"],
            "launch_failed_before_process",
            "{owner}"
        );
        assert!(
            owner["state"]["detail"]["process"].is_null(),
            "no process was created, so no process evidence may exist: {owner}"
        );
        assert!(
            owner["state"]["detail"]["evidence"]
                .as_str()
                .is_some_and(|evidence| evidence.contains("could not be resolved")),
            "the terminal evidence must name the resolution failure: {owner}"
        );
        drop(temp);
    }

    // ---- P9.3: the run-facing validation evidence projection ----

    fn p93_evidence_manifest() -> Value {
        json!({
            "version": 1,
            "commands": [{
                "id": "probe",
                "label": "Probe suite",
                "argv": STRICT_LOCAL_PROBE,
                "scope": "workspace",
                "mandatory": true,
                "runWhen": [{"kind": "always"}]
            }]
        })
    }

    fn p93_evidence_request() -> ValidateProjectRequest {
        ValidateProjectRequest {
            changed_files: Vec::new(),
            include_full_suite: false,
            command_ids: Vec::new(),
            capture_baseline: false,
        }
    }

    // J. Validation provenance: candidate/environment/backend identity and
    // cache-reuse truth survive into the bounded projection.
    #[tokio::test]
    async fn run_validation_evidence_projection_keeps_provenance_and_reuse_truth() {
        #[cfg(windows)]
        if !dedicated_user_backend_available_for_test() {
            eprintln!("F3SKIP evidence_projection: no provisioned sandbox account in this environment");
            return;
        }
        let base = temp_root();
        let root = base.join("project");
        fs::create_dir_all(root.join(".codedweller")).unwrap();
        fs::write(
            root.join(VALIDATION_MANIFEST_PATH),
            serde_json::to_vec(&p93_evidence_manifest()).unwrap(),
        )
        .unwrap();
        let paths = test_paths(&base, &root);
        let owner = bound_main_validation_owner(&paths, &root);

        let first = validate_project(
            &paths,
            &root,
            p93_evidence_request(),
            &owner,
            Some("p93-attempt-1".into()),
        )
        .await
        .unwrap();
        assert_eq!(first["status"], json!("passed"));

        let projection = run_validation_evidence_projection(&paths, &[root.clone()], &owner)
            .expect("projection builder must exist");
        let projection = projection.expect("durable state exists for this workspace");
        assert_eq!(projection.state, ValidationEvidenceStateProjection::Passed);
        assert_eq!(projection.current, Some(true));
        assert_eq!(projection.commands.len(), 1);
        assert_eq!(projection.commands[0].label, "Probe suite");
        assert_eq!(projection.commands[0].outcome, "passed");

        // A cache hit must stay visibly reused: original attempt identity and
        // original execution timestamps survive the projection.
        let second = validate_project(&paths, &root, p93_evidence_request(), &owner, None)
            .await
            .unwrap();
        assert_eq!(second["commands"][0]["cache"]["hit"], json!(true));
        let reused = run_validation_evidence_projection(&paths, &[root.clone()], &owner)
            .unwrap()
            .expect("state still exists");
        assert_eq!(reused.state, ValidationEvidenceStateProjection::Passed);
        let command = &reused.commands[0];
        assert!(command.cache_hit, "a cache hit must project as reused evidence");
        assert!(
            command.reused_from_attempt.is_some(),
            "the original attempt identity must survive projection"
        );
        assert!(
            command.original_started_at.is_some(),
            "the original execution timestamps must survive projection"
        );

        let _ = fs::remove_dir_all(base);
    }

    // J. Evidence whose identity no longer matches the current run must not
    // project as current.
    #[tokio::test]
    async fn run_validation_evidence_projection_marks_identity_drift_not_current() {
        #[cfg(windows)]
        if !dedicated_user_backend_available_for_test() {
            eprintln!("F3SKIP identity_drift: no provisioned sandbox account in this environment");
            return;
        }
        let base = temp_root();
        let root = base.join("project");
        fs::create_dir_all(root.join(".codedweller")).unwrap();
        fs::write(
            root.join(VALIDATION_MANIFEST_PATH),
            serde_json::to_vec(&p93_evidence_manifest()).unwrap(),
        )
        .unwrap();
        let paths = test_paths(&base, &root);
        let owner = bound_main_validation_owner(&paths, &root);

        let first = validate_project(&paths, &root, p93_evidence_request(), &owner, None)
            .await
            .unwrap();
        assert_eq!(first["status"], json!("passed"));

        // Simulate identity drift by binding the durable pass to a different
        // validation identity fingerprint.
        let mut state = read_validation_state(&paths, &root).unwrap().unwrap();
        state.validation_identity_fingerprint = Some("drifted-identity-fingerprint".to_string());
        persist_validation_state(&paths, &root, &state).unwrap();

        let projection = run_validation_evidence_projection(&paths, &[root.clone()], &owner)
            .unwrap()
            .expect("state exists");
        assert_eq!(
            projection.state,
            ValidationEvidenceStateProjection::Stale,
            "drifted evidence must never project as current"
        );
        assert_eq!(projection.current, Some(false));
        // The underlying command outcome is still visible inside the bounded
        // provenance, clearly marked as no longer current.
        assert_eq!(projection.commands[0].outcome, "passed");

        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn run_validation_evidence_projection_reports_missing_state_as_not_run() {
        let base = temp_root();
        let root = base.join("project");
        fs::create_dir_all(&root).unwrap();
        let paths = test_paths(&base, &root);

        let projection = run_validation_evidence_projection(&paths, &[root.clone()], "unscoped")
            .unwrap()
            .expect("a known workspace without validation state must project not_run");
        assert_eq!(projection.state, ValidationEvidenceStateProjection::NotRun);
        assert_eq!(projection.current, None);

        // No known workspace at all: no facet, no claim.
        let missing = run_validation_evidence_projection(&paths, &[], "unscoped").unwrap();
        assert!(missing.is_none());
        let _ = fs::remove_dir_all(base);
    }

}


#[cfg(test)]
mod pre_f2_stabilization_tests {
    use super::*;

    fn temp_workspace(tag: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let base = tempfile::TempDir::new().unwrap();
        let root = base.path().join(tag);
        fs::create_dir_all(&root).unwrap();
        (base, root)
    }

    fn test_paths(base: &tempfile::TempDir, root: &std::path::Path) -> crate::paths::CodeDwellerPaths {
        let paths = crate::paths::CodeDwellerPaths::from_roots(
            base.path().join("data"),
            "test".into(),
            root.to_path_buf(),
        );
        paths.ensure_directories().unwrap();
        paths
    }

    fn state_with_one_command() -> DurableValidationState {
        let (base, root) = temp_workspace("legacy");
        let _paths = test_paths(&base, &root);
        let fingerprint = repository_tree_hash(&root).unwrap_or_default();
        let mut state = DurableValidationState {
            version: 1,
            workspace: project_root_id(&root),
            workspace_root: root.to_string_lossy().to_string(),
            lineage_id: format!("lineage:{}", Uuid::new_v4()),
            lineage_origin_fingerprint: fingerprint.clone(),
            mutation_count: 0,
            repository_fingerprint: fingerprint,
            validated_repository_fingerprint: None,
            validated_scope_fingerprints: BTreeMap::new(),
            status: "passed".to_string(),
            reason: String::new(),
            manifest_fingerprint: String::new(),
            effective_policy_fingerprint: String::new(),
            environment_fingerprint: String::new(),
            environment_binding_fingerprint: String::new(),
            validation_identity_fingerprint: None,
            commands: Vec::new(),
            baselines: BTreeMap::new(),
            updated_at: Utc::now().to_rfc3339(),
        };
        state.commands.push(serde_json::from_value(json!({
            "id": "cmd-1",
            "label": "build",
            "mandatory": true,
            "outcome": "passed",
            "evidenceId": "ev-1",
            "exitCode": 0,
            "stdout": "",
            "stderr": "",
            "durationMs": 12,
            "cache": {
                "hit": false,
                "keySha256": "abc",
                "workspace": "ws",
                "toolSchemaVersion": 1,
                "requestParametersSha256": "params"
            },
            "executable": "cargo",
            "argv": ["cargo", "check"],
            "cwd": ".",
            "sourceManifest": "manifest",
            "riskClassification": "safe",
            "repositoryFingerprint": "repo",
            "postRepositoryFingerprint": "repo",
            "environmentFingerprint": "env",
            "postEnvironmentFingerprint": "env",
            "workerIdentity": {
                "workerRunSessionId": "worker-1",
                "reuseSafe": true
            },
            "stdoutTruncated": false,
            "stderrTruncated": false
        })).unwrap());
        state
    }

    /// Old validation JSON whose per-command evidence predates identity
    /// binding must load conservatively: identity unknown, reuse_safe false,
    /// the old pass cannot be reused, and a fresh validation is required.
    #[test]
    fn legacy_validation_state_without_worker_identity_loads_conservatively() {
        let (base, root) = temp_workspace("legacy-state");
        let paths = test_paths(&base, &root);
        let mut state = state_with_one_command();
        state.workspace = project_root_id(&root);
        state.workspace_root = root.to_string_lossy().to_string();
        let mut encoded = serde_json::to_value(&state).unwrap();
        // Simulate a record written before identity binding: strip the
        // per-command identity entirely.
        encoded["commands"][0]
            .as_object_mut()
            .unwrap()
            .remove("workerIdentity");
        let path = validation_state_path(&paths, &root);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, serde_json::to_vec_pretty(&encoded).unwrap()).unwrap();

        let loaded = read_validation_state(&paths, &root)
            .expect("a legacy record must load, not fail the gate");
        let state = loaded.expect("the legacy record is present");
        assert_eq!(state.commands.len(), 1);
        let identity = &state.commands[0].worker_identity;
        assert!(
            !identity.reuse_safe,
            "identity-less evidence must never read as reuse-safe"
        );
        assert!(identity.worker_run_session_id.is_none());
        assert!(identity.backend_profile.is_none());
        assert!(
            identity.reuse_fingerprint().is_none(),
            "an unfingerprintable legacy identity cannot be reused"
        );
    }

    /// Validation state is cache, not authority: a corrupt record is
    /// quarantined for inspection and replaced by a tombstone marked stale —
    /// it must never come back as a retryable parse error on every mutation,
    /// and it must never silently read as current or as absent.
    #[test]
    fn corrupt_validation_cache_is_quarantined_and_reads_as_stale() {
        let (base, root) = temp_workspace("corrupt-state");
        let paths = test_paths(&base, &root);
        let path = validation_state_path(&paths, &root);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"{ not valid json at all").unwrap();

        let read = read_validation_state(&paths, &root);
        assert!(
            read.is_ok(),
            "a corrupt cache must not surface as an error: {:?}",
            read.err()
        );
        let state = read
            .unwrap()
            .expect("the tombstone state is present, not absent");
        assert_eq!(
            state.status, "stale",
            "the retired evidence reads as stale/unknown"
        );
        assert!(
            state.reason.contains("quarantined"),
            "the tombstone names what happened: {}",
            state.reason
        );
        let quarantined: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| name.contains(".invalid-"))
            .collect();
        assert_eq!(
            quarantined.len(),
            1,
            "exactly one quarantined copy remains for inspection: {quarantined:?}"
        );

        // And a second read is still clean — no repeat parse error.
        assert!(read_validation_state(&paths, &root).unwrap().is_some());
    }

    /// The outside-project denial is actionable: `retryable:false` stays, and
    /// the payload carries the backend-derived blocked-operation identity and
    /// the ask_user resolution. The id is derived, never model-supplied, and
    /// recomputes identically for the same operation while discriminating any
    /// changed field.
    #[test]
    fn outside_project_denial_is_actionable_with_backend_derived_identity() {
        crate::path_authority::reset_for_tests();
        let (base, root) = temp_workspace("outside");
        let outside_target = base.path().join("elsewhere").join("run_proxy.py");
        let metadata = crate::tools::ToolExecutionMetadata {
            session_id: Some("sess-1".to_string()),
            ..Default::default()
        };
        let error = resolve_for_mutation(
            &root,
            &outside_target.to_string_lossy(),
            "write_file",
            &metadata,
        )
        .expect_err("an outside-root mutation is denied");
        let encoded = error.to_string();
        assert!(encoded.contains("CODEDWELLER_TOOL_ERROR"), "{encoded}");
        let payload: Value = crate::tool_loop::typed_error_payload(&encoded)
            .expect("the denial parses as a typed payload");
        assert_eq!(payload["code"], "path_outside_project");
        assert_eq!(payload["retryable"], false);
        assert_eq!(payload["actionable"], true);
        assert_eq!(payload["resolution"], "ask_user");
        assert_eq!(payload["operation"], "write");
        let blocked_id = payload["blockedOperationId"].as_str().unwrap();
        assert!(!blocked_id.is_empty());

        // The recorded denial arms deterministically: same id recomputed.
        let canonical_target = payload["canonicalTarget"].as_str().unwrap();
        let expected_id = crate::path_authority::blocked_operation_id(
            "write_file",
            "write",
            canonical_target,
            &project_root_id(&root),
            "sess-1",
        );
        assert_eq!(blocked_id, expected_id);
        // The denial is recorded, so the ask_user resolution can arm it.
        let armed = crate::path_authority::arm_from_question_text(
            &project_root_id(&root),
            "sess-1",
            &format!("write {canonical_target} through the broker?"),
        )
        .expect("the unambiguous denial is armable");
        assert_eq!(armed.blocked_operation_id, blocked_id);
    }

    /// A user-added additional writable location is honored at call time for
    /// writes inside it — and a prefix-sibling of it stays denied.
    #[test]
    fn additional_writable_location_accepts_child_and_denies_prefix_sibling() {
        let _additional_roots_test = crate::path_authority::additional_roots_test_guard();
        crate::path_authority::reset_for_tests();
        crate::path_authority::reset_additional_roots_for_tests();
        let (base, root) = temp_workspace("ws");
        let paths = test_paths(&base, &root);
        let outside = base.path().join("outside-tooling");
        let sibling = base.path().join("outside-tooling-notes");
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(&sibling).unwrap();
        let main_session = "sess-owning-extra-folder";

        crate::path_authority::add_additional_root(
            &paths,
            main_session,
            &outside.to_string_lossy(),
        )
        .expect("a normal folder is addable");

        // A child of the additional location passes the gate at call time —
        // no restart needed. The dispatcher resolves the effective capability
        // set once and hands the roots to the resolver.
        let child = outside.join("run_proxy.py");
        let effective_roots =
            crate::workspace_assignment::effective_additional_writable_scopes_for_session(&paths, main_session);
        let resolved = resolve_inside_root_with_additional(&root, &child.to_string_lossy(), &effective_roots);
        assert!(
            resolved.is_ok(),
            "a write inside a user-added location is authorized: {:?}",
            resolved.err()
        );

        // The prefix sibling is NOT covered by the grant.
        let sibling_child = sibling.join("run_proxy.py");
        let denied = resolve_inside_root_with_additional(&root, &sibling_child.to_string_lossy(), &effective_roots);
        assert!(
            matches!(denied, Err(ref error) if error.code == "path_outside_project"),
            "a prefix-sibling of the added location stays denied: {:?}",
            denied
        );
        assert!(resolve_inside_root(&root, &child.to_string_lossy()).is_err(),
            "a resolver with no session may not reuse another session's +Write");
        assert!(resolve_inside_root_with_additional(
            &root,
            &child.to_string_lossy(),
            &crate::workspace_assignment::effective_additional_writable_scopes_for_session(&paths, "sess-other"),
        )
        .is_err(), "another Main session on the same project must be refused");
        let own_gate = MutationGateContext {
            tool_name: "write_file",
            source_session: main_session,
            authorization: None,
            additional_writable_roots: &effective_roots,
            protected_roots: &[],
        };
        let other_roots = crate::workspace_assignment::effective_additional_writable_scopes_for_session(&paths, "sess-other");
        let other_gate = MutationGateContext {
            source_session: "sess-other",
            additional_writable_roots: &other_roots,
            ..own_gate
        };
        assert!(resolve_for_mutation_with(&root, &child.to_string_lossy(), &own_gate).is_ok());
        assert!(resolve_for_mutation_with(&root, &child.to_string_lossy(), &other_gate).is_err());

        // Explicit +Write on a parent does not authorize mutation inside an
        // independently protected workspace nested beneath that parent.
        let protected = outside.join("private-checkout");
        let protected_roots = vec![crate::path_safety::normalize(&protected.to_string_lossy())];
        let protected_gate = MutationGateContext {
            protected_roots: &protected_roots,
            ..own_gate
        };
        assert!(resolve_for_mutation_with(&root, &child.to_string_lossy(), &protected_gate).is_ok());
        let denied_private = resolve_for_mutation_with(
            &root, &protected.join("secret.rs").to_string_lossy(), &protected_gate
        );
        assert!(matches!(denied_private, Err(ref error) if error.code == "path_outside_project"));
    }

    /// The one-shot broker authorization authorizes exactly the matching
    /// retried operation and nothing else.
    #[test]
    fn one_shot_authorization_matches_only_the_exact_operation() {
        crate::path_authority::reset_for_tests();
        let (base, root) = temp_workspace("authz");
        let outside_target = base.path().join("elsewhere").join("run_proxy.py");
        let workspace_root_id = project_root_id(&root);
        let canonical_target = crate::path_safety::resolve_with_execution_path(&outside_target)
            .comparison_identity;
        let authorization = crate::tools::OutsidePathAuthorization {
            blocked_operation_id: "blocked-1".to_string(),
            tool: "write_file".to_string(),
            operation: "write".to_string(),
            canonical_target: canonical_target.clone(),
            workspace_root_id: workspace_root_id.clone(),
            source_session: "sess-1".to_string(),
        };
        let metadata = crate::tools::ToolExecutionMetadata {
            session_id: Some("sess-1".to_string()),
            outside_path_authorization: Some(authorization),
            ..Default::default()
        };

        let resolved = resolve_for_mutation(
            &root,
            &outside_target.to_string_lossy(),
            "write_file",
            &metadata,
        );
        assert!(
            resolved.is_ok(),
            "the authorized exact retry passes: {:?}",
            resolved.err()
        );

        // A different target under the same session: denied (and recorded).
        let other = base.path().join("elsewhere").join("other.py");
        let denied = resolve_for_mutation(&root, &other.to_string_lossy(), "write_file", &metadata);
        assert!(matches!(denied, Err(ref error) if error.code == "path_outside_project"));
        // A different tool: denied.
        let denied = resolve_for_mutation(
            &root,
            &outside_target.to_string_lossy(),
            "edit_file",
            &metadata,
        );
        assert!(matches!(denied, Err(ref error) if error.code == "path_outside_project"));
        // A different session: denied.
        let other_session = crate::tools::ToolExecutionMetadata {
            session_id: Some("sess-2".to_string()),
            outside_path_authorization: metadata.outside_path_authorization.clone(),
            ..Default::default()
        };
        let denied = resolve_for_mutation(
            &root,
            &outside_target.to_string_lossy(),
            "write_file",
            &other_session,
        );
        assert!(matches!(denied, Err(ref error) if error.code == "path_outside_project"));
    }

    /// A repeated identical non-retryable outside-project denial is not
    /// treated as a transient/deterministic duplicate: it never enters the
    /// duplicate guard, so an authorized retry is never blocked as a duplicate.
    #[test]
    fn outside_project_denial_never_enters_the_duplicate_guard() {
        let (base, _root) = temp_workspace("dup-guard");
        let paths = test_paths(&base, &base.path());
        let session_key = "sess-dup";
        record_tool_attempt_outcome(
            &paths,
            session_key,
            "write_file",
            "hash-outside",
            true,
            false,
            Some("path_outside_project"),
            false,
        );
        assert!(
            duplicate_ineffective_retry_check(&paths, session_key, "write_file", "hash-outside")
                .is_none(),
            "an outside-project denial must not block a later authorized retry as a duplicate"
        );
    }
}
