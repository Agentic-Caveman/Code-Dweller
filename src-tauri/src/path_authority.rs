//! User-authorized path authority: additional writable locations and the
//! ephemeral blocked-operation registry for outside-project permission
//! escalation.
//!
//! Two distinct concepts live here, and keeping them distinct is the security
//! model:
//!
//! 1. **Additional writable locations** are durable, user-selected filesystem
//!    capabilities. They are NOT workspace composition: they never become
//!    project roots, never affect R/M/Wi, Git integration edges, or workspace
//!    ownership. The only store is backend-owned (a config file plus an
//!    in-memory mirror); no renderer autosave path can forge an entry.
//!
//! 2. **Blocked operations** are the backend's own memory of an exact denied
//!    outside-project operation. Recording a denial authorizes nothing. When a
//!    user, through `ask_user`, chooses the retry-through-broker resolution,
//!    the matching blocked operation is *armed*, which only allows the matching
//!    retried tool call to reach the permission broker instead of terminating
//!    at the outside-project path gate. The broker decision is the sole
//!    authority; the armed state itself is never authority. Armed state expires
//!    at the earliest of: a matching broker attempt, denial, a different
//!    workspace/session context, or five minutes.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::json;

/// Armed state and recent-denial records older than this never match.
pub(crate) const BLOCKED_OPERATION_TTL: Duration = Duration::from_secs(5 * 60);

/// Upper bound on retained denial records. The registry is a short-term
/// bridge between a denial and the next `ask_user` call in the same session;
/// anything older than the TTL is dead weight, and the cap bounds memory if a
/// session denial-loops.
const MAX_RETAINED_BLOCKED_OPERATIONS: usize = 64;

/// One exact denied outside-project operation. Every field is backend-derived;
/// the model never supplies any of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BlockedOperation {
    pub blocked_operation_id: String,
    pub tool: String,
    /// Canonical operation kind ("write" for every mediated file mutation).
    pub operation: String,
    /// Canonical (case-folded, separator-normalized) target path identity.
    pub canonical_target: String,
    /// Canonical workspace root the denial was evaluated against.
    pub canonical_root: String,
    /// Workspace binding (project root id) at denial time.
    pub workspace_root_id: String,
    /// Durable source session/run identity the denial was recorded under.
    pub source_session: String,
    pub recorded_at: String,
    #[serde(default)]
    pub armed: bool,
    /// The agent's stated intent from the `ask_user` exchange that armed this
    /// operation, carried on the broker prompt for display only. INFORMATIONAL:
    /// the authorize decision binds exclusively to the canonical retried
    /// operation, never to this prose.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intent_note: Option<String>,
}

impl BlockedOperation {
    /// Identity fields that must all match for a retried call to reuse this
    /// record's permission route. A changed path, tool, session, or workspace
    /// context never matches.
    fn matches_retry(
        &self,
        tool: &str,
        canonical_target: &str,
        workspace_root_id: &str,
        source_session: &str,
    ) -> bool {
        self.armed
            && self.tool == tool
            && self.canonical_target == canonical_target
            && self.workspace_root_id == workspace_root_id
            && self.source_session == source_session
    }
}

/// Backend-derived identity of the exact denied operation. Deterministic, so
/// the retry path can recompute it structurally from the actual call instead
/// of trusting any model-supplied token.
pub(crate) fn blocked_operation_id(
    tool: &str,
    operation: &str,
    canonical_target: &str,
    workspace_root_id: &str,
    source_session: &str,
) -> String {
    let material = json!({
        "tool": tool,
        "operation": operation,
        "canonicalTarget": crate::path_safety::normalize(canonical_target),
        "workspaceRootId": workspace_root_id,
        "sourceSession": source_session,
    });
    let encoded = serde_json::to_string(&material).unwrap_or_default();
    sha256(encoded.as_bytes())
}

fn sha256(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

static BLOCKED_OPERATIONS: std::sync::LazyLock<Mutex<Vec<BlockedOperation>>> =
    std::sync::LazyLock::new(|| Mutex::new(Vec::new()));

fn purge_expired(records: &mut Vec<BlockedOperation>, now: Instant) {
    records.retain(|record| {
        recorded_instant(record)
            .map(|recorded| now.duration_since(recorded) < BLOCKED_OPERATION_TTL)
            .unwrap_or(false)
    });
}

/// Recorded timestamps are RFC 3339; parse them back for TTL checks. Records
/// with unparsable timestamps never match (purged immediately).
fn recorded_instant(record: &BlockedOperation) -> Option<Instant> {
    // Instant cannot be derived from wall clock directly; store the wall-clock
    // string for audit/projection and compare with a process-relative anchor
    // kept alongside the record. See `record_denial` for the anchor insert.
    RECORDED_AT_ANCHORS
        .lock()
        .ok()?
        .get(&record.blocked_operation_id)
        .copied()
}

static RECORDED_AT_ANCHORS: std::sync::LazyLock<Mutex<HashMap<String, Instant>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// Record a fresh denial (not armed). Returns the blocked-operation id that
/// the denial payload carries. Recording authorizes nothing.
pub(crate) fn record_denial(
    tool: &str,
    operation: &str,
    canonical_target: &str,
    canonical_root: &str,
    workspace_root_id: &str,
    source_session: &str,
) -> String {
    let blocked_operation_id = blocked_operation_id(
        tool,
        operation,
        canonical_target,
        workspace_root_id,
        source_session,
    );
    let record = BlockedOperation {
        blocked_operation_id: blocked_operation_id.clone(),
        tool: tool.to_string(),
        operation: operation.to_string(),
        canonical_target: canonical_target.to_string(),
        canonical_root: canonical_root.to_string(),
        workspace_root_id: workspace_root_id.to_string(),
        source_session: source_session.to_string(),
        recorded_at: chrono::Local::now().to_rfc3339(),
        armed: false,
        intent_note: None,
    };
    if let Ok(mut records) = BLOCKED_OPERATIONS.lock() {
        records.retain(|existing| existing.blocked_operation_id != blocked_operation_id);
        records.push(record);
        while records.len() > MAX_RETAINED_BLOCKED_OPERATIONS {
            records.remove(0);
        }
    }
    if let Ok(mut anchors) = RECORDED_AT_ANCHORS.lock() {
        anchors.insert(blocked_operation_id.clone(), Instant::now());
        anchors.retain(|id, _| {
            BLOCKED_OPERATIONS
                .lock()
                .map(|records| records.iter().any(|record| &record.blocked_operation_id == id))
                .unwrap_or(false)
        });
    }
    blocked_operation_id
}

/// Arm the matching blocked operation after the user selects the
/// retry-through-broker resolution. Arming is not authority; it only lets the
/// matching retried call reach the permission broker.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn arm(blocked_operation_id: &str) -> bool {
    let Ok(mut records) = BLOCKED_OPERATIONS.lock() else {
        return false;
    };
    purge_expired(&mut records, Instant::now());
    let Some(record) = records
        .iter_mut()
        .find(|record| record.blocked_operation_id == blocked_operation_id)
    else {
        return false;
    };
    // A second ask_user round for the same denial re-arms idempotently.
    record.armed = true;
    true
}

/// Resolve the blocked operation a user's `ask_user` selection refers to.
///
/// The model never echoes ids, so the linkage is structural: the question and
/// choice text is searched for the canonical target path (or any of its
/// canonical spellings) of a recent denial from the same session. When the
/// text unambiguously names exactly one recent denial, that operation is
/// armed. Zero or multiple matches arm nothing — the worst case is the same
/// denial again, never an over-broad route.
pub(crate) fn arm_from_question_text(
    workspace_root_id: &str,
    source_session: &str,
    question_text: &str,
) -> Option<BlockedOperation> {
    let Ok(mut records) = BLOCKED_OPERATIONS.lock() else {
        return None;
    };
    purge_expired(&mut records, Instant::now());
    let candidates: Vec<BlockedOperation> = records
        .iter()
        .filter(|record| {
            record.workspace_root_id == workspace_root_id
                && record.source_session == source_session
        })
        .filter(|record| question_text_mentions_path(question_text, &record.canonical_target))
        .cloned()
        .collect();
    if candidates.len() != 1 {
        return None;
    }
    let blocked_operation_id = candidates.first()?.blocked_operation_id.clone();
    let record = records
        .iter_mut()
        .find(|record| record.blocked_operation_id == blocked_operation_id)?;
    // Arm and carry the agent's stated intent for display on the broker
    // prompt. Informational only: authorization binds to the canonical
    // operation, never to this prose.
    record.armed = true;
    record.intent_note = Some(question_text.chars().take(500).collect());
    Some(record.clone())
}

/// Does the free text name the canonical target? Windows targets match under
/// any separator or casing spelling; matching requires the full path, so a
/// question about a sibling directory never arms this operation.
fn question_text_mentions_path(question_text: &str, canonical_target: &str) -> bool {
    crate::path_safety::normalize(question_text)
        .contains(&crate::path_safety::normalize(canonical_target))
}

/// Consume every armed operation recorded for one tool, workspace, and source
/// session, without narrowing on a target.
///
/// This exists for `run_command`, whose mutation target is not an argument: a
/// Flint builtin reaches its target only at the final bound commit, so the
/// dispatcher cannot recompute one canonical target the way a `path`
/// argument lets it. These records are therefore a routing hint only — the
/// permission broker still decides, and the exact-target test is made at the
/// bound commit itself. Every mismatched field (tool, workspace, or session)
/// matches nothing and leaves the records untouched.
pub(crate) fn take_armed_for_tool_session(
    tool: &str,
    workspace_root_id: &str,
    source_session: &str,
) -> Vec<BlockedOperation> {
    let Ok(mut records) = BLOCKED_OPERATIONS.lock() else {
        return Vec::new();
    };
    purge_expired(&mut records, Instant::now());
    let mut taken = Vec::new();
    let mut retained = Vec::with_capacity(records.len());
    for record in records.drain(..) {
        if record.armed
            && record.tool == tool
            && record.workspace_root_id == workspace_root_id
            && record.source_session == source_session
        {
            taken.push(record);
        } else {
            retained.push(record);
        }
    }
    *records = retained;
    taken
}

/// Consume an armed operation for a retried call. Consuming IS the start of a
/// matching broker attempt: the caller must either complete the broker flow
/// for this record or re-arm it. Every mismatched field returns None and
/// leaves the record untouched.
pub(crate) fn take_matching_armed(
    tool: &str,
    canonical_target: &str,
    workspace_root_id: &str,
    source_session: &str,
) -> Option<BlockedOperation> {
    let Ok(mut records) = BLOCKED_OPERATIONS.lock() else {
        return None;
    };
    purge_expired(&mut records, Instant::now());
    let position = records.iter().position(|record| {
        record.matches_retry(tool, canonical_target, workspace_root_id, source_session)
    })?;
    Some(records.remove(position))
}

/// Drop a blocked operation (broker denial, explicit resolution, or test
/// reset). Missing records are fine.
pub(crate) fn clear(blocked_operation_id: &str) {
    if let Ok(mut records) = BLOCKED_OPERATIONS.lock() {
        records.retain(|record| record.blocked_operation_id != blocked_operation_id);
    }
    if let Ok(mut anchors) = RECORDED_AT_ANCHORS.lock() {
        anchors.remove(blocked_operation_id);
    }
}

/// Test-only reset so registry state never leaks between tests.
#[cfg(test)]
pub(crate) fn reset_for_tests() {
    if let Ok(mut records) = BLOCKED_OPERATIONS.lock() {
        records.clear();
    }
    if let Ok(mut anchors) = RECORDED_AT_ANCHORS.lock() {
        anchors.clear();
    }
}

// ---- Additional writable locations ----

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AdditionalWritableRoot {
    /// Canonical (resolved) absolute path of the user-selected folder.
    pub path: String,
    pub added_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdditionalWritableLocationsFile {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    sessions: HashMap<String, Vec<AdditionalWritableRoot>>,
    // Version 1 grants were keyed by physical project, so their original
    // session cannot be established. Keep them inert; never import them into
    // another session's authority.
    #[serde(default, rename = "workspaces")]
    _legacy_workspaces: HashMap<String, Vec<AdditionalWritableRoot>>,
}

/// The backend-owned additional-writable-location store and its revision
/// state, held under ONE mutex so a snapshot of the roots and the revision
/// they were read under is atomic. Splitting them across two locks allowed a
/// stale-root/new-revision capture (roots read before a mutation, revision
/// read after it), which could let an authorization carry revoked roots while
/// claiming a current revision.
struct AdditionalRootsState {
    sessions: HashMap<String, Vec<AdditionalWritableRoot>>,
    /// Per-session mutation counter, advanced in the same lock block as the
    /// roots mutation it describes. Never cleared: a wholesale replace bumps
    /// the epoch instead, so a capture can never mistake a post-replace
    /// revision 0 for its own pre-replace revision 0.
    revisions: HashMap<String, u64>,
    /// Global monotonic epoch. Bumped on every wholesale replace (reload,
    /// test reset) and never reset to zero, so every captured authorization
    /// records an epoch no later state can reproduce.
    epoch: u64,
}

static ADDITIONAL_ROOTS: std::sync::LazyLock<Mutex<AdditionalRootsState>> =
    std::sync::LazyLock::new(|| {
        Mutex::new(AdditionalRootsState {
            sessions: HashMap::new(),
            revisions: HashMap::new(),
            epoch: 0,
        })
    });

/// The revision identity one capture of the additional-writable-location
/// store was taken under. Both fields must match at an ACL grant barrier for
/// the capture to be considered current.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AdditionalRootsRevision {
    /// Global store epoch at capture time. A reload or test reset advances
    /// it, so a pre-replace capture can never match post-replace state.
    pub epoch: u64,
    /// Capability-source session's mutation counter at capture time. A grant
    /// or revoke for that session advances it; unrelated sessions do not.
    pub session_revision: u64,
}

/// Atomic snapshot of one session's authorized roots plus the revision
/// identity they were read under. Callers that later mutate ACLs must
/// revalidate this identity — and recompute the roots — at the grant barrier.
pub(crate) fn snapshot_root_identities_for_session(session_id: &str) -> (Vec<String>, AdditionalRootsRevision) {
    let Ok(guard) = ADDITIONAL_ROOTS.lock() else {
        // A poisoned lock must never read as a stable state: fail closed by
        // returning an identity no capture can ever match.
        return (
            Vec::new(),
            AdditionalRootsRevision {
                epoch: u64::MAX,
                session_revision: u64::MAX,
            },
        );
    };
    let roots = guard
        .sessions
        .get(session_id)
        .map(|roots| roots.iter().map(|root| root.path.clone()).collect())
        .unwrap_or_default();
    let revision = AdditionalRootsRevision {
        epoch: guard.epoch,
        session_revision: guard.revisions.get(session_id).copied().unwrap_or(0),
    };
    (roots, revision)
}

fn bump_additional_roots_revision(guard: &mut AdditionalRootsState, session_id: &str) {
    let revision = guard.revisions.entry(session_id.to_string()).or_insert(0);
    *revision = revision.saturating_add(1);
}

fn additional_locations_file_path(paths: &crate::paths::CodeDwellerPaths) -> PathBuf {
    paths.config.join("additional-writable-locations.json")
}

/// Load the backend-owned store into the in-memory mirror. Called at boot and
/// after every backend-owned mutation; the renderer never writes this file.
pub(crate) fn load_additional_roots(paths: &crate::paths::CodeDwellerPaths) {
    let parsed: AdditionalWritableLocationsFile = std::fs::read(additional_locations_file_path(paths))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    if let Ok(mut state) = ADDITIONAL_ROOTS.lock() {
        state.sessions = parsed.sessions;
        // A wholesale replace must invalidate every previously captured
        // authorization. The epoch advances and is never reset, so a capture
        // taken before the reload can never match post-reload state — even
        // when a session's per-revision counter happens to read the same.
        state.epoch = state.epoch.saturating_add(1);
    }
}

fn persist_additional_roots(
    paths: &crate::paths::CodeDwellerPaths,
    sessions: &HashMap<String, Vec<AdditionalWritableRoot>>,
) -> Result<(), String> {
    // Preserve the old records for manual recovery without ever treating
    // their project-wide authority as belonging to any specific session.
    let legacy_workspaces = std::fs::read(additional_locations_file_path(paths))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<AdditionalWritableLocationsFile>(&bytes).ok())
        .map(|saved| saved._legacy_workspaces)
        .unwrap_or_default();
    let file = AdditionalWritableLocationsFile {
        version: 2,
        sessions: sessions.clone(),
        _legacy_workspaces: legacy_workspaces,
    };
    let bytes = serde_json::to_vec_pretty(&file).map_err(|error| error.to_string())?;
    std::fs::create_dir_all(&paths.config).map_err(|error| error.to_string())?;
    std::fs::write(additional_locations_file_path(paths), &bytes)
        .map_err(|error| error.to_string())
}

/// Canonicalize a user-selected folder into its comparison identity. Returns
/// an error for overbroad grants (drive roots) and non-directories.
pub(crate) fn canonicalize_user_root(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("additional writable location path is empty".to_string());
    }
    let candidate = PathBuf::from(trimmed);
    if is_drive_root(&crate::path_safety::normalize(trimmed)) {
        return Err(format!("refusing an entire drive root as an additional writable location: {trimmed}"));
    }
    let canonical = crate::path_safety::native_path_spelling(&candidate).canonicalize()
        .map(|path| crate::path_safety::normalize(&path.to_string_lossy()))
        .map_err(|error| format!("additional writable location cannot be resolved: {trimmed}: {error}"))?;
    if !candidate.is_dir() {
        return Err(format!(
            "additional writable location is not an existing directory: {trimmed}"
        ));
    }
    if is_drive_root(&canonical) {
        return Err(format!(
            "refusing an entire drive root as an additional writable location: {canonical}"
        ));
    }
    Ok(canonical)
}

fn is_drive_root(canonical: &str) -> bool {
    let normalized = crate::path_safety::normalize(canonical);
    normalized.is_empty() || normalized.ends_with(':')
}

/// Add a user-selected location for a Main session. Backend-owned: the caller is
/// a Tauri command, never a renderer save.
pub(crate) fn add_additional_root(
    paths: &crate::paths::CodeDwellerPaths,
    session_id: &str,
    raw_path: &str,
) -> Result<AdditionalWritableRoot, String> {
    let canonical = canonicalize_user_root(raw_path)?;
    let entry = AdditionalWritableRoot {
        path: canonical,
        added_at: chrono::Local::now().to_rfc3339(),
    };
    // Lock order: the launch barrier is taken OUTERMOST. Readers that hold
    // the barrier (pre-resume authority checks) resolve assignments through
    // this store, so barrier -> store is the only legal nesting; the reverse
    // would deadlock. The whole read-modify-write-persist runs under the
    // store mutex, so two concurrent mutations can never interleave their
    // clone and persist halves and resurrect a removed root.
    let _barrier = crate::permissions::acquire_execution_permission_launch_guard()
        .map_err(|error| format!("additional writable location mutation blocked: {error}"))?;
    let mut state = ADDITIONAL_ROOTS
        .lock()
        .map_err(|_| "additional writable location store lock is poisoned".to_string())?;
    let mut sessions = state.sessions.clone();
    {
        let roots = sessions.entry(session_id.to_string()).or_default();
        if roots.iter().any(|root| root.path == entry.path) {
            return Ok(entry);
        }
        roots.push(entry.clone());
    }
    // Persist before publishing: a failed persist must not leave the mirror
    // ahead of the durable file.
    persist_additional_roots(paths, &sessions)?;
    state.sessions = sessions;
    bump_additional_roots_revision(&mut state, session_id);
    crate::permissions::bump_execution_permission_revision_under_held_barrier(paths);
    Ok(entry)
}

pub(crate) fn remove_additional_root(
    paths: &crate::paths::CodeDwellerPaths,
    session_id: &str,
    raw_path: &str,
) -> Result<bool, String> {
    let canonical = canonicalize_user_root(raw_path)?;
    // Same lock order and whole-mutation serialization as
    // `add_additional_root`: barrier outermost, read-modify-write-persist
    // under the store mutex, so concurrent mutations can never interleave
    // their clone and persist halves and resurrect a removed root.
    let _barrier = crate::permissions::acquire_execution_permission_launch_guard()
        .map_err(|error| format!("additional writable location mutation blocked: {error}"))?;
    let mut state = ADDITIONAL_ROOTS
        .lock()
        .map_err(|_| "additional writable location store lock is poisoned".to_string())?;
    let mut sessions = state.sessions.clone();
    let removed = {
        let Some(roots) = sessions.get_mut(session_id) else {
            return Ok(false);
        };
        let before = roots.len();
        roots.retain(|root| root.path != canonical);
        before != roots.len()
    };
    if removed {
        // Persist before publishing: a failed persist must not leave the
        // mirror ahead of the durable file.
        persist_additional_roots(paths, &sessions)?;
        state.sessions = sessions;
        // Revocation must be immediate and total: the store revision
        // invalidates captured authorizations, and the permission revision
        // invalidates queued execution admitted under the revoked grant.
        bump_additional_roots_revision(&mut state, session_id);
        crate::permissions::bump_execution_permission_revision_under_held_barrier(paths);
    }
    drop(state);
    drop(_barrier);
    if removed {
        // Already-issued worker ACEs under the revoked root are contracted
        // NOW, outside the store mutex and the launch barrier: the
        // contraction takes the containment-identity lock and pauses
        // delegated runs, neither of which may nest inside this mutation's
        // locks. Contraction failure quarantines/pauses the affected owners
        // and is surfaced as an actionable error instead of being swallowed.
        crate::worker_execution::contract_revoked_additional_root_immediately(paths, &canonical)?;
    }
    Ok(removed)
}

pub(crate) fn list_additional_roots(session_id: &str) -> Vec<AdditionalWritableRoot> {
    current_sessions()
        .get(session_id)
        .cloned()
        .unwrap_or_default()
}

fn current_sessions() -> HashMap<String, Vec<AdditionalWritableRoot>> {
    let Ok(state) = ADDITIONAL_ROOTS.lock() else {
        return HashMap::new();
    };
    state.sessions.clone()
}

/// Additional filesystem access belongs to one durable Main session. Two
/// sessions pointing at the same physical project have independent grants.
pub(crate) fn additional_root_identities_for_session(session_id: &str) -> Vec<String> {
    // Read only this session's roots from the already-versioned store.
    // The old helper cloned every session's grants before extracting one.
    snapshot_root_identities_for_session(session_id).0
}

pub(crate) fn add_additional_root_for_session(
    paths: &crate::paths::CodeDwellerPaths,
    session_id: &str,
    raw_path: &str,
) -> Result<AdditionalWritableRoot, String> {
    add_additional_root(paths, session_id, raw_path)
}

pub(crate) fn remove_additional_root_for_session(
    paths: &crate::paths::CodeDwellerPaths,
    session_id: &str,
    raw_path: &str,
) -> Result<bool, String> {
    remove_additional_root(paths, session_id, raw_path)
}

/// Test-only reset so store state never leaks between tests. The epoch
/// advances and is never reset, so an authorization captured before the reset
/// can never match post-reset state — even though the cleared sessions map
/// makes every per-session revision read as 0 again.
#[cfg(test)]
pub(crate) fn additional_roots_test_guard() -> std::sync::MutexGuard<'static, ()> {
    // Tests have independent data roots but this app-owned store is a singleton.
    // Hold this guard for the whole test, including its internal writer threads.
    static GUARD: std::sync::Mutex<()> = std::sync::Mutex::new(());
    GUARD.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
pub(crate) fn reset_additional_roots_for_tests() {
    if let Ok(mut state) = ADDITIONAL_ROOTS.lock() {
        state.sessions.clear();
        state.epoch = state.epoch.saturating_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(tool: &str, target: &str, session: &str) -> String {
        record_denial(
            tool,
            "write",
            target,
            "E:\\proj",
            "root-id-1",
            session,
        )
    }

    #[test]
    fn blocked_operation_id_is_deterministic_and_discriminating() {
        let first = blocked_operation_id("write_file", "write", "e:\\x\\y.py", "root", "sess");
        let second = blocked_operation_id("write_file", "write", "E:\\X\\Y.PY", "root", "sess");
        // Canonical (already case-folded) inputs produce identical ids...
        assert_eq!(first, second);
        // ...and any field change produces a different id.
        assert_ne!(
            first,
            blocked_operation_id("edit_file", "write", "e:\\x\\y.py", "root", "sess")
        );
        assert_ne!(
            first,
            blocked_operation_id("write_file", "write", "e:\\x\\y.py", "root", "sess-2")
        );
    }

    #[test]
    fn armed_state_routes_only_the_exact_matching_retry() {
        reset_for_tests();
        let id = record("write_file", "e:\\outside\\run_proxy.py", "sess-1");
        // Not armed yet: no route.
        assert!(take_matching_armed(
            "write_file",
            "e:\\outside\\run_proxy.py",
            "root-id-1",
            "sess-1"
        )
        .is_none());
        assert!(arm(&id));
        // Exact match consumes the armed record.
        let taken = take_matching_armed(
            "write_file",
            "e:\\outside\\run_proxy.py",
            "root-id-1",
            "sess-1",
        )
        .expect("armed record must match the identical retry");
        assert_eq!(taken.blocked_operation_id, id);
        // Consumed: a second identical retry no longer matches.
        assert!(take_matching_armed(
            "write_file",
            "e:\\outside\\run_proxy.py",
            "root-id-1",
            "sess-1"
        )
        .is_none());
    }

    #[test]
    fn changed_path_tool_or_session_cannot_reuse_the_armed_blocker() {
        reset_for_tests();
        let id = record("write_file", "e:\\outside\\run_proxy.py", "sess-1");
        assert!(arm(&id));
        // Different target path.
        assert!(take_matching_armed(
            "write_file",
            "e:\\outside\\other.py",
            "root-id-1",
            "sess-1"
        )
        .is_none());
        // Different tool.
        assert!(take_matching_armed(
            "edit_file",
            "e:\\outside\\run_proxy.py",
            "root-id-1",
            "sess-1"
        )
        .is_none());
        // Different session.
        assert!(take_matching_armed(
            "write_file",
            "e:\\outside\\run_proxy.py",
            "root-id-1",
            "sess-2"
        )
        .is_none());
        // Different workspace.
        assert!(take_matching_armed(
            "write_file",
            "e:\\outside\\run_proxy.py",
            "root-id-2",
            "sess-1"
        )
        .is_none());
        // The record survives every mismatch and still routes the exact retry.
        assert!(take_matching_armed(
            "write_file",
            "e:\\outside\\run_proxy.py",
            "root-id-1",
            "sess-1"
        )
        .is_some());
        let _ = id;
    }

    #[test]
    fn arming_requires_an_unambiguous_path_mention_in_the_question() {
        reset_for_tests();
        record("write_file", "e:\\outside\\run_proxy.py", "sess-1");
        // Spelling variance (casing, separators) still names the same path.
        let armed = arm_from_question_text(
            "root-id-1",
            "sess-1",
            "Write the helper to E:/OUTSIDE/run_proxy.py — retry through the broker?",
        );
        assert!(armed.is_some());
        reset_for_tests();
        // No mention: no arming.
        record("write_file", "e:\\outside\\run_proxy.py", "sess-1");
        assert!(arm_from_question_text("root-id-1", "sess-1", "how do I proceed?").is_none());
        reset_for_tests();
        // Two mentions: ambiguous, arm nothing.
        record("write_file", "e:\\outside\\a.py", "sess-1");
        record("write_file", "e:\\outside\\b.py", "sess-1");
        assert!(arm_from_question_text(
            "root-id-1",
            "sess-1",
            "write e:\\outside\\a.py or e:\\outside\\b.py?"
        )
        .is_none());
    }

    #[test]
    fn arming_is_scoped_to_the_requesting_session_and_workspace() {
        reset_for_tests();
        record("write_file", "e:\\outside\\run_proxy.py", "sess-1");
        // Another session cannot arm (or even see) this denial.
        assert!(
            arm_from_question_text("root-id-1", "sess-2", "e:\\outside\\run_proxy.py").is_none()
        );
        assert!(arm_from_question_text("root-id-9", "sess-1", "e:\\outside\\run_proxy.py").is_none());
    }

    #[test]
    fn drive_roots_are_refused_as_additional_writable_locations() {
        assert!(canonicalize_user_root("E:\\").is_err());
        assert!(canonicalize_user_root("E:/").is_err());
        assert!(canonicalize_user_root("").is_err());
        assert!(canonicalize_user_root("Q:\\definitely-missing-folder").is_err());
    }

    #[test]
    fn additional_roots_round_trip_through_the_backend_owned_store() {
        let _additional_roots_test = crate::path_authority::additional_roots_test_guard();
        let temp = tempfile::TempDir::new().unwrap();
        let paths = crate::paths::CodeDwellerPaths::from_roots(
            temp.path().to_path_buf(),
            "test".to_string(),
            temp.path().join("source"),
        );
        std::fs::create_dir_all(temp.path().join("outside")).unwrap();
        std::fs::create_dir_all(&paths.config).unwrap();
        paths.ensure_directories().unwrap();
        reset_additional_roots_for_tests();
        load_additional_roots(&paths);
        assert!(list_additional_roots("ws-1").is_empty());

        let added = add_additional_root(&paths, "ws-1", &temp.path().join("outside").to_string_lossy())
            .expect("a normal folder is addable");
        assert!(!added.path.is_empty());
        assert_eq!(list_additional_roots("ws-1").len(), 1);

        // A fresh mirror (simulating a restart) loads the persisted entry.
        reset_additional_roots_for_tests();
        load_additional_roots(&paths);
        assert_eq!(list_additional_roots("ws-1").len(), 1);

        assert!(
            remove_additional_root(&paths, "ws-1", &temp.path().join("outside").to_string_lossy())
                .unwrap()
        );
        assert!(list_additional_roots("ws-1").is_empty());
    }

    #[test]
    fn additional_writable_grants_follow_session_not_shared_project_root() {
        let _additional_roots_test = crate::path_authority::additional_roots_test_guard();
        let temp = tempfile::TempDir::new().unwrap();
        let paths = crate::paths::CodeDwellerPaths::from_roots(
            temp.path().to_path_buf(),
            "test".to_string(),
            temp.path().join("source"),
        );
        let permitted = temp.path().join("permitted");
        let other = temp.path().join("other");
        for path in [&permitted, &other] {
            std::fs::create_dir_all(path).unwrap();
        }
        paths.ensure_directories().unwrap();
        reset_additional_roots_for_tests();
        load_additional_roots(&paths);

        add_additional_root_for_session(&paths, "session-a", &permitted.to_string_lossy()).unwrap();
        assert_eq!(additional_root_identities_for_session("session-a").len(), 1);
        assert!(additional_root_identities_for_session("session-b").is_empty());
        assert!(!additional_root_identities_for_session("session-a")
            .contains(&other.to_string_lossy().to_string()));
        // Repeated additions do not create duplicate grants, and a restart
        // restores only the original owner.
        add_additional_root_for_session(&paths, "session-a", &permitted.to_string_lossy()).unwrap();
        assert_eq!(list_additional_roots("session-a").len(), 1);
        reset_additional_roots_for_tests();
        load_additional_roots(&paths);
        assert_eq!(list_additional_roots("session-a").len(), 1);
        assert!(list_additional_roots("session-b").is_empty());
        assert!(remove_additional_root_for_session(&paths, "session-a", &permitted.to_string_lossy()).unwrap());
        assert!(list_additional_roots("session-a").is_empty());
    }

    #[test]
    fn legacy_project_wide_grants_never_enter_session_authority() {
        let _additional_roots_test = crate::path_authority::additional_roots_test_guard();
        let temp = tempfile::TempDir::new().unwrap();
        let paths = crate::paths::CodeDwellerPaths::from_roots(
            temp.path().to_path_buf(), "test".to_string(), temp.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        std::fs::write(
            additional_locations_file_path(&paths),
            r#"{"version":1,"workspaces":{"project-hash":[{"path":"E:\\outside","addedAt":"2026-01-01"}]}}"#,
        ).unwrap();
        reset_additional_roots_for_tests();
        load_additional_roots(&paths);
        assert!(additional_root_identities_for_session("session-a").is_empty());
        assert!(additional_root_identities_for_session("session-b").is_empty());
        let new_folder = temp.path().join("new-grant");
        std::fs::create_dir_all(&new_folder).unwrap();
        add_additional_root_for_session(&paths, "session-a", &new_folder.to_string_lossy()).unwrap();
        let stored: AdditionalWritableLocationsFile = serde_json::from_slice(
            &std::fs::read(additional_locations_file_path(&paths)).unwrap(),
        ).unwrap();
        assert_eq!(stored._legacy_workspaces.len(), 1, "historical records stay recoverable but inert");
        assert!(stored.sessions.contains_key("session-a"));
        assert!(!stored.sessions.contains_key("session-b"));
    }

    /// Two writers mutating disjoint sessions concurrently must both survive:
    /// with the pre-fix clone-outside-the-lock mutation, the second writer's
    /// persist resurrected its own stale view and dropped the first writer's
    /// roots. The whole read-modify-write-persist now runs under the store
    /// mutex, so the durable file agrees with the mirror for both sessions.
    #[test]
    fn concurrent_mutations_to_disjoint_sessions_do_not_lose_updates() {
        let _additional_roots_test = crate::path_authority::additional_roots_test_guard();
        let temp = tempfile::TempDir::new().unwrap();
        let paths = crate::paths::CodeDwellerPaths::from_roots(
            temp.path().to_path_buf(),
            "test".to_string(),
            temp.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        reset_additional_roots_for_tests();
        load_additional_roots(&paths);

        let make_root = |index: usize, prefix: &str| {
            let dir = temp.path().join(format!("{prefix}-root-{index}"));
            std::fs::create_dir_all(&dir).unwrap();
            dir.to_string_lossy().to_string()
        };
        let roots_x: Vec<String> = (0..5).map(|index| make_root(index, "x")).collect();
        let roots_y: Vec<String> = (0..5).map(|index| make_root(index, "y")).collect();

        let paths_x = paths.clone();
        let paths_y = paths.clone();
        let x_roots = roots_x.clone();
        let y_roots = roots_y.clone();
        let writer_x = std::thread::spawn(move || {
            for root in &x_roots {
                add_additional_root(&paths_x, "sess-conc-x", root).unwrap();
            }
        });
        let writer_y = std::thread::spawn(move || {
            for root in &y_roots {
                add_additional_root(&paths_y, "sess-conc-y", root).unwrap();
            }
        });
        writer_x.join().unwrap();
        writer_y.join().unwrap();

        assert_eq!(
            list_additional_roots("sess-conc-x").len(),
            5,
            "the first writer's roots must survive the second writer's mutations"
        );
        assert_eq!(
            list_additional_roots("sess-conc-y").len(),
            5,
            "the second writer's roots must survive the first writer's mutations"
        );

        // The durable file agrees with the mirror: a reload restores both.
        reset_additional_roots_for_tests();
        load_additional_roots(&paths);
        assert_eq!(list_additional_roots("sess-conc-x").len(), 5);
        assert_eq!(list_additional_roots("sess-conc-y").len(), 5);

        reset_additional_roots_for_tests();
    }
}
