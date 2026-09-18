//! Worker workspace isolation for delegated mutating runs.
//!
//! A mutating delegated run never shares the parent checkout. During
//! delegation the host captures the parent-visible state into a Git tree
//! (temporary-index snapshot, dirty files included), pins it with an internal
//! ref, and hands the run a detached worktree checked out from that baseline.
//! Acceptance integrates only the run's own delta — diff(baseline, head) —
//! back into the recorded parent lineage; nothing is ever merged into `main`
//! by assumption and nothing here silently switches the user's branch.
//!
//! See `dev_docs/worker-workspace-isolation.md` for the full architecture.

use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
    sessions,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
};

/// Internal ref namespace under which every run's durable refs live. Never
/// visible in `git branch` (that lists `refs/heads` only).
pub(crate) const REF_NAMESPACE: &str = "refs/code-dweller/runs";

/// App-data directory holding one metadata dir per run.
const WORKER_WORKSPACES_DIR: &str = "worker-workspaces";

/// Metadata file inside a run's workspace dir.
const META_FILE: &str = "workspace.json";

/// Worker checkout directory inside a run's workspace dir.
const CHECKOUT_DIR: &str = "checkout";

const INTEGRATION_AUTHOR_NAME: &str = "Code Dweller Integration";
const INTEGRATION_AUTHOR_EMAIL: &str = "integration@code-dweller.local";

/// P2: schema 2 adds durable context/placement records (`project_id`,
/// `placement`). Every added field is optional with an absent default, so a
/// v1 record migrates without inheriting any new capability or state claim.
const META_SCHEMA: u32 = 2;

/// Where a workspace's physical checkout lives. Resolved ONCE at creation and
/// immutable for that workspace (plan P2 item 2): metadata stays under app
/// data keyed by run id, while the checkout may live on any approved root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlacementRecord {
    /// The owned location root the workspace was created under
    /// (`<root>/<project-dir>`), canonicalized at creation.
    pub location_root: String,
    /// Physical checkout path as created (mirrors `worktree_path`).
    pub checkout_path: String,
    /// Coarse volume identity: the drive-root prefix of the checkout (for
    /// example `E:\`). A filesystem UUID requires a backend probe and is NOT
    /// claimed here.
    pub volume: String,
}

/// Lifecycle of a run's isolated workspace. Deliberately separate from
/// `RunStatus`: the run's status answers "what is the worker doing", this
/// answers "who owns the workspace and what may happen to it".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkspaceState {
    /// Delegated, worker owns the checkout.
    Active,
    /// A turn finished and awaits review; ownership continues.
    ReadyForReview,
    /// A correction round is in flight; same workspace, same baseline.
    Correcting,
    /// Custody transferred to the parent; the worker can never resume.
    TakenOver,
    /// Paused without integration; retained and resumable under the same run.
    Stopped,
    /// An integration attempt is between its lineage check and its commit.
    Integrating,
    /// Integration succeeded; cleanup eligible.
    Integrated,
    /// Integration failed (conflict / mismatch / dirty collision); parent
    /// untouched, worker workspace and evidence preserved.
    Conflict,
    /// Workspace and refs removed; only the tombstone metadata remains.
    Released,
}

impl WorkspaceState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            WorkspaceState::Active => "active",
            WorkspaceState::ReadyForReview => "ready_for_review",
            WorkspaceState::Correcting => "correcting",
            WorkspaceState::TakenOver => "taken_over",
            WorkspaceState::Stopped => "stopped",
            WorkspaceState::Integrating => "integrating",
            WorkspaceState::Integrated => "integrated",
            WorkspaceState::Conflict => "conflict",
            WorkspaceState::Released => "released",
        }
    }
}

/// A recorded integration failure: the exact paths and the reason, durable so
/// a restarted app surfaces the same conflict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ConflictRecord {
    pub paths: Vec<String>,
    pub reason: String,
    pub recorded_at: String,
}

/// P1 truthful-cleanup axis: independent of [`WorkspaceState`]. The workspace
/// state answers "who owns the work"; this answers "what happened to the
/// physical checkout/refs". Absent (legacy/`None`) means NotRequested.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CleanupStatus {
    /// Cleanup was marked durably as intended and is in flight or awaiting
    /// retry. The workspace must not be rebuilt/resumed while pending.
    Pending,
    /// The last attempt did not verify physical removal. Details are durable.
    Failed,
    /// Physical removal (checkout + refs + scratch) was verified.
    Removed,
}

/// Durable category of a cleanup failure; drives retry eligibility and UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CleanupFailureCategory {
    /// A Git metadata operation (worktree remove/prune/update-ref) failed.
    GitMetadata,
    /// Filesystem removal failed for a non-lock reason.
    Filesystem,
    /// Files are still held (locked DLL, running process, antivirus).
    Locked,
    /// The path does not match its recorded ownership; it is never deleted.
    AmbiguousOwnership,
    /// Pre-deletion verification could not prove ownership/absence of users.
    Verification,
    /// A durable execution owner for this run is still unsettled (queued,
    /// launching, or verified still alive). Deletion waits for it to settle.
    OwnedExecutionActive,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CleanupFailure {
    pub category: CleanupFailureCategory,
    pub detail: String,
    pub attempted_at: String,
    /// Locked/not-found failures are retryable; ambiguous ownership is not.
    pub retryable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CleanupRecord {
    pub status: CleanupStatus,
    pub failure: Option<CleanupFailure>,
    pub attempts: u32,
    pub last_attempt_at: Option<String>,
    /// Durable authorization for this cleanup episode. P6.5+ workspaces must
    /// retain the exact immutable Worker Result revision that made deletion
    /// legal so restart cannot continue from workspace state alone.
    #[serde(default)]
    pub disposal_reason: Option<DisposalReason>,
    #[serde(default)]
    pub result_revision: Option<u32>,
    /// Ownership was positively verified for this cleanup episode. Retries
    /// must not re-require a `.git` marker that earlier deletion steps may
    /// already have removed from a partially-deleted (locked) tree.
    #[serde(default)]
    pub verified_ownership: bool,
    /// Physical directory instance proven when ownership was first verified.
    /// A retry may trust the carried verification only while the same
    /// directory instance still exists. Path equality alone never authorizes
    /// deleting a newly recreated directory.
    #[serde(default)]
    pub verified_path_identity: Option<String>,
}

impl Default for CleanupRecord {
    /// A fresh record marks the durable cleanup INTENT (pending) before any
    /// deletion runs.
    fn default() -> Self {
        Self {
            status: CleanupStatus::Pending,
            failure: None,
            attempts: 0,
            last_attempt_at: None,
            disposal_reason: None,
            result_revision: None,
            verified_ownership: false,
            verified_path_identity: None,
        }
    }
}

/// The checked precondition that authorizes destroying a worker workspace. A
/// bare boolean must never be the only evidence (spec §18.2): every call site
/// names WHY disposal is allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DisposalReason {
    /// The candidate was integrated (accept / completed takeover); evidence
    /// lives in the parent transcript and the integration is durable.
    AcceptedResult,
    /// The user explicitly authorized permanent deletion of the parent (and
    /// therefore the run's workspace).
    ExplicitDiscard,
    /// A capability transition prepared a private checkout but failed before
    /// the successor lease was activated. No worker ever owned this checkout.
    AbandonedPreparation,
}

/// What one release attempt actually achieved. `Ok` from
/// [`release_worker_workspace`] means the ATTEMPT was legitimate, not that
/// removal happened; callers surface `failure` separately from acceptance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CleanupOutcome {
    pub removed: bool,
    pub failure: Option<CleanupFailure>,
}

impl CleanupOutcome {
    fn removed() -> Self {
        Self {
            removed: true,
            failure: None,
        }
    }

    fn failed(category: CleanupFailureCategory, detail: String, retryable: bool) -> Self {
        Self {
            removed: false,
            failure: Some(CleanupFailure {
                category,
                detail,
                attempted_at: now_stamp(),
                retryable,
            }),
        }
    }
}

/// Durable per-run workspace record. One file per run at
/// `<data_root>/worker-workspaces/<run_session_id>/workspace.json`; every path
/// and ref inside is derived from the run id, so a restarted app can never
/// associate one run's worktree/ref with another.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct WorkerWorkspaceMeta {
    pub schema: u32,
    pub run_session_id: String,
    pub parent_session_id: String,
    pub soul_id: String,
    pub display_name: String,
    pub objective: String,
    /// Canonicalized Git repository top-level — the repository identity the
    /// run belongs to and the root all Git plumbing operates against.
    pub repo_root: String,
    /// The exact parent workspace root the user selected (canonicalized).
    /// May be a nested folder inside the repository; the worker's
    /// project-relative scope is THIS folder, never the repository top-level.
    pub workspace_root: String,
    /// Workspace-relative path from the Git top-level to the selected root
    /// (forward slashes; empty = the repository top-level itself).
    pub workspace_relative: String,
    /// Parent HEAD at delegation. Absent only when the repo was unborn.
    pub parent_head_sha: Option<String>,
    /// Parent branch at delegation. Absent = detached HEAD.
    pub parent_branch: Option<String>,
    /// True when the parent repo had no commits at delegation.
    pub parent_unborn: bool,
    /// Synthetic snapshot commit whose tree is the parent-visible state.
    pub baseline_commit: String,
    pub worker_ref: String,
    pub baseline_ref: String,
    pub worktree_path: String,
    pub state: WorkspaceState,
    pub conflict: Option<ConflictRecord>,
    pub integrated_commit: Option<String>,
    /// Durable integration transaction journal. Present only between the
    /// merge decision and lifecycle finalization; lets a restart determine
    /// exactly where an interrupted integration stopped.
    pub integration: Option<IntegrationJournal>,
    /// P1 truthful cleanup axis (spec §15.2 disposition facts). `None` on
    /// legacy records and until a first release attempt: cleanup not requested.
    #[serde(default)]
    pub cleanup: Option<CleanupRecord>,
    /// Project identity the run is delegated under (from the session chain).
    /// `None` on legacy records: identity unknown, never guessed.
    #[serde(default)]
    pub project_id: Option<String>,
    /// Physical placement facts, resolved once at creation. `None` on legacy
    /// records means "legacy app-data placement", not any new claim.
    #[serde(default)]
    pub placement: Option<PlacementRecord>,
    /// Environment record axis (P4). `None` on legacy records = unknown,
    /// never a readiness claim.
    #[serde(default)]
    pub environment: Option<crate::worker_environment::EnvironmentRecord>,
    pub created_at: String,
    pub updated_at: String,
}

/// Phase of an interrupted/running integration transaction.
///
/// Acceptance NEVER commits, so there is no branch-CAS phase anymore:
/// `Prepared` means the candidate is decided and journalled but nothing has
/// been applied to the parent working tree, and `Materialized` means every
/// journalled path has been written.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum JournalPhase {
    /// Candidate decided, per-path identity journalled; the parent working
    /// tree is not yet modified.
    Prepared,
    /// LEGACY schema (acceptance used to commit + CAS the parent branch).
    /// Never produced anymore; reconciliation treats a journal carrying it as
    /// an aborted transaction from an older build.
    #[serde(rename = "committed")]
    Committed,
    /// Every journalled path applied; lifecycle finalization pending.
    Materialized,
}

/// One journalled path: durable pre/post Git entry identity.
///
/// The tree mode identifies ordinary files, symlinks, and Gitlinks; the OID is
/// the matching blob or commit identity. `pre` is what the parent working tree
/// held when the candidate was prepared (absent = no outer entry); `post` is
/// what the integrated candidate holds. Crash classification compares the
/// current entry kind + OID against exactly these two identities and never
/// treats a directory or Gitlink as an absent/ordinary file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct JournalEntry {
    /// Repo-top-relative path.
    pub path: String,
    /// Change letter vs the parent snapshot tree: "A", "M", or "D".
    pub change: String,
    /// Tree mode of the parent-side content (e.g. "100644"); None = absent.
    pub pre_mode: Option<String>,
    /// Git object oid of the parent-side entry; None = absent.
    pub pre_blob: Option<String>,
    /// Tree mode of the integrated content; None = deleted by the candidate.
    pub post_mode: Option<String>,
    /// Git object oid of the integrated entry; None = deleted by the candidate.
    pub post_blob: Option<String>,
}

impl Default for JournalEntry {
    fn default() -> Self {
        Self {
            path: String::new(),
            change: String::new(),
            pre_mode: None,
            pre_blob: None,
            post_mode: None,
            post_blob: None,
        }
    }
}

/// One durable integration transaction. Written BEFORE anything touches the
/// parent working tree, so a restart can always classify every journalled
/// path as not-yet-applied (roll forward), already-applied (idempotent), or
/// changed-underneath (blocked — the user's data is never overwritten).
///
/// Acceptance is NOT a commit: nothing here names a branch ref or an
/// integration commit on the user's branch. The merge input for "ours" is the
/// parent's CURRENT WORKING TREE snapshot — committed, staged, unstaged and
/// untracked work all participate — and materialization writes the resulting
/// blobs straight into the working tree, leaving HEAD, `refs/heads/*` and the
/// real `.git/index` untouched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct IntegrationJournal {
    pub phase: JournalPhase,
    /// Workspace state before the transaction started (restored on safe abort).
    pub pre_state: WorkspaceState,
    /// Parent HEAD at preparation — lineage bookkeeping only. It is never
    /// moved by this transaction and is the value `integratedCommit` reports
    /// after success (acceptance does not create a commit).
    pub target_head: String,
    /// The parent's current working-tree snapshot commit used as the merge's
    /// "ours" side (temp-index tree pinned as a synthetic commit).
    pub parent_snapshot_commit: String,
    /// That snapshot's tree id.
    pub parent_snapshot_tree: String,
    /// Candidate tree: merge-base = baseline, ours = parent snapshot,
    /// theirs = the worker's final snapshot.
    pub merged_tree: String,
    /// Per-path pre/post identity for every path the candidate changes.
    pub entries: Vec<JournalEntry>,
    /// LEGACY transactions (branch-CAS schema) recorded (change, path) pairs
    /// here and no entries. New code never writes it; reconciliation uses a
    /// non-empty `touched` with empty `entries` to recognize and safely abort
    /// an in-flight transaction left by an older build.
    #[serde(default)]
    pub touched: Vec<(String, String)>,
}

impl Default for IntegrationJournal {
    fn default() -> Self {
        Self {
            phase: JournalPhase::Prepared,
            pre_state: WorkspaceState::Active,
            target_head: String::new(),
            parent_snapshot_commit: String::new(),
            parent_snapshot_tree: String::new(),
            merged_tree: String::new(),
            entries: Vec::new(),
            touched: Vec::new(),
        }
    }
}

impl Default for WorkerWorkspaceMeta {
    fn default() -> Self {
        Self {
            schema: META_SCHEMA,
            run_session_id: String::new(),
            parent_session_id: String::new(),
            soul_id: String::new(),
            display_name: String::new(),
            objective: String::new(),
            repo_root: String::new(),
            // Legacy records predate the scope split: they were captured at
            // the repository top-level.
            workspace_root: String::new(),
            workspace_relative: String::new(),
            parent_head_sha: None,
            parent_branch: None,
            parent_unborn: false,
            baseline_commit: String::new(),
            worker_ref: String::new(),
            baseline_ref: String::new(),
            worktree_path: String::new(),
            state: WorkspaceState::Active,
            conflict: None,
            integrated_commit: None,
            integration: None,
            cleanup: None,
            project_id: None,
            placement: None,
            environment: None,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }
}

impl WorkerWorkspaceMeta {
    /// The delegated workspace scope as a normalized (forward-slash)
    /// repo-top-relative path. Empty = the repository top-level (also the
    /// legacy-record default).
    pub(crate) fn scope(&self) -> String {
        self.workspace_relative.replace('\\', "/").trim_matches('/').to_string()
    }
}

/// Why an integration attempt did not happen. Everything here is surfaced to
/// the user/model verbatim; nothing silently guesses a resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum IntegrationFailure {
    /// Delegated parent lineage no longer matches the parent's current state.
    LineageMismatch(String),
    /// Controlled three-way conflict. Nothing was integrated.
    Conflicted(Vec<String>),
    /// The candidate was prepared against parent state that has since changed
    /// on these paths (post-snapshot drift). The parent is untouched, the
    /// worker delta is preserved, and the transaction stays resumable.
    DirtyCollision(Vec<String>),
    /// The worker delta contains changes outside the delegated workspace
    /// scope. Never silently accepted.
    OutOfScope(Vec<String>),
    /// git plumbing failure.
    Git(String),
}

impl IntegrationFailure {
    pub(crate) fn message(&self) -> String {
        match self {
            IntegrationFailure::LineageMismatch(reason) => {
                format!("Integration stopped — parent lineage mismatch. {reason}")
            }
            IntegrationFailure::Conflicted(paths) => format!(
                "Integration conflict — nothing was integrated, both workspaces are intact. Conflicting files: {}",
                paths.join(", ")
            ),
            IntegrationFailure::DirtyCollision(paths) => format!(
                "Integration blocked — these paths changed after the integration candidate was prepared: {}. The worker's delta is preserved and the parent is untouched. Resolve the paths, then accept again.",
                paths.join(", ")
            ),
            IntegrationFailure::OutOfScope(paths) => format!(
                "Integration stopped — this run changed paths outside its delegated workspace scope: {}. Nothing was integrated.",
                paths.join(", ")
            ),
            IntegrationFailure::Git(error) => {
                format!("Integration failed on a git operation, nothing was integrated: {error}")
            }
        }
    }
}

/// One file in the worker delta: the unit of integration and of review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct DeltaFile {
    pub path: String,
    /// Git change letter: "A", "M", "D".
    pub change: String,
}

/// Successful integration result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IntegrationOutcome {
    /// The parent HEAD, unchanged by acceptance (acceptance is not a commit;
    /// the integrated work is present in the working tree and UNSTAGED).
    pub commit: String,
    pub branch: Option<String>,
    pub files: Vec<DeltaFile>,
}

fn now_stamp() -> String {
    chrono::Local::now().to_rfc3339()
}

/// Public paths constructor for sibling-module tests.
#[cfg(test)]
pub(crate) fn paths_for_test(temp: &std::path::Path) -> CodeDwellerPaths {
    CodeDwellerPaths::from_roots(
        temp.join("data"),
        "test".to_string(),
        temp.join("source"),
    )
}

/// Public timestamp for sibling modules (evidence records). Same format as
/// internal stamps.
pub(crate) fn now_stamp_public() -> String {
    now_stamp()
}

/// P9.1 projection-test fixture: a minimal durable workspace meta that sibling
/// modules can save with [`save_meta`]. Only `META_SCHEMA` stays private here;
/// every field the fixture pre-fills is `pub` and callers mutate the rest.
#[cfg(test)]
pub(crate) fn test_workspace_meta(
    run_session_id: &str,
    parent_session_id: &str,
    state: WorkspaceState,
) -> WorkerWorkspaceMeta {
    WorkerWorkspaceMeta {
        schema: META_SCHEMA,
        run_session_id: run_session_id.to_string(),
        parent_session_id: parent_session_id.to_string(),
        soul_id: "CODING".to_string(),
        display_name: "CODING 1".to_string(),
        objective: "projection fixture".to_string(),
        repo_root: "\\\\?\\C:\\fixture\\repo".to_string(),
        workspace_root: "\\\\?\\C:\\fixture\\repo".to_string(),
        workspace_relative: String::new(),
        parent_head_sha: None,
        parent_branch: Some("feature/foo".to_string()),
        parent_unborn: false,
        baseline_commit: "0123456789abcdef0123456789abcdef01234567".to_string(),
        worker_ref: head_ref(run_session_id),
        baseline_ref: baseline_ref(run_session_id),
        worktree_path: "\\\\?\\C:\\fixture\\repo\\.codedweller\\checkout".to_string(),
        state,
        conflict: None,
        integrated_commit: None,
        integration: None,
        cleanup: None,
        project_id: None,
        placement: None,
        environment: None,
        created_at: now_stamp(),
        updated_at: now_stamp(),
    }
}

#[cfg(test)]
pub(crate) fn test_workspace_meta_path(paths: &CodeDwellerPaths, run_id: &str) -> PathBuf {
    meta_file_path(paths, run_id)
}

// ---- Workspace mutation lease (R9; plan §3.1/§11, re-keyed in F2 §4.4) ---
// Exclusive per-workspace ownership for phases that mutate a checkout
// (environment publication, built-in edits, Flint writes, snapshots,
// integration). F2 re-keys the coordinator from run identity to the canonical
// workspace MUTATION DOMAIN, so Main, shared children, aliases, and private
// workers of the same physical checkout contend on one key. The lease is
// SHORT-LIVED: holders never wait on admission permits, session locks, or
// integration locks while holding it, and cancellation never waits on the
// lease it cancels (plan §11 locking gate).

#[derive(Debug)]
struct MutationLeaseSlot {
    held: Mutex<bool>,
    signal: std::sync::Condvar,
}

static WORKSPACE_MUTATION_LEASES: OnceLock<Mutex<HashMap<String, Arc<MutationLeaseSlot>>>> =
    OnceLock::new();

fn workspace_mutation_lease_map() -> &'static Mutex<HashMap<String, Arc<MutationLeaseSlot>>> {
    WORKSPACE_MUTATION_LEASES.get_or_init(Default::default)
}

/// RAII exclusive mutation lease for one workspace mutation domain. Drop
/// releases the slot and wakes the next waiter.
#[derive(Debug)]
pub(crate) struct WorkspaceMutationLease {
    domain: String,
    slot: Arc<MutationLeaseSlot>,
}

impl Drop for WorkspaceMutationLease {
    fn drop(&mut self) {
        *self.slot.held.lock().unwrap() = false;
        self.slot.signal.notify_one();
        // Prune the slot only when this was the last reference.
        if let Ok(mut map) = workspace_mutation_lease_map().lock() {
            if map
                .get(&self.domain)
                .map(|slot| Arc::strong_count(slot) == 1)
                .unwrap_or(false)
            {
                map.remove(&self.domain);
            }
        }
    }
}

/// The canonical key of one workspace MUTATION DOMAIN (four-mode plan §4.4,
/// F2): every owner writing the same physical checkout — Main, shared
/// children, selected subdirectories, canonical aliases — resolves the SAME
/// key, while distinct managed worktrees from one project stay distinct. A
/// conservative checkout-wide domain is intentional for this delivery; the
/// key is a coordination identity only and never expands source authority.
/// Whether the session is a delegated run whose durable lease resolves an
/// INTENTIONAL SHARED workspace assignment (F2). Only such runs are refused at
/// the external-command gates until F3 generalizes execution admission; a
/// legacy pre-lease run keeps its historical parent-lane behavior (plan
/// §8.1: history is preserved, not re-authoritized), and private workers are
/// handled by the worker gate before this check.
pub(crate) fn workspace_mutation_domain_key(root: &str) -> String {
    let canonical = canonical_root_str(root).unwrap_or_else(|| root.trim().to_string());
    let normalized = canonical.replace('\\', "/").trim_end_matches('/').to_string();
    if cfg!(windows) {
        normalized.to_ascii_lowercase()
    } else {
        normalized
    }
}

/// Resolve the mutation domain an owner (Main session or delegated run) must
/// contend on before mutating source. An authoritative assignment always wins;
/// private metadata is only a legacy compatibility source when there is no
/// assignment. This keeps permit identity and mutation-domain identity on the
/// same authority chain even if stale private metadata survives. `Ok(None)` =
/// the owner has no workspace (rootless). Corrupt assignment state is an error,
/// never a substituted fallback.
pub(crate) fn workspace_mutation_domain_for_session_without_fallback(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> Result<Option<String>, String> {
    match crate::workspace_assignment::resolve_effective_workspace(paths, session_id, None) {
        Ok(crate::workspace_assignment::EffectiveWorkspace::Assigned(resolved)) => Ok(Some(
            workspace_mutation_domain_key(&resolved.base_workspace_root),
        )),
        Ok(crate::workspace_assignment::EffectiveWorkspace::Unassigned { .. }) => {
            if let Some(meta) = load_meta(paths, session_id)? {
                if !matches!(
                    meta.state,
                    WorkspaceState::Released | WorkspaceState::Integrating
                ) {
                    return Ok(Some(workspace_mutation_domain_key(&meta.worktree_path)));
                }
            }
            Ok(None)
        }
        Ok(
            crate::workspace_assignment::EffectiveWorkspace::Rootless
            | crate::workspace_assignment::EffectiveWorkspace::NotApplicable,
        ) => Ok(None),
        Err(error) => Err(format!(
            "workspace mutation domain for {session_id} could not be resolved: {error:?}"
        )),
    }
}

pub(crate) fn workspace_mutation_domain_for_session(
    app: &tauri::AppHandle,
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> Result<Option<String>, String> {
    use tauri::Manager;
    if let Some(domain) = workspace_mutation_domain_for_session_without_fallback(paths, session_id)? {
        return Ok(Some(domain));
    }
    // Unassigned/rootless/incognito: coordinate on the effective root the
    // session's own tools would resolve, so a legacy Main session still
    // contends with an assigned owner of the same checkout.
    let state = app
        .try_state::<crate::code_mode::CodeModeState>()
        .ok_or_else(|| "code mode state is unavailable".to_string())?;
    match crate::code_mode::current_root(paths, &state, Some(session_id)) {
        Ok(Some(root)) => Ok(Some(workspace_mutation_domain_key(
            &root.to_string_lossy(),
        ))),
        Ok(None) => Ok(None),
        Err(error) => Err(format!(
            "workspace mutation domain for {session_id} could not be resolved: {error:?}"
        )),
    }
}

/// Acquire the exclusive mutation lease for one workspace mutation domain.
/// Blocks until any current holder (e.g. environment publication, another
/// member's built-in edit, hydration) releases. Callers must hold it only for
/// short, non-blocking critical sections.
pub(crate) fn acquire_workspace_mutation_lease_for_domain(
    domain: &str,
) -> WorkspaceMutationLease {
    acquire_workspace_mutation_lease_for_domain_with_cancel(domain, None)
        .expect("uncancellable workspace mutation lease acquisition cannot be cancelled")
}

/// Cancellable form used by external-process admission. The process permit is
/// already queued before this wait, so cancellation must be able to unwind the
/// wait without launching anything. The slot is still the exact same physical
/// workspace mutation domain used by built-in edits and environment
/// publication.
pub(crate) fn acquire_workspace_mutation_lease_for_domain_with_cancel(
    domain: &str,
    cancel_check: Option<crate::agent_subprocess::CancelCheck>,
) -> Result<WorkspaceMutationLease, String> {
    let slot = {
        let mut map = workspace_mutation_lease_map().lock().unwrap();
        map.entry(domain.to_string())
            .or_insert_with(|| {
                Arc::new(MutationLeaseSlot {
                    held: Mutex::new(false),
                    signal: std::sync::Condvar::new(),
                })
            })
            .clone()
    };
    let mut held = slot.held.lock().unwrap();
    while *held {
        if cancel_check.as_ref().is_some_and(|cancelled| cancelled()) {
            return Err("workspace mutation wait cancelled before process launch".to_string());
        }
        let (next, _) = slot
            .signal
            .wait_timeout(held, std::time::Duration::from_millis(50))
            .unwrap();
        held = next;
    }
    if cancel_check.as_ref().is_some_and(|cancelled| cancelled()) {
        return Err("workspace mutation wait cancelled before process launch".to_string());
    }
    *held = true;
    // Release the flag mutex: ownership is the boolean, not the guard.
    drop(held);
    Ok(WorkspaceMutationLease {
        domain: domain.to_string(),
        slot,
    })
}

/// Acquire the exclusive mutation lease keyed by a run's OWN checkout domain.
/// Equivalent to [`acquire_workspace_mutation_lease_for_domain`] on the run's
/// worktree path; kept for callers that already hold the run's meta and for
/// tests of the lease primitive itself.
pub(crate) fn acquire_workspace_mutation_lease_for_checkout(checkout: &str) -> WorkspaceMutationLease {
    acquire_workspace_mutation_lease_for_domain(&workspace_mutation_domain_key(checkout))
}

/// Component-wise scope containment for repo-top-relative Git paths (which
/// always use '/'). Never a naive string prefix: `packages/foo` must not
/// match `packages/foobar`.
fn path_within_scope(path: &str, scope: &str) -> bool {
    if scope.is_empty() {
        return true;
    }
    let path = path.replace('\\', "/");
    path == scope || path.starts_with(&format!("{scope}/"))
}

/// Authoritative mutator classification from the soul capability matrix.
///
/// A delegated run can mutate project state when ANY legitimate task scope can
/// give it command execution OR project/file write capability — including the
/// CONDITIONAL artifact-write grant. The complete possible capability is
/// `granted_tools + artifact_write_tools` (the matrix's own
/// `all_permitted_tools` helper); asking only the base grant is exactly the
/// trap the matrix documents: RESEARCH writes through its conditional
/// artifact grant and must never be treated as read-only. Classification
/// never comes from naming; an unknown soul fails closed as mutating.
///
/// Legacy test fixture: production derives isolation from the persisted
/// capability lease (`SemanticAuthoritySet::requires_project_isolation`),
/// never from the soul name.
#[cfg(test)]
pub(crate) fn soul_is_mutating(soul_id: &str) -> bool {
    crate::soul_capability_matrix::SOUL_CAPABILITY_MATRIX
        .iter()
        .find(|soul| soul.id.eq_ignore_ascii_case(soul_id))
        .map(|soul| {
            soul.may_run_commands
                || crate::soul_capability_matrix::all_permitted_tools(soul.id)
                    .iter()
                    .any(|tool| {
                        matches!(
                            *tool,
                            "write_file" | "write_file_chunked" | "edit_file" | "apply_patch"
                        )
                    })
        })
        .unwrap_or(true)
}

/// Souls eligible to share the parent's READ view without a private workspace
/// (plan P2 item 7): a KNOWN soul whose complete permitted tool set — base
/// grant AND conditional artifact-write grant — contains no file writes and
/// no command execution. Unknown souls fail closed (never eligible), and a
/// conditional writer such as RESEARCH is never eligible: its grant can
/// become a write at runtime.
///
/// Legacy test fixture, paired with [`soul_is_mutating`]: production derives
/// the workspace requirement from the persisted capability lease instead.
#[cfg(test)]
pub(crate) fn soul_eligible_for_shared_reads(soul_id: &str) -> bool {
    crate::soul_capability_matrix::SOUL_CAPABILITY_MATRIX
        .iter()
        .find(|soul| soul.id.eq_ignore_ascii_case(soul_id))
        .map(|soul| {
            !soul.may_run_commands
                && soul.artifact_write_tools.is_empty()
                && !crate::soul_capability_matrix::all_permitted_tools(soul.id)
                    .iter()
                    .any(|tool| {
                        matches!(
                            *tool,
                            "write_file" | "write_file_chunked" | "edit_file" | "apply_patch"
                        )
                    })
        })
        .unwrap_or(false)
}

/// Trusted worker execution context (plan P2 item 5). Resolved ONLY from
/// durable session/run ownership — never accepted from model arguments or
/// deserialized renderer fields (it deliberately does not implement
/// `Deserialize`). Later increments attach it to every worker-reachable
/// launch route; until P3 proves containment and P5 provisions environments,
/// the capability fields stay at their absent/false defaults.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkerExecutionContext {
    pub run_session_id: String,
    pub parent_session_id: String,
    /// The private source workspace root the worker edits. `None` only for a
    /// shared read-only view.
    pub routed_root: Option<String>,
    /// Immutable candidate identity: the baseline the worker started from and
    /// its latest durable snapshot.
    pub candidate_baseline: String,
    pub candidate_head: Option<String>,
    /// Environment generation provenance. Absent until provisioning exists
    /// (P4/P5); NEVER inferred as prepared.
    pub environment_generation: Option<String>,
    pub source_private: bool,
    pub shared_read_only: bool,
    /// Strict execution containment. False until P3 demonstrates the Windows
    /// profile end to end; no code path may claim it by default.
    pub execution_contained: bool,
}

/// Immutable Git identity captured for one Worker Result publication. The
/// internal worker ref may advance on later correction turns; acceptance must
/// use these OIDs instead of dereferencing that mutable ref again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FrozenWorkerGitSource {
    pub baseline_commit_oid: String,
    pub baseline_tree_oid: String,
    pub candidate_commit_oid: String,
    pub candidate_tree_oid: String,
    pub candidate_ref: String,
}

/// Resolve the trusted execution context for a run from its durable records.
/// `Ok(None)` = the run has no isolated workspace (legacy shared-root or
/// released).
pub(crate) fn resolve_worker_execution_context(
    paths: &CodeDwellerPaths,
    run_id: &str,
) -> Result<Option<WorkerExecutionContext>, String> {
    let Some(meta) = load_meta(paths, run_id)? else {
        return Ok(None);
    };
    if matches!(
        meta.state,
        WorkspaceState::Released | WorkspaceState::Integrating
    ) {
        return Ok(None);
    }
    let repo = std::path::PathBuf::from(&meta.repo_root);
    let checkout = std::path::PathBuf::from(&meta.worktree_path);
    crate::worker_filesystem::verify_worktree_owner(&repo, &checkout, run_id).map_err(
        |failure| {
            format!(
                "worker workspace ownership for run {run_id} could not be proven: {}",
                failure.detail()
            )
        },
    )?;
    let execution_contained = crate::worker_execution::worker_containment_ready(
        paths,
        run_id,
        &meta.worktree_path,
    )?;
    Ok(Some(WorkerExecutionContext {
        run_session_id: meta.run_session_id.clone(),
        parent_session_id: meta.parent_session_id.clone(),
        routed_root: Some(worker_routed_root(&meta)),
        candidate_baseline: meta.baseline_commit.clone(),
        candidate_head: resolve_ref(
            &std::path::PathBuf::from(&meta.repo_root),
            &meta.worker_ref,
        ),
        environment_generation: None,
        source_private: true,
        shared_read_only: false,
        execution_contained,
    }))
}

pub(crate) fn baseline_ref(run_id: &str) -> String {
    format!("{REF_NAMESPACE}/{run_id}/baseline")
}

pub(crate) fn head_ref(run_id: &str) -> String {
    format!("{REF_NAMESPACE}/{run_id}/head")
}

/// Run ids become directory names and ref path components; keep them to a
/// safe character set. Real session ids (`sess-<nanos>`) qualify.
fn validate_run_id(run_id: &str) -> Result<(), CommandError> {
    let ok = !run_id.is_empty()
        && run_id.len() <= 100
        && !run_id.starts_with('-')
        && run_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if ok {
        Ok(())
    } else {
        Err(CommandError::SessionFailed(format!(
            "invalid run workspace id: {run_id:?}"
        )))
    }
}

fn workspaces_root(paths: &CodeDwellerPaths) -> PathBuf {
    paths.data_root.join(WORKER_WORKSPACES_DIR)
}

/// Physical private-workspace roots that still consume Code Dweller-managed
/// storage. Resource accounting uses durable workspace records rather than
/// scanning arbitrary directories by name; Released tombstones have no live
/// managed checkout and are excluded.
#[cfg(windows)]
fn resource_accounting_metadata_is_reparse(metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn resource_accounting_metadata_is_reparse(metadata: &std::fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

pub(crate) fn managed_workspace_roots_for_resource_accounting(
    paths: &CodeDwellerPaths,
) -> Result<Vec<PathBuf>, String> {
    let root = workspaces_root(paths);
    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(format!(
                "read worker workspace metadata root {} for resource accounting: {error}",
                root.display()
            ))
        }
    };
    let mut roots = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| {
            format!(
                "read worker workspace metadata entry {} for resource accounting: {error}",
                root.display()
            )
        })?;
        let metadata = std::fs::symlink_metadata(entry.path()).map_err(|error| {
            format!(
                "inspect worker workspace metadata entry {}: {error}",
                entry.path().display()
            )
        })?;
        if resource_accounting_metadata_is_reparse(&metadata) || !metadata.is_dir() {
            continue;
        }
        let run_id = entry.file_name().into_string().map_err(|_| {
            format!(
                "worker workspace metadata entry has non-Unicode identity: {}",
                entry.path().display()
            )
        })?;
        let Some(meta) = load_meta(paths, &run_id)? else {
            continue;
        };
        if meta.state == WorkspaceState::Released {
            continue;
        }
        let checkout = PathBuf::from(meta.worktree_path);
        if checkout.exists() {
            roots.push(checkout);
        }
    }
    roots.sort();
    roots.dedup();
    Ok(roots)
}


/// Per-run backend scratch roots (workspace metadata, indices, environment
/// plans/journals/staging) that consume managed storage independently of the
/// source checkout. The checkout may be nested here in legacy layouts; the
/// resource layer de-duplicates descendant roots before measuring.
pub(crate) fn managed_run_scratch_roots_for_resource_accounting(
    paths: &CodeDwellerPaths,
) -> Result<Vec<PathBuf>, String> {
    let root = workspaces_root(paths);
    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(format!(
                "read worker scratch root {} for resource accounting: {error}",
                root.display()
            ))
        }
    };
    let mut roots = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| {
            format!("read worker scratch accounting entry {}: {error}", root.display())
        })?;
        let metadata = std::fs::symlink_metadata(entry.path()).map_err(|error| {
            format!("inspect worker scratch accounting entry {}: {error}", entry.path().display())
        })?;
        if resource_accounting_metadata_is_reparse(&metadata) || !metadata.is_dir() {
            continue;
        }
        roots.push(entry.path());
    }
    roots.sort();
    roots.dedup();
    Ok(roots)
}

pub(crate) fn meta_dir(paths: &CodeDwellerPaths, run_id: &str) -> PathBuf {
    workspaces_root(paths).join(run_id)
}

fn meta_file_path(paths: &CodeDwellerPaths, run_id: &str) -> PathBuf {
    meta_dir(paths, run_id).join(META_FILE)
}

/// Local settings for worker workspace placement (plan P2 item 3). Stored
/// under app config; the renderer may display/edit it later (P9), but the
/// backend resolver is authoritative. Absent file = legacy default root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct WorkerWorkspaceSettings {
    /// Optional physical root for NEW worker checkouts only. Existing
    /// workspaces are never relocated (spec §14).
    worker_workspace_root: Option<String>,
}

fn settings_path(paths: &CodeDwellerPaths) -> PathBuf {
    paths.config.join("worker-workspace-settings.json")
}

/// Directory holding per-project environment settings (P4), keyed by the
/// project's safe directory name.
pub(crate) fn worker_environment_settings_dir(paths: &CodeDwellerPaths) -> PathBuf {
    paths.config.join("worker-environment")
}

fn load_workspace_settings(paths: &CodeDwellerPaths) -> WorkerWorkspaceSettings {
    fs::read(settings_path(paths))
        .ok()
        .and_then(|body| serde_json::from_slice(&body).ok())
        .unwrap_or_default()
}

/// Persist placement settings. Validation happens at use; saving an unusable
/// root is allowed and reported by the resolver so the UI can surface it.
/// Only tests write the file today — the resolver reads whatever a user or a
/// later settings surface puts there.
#[cfg(test)]
pub(crate) fn save_workspace_settings(
    paths: &CodeDwellerPaths,
    settings: &WorkerWorkspaceSettings,
) -> Result<(), String> {
    let path = settings_path(paths);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("create config dir: {error}"))?;
    }
    let body = serde_json::to_vec_pretty(settings)
        .map_err(|error| format!("serialize workspace settings: {error}"))?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, &body).map_err(|error| format!("write workspace settings: {error}"))?;
    fs::rename(&tmp, &path).map_err(|error| format!("commit workspace settings: {error}"))?;
    Ok(())
}

/// The resolved physical location for a NEW workspace (plan P2 item 2/3).
/// Chosen once at creation; recorded in the meta's placement and never
/// re-resolved for an existing workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkspaceLocation {
    /// `<root>/<project-dir>` — the owned location root.
    pub location_root: PathBuf,
    /// `<location-root>/<run-id>/checkout`.
    pub checkout: PathBuf,
    /// Coarse volume identity of the location root.
    pub volume: String,
}

/// Stable, safe directory name for a project identity: never a repository or
/// branch name (spec §14). `sha2` over the exact project id string.
pub(crate) fn project_dir_name(project_id: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(project_id.trim().as_bytes());
    let hex: String = digest.iter().take(8).map(|byte| format!("{byte:02x}")).collect();
    format!("p-{hex}")
}

/// The drive-root prefix of an absolute Windows path (`E:\`, `\\server\share`).
/// Coarse identity only — it distinguishes volumes for same-volume preference
/// and cross-volume accounting, and claims nothing about filesystem UUIDs.
fn volume_prefix(path: &std::path::Path) -> String {
    let text = path.to_string_lossy().replace('/', "\\");
    if let Some(rest) = text.strip_prefix(r"\\") {
        // UNC: \\server\share\...
        let parts: Vec<&str> = rest.splitn(3, '\\').filter(|p| !p.is_empty()).collect();
        if parts.len() >= 2 {
            return format!(r"\\{}\{}", parts[0], parts[1]);
        }
        return String::new();
    }
    if let Some(index) = text.find(r":\") {
        return text[..index + 2].to_string();
    }
    String::new()
}

/// Public accessor for sibling modules (volume reservations in P5).
pub(crate) fn volume_prefix_public(path: &std::path::Path) -> String {
    volume_prefix(path)
}

/// Separator-aware containment on already-canonicalized paths: `E:\tmp\x`
/// must not match `E:\tmp\xyz`. Both sides get a trailing separator before
/// the prefix comparison.
fn canonical_contains(ancestor: &std::path::Path, child: &std::path::Path) -> bool {
    let normalize = |path: &std::path::Path| {
        let mut text = crate::paths::strip_windows_verbatim_prefix(path.to_path_buf())
            .to_string_lossy()
            .replace('/', "\\");
        while text.ends_with('\\') {
            text.pop();
        }
        format!("{text}\\")
    };
    normalize(child).starts_with(&normalize(ancestor))
}

/// Validate a configured workspace root (plan P2 item 3): absolute, not a
/// reparse point, not inside the project or its Git administration, and not
/// inside/around another owned worker's checkout.
fn validate_workspace_root(
    root: &std::path::Path,
    project_root: Option<&str>,
    paths: &CodeDwellerPaths,
) -> Result<(), String> {
    let refuse = |reason: String| Err::<(), String>(format!("workspace root rejected: {reason}"));
    if !root.is_absolute() {
        return refuse(format!("{} is not absolute", root.display()));
    }
    if let Ok(metadata) = fs::symlink_metadata(root) {
        if metadata.file_type().is_symlink() {
            return refuse(format!("{} is a link", root.display()));
        }
    }
    let canonical = crate::paths::strip_windows_verbatim_prefix(root.to_path_buf())
        .canonicalize()
        .map_err(|error| format!("workspace root rejected: cannot resolve {}: {error}", root.display()))?;
    if let Ok(metadata) = fs::symlink_metadata(&canonical) {
        if metadata.file_type().is_symlink() {
            return refuse("resolved root is a link".to_string());
        }
    }
    if let Some(project_root) = project_root {
        if let Some(project) = std::path::PathBuf::from(project_root.trim()).canonicalize().ok() {
            if canonical_contains(&project, &canonical) {
                return refuse("the root must not live inside the project".to_string());
            }
            if canonical_contains(&project.join(".git"), &canonical) {
                return refuse("the root must not live inside the project's Git administration".to_string());
            }
        }
    }
    // Not INSIDE another owned worker's checkout: a root that nests under a
    // checkout would be destroyed with it. A root that CONTAINS checkouts is
    // the normal layout (the default external root holds every run).
    if let Ok(entries) = fs::read_dir(workspaces_root(paths)) {
        for entry in entries.flatten() {
            let Ok(Some(meta)) = load_meta_at(&entry.path().join(META_FILE)) else {
                continue;
            };
            if meta.worktree_path.trim().is_empty() {
                continue;
            }
            let worktree = std::path::PathBuf::from(&meta.worktree_path);
            if canonical_contains(&worktree, &canonical) {
                return refuse(format!(
                    "the root would live inside the owned workspace of run {}",
                    meta.run_session_id
                ));
            }
        }
    }
    Ok(())
}

/// Resolve the physical location for a NEW worker checkout. The default is
/// the owned EXTERNAL workspace root (`<data_root>/worker-roots`, repaired
/// plan P2 item 3: new workspaces no longer nest checkouts under the app-data
/// metadata store); a validated configured override wins when present.
/// Volume/same-volume preference is honored naturally because the root is
/// the user's choice (spec §14: never force a drive). The choice is resolved
/// ONCE per workspace and recorded in its placement — live workspaces are
/// never relocated.
pub(crate) fn resolve_workspace_location(
    paths: &CodeDwellerPaths,
    run_id: &str,
    project_id: Option<&str>,
    project_root: Option<&str>,
) -> Result<WorkspaceLocation, String> {
    let settings = load_workspace_settings(paths);
    let default_root = paths.data_root.join("worker-roots");
    let root: PathBuf = match settings.worker_workspace_root.as_deref() {
        Some(value) if !value.trim().is_empty() => {
            let root = std::path::PathBuf::from(value.trim());
            validate_workspace_root(&root, project_root, paths)?;
            root
        }
        _ => {
            // The default root is owned by the app and lives outside project
            // trees; validate it the same way a configured root is validated.
            let _ = std::fs::create_dir_all(&default_root);
            validate_workspace_root(&default_root, project_root, paths)?;
            default_root
        }
    };
    let project_dir = match project_id.map(str::trim) {
        Some(id) if !id.is_empty() => project_dir_name(id),
        _ => "default".to_string(),
    };
    let location_root = root.join(project_dir);
    Ok(WorkspaceLocation {
        checkout: location_root.join(run_id).join(CHECKOUT_DIR),
        volume: volume_prefix(&location_root),
        location_root,
    })
}

fn save_meta_at(dir: &std::path::Path, meta: &WorkerWorkspaceMeta) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|error| format!("create workspace meta dir: {error}"))?;
    let path = dir.join(META_FILE);
    let body = serde_json::to_vec_pretty(meta)
        .map_err(|error| format!("serialize worker workspace meta: {error}"))?;
    let tmp = dir.join(format!("{META_FILE}.tmp"));
    fs::write(&tmp, &body).map_err(|error| format!("write worker workspace meta: {error}"))?;
    fs::rename(&tmp, &path).map_err(|error| format!("commit worker workspace meta: {error}"))?;
    Ok(())
}

pub(crate) fn save_meta(paths: &CodeDwellerPaths, meta: &WorkerWorkspaceMeta) -> Result<(), String> {
    let mut meta = meta.clone();
    meta.updated_at = now_stamp();
    save_meta_at(&meta_dir(paths, &meta.run_session_id), &meta)
}

/// Conditional rollback used by the parent-serialized run lifecycle. It only
/// restores the state written by the caller's own failed transition, so a
/// final workspace transaction that already moved elsewhere is never undone.
pub(crate) fn restore_workspace_state_if(
    paths: &CodeDwellerPaths,
    run_id: &str,
    expected: WorkspaceState,
    restore: WorkspaceState,
) -> CommandResult<bool> {
    let Some(mut meta) = load_meta(paths, run_id).map_err(CommandError::SessionFailed)? else {
        return Ok(false);
    };
    if meta.state != expected {
        return Ok(false);
    }
    meta.state = restore;
    save_meta(paths, &meta).map_err(CommandError::SessionFailed)?;
    Ok(true)
}

/// Load one run's workspace metadata. `Ok(None)` = no workspace (legacy
/// shared-root run or non-Git parent).
pub(crate) fn load_meta(
    paths: &CodeDwellerPaths,
    run_id: &str,
) -> Result<Option<WorkerWorkspaceMeta>, String> {
    load_meta_at(&meta_file_path(paths, run_id))
}

fn load_meta_at(path: &std::path::Path) -> Result<Option<WorkerWorkspaceMeta>, String> {
    if !path.is_file() {
        return Ok(None);
    }
    let body = fs::read(path).map_err(|error| format!("read worker workspace meta: {error}"))?;
    let meta: WorkerWorkspaceMeta = serde_json::from_slice(&body).map_err(|error| {
        format!("parse worker workspace meta {}: {error}", path.display())
    })?;
    migrate_meta(meta).map(Some)
}

/// Explicit schema migration (plan P2 item 1). An unknown NEWER schema fails
/// loudly instead of being read with guessed semantics; older schemas migrate
/// forward with every new field left ABSENT — migration never assigns
/// containment capabilities, environment states, or placement facts that the
/// original record did not carry.
fn migrate_meta(mut meta: WorkerWorkspaceMeta) -> Result<WorkerWorkspaceMeta, String> {
    if meta.schema > META_SCHEMA {
        return Err(format!(
            "worker workspace record schema {} is newer than this build supports ({})",
            meta.schema, META_SCHEMA
        ));
    }
    if meta.schema < META_SCHEMA {
        // v1 -> v2: `project_id`/`placement` stay None (unknown), `cleanup`
        // stays None (not requested). Nothing else changes.
        meta.schema = META_SCHEMA;
    }
    Ok(meta)
}

/// Run one git command against `repo` (worktree or repo root) and return its
/// stdout, or a user-facing error carrying git's stderr. Paths handed to git
/// must shed the Windows verbatim prefix — git cannot open `\\?\E:\...`.
fn git(repo: &std::path::Path, args: &[&str]) -> Result<String, String> {
    git_with_env(repo, args, &[])
}

/// Like [`git`], but the command runs with extra environment variables (the
/// temporary-index `GIT_INDEX_FILE`, deterministic author identity).
fn git_with_env(
    repo: &std::path::Path,
    args: &[&str],
    env: &[(&str, std::ffi::OsString)],
) -> Result<String, String> {
    let output = git_raw_with_env(repo, args, env)?;
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    if output.status.success() {
        Ok(stdout)
    } else {
        Err(git_error_text(args, &output))
    }
}

/// git with literal pathspecs: worker-created paths must never be interpreted
/// as glob patterns (`src/*.rs` is a file name, not a wildcard).
fn git_lit(repo: &std::path::Path, args: &[&str]) -> Result<String, String> {
    let mut all: Vec<&str> = vec!["--literal-pathspecs"];
    all.extend_from_slice(args);
    git(repo, &all)
}

/// Raw exit status + output, for plumbing whose exit code carries meaning
/// (`merge-tree` reports conflicts with exit 1).
fn git_raw(repo: &std::path::Path, args: &[&str]) -> Result<std::process::Output, String> {
    git_raw_with_env(repo, args, &[])
}

fn git_raw_with_env(
    repo: &std::path::Path,
    args: &[&str],
    env: &[(&str, std::ffi::OsString)],
) -> Result<std::process::Output, String> {
    let mut command = std::process::Command::new("git");
    command
        .arg("-C")
        .arg(crate::paths::strip_windows_verbatim_prefix(repo.to_path_buf()))
        .args(args);
    for (key, value) in env {
        command.env(key, value);
    }
    // Noninteractive plumbing: never flash a console window (R0).
    crate::windows_spawn::mark_no_window(&mut command);
    command
        .output()
        .map_err(|error| format!("failed to run git: {error}"))
}

fn git_error_text(args: &[&str], output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if stderr.is_empty() {
        format!(
            "git {} failed with exit code {:?}",
            args.first().copied().unwrap_or(""),
            output.status.code()
        )
    } else {
        stderr
    }
}

/// Deterministic author/committer identity for every commit the host creates
/// (baselines, worker-state snapshots, integration commits).
fn author_env() -> Vec<(&'static str, std::ffi::OsString)> {
    [
        ("GIT_AUTHOR_NAME", INTEGRATION_AUTHOR_NAME),
        ("GIT_AUTHOR_EMAIL", INTEGRATION_AUTHOR_EMAIL),
        ("GIT_COMMITTER_NAME", INTEGRATION_AUTHOR_NAME),
        ("GIT_COMMITTER_EMAIL", INTEGRATION_AUTHOR_EMAIL),
    ]
    .into_iter()
    .map(|(key, value)| (key, std::ffi::OsString::from(value)))
    .collect()
}

fn temp_index_env(index_file: &std::path::Path) -> Vec<(&'static str, std::ffi::OsString)> {
    vec![(
        "GIT_INDEX_FILE",
        std::ffi::OsString::from(crate::paths::strip_windows_verbatim_prefix(
            index_file.to_path_buf(),
        )),
    )]
}

/// True when `repo` is a non-bare Git working tree (isolation is possible).
fn is_git_worktree(repo: &std::path::Path) -> bool {
    git(repo, &["rev-parse", "--is-inside-work-tree"])
        .map(|out| out.trim() == "true")
        .unwrap_or(false)
}

/// Canonicalize a workspace root into the string identity used for lineage
/// comparison and metadata storage.
pub(crate) fn canonical_root_str(root: &str) -> Option<String> {
    if root.trim().is_empty() {
        return None;
    }
    let path = PathBuf::from(root.trim());
    let canonical = path.canonicalize().unwrap_or(path);
    Some(
        crate::paths::strip_windows_verbatim_prefix(canonical)
            .to_string_lossy()
            .to_string(),
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OuterOwnedEntry {
    mode: String,
    oid: String,
    path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct NestedRepoBoundary {
    path: String,
    real_gitlink: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum WorktreeEntryIdentity {
    Absent,
    Regular(String),
    Symlink(String),
    Gitlink(String),
    Directory,
    Other,
}

fn parse_index_entry(record: &str) -> Option<(String, String, String, String)> {
    let (meta, path) = record.split_once('\t')?;
    let mut parts = meta.split_whitespace();
    let mode = parts.next()?.to_string();
    let oid = parts.next()?.to_string();
    let stage = parts.next()?.to_string();
    Some((mode, oid, stage, path.to_string()))
}

fn parse_tree_entry(record: &str) -> Option<OuterOwnedEntry> {
    let (meta, path) = record.split_once('\t')?;
    let mut parts = meta.split_whitespace();
    let mode = parts.next()?.to_string();
    let _kind = parts.next()?;
    let oid = parts.next()?.to_string();
    Some(OuterOwnedEntry {
        mode,
        oid,
        path: path.to_string(),
    })
}

/// The outer repository's ownership set. HEAD contributes paths staged for
/// deletion but still visible on disk; stage-0 index entries override those
/// with the user's current staged mode/OID. Visible bytes are measured later.
fn outer_owned_entries(root: &std::path::Path) -> Result<Vec<OuterOwnedEntry>, String> {
    let mut owned = std::collections::BTreeMap::<String, OuterOwnedEntry>::new();
    if let Ok(head) = git(root, &["rev-parse", "--verify", "--quiet", "HEAD^{tree}"]) {
        let head = head.trim();
        if !head.is_empty() {
            let listed = git(root, &["ls-tree", "-r", "-z", head])?;
            for record in listed.split('\0').filter(|record| !record.is_empty()) {
                if let Some(entry) = parse_tree_entry(record) {
                    owned.insert(entry.path.clone(), entry);
                }
            }
        }
    }
    let listed = git(root, &["ls-files", "-s", "-z"])?;
    for record in listed.split('\0').filter(|record| !record.is_empty()) {
        let Some((mode, oid, stage, path)) = parse_index_entry(record) else {
            continue;
        };
        if stage == "0" {
            owned.insert(
                path.clone(),
                OuterOwnedEntry {
                    mode,
                    oid,
                    path,
                },
            );
        }
    }
    Ok(owned.into_values().collect())
}

fn path_at_or_below(path: &str, root: &str) -> bool {
    path == root
        || path
            .strip_prefix(root)
            .is_some_and(|tail| tail.starts_with('/'))
}

fn repo_relative(root: &std::path::Path, path: &std::path::Path) -> Option<String> {
    path.strip_prefix(root).ok().map(|relative| {
        relative
            .to_string_lossy()
            .replace('\\', "/")
            .trim_matches('/')
            .to_string()
    })
}

fn is_valid_nested_repository_boundary(
    root: &std::path::Path,
    candidate: &std::path::Path,
) -> bool {
    if candidate == root {
        return false;
    }
    if fs::symlink_metadata(candidate.join(".git")).is_ok() {
        let Ok(top) = git(candidate, &["rev-parse", "--show-toplevel"]) else {
            return false;
        };
        let Some(expected) = canonical_root_str(candidate.to_string_lossy().as_ref()) else {
            return false;
        };
        return canonical_root_str(top.trim()).as_deref() == Some(expected.as_str());
    }
    git(candidate, &["rev-parse", "--is-bare-repository"])
        .map(|value| value.trim() == "true")
        .unwrap_or(false)
}

/// Find nested repository boundaries from paths Git already exposes as outer
/// ownership or non-ignored visible content. A real outer mode-160000 entry is
/// retained as a Gitlink even when its nested checkout is uninitialized.
fn nested_repo_boundaries(
    root: &std::path::Path,
    owned: &[OuterOwnedEntry],
) -> Result<Vec<NestedRepoBoundary>, String> {
    let mut roots = std::collections::BTreeMap::<String, bool>::new();
    for entry in owned.iter().filter(|entry| entry.mode == "160000") {
        roots.insert(entry.path.clone(), true);
    }

    let visible = git(
        root,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    )?;
    let mut candidates: Vec<String> = visible
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(|path| path.trim_end_matches('/').to_string())
        .collect();
    candidates.extend(owned.iter().map(|entry| entry.path.clone()));

    for candidate in candidates {
        let full = root.join(candidate.replace('/', std::path::MAIN_SEPARATOR_STR));
        let start = if full.is_dir() {
            full.as_path()
        } else {
            full.parent().unwrap_or(root)
        };
        let mut cursor = Some(start);
        while let Some(dir) = cursor {
            if dir == root {
                break;
            }
            if is_valid_nested_repository_boundary(root, dir) {
                if let Some(relative) = repo_relative(root, dir) {
                    let real_gitlink = owned
                        .iter()
                        .any(|entry| entry.path == relative && entry.mode == "160000");
                    roots
                        .entry(relative)
                        .and_modify(|value| *value |= real_gitlink)
                        .or_insert(real_gitlink);
                }
                break;
            }
            cursor = dir.parent();
        }
    }

    Ok(roots
        .into_iter()
        .map(|(path, real_gitlink)| NestedRepoBoundary { path, real_gitlink })
        .collect())
}

fn hash_blob_bytes(
    repo: &std::path::Path,
    bytes: &[u8],
    write: bool,
) -> Result<String, String> {
    let mut command = std::process::Command::new("git");
    command
        .arg("-C")
        .arg(crate::paths::strip_windows_verbatim_prefix(repo.to_path_buf()))
        .arg("hash-object");
    if write {
        command.arg("-w");
    }
    command.arg("--stdin");
    command.stdin(std::process::Stdio::piped());
    command.stdout(std::process::Stdio::piped());
    command.stderr(std::process::Stdio::piped());
    crate::windows_spawn::mark_no_window(&mut command);
    let mut child = command
        .spawn()
        .map_err(|error| format!("failed to run git hash-object: {error}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write as _;
        stdin
            .write_all(bytes)
            .map_err(|error| format!("write git hash-object stdin: {error}"))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|error| format!("wait for git hash-object: {error}"))?;
    if !output.status.success() {
        return Err(git_error_text(&["hash-object"], &output));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn hash_regular_path(
    repo: &std::path::Path,
    path: &std::path::Path,
    write: bool,
) -> Result<String, String> {
    let path = crate::paths::strip_windows_verbatim_prefix(path.to_path_buf())
        .to_string_lossy()
        .to_string();
    let mut args = vec!["hash-object"];
    if write {
        args.push("-w");
    }
    args.extend(["--", path.as_str()]);
    let output = git_raw(repo, &args)?;
    if !output.status.success() {
        return Err(git_error_text(&args, &output));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn directory_is_empty(path: &std::path::Path) -> Result<bool, String> {
    let mut entries = fs::read_dir(path)
        .map_err(|error| format!("read directory {}: {error}", path.display()))?;
    Ok(entries.next().is_none())
}

fn symlink_target_bytes(path: &std::path::Path) -> Result<Vec<u8>, String> {
    let target = fs::read_link(path)
        .map_err(|error| format!("read symlink target {}: {error}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        return Ok(target.as_os_str().as_bytes().to_vec());
    }
    #[cfg(not(unix))]
    {
        Ok(target.to_string_lossy().as_bytes().to_vec())
    }
}

fn nested_git_head_oid(path: &std::path::Path) -> Result<Option<String>, String> {
    if fs::symlink_metadata(path.join(".git")).is_err() {
        return Ok(None);
    }
    let Ok(top) = git(path, &["rev-parse", "--show-toplevel"]) else {
        return Ok(None);
    };
    let Some(expected) = canonical_root_str(path.to_string_lossy().as_ref()) else {
        return Ok(None);
    };
    if canonical_root_str(top.trim()).as_deref() != Some(expected.as_str()) {
        return Ok(None);
    }
    let oid = git(path, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])?;
    let oid = oid.trim();
    if oid.is_empty() {
        Ok(None)
    } else {
        Ok(Some(oid.to_string()))
    }
}

fn visible_owned_entry(
    root: &std::path::Path,
    entry: &OuterOwnedEntry,
) -> Result<Option<(String, String)>, String> {
    let full = root.join(entry.path.replace('/', std::path::MAIN_SEPARATOR_STR));
    let metadata = match fs::symlink_metadata(&full) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!(
                "inspect outer-owned path {}: {error}",
                entry.path
            ))
        }
    };

    if entry.mode == "160000" {
        if !metadata.is_dir() {
            return Err(format!(
                "tracked Gitlink {} is no longer a directory-backed Gitlink; baseline is incomplete",
                entry.path
            ));
        }
        if let Some(oid) = nested_git_head_oid(&full)? {
            return Ok(Some(("160000".to_string(), oid)));
        }
        if directory_is_empty(&full)? {
            return Ok(Some(("160000".to_string(), entry.oid.clone())));
        }
        return Err(format!(
            "tracked Gitlink {} is neither an initialized nested repository nor an empty uninitialized checkout; baseline is incomplete",
            entry.path
        ));
    }
    if metadata.file_type().is_symlink() {
        let oid = hash_blob_bytes(root, &symlink_target_bytes(&full)?, true)?;
        return Ok(Some(("120000".to_string(), oid)));
    }
    if metadata.is_file() {
        let oid = hash_regular_path(root, &full, true)?;
        let mode = if entry.mode == "100755" {
            "100755"
        } else {
            "100644"
        };
        return Ok(Some((mode.to_string(), oid)));
    }
    if metadata.is_dir() {
        return Ok(None);
    }
    Err(format!(
        "outer-owned path {} has an unsupported filesystem entry kind",
        entry.path
    ))
}

fn update_temp_index_entry(
    root: &std::path::Path,
    index_file: &std::path::Path,
    mode: &str,
    oid: &str,
    path: &str,
) -> Result<(), String> {
    git_with_env(
        root,
        &["update-index", "--add", "--cacheinfo", mode, oid, path],
        &temp_index_env(index_file),
    )
    .map(|_| ())
}

/// Snapshot the outer repository's visible state without recursively absorbing
/// nested repositories. Ordinary non-ignored untracked files are still added.
fn write_tree_from_worktree(
    root: &std::path::Path,
    index_file: &std::path::Path,
) -> Result<String, String> {
    let owned = outer_owned_entries(root)?;
    let boundaries = nested_repo_boundaries(root, &owned)?;
    let _ = fs::remove_file(index_file);

    let mut add_args = vec![
        "add".to_string(),
        "-A".to_string(),
        "--".to_string(),
        ".".to_string(),
    ];
    add_args.extend(
        boundaries
            .iter()
            .map(|boundary| format!(":(exclude,literal){}", boundary.path)),
    );
    let add_refs: Vec<&str> = add_args.iter().map(String::as_str).collect();
    git_with_env(root, &add_refs, &temp_index_env(index_file))?;

    for boundary in &boundaries {
        for entry in owned
            .iter()
            .filter(|entry| path_at_or_below(&entry.path, &boundary.path))
        {
            if let Some((mode, oid)) = visible_owned_entry(root, entry)? {
                update_temp_index_entry(root, index_file, &mode, &oid, &entry.path)?;
            }
        }
        if boundary.real_gitlink
            && !owned
                .iter()
                .any(|entry| entry.path == boundary.path && entry.mode == "160000")
        {
            return Err(format!(
                "tracked Gitlink {} lost its outer-repository ownership record",
                boundary.path
            ));
        }
    }

    re_add_tracked_but_ignored(root, index_file, &owned, &boundaries)?;
    let tree = git_with_env(root, &["write-tree"], &temp_index_env(index_file))?;
    Ok(tree.trim().to_string())
}

fn re_add_tracked_but_ignored(
    root: &std::path::Path,
    index_file: &std::path::Path,
    owned: &[OuterOwnedEntry],
    boundaries: &[NestedRepoBoundary],
) -> Result<(), String> {
    let listed = git(
        root,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--ignored",
            "--exclude-standard",
        ],
    )?;
    for path in listed.split('\0').filter(|path| !path.is_empty()) {
        if boundaries
            .iter()
            .any(|boundary| path_at_or_below(path, &boundary.path))
        {
            continue;
        }
        let Some(entry) = owned.iter().find(|entry| entry.path == path) else {
            continue;
        };
        if let Some((mode, oid)) = visible_owned_entry(root, entry)? {
            update_temp_index_entry(root, index_file, &mode, &oid, path)?;
        }
    }
    Ok(())
}

/// Parse `git diff --name-status --no-renames -z` output into (change, path).
fn parse_name_status_z(out: &str) -> Vec<(String, String)> {
    let mut records = out.split('\0').filter(|record| !record.is_empty());
    let mut result = Vec::new();
    while let Some(status) = records.next() {
        let Some(path) = records.next() else {
            break;
        };
        // --no-renames makes R/C impossible, but stay defensive about the
        // two-path record shape so a future flag change cannot silently
        // desynchronize the parse.
        let two_paths = status.starts_with('R') || status.starts_with('C');
        result.push((
            status.chars().next().unwrap_or('?').to_string(),
            path.to_string(),
        ));
        if two_paths {
            records.next();
        }
    }
    result
}

/// Parse `git diff --name-status --no-renames -z` output into (change, path).
fn diff_name_status(
    repo: &std::path::Path,
    old: &str,
    new: &str,
) -> Result<Vec<(String, String)>, String> {
    let out = git_lit(
        repo,
        &["diff", "--name-status", "--no-renames", "-z", old, new],
    )?;
    Ok(parse_name_status_z(&out))
}

/// The parent's Git state at delegation. All three fields are durable in the
/// workspace metadata so integration can re-verify the lineage later.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ParentLineage {
    /// HEAD commit at delegation; `None` only when the repo has no commits.
    head: Option<String>,
    /// Symbolic branch at delegation; `None` = detached HEAD.
    branch: Option<String>,
}

/// Read the parent lineage. A detached HEAD yields `branch: None`; an unborn
/// repository (no commits) yields `head: None`. Both shapes are recorded
/// explicitly — integration refuses to guess which lineage was meant.
fn read_parent_lineage(repo: &std::path::Path) -> Result<ParentLineage, String> {
    let branch = git(repo, &["symbolic-ref", "--short", "--quiet", "HEAD"])
        .ok()
        .map(|out| out.trim().to_string())
        .filter(|out| !out.is_empty());
    let head = git(repo, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])
        .ok()
        .map(|out| out.trim().to_string())
        .filter(|out| !out.is_empty());
    Ok(ParentLineage { head, branch })
}

/// Create the baseline snapshot commit: `tree` (already written from a
/// temporary index) pinned as a commit whose parent is the parent's real HEAD
/// when one exists, parentless for an unborn repository. The commit object is
/// durable in the parent's object database from this moment.
fn commit_baseline_snapshot(
    repo: &std::path::Path,
    tree: &str,
    run_id: &str,
) -> Result<String, String> {
    let message = format!("code-dweller baseline snapshot {run_id}");
    let mut args: Vec<&str> = vec!["commit-tree", tree, "-m", &message];
    let head = read_parent_lineage(repo)?.head;
    if head.is_some() {
        args.push("-p");
        args.push(head.as_deref().unwrap());
    }
    let commit = git_with_env(repo, &args, &author_env())?;
    Ok(commit.trim().to_string())
}

/// Create the run's isolated checkout: a detached worktree pinned to the
/// baseline commit. No branch is ever created — `git branch` stays clean.
fn create_worker_checkout(
    repo: &std::path::Path,
    checkout: &std::path::Path,
    baseline_commit: &str,
) -> Result<(), String> {
    if let Some(parent) = checkout.parent() {
        fs::create_dir_all(parent).map_err(|error| format!("create checkout parent dir: {error}"))?;
    }
    let checkout_str = crate::paths::strip_windows_verbatim_prefix(checkout.to_path_buf())
        .to_string_lossy()
        .to_string();
    git(
        repo,
        &["worktree", "add", "--detach", &checkout_str, baseline_commit],
    )
    .map(|_| ())
}

/// Create a worker checkout and durably bind its Git worktree administration
/// entry to this exact run before any workspace metadata may claim the
/// checkout. Path/repository identity alone is insufficient because another
/// same-repository worktree can later be recreated at the identical path.
fn create_owned_worker_checkout(
    repo: &std::path::Path,
    checkout: &std::path::Path,
    baseline_commit: &str,
    run_session_id: &str,
) -> Result<(), String> {
    create_worker_checkout(repo, checkout, baseline_commit)?;
    crate::worker_filesystem::bind_worktree_owner(repo, checkout, run_session_id)
        .map_err(|failure| failure.detail())
}

/// Resolve the commit a run's internal head ref currently points at.
pub(crate) fn resolve_ref(repo: &std::path::Path, ref_name: &str) -> Option<String> {
    git(repo, &["rev-parse", "--verify", "--quiet", ref_name])
        .ok()
        .map(|out| out.trim().to_string())
        .filter(|out| !out.is_empty())
}

/// The tree of a commit (or the id itself when it is already a tree).
fn commit_tree(repo: &std::path::Path, commit: &str) -> Result<String, String> {
    let spec = format!("{commit}^{{tree}}");
    let tree = git(repo, &["rev-parse", &spec])?;
    Ok(tree.trim().to_string())
}

/// Snapshot the worker checkout's full state (committed + staged + unstaged +
/// untracked, same temp-index technique as the baseline) into a commit chained
/// onto the previous snapshot (or the baseline), and move the run's internal
/// `head` ref there. Uncommitted worker work becomes durable and attributable
/// without depending on the model committing anything.
fn commit_worker_state(
    paths: &CodeDwellerPaths,
    meta: &WorkerWorkspaceMeta,
) -> Result<String, String> {
    let run_id = &meta.run_session_id;
    // F2: keyed by the checkout's mutation domain so a run-private checkout
    // and any other owner of the same physical tree contend on one key.
    let _mutation_lease = acquire_workspace_mutation_lease_for_checkout(&meta.worktree_path);
    let checkout = std::path::PathBuf::from(&meta.worktree_path);
    let repo = std::path::PathBuf::from(&meta.repo_root);
    crate::worker_filesystem::verify_worktree_owner(&repo, &checkout, run_id).map_err(
        |failure| {
            format!(
                "worker checkout ownership could not be proven before snapshot: {}",
                failure.detail()
            )
        },
    )?;
    let index_file = meta_dir(paths, run_id).join("worker.index");
    let tree = write_tree_from_worktree(&checkout, &index_file)?;
    let message = format!("code-dweller worker state {run_id}");
    let previous = resolve_ref(&repo, &head_ref(run_id));
    let parent = previous.unwrap_or_else(|| meta.baseline_commit.clone());
    let commit = git_with_env(
        &checkout,
        &["commit-tree", &tree, "-p", &parent, "-m", &message],
        &author_env(),
    )?;
    let commit = commit.trim().to_string();
    git(&repo, &["update-ref", &head_ref(run_id), &commit])?;
    Ok(commit)
}

/// Durable worker-state snapshot for a run that owns a workspace. Errors are
/// returned (callers at accept/takeover boundaries surface them); per-turn
/// callers may choose best-effort.
pub(crate) fn snapshot_worker_state(
    paths: &CodeDwellerPaths,
    run_id: &str,
) -> Result<String, String> {
    let Some(meta) = load_meta(paths, run_id)? else {
        return Err(format!("run {run_id} has no isolated workspace"));
    };
    if meta.state == WorkspaceState::Released {
        return Err(format!("run {run_id} workspace is released"));
    }
    commit_worker_state(paths, &meta)
}

/// Freeze the exact Git candidate that will belong to a published Worker
/// Result. `Ok(None)` means the run is intentionally shared/read-only and has
/// no private source checkout, so its result may still consist solely of
/// retained artifacts.
pub(crate) fn freeze_worker_git_source(
    paths: &CodeDwellerPaths,
    run_id: &str,
) -> Result<Option<FrozenWorkerGitSource>, String> {
    let Some(meta) = load_meta(paths, run_id)? else {
        return Ok(None);
    };
    if matches!(meta.state, WorkspaceState::Released | WorkspaceState::Integrating) {
        return Err(format!(
            "run {run_id} workspace is {:?}; cannot freeze a review candidate",
            meta.state
        ));
    }
    let candidate_commit_oid = commit_worker_state(paths, &meta)?;
    let repo = std::path::PathBuf::from(&meta.repo_root);
    let baseline_tree_oid = commit_tree(&repo, &meta.baseline_commit)?;
    let candidate_tree_oid = commit_tree(&repo, &candidate_commit_oid)?;
    Ok(Some(FrozenWorkerGitSource {
        baseline_commit_oid: meta.baseline_commit,
        baseline_tree_oid,
        candidate_commit_oid,
        candidate_tree_oid,
        candidate_ref: meta.worker_ref,
    }))
}

/// Return the private checkout folder the delegated run is actually routed to.
/// Shared read-only runs intentionally have no private worker workspace.
pub(crate) fn worker_routed_root_for_run(
    paths: &CodeDwellerPaths,
    run_id: &str,
) -> Result<Option<PathBuf>, String> {
    let Some(meta) = load_meta(paths, run_id)? else {
        return Ok(None);
    };
    Ok(Some(PathBuf::from(worker_routed_root(&meta))))
}

/// Post-turn bookkeeping for an isolated run: snapshot the checkout into the
/// internal head ref and mirror the run's lifecycle into the workspace state.
/// Best-effort by design — the next turn, accept, or takeover re-snapshots.
pub(crate) fn on_run_turn_committed(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
    status: crate::sessions::RunStatus,
) {
    let Ok(Some(mut meta)) = load_meta(paths, run_session_id) else {
        return; // legacy shared-root run: nothing to snapshot
    };
    if matches!(
        meta.state,
        WorkspaceState::TakenOver | WorkspaceState::Integrated | WorkspaceState::Released
    ) {
        return;
    }
    let frozen_review_result = status == crate::sessions::RunStatus::ReadyForReview
        && crate::sessions::read_agent_run(paths, run_session_id)
            .ok()
            .flatten()
            .and_then(|run| run.review_result_revision)
            .is_some();
    if !frozen_review_result {
        // Legacy/pre-P6.6 runs still need the historical turn snapshot. New
        // reviewable runs were already frozen before ReadyForReview became
        // durable, so advancing the mutable head ref here would create an
        // unreviewed successor candidate after publication.
        let _ = snapshot_worker_state(paths, run_session_id);
    }
    meta.state = match status {
        crate::sessions::RunStatus::ReadyForReview => WorkspaceState::ReadyForReview,
        crate::sessions::RunStatus::Correcting => WorkspaceState::Correcting,
        crate::sessions::RunStatus::Working | crate::sessions::RunStatus::WaitingForParent => {
            WorkspaceState::Active
        }
        crate::sessions::RunStatus::Stopped => WorkspaceState::Stopped,
        crate::sessions::RunStatus::TakenOver => WorkspaceState::TakenOver,
        // Terminal-through-integration states are owned by the integration
        // path; never regress them from a turn hook.
        _ => return,
    };
    let _ = save_meta(paths, &meta);
}

/// The authoritative worker delta, file by file: diff(baseline, head). Every
/// consumer — review, evidence, acceptance — reads this same definition.
/// `None` when the run has no isolated workspace (legacy shared-root run).
#[allow(dead_code)] // authoritative review/evidence API surface (tested)
pub(crate) fn worker_delta_files(
    paths: &CodeDwellerPaths,
    run_id: &str,
) -> Option<Vec<DeltaFile>> {
    let meta = load_meta(paths, run_id).ok()??;
    let repo = std::path::PathBuf::from(&meta.repo_root);
    let head = resolve_ref(&repo, &head_ref(run_id))?;
    let changes = diff_name_status(&repo, &meta.baseline_commit, &head).ok()?;
    Some(
        changes
            .into_iter()
            .map(|(change, path)| DeltaFile { path, change })
            .collect(),
    )
}

/// Bounded `--stat` summary of the worker delta for report texts.
pub(crate) fn worker_delta_stat(paths: &CodeDwellerPaths, run_id: &str) -> Option<String> {
    let meta = load_meta(paths, run_id).ok()??;
    let repo = std::path::PathBuf::from(&meta.repo_root);
    let head = resolve_ref(&repo, &head_ref(run_id))?;
    let out = git(
        &repo,
        &[
            "--literal-pathspecs",
            "diff",
            "--stat",
            &meta.baseline_commit,
            &head,
        ],
    )
    .ok()?;
    Some(out.trim().to_string())
}

/// Bounded exact patch of the worker delta. Deterministic truncation: the
/// patch is either whole or cut at a hard character ceiling with a marker.
/// Wired to the `read_agent` review surface so the parent can see hunks
/// before accepting.
pub(crate) fn worker_delta_patch(
    paths: &CodeDwellerPaths,
    run_id: &str,
    max_chars: usize,
) -> Option<String> {
    let meta = load_meta(paths, run_id).ok()??;
    let repo = std::path::PathBuf::from(&meta.repo_root);
    let head = resolve_ref(&repo, &head_ref(run_id))?;
    let patch = git(
        &repo,
        &[
            "--literal-pathspecs",
            "diff",
            &meta.baseline_commit,
            &head,
        ],
    )
    .ok()?;
    let trimmed = patch.trim_end().to_string();
    if trimmed.chars().count() <= max_chars {
        Some(trimmed)
    } else {
        Some(format!(
            "{}\n… [delta patch truncated at {max_chars} characters — full diff available from the workspace refs]",
            trimmed.chars().take(max_chars).collect::<String>()
        ))
    }
}

/// Which parent-session roots are acceptable for integration of a workspace
/// in `state`: the exact delegated workspace scope (never the broader
/// repository top-level unless that was the selected scope). While custody is
/// transferred (takeover) the parent session legitimately routes into the
/// worker checkout.
fn acceptable_parent_roots(meta: &WorkerWorkspaceMeta) -> Vec<String> {
    let mut roots = vec![if meta.workspace_root.is_empty() {
        meta.repo_root.clone()
    } else {
        meta.workspace_root.clone()
    }];
    if meta.state == WorkspaceState::TakenOver {
        roots.push(meta.worktree_path.clone());
        // The worker routes into the scoped folder inside its checkout.
        roots.push(worker_routed_root(meta));
    }
    // Canonicalize so stored roots with differing separators compare equal.
    roots
        .iter()
        .filter_map(|root| canonical_root_str(root))
        .collect()
}

/// The worker checkout's delegated-scope folder (what the run session is
/// routed to). Falls back to the bare checkout for legacy records.
fn worker_routed_root(meta: &WorkerWorkspaceMeta) -> String {
    let scope = meta.scope();
    if scope.is_empty() {
        meta.worktree_path.clone()
    } else {
        std::path::Path::new(&meta.worktree_path)
            .join(&scope)
            .to_string_lossy()
            .replace('\\', "/")
    }
}

/// Re-validate the delegated lineage against the parent's CURRENT state and
/// return the integration target (current parent HEAD).
fn check_lineage(
    repo: &std::path::Path,
    meta: &WorkerWorkspaceMeta,
    parent_root_now: Option<&str>,
) -> Result<String, IntegrationFailure> {
    // Repository identity: the delegating session must still work in the
    // delegated repository (or, mid-takeover, in the transferred checkout).
    let acceptable = acceptable_parent_roots(meta);
    let canonical_now = parent_root_now.and_then(canonical_root_str);
    let root_ok = canonical_now
        .as_deref()
        .map(|now| acceptable.iter().any(|root| root == now))
        .unwrap_or(false);
    if !root_ok {
        return Err(IntegrationFailure::LineageMismatch(format!(
            "the delegating session now works in {}, but this run belongs to {}",
            canonical_now.as_deref().unwrap_or("no workspace"),
            meta.repo_root
        )));
    }

    // An unborn parent has no lineage to integrate into — ever.
    if meta.parent_unborn || meta.parent_head_sha.is_none() {
        return Err(IntegrationFailure::LineageMismatch(
            "the parent repository had no commits when this run was delegated; there is no lineage to integrate into".to_string(),
        ));
    }

    // Branch identity: delegated branch must still be the checked-out one.
    let current_branch = git(repo, &["symbolic-ref", "--short", "--quiet", "HEAD"])
        .ok()
        .map(|out| out.trim().to_string())
        .filter(|out| !out.is_empty());
    let delegated_branch = meta.parent_branch.as_deref().ok_or_else(|| {
        IntegrationFailure::LineageMismatch(
            "this run was delegated from a detached HEAD; automatic integration is disabled for detached lineage".to_string(),
        )
    })?;
    match current_branch.as_deref() {
        Some(now) if now == delegated_branch => {}
        Some(now) => {
            return Err(IntegrationFailure::LineageMismatch(format!(
                "this run was delegated from branch '{delegated_branch}', but the parent checkout is now on '{now}'; return to '{delegated_branch}' and accept again — the run was NOT integrated into '{now}'"
            )));
        }
        None => {
            return Err(IntegrationFailure::LineageMismatch(format!(
                "this run was delegated from branch '{delegated_branch}', but the parent checkout is now detached; the run was NOT integrated"
            )));
        }
    }

    // Head sanity: current HEAD must be the delegation HEAD or a descendant
    // (parent may have kept working — that is the supported case). A rewound
    // or rewritten branch is a different lineage, never a silent target.
    let current_head = git(repo, &["rev-parse", "--verify", "HEAD^{commit}"])
        .map_err(IntegrationFailure::Git)?
        .trim()
        .to_string();
    let delegated_head = meta.parent_head_sha.as_deref().unwrap_or_default();
    if current_head != delegated_head {
        let descendant = git(
            repo,
            &["merge-base", "--is-ancestor", delegated_head, &current_head],
        )
        .is_ok();
        if !descendant {
            return Err(IntegrationFailure::LineageMismatch(
                "the parent branch moved off the delegated lineage (rewound or rewritten); integration stopped".to_string(),
            ));
        }
    }
    Ok(current_head)
}

/// Parse `git merge-tree --write-tree` output: line 1 is the (possibly
/// conflicted) tree, following lines are `<mode> <oid> <stage>\t<path>` stage
/// entries. Returns (tree, conflicted paths).
fn parse_merge_tree_output(out: &str) -> (Option<String>, Vec<String>) {
    let mut lines = out.lines();
    let tree = lines.next().map(str::trim).filter(|t| !t.is_empty());
    let mut conflicts = std::collections::BTreeSet::new();
    for line in lines {
        let Some((meta_part, path)) = line.split_once('\t') else {
            continue;
        };
        let parts: Vec<&str> = meta_part.split_whitespace().collect();
        if parts.len() == 3 {
            conflicts.insert(path.to_string());
        }
    }
    (tree.map(str::to_string), conflicts.into_iter().collect())
}

// ---- Integration transaction primitives ----

/// Per-repository integration locks, keyed by canonical repo root.
///
/// Everything from lock acquisition to finalization runs under the lock, so
/// two accepts into the same repository cannot interleave their snapshot,
/// merge, or materialization steps. Sequential acceptance of parallel workers
/// is the point: worker B's merge must see worker A's already-materialized
/// (still-uncommitted) files in the parent working tree.
fn integration_locks(
) -> &'static std::sync::Mutex<std::collections::HashMap<String, &'static std::sync::Mutex<()>>> {
    static LOCKS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, &'static std::sync::Mutex<()>>>,
    > = std::sync::OnceLock::new();
    LOCKS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Held for the whole of one repository's integration transaction.
struct RepoIntegrationGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
}

fn acquire_integration_lock(repo_root: &str) -> Result<RepoIntegrationGuard, IntegrationFailure> {
    let Some(key) = canonical_root_str(repo_root) else {
        return Err(IntegrationFailure::Git(format!(
            "integration target {repo_root} has no canonical root"
        )));
    };
    // Take (and leak-once) the per-repo mutex, then DROP the registry lock
    // before acquiring the per-repo lock, so a thread holding a repo lock can
    // never block another thread's registry lookup.
    let per_repo: &'static std::sync::Mutex<()> = {
        let mut map = integration_locks()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *map.entry(key).or_insert_with(|| {
            Box::leak(Box::new(std::sync::Mutex::new(())))
        })
    };
    // Serialize rather than busy-fail: a second accept into the same repo
    // waits for the first to converge instead of interleaving.
    let guard = per_repo
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    Ok(RepoIntegrationGuard { _lock: guard })
}

/// The (mode, oid) of `path` inside `tree`; `None` when the tree has no entry.
fn tree_entry_at(
    repo: &std::path::Path,
    tree: &str,
    path: &str,
) -> Result<Option<(String, String)>, String> {
    let out = git_raw(repo, &["ls-tree", tree, "--", path])?;
    if !out.status.success() {
        return Err(git_error_text(&["ls-tree"], &out));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let Some(line) = stdout.lines().next() else {
        return Ok(None);
    };
    let Some((meta, _)) = line.split_once('\t') else {
        return Ok(None);
    };
    // "<mode> <type> <oid>\t<path>"
    let mut parts = meta.split_whitespace();
    let mode = parts.next().unwrap_or_default();
    let oid = parts.nth(1).unwrap_or_default();
    if mode.is_empty() || oid.is_empty() {
        return Ok(None);
    }
    Ok(Some((mode.to_string(), oid.to_string())))
}

fn indexed_gitlink_oid(repo: &std::path::Path, path: &str) -> Result<Option<String>, String> {
    let listed = git(repo, &["ls-files", "-s", "-z", "--", path])?;
    for record in listed.split('\0').filter(|record| !record.is_empty()) {
        let Some((mode, oid, stage, listed_path)) = parse_index_entry(record) else {
            continue;
        };
        if stage == "0" && mode == "160000" && listed_path == path {
            return Ok(Some(oid));
        }
    }
    Ok(None)
}

/// Measure the current on-disk identity without collapsing directories,
/// symlinks, or real Gitlinks into the ordinary-file/absent cases. For an
/// uninitialized tracked Gitlink, the outer index (or the already-snapshotted
/// expected OID) is its effective identity; no nested content is traversed.
fn hash_worktree_file(
    repo: &std::path::Path,
    path: &str,
    expected_mode: Option<&str>,
    expected_oid: Option<&str>,
) -> Result<WorktreeEntryIdentity, String> {
    let full = repo.join(path.replace('/', std::path::MAIN_SEPARATOR_STR));
    let metadata = match fs::symlink_metadata(&full) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(WorktreeEntryIdentity::Absent)
        }
        Err(error) => return Err(format!("inspect worktree path {path}: {error}")),
    };

    if expected_mode == Some("160000") {
        if !metadata.is_dir() {
            return Ok(WorktreeEntryIdentity::Other);
        }
        if let Some(oid) = nested_git_head_oid(&full)? {
            return Ok(WorktreeEntryIdentity::Gitlink(oid));
        }
        if directory_is_empty(&full)? {
            if let Some(oid) = indexed_gitlink_oid(repo, path)? {
                return Ok(WorktreeEntryIdentity::Gitlink(oid));
            }
            if let Some(oid) = expected_oid {
                return Ok(WorktreeEntryIdentity::Gitlink(oid.to_string()));
            }
        }
        return Ok(WorktreeEntryIdentity::Directory);
    }
    if metadata.file_type().is_symlink() {
        let oid = hash_blob_bytes(repo, &symlink_target_bytes(&full)?, false)?;
        return Ok(WorktreeEntryIdentity::Symlink(oid));
    }
    if metadata.is_file() {
        let oid = hash_regular_path(repo, &full, false)?;
        return Ok(WorktreeEntryIdentity::Regular(oid));
    }
    if metadata.is_dir() {
        return Ok(WorktreeEntryIdentity::Directory);
    }
    Ok(WorktreeEntryIdentity::Other)
}

fn worktree_identity_matches(
    disk: &WorktreeEntryIdentity,
    mode: Option<&str>,
    oid: Option<&str>,
) -> bool {
    match (mode, oid, disk) {
        (None, None, WorktreeEntryIdentity::Absent) => true,
        (Some("160000"), Some(expected), WorktreeEntryIdentity::Gitlink(actual)) => {
            actual == expected
        }
        (Some("120000"), Some(expected), WorktreeEntryIdentity::Symlink(actual)) => {
            actual == expected
        }
        (Some("100644" | "100755"), Some(expected), WorktreeEntryIdentity::Regular(actual)) => {
            actual == expected
        }
        _ => false,
    }
}

/// Write blob bytes into the working tree through a temp file + rename, so an
/// interrupted write can never leave a half-file where user data lives.
fn write_blob_to_worktree(
    repo: &std::path::Path,
    path: &str,
    bytes: &[u8],
) -> Result<(), String> {
    let target = repo.join(path);
    let parent = target
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| repo.to_path_buf());
    fs::create_dir_all(&parent).map_err(|error| format!("create parent dir for {path}: {error}"))?;
    static TEMP_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let temp = parent.join(format!(
        ".cd-materialize-{}-{}",
        std::process::id(),
        TEMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    ));
    fs::write(&temp, bytes).map_err(|error| format!("write temp blob for {path}: {error}"))?;
    // std::fs::rename replaces an existing destination on both Unix and
    // Windows (MoveFileEx with MOVEFILE_REPLACE_EXISTING).
    fs::rename(&temp, &target).map_err(|error| {
        let _ = fs::remove_file(&temp);
        format!("materialize {path}: {error}")
    })
}

fn write_symlink_to_worktree(
    repo: &std::path::Path,
    path: &str,
    target_bytes: &[u8],
) -> Result<(), String> {
    let target = repo.join(path.replace('/', std::path::MAIN_SEPARATOR_STR));
    let parent = target
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| repo.to_path_buf());
    fs::create_dir_all(&parent).map_err(|error| format!("create parent dir for {path}: {error}"))?;
    match fs::symlink_metadata(&target) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {
            return Err(format!(
                "cannot materialize symlink {path}: an ordinary directory already exists there"
            ))
        }
        Ok(_) => fs::remove_file(&target)
            .map_err(|error| format!("remove previous entry for symlink {path}: {error}"))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("inspect symlink destination {path}: {error}")),
    }

    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt as _;
        let link_target = std::ffi::OsString::from_vec(target_bytes.to_vec());
        std::os::unix::fs::symlink(link_target, &target)
            .map_err(|error| format!("materialize symlink {path}: {error}"))?;
        return Ok(());
    }
    #[cfg(windows)]
    {
        let link_target = String::from_utf8(target_bytes.to_vec())
            .map_err(|_| format!("symlink target for {path} is not valid UTF-8 on Windows"))?;
        let resolved = {
            let candidate = std::path::PathBuf::from(&link_target);
            if candidate.is_absolute() {
                candidate
            } else {
                parent.join(&candidate)
            }
        };
        let result = if resolved.is_dir() {
            std::os::windows::fs::symlink_dir(&link_target, &target)
        } else {
            std::os::windows::fs::symlink_file(&link_target, &target)
        };
        result.map_err(|error| format!("materialize symlink {path}: {error}"))?;
        return Ok(());
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = target_bytes;
        Err(format!(
            "symlink materialization is unsupported on this platform for {path}"
        ))
    }
}

fn checkout_gitlink_to_worktree(
    repo: &std::path::Path,
    path: &str,
    oid: &str,
) -> Result<(), String> {
    let nested = repo.join(path.replace('/', std::path::MAIN_SEPARATOR_STR));
    let current = nested_git_head_oid(&nested)?.ok_or_else(|| {
        format!(
            "cannot materialize Gitlink {path}: the nested repository is not initialized; no fetch is performed implicitly"
        )
    })?;
    if current == oid {
        return Ok(());
    }
    let commit_spec = format!("{oid}^{{commit}}");
    git(&nested, &["cat-file", "-e", &commit_spec]).map_err(|_| {
        format!(
            "cannot materialize Gitlink {path}: commit {oid} is not available locally; no fetch is performed implicitly"
        )
    })?;
    git(&nested, &["checkout", "--detach", oid])
        .map(|_| ())
        .map_err(|error| format!("materialize Gitlink {path} at {oid}: {error}"))
}

fn remove_materialized_entry(
    repo: &std::path::Path,
    path: &str,
    pre_mode: Option<&str>,
) -> Result<(), String> {
    if pre_mode == Some("160000") {
        return Err(format!(
            "cannot materialize deletion of Gitlink {path} without explicit submodule disposal"
        ));
    }
    let target = repo.join(path.replace('/', std::path::MAIN_SEPARATOR_STR));
    match fs::symlink_metadata(&target) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => Err(format!(
            "cannot delete {path}: an ordinary directory occupies the journalled path"
        )),
        Ok(_) => fs::remove_file(&target).map_err(|error| format!("delete {path}: {error}")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("inspect deletion target {path}: {error}")),
    }
}

fn materialize_post_entry(
    repo: &std::path::Path,
    entry: &JournalEntry,
) -> Result<(), String> {
    match (entry.post_mode.as_deref(), entry.post_blob.as_deref()) {
        (Some("100644" | "100755"), Some(oid)) => {
            let bytes = blob_bytes(repo, oid)?;
            write_blob_to_worktree(repo, &entry.path, &bytes)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = if entry.post_mode.as_deref() == Some("100755") {
                    0o755
                } else {
                    0o644
                };
                fs::set_permissions(repo.join(&entry.path), fs::Permissions::from_mode(mode))
                    .map_err(|error| format!("set mode for {}: {error}", entry.path))?;
            }
            Ok(())
        }
        (Some("120000"), Some(oid)) => {
            let target = blob_bytes(repo, oid)?;
            write_symlink_to_worktree(repo, &entry.path, &target)
        }
        (Some("160000"), Some(oid)) => checkout_gitlink_to_worktree(repo, &entry.path, oid),
        (None, None) => remove_materialized_entry(repo, &entry.path, entry.pre_mode.as_deref()),
        (Some(mode), Some(_)) => Err(format!(
            "journalled entry for {} has unsupported tree mode {mode}",
            entry.path
        )),
        (Some(_), None) => Err(format!(
            "journalled entry for {} has a mode without an object id",
            entry.path
        )),
        (None, Some(_)) => Err(format!(
            "journalled entry for {} has an object id without a mode",
            entry.path
        )),
    }
}

/// The parent-side identity of `path`: mode + object OID from the parent
/// snapshot, paired with entry-kind-aware identity measured from the worktree.
/// Gitlinks compare nested HEAD/index commit identity; symlinks compare link
/// target blob identity; ordinary files compare content blob identity.
fn journal_entry_for(
    repo: &std::path::Path,
    parent_tree: &str,
    merged_tree: &str,
    change: &str,
    path: &str,
) -> Result<JournalEntry, String> {
    let pre = tree_entry_at(repo, parent_tree, path)?;
    let post = tree_entry_at(repo, merged_tree, path)?;
    let pre_disk = hash_worktree_file(
        repo,
        path,
        pre.as_ref().map(|(mode, _)| mode.as_str()),
        pre.as_ref().map(|(_, oid)| oid.as_str()),
    )?;
    // Under the lock the disk content IS what the snapshot staged. A
    // discrepancy (filesystem racing the snapshot) must not silently pass:
    // identity comes from the disk, which is what materialization would
    // overwrite.
    if !worktree_identity_matches(
        &pre_disk,
        pre.as_ref().map(|(mode, _)| mode.as_str()),
        pre.as_ref().map(|(_, oid)| oid.as_str()),
    ) {
        return Err(format!(
            "the parent working tree changed while the candidate was being prepared: {path}"
        ));
    }
    // Type and mode changes (file↔symlink↔gitlink, exec bit) are detected and
    // refused rather than guessed — a raw blob write cannot express them.
    if let (Some((pre_mode, _)), Some((post_mode, _))) = (&pre, &post) {
        if pre_mode != post_mode {
            return Err(format!(
                "integration would change the type or mode of {path} ({pre_mode} → {post_mode}); refusing rather than guessing"
            ));
        }
    }
    let (pre_mode, pre_blob) = match pre {
        Some((mode, blob)) => (Some(mode), Some(blob)),
        None => (None, None),
    };
    let (post_mode, post_blob) = match post {
        Some((mode, blob)) => (Some(mode), Some(blob)),
        None => (None, None),
    };
    Ok(JournalEntry {
        path: path.to_string(),
        change: change.to_string(),
        pre_mode,
        pre_blob,
        post_mode,
        post_blob,
    })
}

/// Where a journalled path stands at classification time.
enum EntryState {
    /// The file still holds its pre-integration content.
    NotApplied,
    /// The file already holds the integrated content.
    Applied,
    /// The file holds something else: someone changed it underneath.
    Drifted,
}

fn classify_entry(
    repo: &std::path::Path,
    entry: &JournalEntry,
) -> Result<EntryState, String> {
    let post_disk = hash_worktree_file(
        repo,
        &entry.path,
        entry.post_mode.as_deref(),
        entry.post_blob.as_deref(),
    )?;
    if worktree_identity_matches(
        &post_disk,
        entry.post_mode.as_deref(),
        entry.post_blob.as_deref(),
    ) {
        return Ok(EntryState::Applied);
    }
    let pre_disk = hash_worktree_file(
        repo,
        &entry.path,
        entry.pre_mode.as_deref(),
        entry.pre_blob.as_deref(),
    )?;
    if worktree_identity_matches(
        &pre_disk,
        entry.pre_mode.as_deref(),
        entry.pre_blob.as_deref(),
    ) {
        return Ok(EntryState::NotApplied);
    }
    Ok(EntryState::Drifted)
}

/// Integrate a run's worker delta into the parent's CURRENT working tree.
///
/// `parent_root_now` is the delegating session's CURRENT workspace root. The
/// whole sequence is a DURABLE TRANSACTION (see `IntegrationJournal`) run
/// under the per-repository integration lock: the journal — with per-path
/// pre/post content identity — is written before the parent working tree is
/// touched, and every step after it is idempotently resumable by
/// `reconcile_integration`. On retry or restart the transaction converges to
/// exactly one of:
/// A) nothing integrated (parent untouched, run reviewable), or
/// B) integration durably complete (working tree holds the merged result;
///    HEAD, every `refs/heads/*` ref, and the real `.git/index` untouched).
fn integrate_with_root(
    paths: &CodeDwellerPaths,
    run_id: &str,
    parent_root_now: Option<String>,
) -> Result<IntegrationOutcome, IntegrationFailure> {
    let mut meta = load_meta(paths, run_id)
        .map_err(IntegrationFailure::Git)?
        .ok_or_else(|| {
            IntegrationFailure::Git(format!("run {run_id} has no isolated workspace to integrate"))
        })?;
    // Serialize per repository BEFORE anything reads or writes the parent:
    // two accepts into one repo must never interleave, and sequential
    // acceptance must see the previous worker's still-uncommitted files.
    let _lock = acquire_integration_lock(&meta.repo_root)?;

    // 0. Resume/roll forward any interrupted transaction first. On retry this
    //    is what makes acceptance idempotent instead of failing or, worse,
    //    applying the delta a second time.
    if let Some(outcome) = reconcile_integration(paths, &mut meta)? {
        return Ok(outcome);
    }

    // 1. Already durably integrated (crash between integration and lifecycle
    //    finalization): return the recorded outcome; the caller finishes the
    //    run lifecycle. Never integrate twice.
    if meta.state == WorkspaceState::Integrated {
        return Ok(IntegrationOutcome {
            commit: meta.integrated_commit.clone().unwrap_or_default(),
            branch: meta.parent_branch.clone(),
            files: Vec::new(),
        });
    }
    match meta.state {
        WorkspaceState::Released | WorkspaceState::Stopped => {
            return Err(IntegrationFailure::Git(format!(
                "run {run_id} workspace is {:?}; there is nothing to integrate",
                meta.state
            )));
        }
        _ => {}
    }

    match integration_prepare(paths, &mut meta, parent_root_now.as_deref())? {
        PrepareOutcome::Empty => {
            // Nothing to integrate: already finalized to the target head.
            Ok(IntegrationOutcome {
                commit: meta.integrated_commit.clone().unwrap_or_default(),
                branch: meta.parent_branch.clone(),
                files: Vec::new(),
            })
        }
        PrepareOutcome::Ready(journal) => {
            integration_materialize(paths, &mut meta, &journal)?;
            integration_finalize(paths, &mut meta, &journal)
        }
    }
}

/// What `integration_prepare` can conclude.
enum PrepareOutcome {
    /// Transaction journal written; working-tree materialization pending.
    Ready(IntegrationJournal),
    /// The worker delta was empty (or fully consumed): finalized without
    /// touching anything; `meta.integrated_commit` holds the unchanged
    /// parent HEAD.
    Empty,
}

/// Transaction phase 1 (reversible): final worker snapshot, lineage
/// validation, scope check, parent working-tree snapshot, three-way merge,
/// per-path identity journal. Nothing here has modified the parent's working
/// tree, index, or refs.
fn integration_prepare(
    paths: &CodeDwellerPaths,
    meta: &mut WorkerWorkspaceMeta,
    parent_root_now: Option<&str>,
) -> Result<PrepareOutcome, IntegrationFailure> {
    integration_prepare_impl(paths, meta, parent_root_now, None)
}

fn integration_prepare_frozen(
    paths: &CodeDwellerPaths,
    meta: &mut WorkerWorkspaceMeta,
    parent_root_now: Option<&str>,
    source: &crate::worker_results::WorkerGitSourceDelta,
) -> Result<PrepareOutcome, IntegrationFailure> {
    integration_prepare_impl(paths, meta, parent_root_now, Some(source))
}

fn integration_prepare_impl(
    paths: &CodeDwellerPaths,
    meta: &mut WorkerWorkspaceMeta,
    parent_root_now: Option<&str>,
    frozen_source: Option<&crate::worker_results::WorkerGitSourceDelta>,
) -> Result<PrepareOutcome, IntegrationFailure> {
    // The workspace state to restore on a safe abort is whatever the run was
    // in BEFORE this transaction started.
    let pre_state = meta.state;
    let repo = std::path::PathBuf::from(&meta.repo_root);
    let (baseline_commit, head_commit) = if let Some(source) = frozen_source {
        if source.baseline_commit_oid != meta.baseline_commit {
            return Err(IntegrationFailure::Git(format!(
                "frozen Worker Result baseline {} does not match run baseline {}",
                source.baseline_commit_oid, meta.baseline_commit
            )));
        }
        let actual_baseline_tree =
            commit_tree(&repo, &source.baseline_commit_oid).map_err(IntegrationFailure::Git)?;
        let actual_candidate_tree =
            commit_tree(&repo, &source.candidate_commit_oid).map_err(IntegrationFailure::Git)?;
        if actual_baseline_tree != source.baseline_tree_oid
            || actual_candidate_tree != source.candidate_tree_oid
        {
            return Err(IntegrationFailure::Git(
                "frozen Worker Result commit/tree identity mismatch".to_string(),
            ));
        }
        let ancestry = git_raw(
            &repo,
            &[
                "merge-base",
                "--is-ancestor",
                &source.baseline_commit_oid,
                &source.candidate_commit_oid,
            ],
        )
        .map_err(IntegrationFailure::Git)?;
        if !ancestry.status.success() {
            return Err(IntegrationFailure::Git(
                "frozen Worker Result candidate is not descended from its baseline".to_string(),
            ));
        }
        (
            source.baseline_commit_oid.clone(),
            source.candidate_commit_oid.clone(),
        )
    } else {
        // Legacy integration freezes the live worker at accept time. New P6.6
        // acceptance always supplies an immutable Worker Result source above.
        (
            meta.baseline_commit.clone(),
            commit_worker_state(paths, meta).map_err(IntegrationFailure::Git)?,
        )
    };

    // Lineage validation against the parent's current state. The HEAD is the
    // LINEAGE ANCHOR only — it is no longer the merge input, and acceptance
    // never moves it.
    let target_head = check_lineage(&repo, meta, parent_root_now)?;

    // Empty delta: nothing to integrate; acceptance completes without
    // touching the parent.
    let baseline_tree = commit_tree(&repo, &baseline_commit).map_err(IntegrationFailure::Git)?;
    let worker_tree = commit_tree(&repo, &head_commit).map_err(IntegrationFailure::Git)?;
    if baseline_tree == worker_tree {
        meta.state = WorkspaceState::Integrated;
        meta.conflict = None;
        meta.integrated_commit = Some(target_head.clone());
        save_meta(paths, meta).map_err(IntegrationFailure::Git)?;
        return Ok(PrepareOutcome::Empty);
    }

    // Out-of-scope gate: the worker delta must stay inside the delegated
    // workspace scope. A worker that wrote outside its scope (e.g. a sibling
    // package in a monorepo) is never silently integrated.
    let delta = diff_name_status(&repo, &baseline_commit, &head_commit)
        .map_err(IntegrationFailure::Git)?;
    let scope = meta.scope();
    let out_of_scope: Vec<String> = delta
        .iter()
        .map(|(_, path)| path.clone())
        .filter(|path| !path_within_scope(path, &scope))
        .collect();
    if !out_of_scope.is_empty() {
        meta.state = WorkspaceState::Conflict;
        meta.conflict = Some(ConflictRecord {
            paths: out_of_scope.clone(),
            reason: "worker changed paths outside the delegated workspace scope".to_string(),
            recorded_at: now_stamp(),
        });
        save_meta(paths, meta).map_err(IntegrationFailure::Git)?;
        return Err(IntegrationFailure::OutOfScope(out_of_scope));
    }

    meta.state = WorkspaceState::Integrating;
    save_meta(paths, meta).map_err(IntegrationFailure::Git)?;

    // Snapshot the parent's CURRENT WORKING TREE (committed + staged +
    // unstaged + untracked, via a temporary index) and pin it as a synthetic
    // commit. Taken under the integration lock, so it reflects the parent
    // state at the moment integration truly begins — and the parent's
    // uncommitted work is a merge INPUT, never a refusal.
    let snapshot_index = meta_dir(paths, &meta.run_session_id).join("parent-snapshot.index");
    let parent_tree = write_tree_from_worktree(&repo, &snapshot_index)
        .map_err(IntegrationFailure::Git)?;
    let parent_snapshot_commit = commit_parent_snapshot(&repo, &parent_tree, target_head.trim(), &meta.run_session_id)
        .map_err(IntegrationFailure::Git)?;

    // Three-way merge with the explicit baseline as merge base:
    // result = (parent current working tree) + worker_delta(P0 -> W).
    // Pure plumbing — the user's checkout and index are not touched.
    let merge_base_arg = format!("--merge-base={baseline_commit}");
    let merge_output = git_raw(
        &repo,
        &[
            "merge-tree",
            "--write-tree",
            &merge_base_arg,
            &parent_snapshot_commit,
            &head_commit,
        ],
    )
    .map_err(IntegrationFailure::Git)?;
    let stdout = String::from_utf8_lossy(&merge_output.stdout).to_string();
    let (merged_tree, conflicts) = parse_merge_tree_output(&stdout);
    if !merge_output.status.success() {
        if merge_output.status.code() == Some(1) {
            let conflict_paths = if conflicts.is_empty() {
                vec!["<unknown — merge-tree reported conflict without stage entries>".to_string()]
            } else {
                conflicts
            };
            meta.state = WorkspaceState::Conflict;
            meta.conflict = Some(ConflictRecord {
                paths: conflict_paths.clone(),
                reason: "three-way merge conflict against the parent's current working state".to_string(),
                recorded_at: now_stamp(),
            });
            save_meta(paths, meta).map_err(IntegrationFailure::Git)?;
            return Err(IntegrationFailure::Conflicted(conflict_paths));
        }
        meta.state = WorkspaceState::Conflict;
        save_meta(paths, meta).map_err(IntegrationFailure::Git)?;
        return Err(IntegrationFailure::Git(git_error_text(
            &["merge-tree"],
            &merge_output,
        )));
    }
    let merged_tree = merged_tree
        .ok_or_else(|| IntegrationFailure::Git("merge-tree produced no tree".to_string()))?;

    // Touched paths = what the candidate would change in the parent's CURRENT
    // working state (not vs HEAD — HEAD is bookkeeping).
    let touched = diff_name_status(&repo, &parent_tree, &merged_tree)
        .map_err(IntegrationFailure::Git)?;
    if touched.is_empty() {
        // The merge consumed every worker change into something the parent
        // already has; nothing to write.
        meta.state = WorkspaceState::Integrated;
        meta.conflict = None;
        meta.integrated_commit = Some(target_head.clone());
        save_meta(paths, meta).map_err(IntegrationFailure::Git)?;
        return Ok(PrepareOutcome::Empty);
    }

    // Durable per-path identity: pre/post blob oids and modes. This is the
    // journal the whole crash story is built on.
    let mut entries = Vec::with_capacity(touched.len());
    for (change, path) in &touched {
        let entry = journal_entry_for(&repo, &parent_tree, &merged_tree, change, path)
            .map_err(IntegrationFailure::Git)?;
        entries.push(entry);
    }

    let journal = IntegrationJournal {
        phase: JournalPhase::Prepared,
        pre_state,
        target_head,
        parent_snapshot_commit,
        parent_snapshot_tree: parent_tree,
        merged_tree,
        entries,
        touched: Vec::new(),
    };
    // DURABLE BOUNDARY: the journal exists before the parent working tree is
    // touched, so a restart can always classify the transaction.
    meta.integration = Some(journal.clone());
    save_meta(paths, meta).map_err(IntegrationFailure::Git)?;
    Ok(PrepareOutcome::Ready(journal))
}

/// Pin a tree as the parent's working-tree snapshot commit: parented on the
/// parent's real HEAD when one exists, parentless for an unborn repository.
/// The commit object is durable in the parent's object database but is never
/// referenced by any branch — `git log` and `git branch` never show it.
fn commit_parent_snapshot(
    repo: &std::path::Path,
    tree: &str,
    head: &str,
    run_id: &str,
) -> Result<String, String> {
    let message = format!("code-dweller parent snapshot {run_id}");
    let mut args: Vec<&str> = vec!["commit-tree", tree, "-m", &message];
    if !head.is_empty() {
        args.push("-p");
        args.push(head);
    }
    let commit = git_with_env(repo, &args, &author_env())?;
    Ok(commit.trim().to_string())
}

/// The blob content of `oid` (`git cat-file blob`).
fn blob_bytes(repo: &std::path::Path, oid: &str) -> Result<Vec<u8>, String> {
    let output = git_raw(repo, &["cat-file", "blob", oid])?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(git_error_text(&["cat-file", "blob"], &output))
    }
}

/// Transaction phase 2: materialize exactly the journalled paths into the
/// parent's working tree. Always preceded by per-path re-verification: a path
/// whose on-disk content matches neither the pre nor the post identity was
/// changed after the candidate was prepared — abort, keep the worker, mark
/// the workspace blocked. Never `git checkout`, never `git rm`: the real
/// `.git/index` is not a participant, so the accepted work lands UNSTAGED.
/// Idempotent: paths already holding their post content are skipped.
fn integration_materialize(
    paths: &CodeDwellerPaths,
    meta: &mut WorkerWorkspaceMeta,
    journal: &IntegrationJournal,
) -> Result<(), IntegrationFailure> {
    let repo = std::path::PathBuf::from(&meta.repo_root);
    let _mutation_lease = acquire_workspace_mutation_lease_for_checkout(&meta.repo_root);
    let mut source_mutation_epoch = crate::workspace_assignment::begin_source_mutation_epoch_for_root(
        paths,
        &meta.repo_root,
    )
    .map_err(|error| IntegrationFailure::Git(format!("claim parent workspace mutation revision: {error:?}")))?;
    let mut drifted: Vec<String> = Vec::new();
    for entry in &journal.entries {
        match classify_entry(&repo, entry).map_err(IntegrationFailure::Git)? {
            EntryState::Applied => {}
            EntryState::NotApplied => {
                materialize_post_entry(&repo, entry).map_err(IntegrationFailure::Git)?;
            }
            EntryState::Drifted => drifted.push(entry.path.clone()),
        }
    }
    if !drifted.is_empty() {
        // Re-verify refused: someone changed these paths after the candidate
        // was prepared (the out-of-process writer the lock cannot see). The
        // journal STAYS so a retry converges after the user resolves; the
        // worker's delta is untouched.
        meta.state = WorkspaceState::Conflict;
        meta.conflict = Some(ConflictRecord {
            paths: drifted.clone(),
            reason: "integration blocked: these paths changed after the candidate was prepared; resolve them and retry — the worker delta is preserved".to_string(),
            recorded_at: now_stamp(),
        });
        save_meta(paths, meta).map_err(IntegrationFailure::Git)?;
        return Err(IntegrationFailure::DirtyCollision(drifted));
    }
    if let Some(epoch) = source_mutation_epoch.as_mut() {
        epoch.close().map_err(|error| {
            IntegrationFailure::Git(format!("close parent workspace mutation revision: {error:?}"))
        })?;
    }
    let mut journal = journal.clone();
    journal.phase = JournalPhase::Materialized;
    meta.integration = Some(journal);
    save_meta(paths, meta).map_err(IntegrationFailure::Git)?;
    Ok(())
}

/// Transaction phase 3 (lifecycle finalization): clear the journal and mark
/// the workspace Integrated. `integratedCommit` records the parent HEAD —
/// which acceptance leaves exactly where it was.
fn integration_finalize(
    paths: &CodeDwellerPaths,
    meta: &mut WorkerWorkspaceMeta,
    journal: &IntegrationJournal,
) -> Result<IntegrationOutcome, IntegrationFailure> {
    meta.state = WorkspaceState::Integrated;
    meta.conflict = None;
    meta.integrated_commit = Some(journal.target_head.clone());
    meta.integration = None;
    save_meta(paths, meta).map_err(IntegrationFailure::Git)?;
    Ok(IntegrationOutcome {
        commit: journal.target_head.clone(),
        branch: meta.parent_branch.clone(),
        files: journal
            .entries
            .iter()
            .map(|entry| DeltaFile {
                path: entry.path.clone(),
                change: entry.change.clone(),
            })
            .collect(),
    })
}

/// Bring an interrupted integration transaction to a converged state. Called
/// from `integrate_with_root` (retry) and `recover_all` (restart). Returns
/// `Some(outcome)` when the transaction reached full completion here.
///
/// Classification is per journalled path, by content identity: disk == pre →
/// not yet applied (roll forward); disk == post → already applied (skip);
/// either of the two legitimate contents everywhere → materialize the rest
/// and finalize. Anything else means the user (or another process) changed
/// the file underneath the transaction: block, preserve the worker, keep the
/// journal — never guess.
fn reconcile_integration(
    paths: &CodeDwellerPaths,
    meta: &mut WorkerWorkspaceMeta,
) -> Result<Option<IntegrationOutcome>, IntegrationFailure> {
    let Some(journal) = meta.integration.clone() else {
        return Ok(None);
    };
    // A journal from an older build (branch-CAS schema) has path pairs but no
    // per-path identity, so it can neither be rolled forward safely nor
    // classified. Abort it durably: nothing was applied by this schema, the
    // worker is intact, and a fresh accept re-prepares from scratch.
    if journal.entries.is_empty()
        && (!journal.touched.is_empty() || journal.phase == JournalPhase::Committed)
    {
        meta.integration = None;
        meta.state = WorkspaceState::Conflict;
        meta.conflict = Some(ConflictRecord {
            paths: Vec::new(),
            reason: "integration journal from an older Code Dweller schema; the transaction was aborted without applying anything — retry accept".to_string(),
            recorded_at: now_stamp(),
        });
        save_meta(paths, meta).map_err(IntegrationFailure::Git)?;
        return Err(IntegrationFailure::Git(
            "integration journal from an older schema was aborted without applying anything; retry accept".to_string(),
        ));
    }
    match journal.phase {
        JournalPhase::Prepared | JournalPhase::Materialized => {
            // Roll forward: classify every path, apply the pending ones,
            // skip the applied ones, block on drift. Then finalize.
            integration_materialize(paths, meta, &journal)?;
            integration_finalize(paths, meta, &journal).map(Some)
        }
        JournalPhase::Committed => {
            // Handled above via the legacy detection; unreachable for a
            // new-schema journal because Committed is never written anymore.
            Err(IntegrationFailure::Git(
                "integration journal is from an older schema; retry accept".to_string(),
            ))
        }
    }
}

/// Delegation routing outcome for a run's workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RunWorkspaceRouting {
    /// Run isolated in its own checkout; route the session to this path (the
    /// delegated workspace scope inside the worker checkout).
    Isolated(String),
    /// The soul provably cannot mutate project state (authoritative capability
    /// matrix: no write tools, no command execution) AND the effective parent
    /// workspace is not an isolatable Git worktree. The legacy shared-root
    /// routing applies; there is no mutation path to isolate.
    SharedReadOnly,
}

/// Resolve the effective target once, before a delegated run is created.
/// Every target has an effective workspace identity. Git identity is optional
/// because a proven shared reader may operate on a non-Git workspace.
pub(crate) fn resolve_run_target_binding(
    effective_parent_root: &str,
    project_id: Option<String>,
) -> CommandResult<sessions::RunTargetBinding> {
    let selected = canonical_root_str(effective_parent_root).ok_or_else(|| {
        CommandError::SessionFailed("the effective parent workspace root is empty".to_string())
    })?;
    let selected_path = std::path::PathBuf::from(&selected);
    let repository_root = git(&selected_path, &["rev-parse", "--show-toplevel"])
        .ok()
        .map(|out| canonical_root_str(out.trim()).unwrap_or_else(|| out.trim().to_string()))
        .filter(|_| is_git_worktree(&selected_path));
    let selected_relative_scope = repository_root
        .as_ref()
        .map(|repo_root| {
            std::path::Path::new(&selected)
                .strip_prefix(std::path::Path::new(repo_root))
                .map(|relative| {
                    relative
                        .to_string_lossy()
                        .replace('\\', "/")
                        .trim_matches('/')
                        .to_string()
                })
                .map(|relative| if relative == "." { String::new() } else { relative })
                .map_err(|_| {
                    CommandError::SessionFailed(format!(
                        "the selected workspace {selected} is not contained in the repository top-level {repo_root}"
                    ))
                })
        })
        .transpose()?;

    Ok(sessions::RunTargetBinding {
        schema_version: sessions::RUN_TARGET_BINDING_SCHEMA_VERSION,
        effective_workspace_root: selected,
        repository_root,
        selected_relative_scope,
        project_id,
    })
}

/// Pre-P6.5 test fixture: derives the target binding and workspace requirement
/// from the soul name, which production must never do. Production calls
/// [`prepare_for_run_bound`] with already-authorized, persisted inputs.
#[cfg(test)]
pub(crate) fn prepare_for_run_at(
    paths: &CodeDwellerPaths,
    parent_session_id: &str,
    effective_parent_root: &str,
    run_session_id: &str,
    soul_id: &str,
    display_name: &str,
    objective: &str,
) -> CommandResult<RunWorkspaceRouting> {
    let project_id = sessions::session_project_id(paths, parent_session_id).unwrap_or(None);
    let target = resolve_run_target_binding(effective_parent_root, project_id)?;
    let requirement = if soul_eligible_for_shared_reads(soul_id) {
        sessions::RunWorkspaceRequirement::SharedProjectReadOnly
    } else {
        sessions::RunWorkspaceRequirement::Isolated
    };
    prepare_for_run_bound(
        paths,
        parent_session_id,
        run_session_id,
        soul_id,
        display_name,
        objective,
        &target,
        requirement,
    )
}

/// P6.5 workspace preparation consumes the already-bound target and the
/// persisted lease's workspace requirement. It does not derive authority from
/// the soul name or rediscover a different effective root after run creation.
pub(crate) fn prepare_for_run_bound(
    paths: &CodeDwellerPaths,
    parent_session_id: &str,
    run_session_id: &str,
    soul_id: &str,
    display_name: &str,
    objective: &str,
    target: &sessions::RunTargetBinding,
    requirement: sessions::RunWorkspaceRequirement,
) -> CommandResult<RunWorkspaceRouting> {
    validate_run_id(run_session_id)?;
    if requirement == sessions::RunWorkspaceRequirement::SharedProjectReadOnly {
        return Ok(RunWorkspaceRouting::SharedReadOnly);
    }

    let selected = target.effective_workspace_root.clone();
    let repo_root = target.repository_root.clone().ok_or_else(|| {
        CommandError::SessionFailed(format!(
            "worker workspace isolation failed for {run_session_id} ({soul_id}); effective target {selected} is not a Git working tree"
        ))
    })?;
    let workspace_relative = target.selected_relative_scope.clone().ok_or_else(|| {
        CommandError::SessionFailed(format!(
            "worker workspace isolation failed for {run_session_id} ({soul_id}); bound Git target is missing its selected relative scope"
        ))
    })?;

    if load_meta(paths, run_session_id)
        .map_err(CommandError::SessionFailed)?
        .is_some()
    {
        return Err(CommandError::SessionFailed(format!(
            "run {run_session_id} already has a worker workspace"
        )));
    }
    let repo = std::path::PathBuf::from(&repo_root);
    // Resolve every fallible read-only placement/lineage input before creating
    // refs, scratch directories, or a checkout. A rejected preparation should
    // leave nothing that can block a retry.
    let lineage = read_parent_lineage(&repo).map_err(|error| {
        CommandError::SessionFailed(format!("read parent git lineage: {error}"))
    })?;
    let project_id = target.project_id.clone();
    let location = resolve_workspace_location(
        paths,
        run_session_id,
        project_id.as_deref(),
        Some(&selected),
    )
    .map_err(CommandError::SessionFailed)?;
    let checkout = location.checkout.clone();
    let checkout_str = crate::paths::strip_windows_verbatim_prefix(checkout.clone())
        .to_string_lossy()
        .to_string();
    let base_dir = meta_dir(paths, run_session_id);
    let mut checkout_existed_at_start = checkout.exists();
    if base_dir.exists() {
        // A previous attempt crashed between its reservation and the durable
        // meta commit. Adopt its provably-owned residue so the run can retry;
        // anything unrecognizable is retained for audit and blocks the retry.
        let cleared_residue_checkout = adopt_abandoned_preparation_residue(
            run_session_id,
            &repo,
            &checkout,
            &base_dir,
        )
        .map_err(CommandError::SessionFailed)?;
        if cleared_residue_checkout {
            checkout_existed_at_start = false;
        }
    }
    fs::create_dir_all(&base_dir)
        .map_err(|error| CommandError::SessionFailed(format!("create worker workspace dir: {error}")))?;
    let prepared = (|| -> CommandResult<RunWorkspaceRouting> {
        let index_file = base_dir.join("baseline.index");
        let tree = write_tree_from_worktree(&repo, &index_file).map_err(|error| {
            CommandError::SessionFailed(format!("capture parent baseline snapshot: {error}"))
        })?;
        let baseline_commit = commit_baseline_snapshot(&repo, &tree, run_session_id).map_err(|error| {
            CommandError::SessionFailed(format!("commit parent baseline snapshot: {error}"))
        })?;
        git(&repo, &["update-ref", &baseline_ref(run_session_id), &baseline_commit])
            .map_err(|error| CommandError::SessionFailed(format!("pin baseline ref: {error}")))?;

        create_owned_worker_checkout(&repo, &checkout, &baseline_commit, run_session_id).map_err(|error| {
            CommandError::SessionFailed(format!("create isolated worker checkout: {error}"))
        })?;

        let routed = if workspace_relative.is_empty() {
            checkout_str.clone()
        } else {
            let scoped = std::path::Path::new(&checkout_str).join(&workspace_relative);
            if !scoped.is_dir() {
                fs::create_dir_all(&scoped).map_err(|error| {
                    CommandError::SessionFailed(format!("create scoped worker workspace dir: {error}"))
                })?;
            }
            crate::paths::strip_windows_verbatim_prefix(scoped)
                .to_string_lossy()
                .replace('\\', "/")
        };

        let meta = WorkerWorkspaceMeta {
            schema: META_SCHEMA,
            run_session_id: run_session_id.to_string(),
            parent_session_id: parent_session_id.to_string(),
            soul_id: soul_id.to_string(),
            display_name: display_name.to_string(),
            objective: objective.to_string(),
            repo_root: repo_root.clone(),
            workspace_root: selected.clone(),
            workspace_relative: workspace_relative.clone(),
            parent_head_sha: lineage.head.clone(),
            parent_branch: lineage.branch.clone(),
            parent_unborn: lineage.head.is_none(),
            baseline_commit,
            worker_ref: head_ref(run_session_id),
            baseline_ref: baseline_ref(run_session_id),
            worktree_path: checkout_str.clone(),
            state: WorkspaceState::Active,
            conflict: None,
            integrated_commit: None,
            integration: None,
            cleanup: None,
            project_id: project_id.clone(),
            environment: None,
            placement: Some(PlacementRecord {
                location_root: crate::paths::strip_windows_verbatim_prefix(
                    location.location_root.clone(),
                )
                .to_string_lossy()
                .to_string(),
                checkout_path: checkout_str.clone(),
                volume: location.volume.clone(),
            }),
            created_at: now_stamp(),
            updated_at: now_stamp(),
        };
        save_meta(paths, &meta).map_err(|error| {
            CommandError::SessionFailed(format!("persist worker workspace metadata: {error}"))
        })?;
        crate::worker_execution::provision_worker_containment_identity(
            paths,
            run_session_id,
            std::slice::from_ref(&checkout_str),
        )
        .map_err(|error| {
            CommandError::SessionFailed(format!(
                "provision worker containment identity: {error}"
            ))
        })?;
        Ok(RunWorkspaceRouting::Isolated(routed))
    })();

    if prepared.is_err() {
        // This checkout has never been activated by a worker. Its path and refs
        // are backend-derived from the run id, so rollback can safely remove
        // only those owned preparation artifacts — and only when THIS attempt
        // created the checkout: a path this attempt did not create was already
        // refused or retained by the residue adoption boundary, never deleted.
        // Best-effort cleanup is paired with the original error; the recovery
        // pass finishes any OS-level locked residue.
        if checkout.exists() && !checkout_existed_at_start {
            let _ = crate::worker_filesystem::remove_tree_no_follow(&checkout);
        }
        let _ = git(&repo, &["update-ref", "-d", &head_ref(run_session_id)]);
        let _ = git(&repo, &["update-ref", "-d", &baseline_ref(run_session_id)]);
        let _ = git(&repo, &["worktree", "prune"]);
        let _ = fs::remove_file(base_dir.join("baseline.index"));
        let _ = fs::remove_file(base_dir.join("worker.index"));
        let _ = fs::remove_file(base_dir.join(META_FILE));
        let _ = crate::worker_execution::revoke_worker_containment_identity(
            paths,
            run_session_id,
        );
        let _ = fs::remove_dir(&base_dir);
    }
    prepared
}

/// Adopt residue from a preparation that crashed between its reservation and
/// the durable meta commit, so the run can retry instead of being rejected
/// forever. Strict provenance rules keep this boundary from becoming a general
/// purpose deleter:
///
/// - The meta dir may hold only exact preparation artifact names
///   (`baseline.index`, `worker.index`, `workspace.json.tmp`); anything else
///   is retained for audit and blocks the retry.
/// - A checkout is removed only when its `.git` marker verifies it as a
///   worktree of the TARGET repository AND its detached HEAD exactly matches
///   this run's surviving baseline ref. Repository/path identity alone is not
///   enough: another owner could recreate the same path with another worktree
///   of the same repository after the crash. A marker-less directory is also
///   retained for the same reason.
/// - Stale worktree administration entries are pruned from the target repo.
///
/// Returns whether a residue checkout was cleared (the caller then treats the
/// recreated checkout as its own for rollback purposes). The workspace was
/// never activated — the meta-absence check runs before this — so nothing a
/// worker produced can live in what is removed here.
fn adopt_abandoned_preparation_residue(
    run_session_id: &str,
    repo: &std::path::Path,
    checkout: &std::path::Path,
    base_dir: &std::path::Path,
) -> Result<bool, String> {
    let mut cleared_checkout = false;
    if crate::worker_filesystem::is_reparse_point(base_dir)
        .map_err(|failure| format!("inspect preparation residue root: {}", failure.detail()))?
    {
        return Err(format!(
            "worker workspace directory for {run_session_id} is a link/reparse point; preparation residue ownership is ambiguous, so it is retained for audit and preparation is blocked"
        ));
    }
    let base_metadata = fs::symlink_metadata(base_dir)
        .map_err(|error| format!("inspect preparation residue root: {error}"))?;
    if !base_metadata.is_dir() {
        return Err(format!(
            "worker workspace directory for {run_session_id} is not a real directory; preparation residue ownership is ambiguous, so it is retained for audit and preparation is blocked"
        ));
    }
    let entries = fs::read_dir(base_dir)
        .map_err(|error| format!("inspect preparation residue: {error}"))?;
    let mut removable_residue = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| {
            format!(
                "inspect preparation residue entry for {run_session_id}: {error}; preparation is blocked"
            )
        })?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        match name.as_ref() {
            "baseline.index" | "worker.index" | "workspace.json.tmp" => {
                let file_type = entry.file_type().map_err(|error| {
                    format!(
                        "inspect preparation residue {name:?} for {run_session_id}: {error}; it is retained for audit and preparation is blocked"
                    )
                })?;
                if !file_type.is_file() {
                    return Err(format!(
                        "worker workspace directory for {run_session_id} holds preparation residue {name:?} with an unexpected entry type; it is retained for audit and preparation is blocked"
                    ));
                }
                removable_residue.push(entry.path());
            }
            other => {
                return Err(format!(
                    "worker workspace directory for {run_session_id} holds unrecognized preparation residue {other:?}; it is retained for audit and preparation is blocked"
                ));
            }
        }
    }
    // Mutate only after the entire directory was inspected successfully.
    for path in removable_residue {
        fs::remove_file(&path).map_err(|error| {
            format!(
                "remove owned preparation residue {} for {run_session_id}: {error}; preparation is blocked",
                path.display()
            )
        })?;
    }
    fs::remove_dir(base_dir).map_err(|error| {
        format!(
            "remove emptied preparation residue directory for {run_session_id}: {error}; preparation is blocked"
        )
    })?;
    if checkout.exists() {
        let git_marker = checkout.join(".git");
        if !git_marker.exists() {
            return Err(format!(
                "worker checkout {} exists without a Git worktree marker; path identity alone cannot prove ownership for run {run_session_id}, so it is retained for audit and preparation is blocked",
                checkout.display()
            ));
        }
        if let Err(failure) =
            crate::worker_filesystem::verify_worktree_owner(repo, checkout, run_session_id)
        {
            return Err(format!(
                "worker checkout {} exists but its ownership could not be proven for run {run_session_id} ({}); it is retained for audit and preparation is blocked",
                checkout.display(),
                failure.detail()
            ));
        }
        let expected_baseline = resolve_ref(repo, &baseline_ref(run_session_id)).ok_or_else(|| {
            format!(
                "worker checkout {} belongs to the target repository, but run {run_session_id} has no surviving baseline ref proving this checkout came from the crashed preparation; it is retained for audit and preparation is blocked",
                checkout.display()
            )
        })?;
        let checkout_head = git(checkout, &["rev-parse", "HEAD"]).map_err(|error| {
            format!(
                "worker checkout {} belongs to the target repository, but its HEAD could not be verified for run {run_session_id}: {error}; it is retained for audit and preparation is blocked",
                checkout.display()
            )
        })?;
        if checkout_head.trim() != expected_baseline {
            return Err(format!(
                "worker checkout {} belongs to the target repository, but its HEAD does not match run {run_session_id}'s surviving preparation baseline; ownership is not proven, so it is retained for audit and preparation is blocked",
                checkout.display()
            ));
        }
        let checkout_branch = git(checkout, &["rev-parse", "--abbrev-ref", "HEAD"])
            .map_err(|error| {
                format!(
                    "worker checkout {} belongs to the target repository, but its detached-worktree state could not be verified for run {run_session_id}: {error}; it is retained for audit and preparation is blocked",
                    checkout.display()
                )
            })?;
        if checkout_branch.trim() != "HEAD" {
            return Err(format!(
                "worker checkout {} is attached to branch {:?}, while run {run_session_id}'s crashed preparation creates only detached worktrees; ownership is not proven, so it is retained for audit and preparation is blocked",
                checkout.display(),
                checkout_branch.trim()
            ));
        }
        let checkout_status = git(
            checkout,
            &["status", "--porcelain=v1", "--untracked-files=all"],
        )
        .map_err(|error| {
            format!(
                "worker checkout {} matches run {run_session_id}'s preparation identity, but its working-tree state could not be verified: {error}; it is retained for audit and preparation is blocked",
                checkout.display()
            )
        })?;
        if !checkout_status.trim().is_empty() {
            return Err(format!(
                "worker checkout {} matches run {run_session_id}'s preparation identity but contains changed/untracked bytes that initial preparation never creates; it is retained for audit and preparation is blocked",
                checkout.display()
            ));
        }
        if checkout.is_dir() {
            crate::worker_filesystem::remove_tree_no_follow(checkout).map_err(|failure| {
                format!(
                    "remove crashed preparation checkout {}: {}",
                    checkout.display(),
                    failure.detail()
                )
            })?;
        } else {
            fs::remove_file(checkout).map_err(|error| {
                format!(
                    "remove crashed preparation checkout {}: {error}",
                    checkout.display()
                )
            })?;
        }
        cleared_checkout = true;
        let _ = git(repo, &["worktree", "prune"]);
    }
    // The run's placement directory is ours; remove it when adoption emptied it.
    if let Some(run_dir) = checkout.parent() {
        let _ = fs::remove_dir(run_dir);
    }
    Ok(cleared_checkout)
}

/// Integrate a run's worker delta into its recorded parent lineage, using the
/// delegating session's CURRENT workspace root for the lineage check.
pub(crate) fn integrate_worker_delta(
    paths: &CodeDwellerPaths,
    run_id: &str,
    parent_root_now: Option<String>,
) -> Result<IntegrationOutcome, IntegrationFailure> {
    integrate_with_root(paths, run_id, parent_root_now)
}

/// Integrate the exact immutable Git source recorded in one published Worker
/// Result. The mutable worker head/worktree is deliberately not consulted for
/// candidate identity, so correction work after publication cannot change what
/// an acceptance action applies.
pub(crate) fn integrate_worker_result_delta(
    paths: &CodeDwellerPaths,
    run_id: &str,
    parent_root_now: Option<String>,
    source: &crate::worker_results::WorkerGitSourceDelta,
) -> Result<IntegrationOutcome, IntegrationFailure> {
    let mut meta = load_meta(paths, run_id)
        .map_err(IntegrationFailure::Git)?
        .ok_or_else(|| {
            IntegrationFailure::Git(format!("run {run_id} has no isolated workspace to integrate"))
        })?;
    let _lock = acquire_integration_lock(&meta.repo_root)?;

    if let Some(outcome) = reconcile_integration(paths, &mut meta)? {
        return Ok(outcome);
    }
    if meta.state == WorkspaceState::Integrated {
        return Ok(IntegrationOutcome {
            commit: meta.integrated_commit.clone().unwrap_or_default(),
            branch: meta.parent_branch.clone(),
            files: Vec::new(),
        });
    }
    match meta.state {
        WorkspaceState::Released | WorkspaceState::Stopped => {
            return Err(IntegrationFailure::Git(format!(
                "run {run_id} workspace is {:?}; there is nothing to integrate",
                meta.state
            )));
        }
        _ => {}
    }

    match integration_prepare_frozen(paths, &mut meta, parent_root_now.as_deref(), source)? {
        PrepareOutcome::Empty => Ok(IntegrationOutcome {
            commit: meta.integrated_commit.clone().unwrap_or_default(),
            branch: meta.parent_branch.clone(),
            files: Vec::new(),
        }),
        PrepareOutcome::Ready(journal) => {
            integration_materialize(paths, &mut meta, &journal)?;
            integration_finalize(paths, &mut meta, &journal)
        }
    }
}

/// P9.1 ephemeral worker-truth projection for one delegated run. Everything
/// here is derived from worker-owned durable records at projection time and is
/// never persisted: the durable [`crate::sessions::AgentRun`] stays untouched,
/// and React renders this instead of inferring workspace state. One builder
/// ([`project_run_worker_truth`]) feeds both the roster and the model-facing
/// `run_view`, so the two surfaces cannot drift.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RunWorkerTruth {
    /// The authoritative [`WorkspaceState`] lifecycle. Never derived from the
    /// run's status on the frontend.
    pub integration_state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflict_paths: Option<Vec<String>>,
    pub cleanup: CleanupProjection,
    /// Environment provisioning state; `"unknown"` on legacy records — absence
    /// is never rendered as readiness (P2/P4 contract).
    pub environment_state: String,
    /// Containment stays `"unknown"` until the P3 assessment is wired to this
    /// projection; never render as contained by default.
    pub execution_capability: String,
    /// Display-only fallout truth bound to the exact result revision it was
    /// read from. Omitted when no current revision exists or its disposition
    /// cannot be loaded — absence is never fabricated as resolved (P9.1).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallout: Option<ResultFalloutProjection>,
}

/// P9.1 cleanup truth. The projection-level `status` is the durable record's
/// state, or `not_requested` when the workspace has no cleanup episode yet —
/// absence never reads as `removed`. `disposalReason`/`resultRevision` name
/// the authorization that made cleanup legal. `verified_ownership` stays
/// internal: it is pre-deletion bookkeeping, not a user decision input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CleanupProjection {
    pub status: CleanupProjectionStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<CleanupFailure>,
    pub attempts: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_attempt_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disposal_reason: Option<DisposalReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result_revision: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CleanupProjectionStatus {
    NotRequested,
    Pending,
    Failed,
    Removed,
}

/// Fallout disposition bound to the immutable result revision it was read
/// from, so a stale projection can never present another revision's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ResultFalloutProjection {
    pub result_revision: u32,
    pub disposition: crate::worker_results::WorkerResultFalloutDisposition,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkerTruthUnavailableCategory {
    WorkspaceMetadata,
}

/// Explicit projection failure. A run whose durable worker metadata cannot be
/// read must never collapse into the same wire shape as a run that genuinely
/// has no private worker workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkerTruthUnavailableProjection {
    pub category: WorkerTruthUnavailableCategory,
}

/// Single authoritative extraction of worker truth, shared by the roster and
/// `run_view`. `Ok(None)` means the run genuinely has no worker workspace
/// (legacy or shared-read-only runs), so projection fields stay absent.
/// `Err(...)` means durable worker metadata exists or was addressed but could
/// not be read/projected; callers surface that unavailability explicitly rather
/// than fabricating absence, readiness, containment, or cleanup success.
pub(crate) fn project_run_worker_truth(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
    run: &crate::sessions::AgentRun,
) -> Result<Option<RunWorkerTruth>, WorkerTruthUnavailableProjection> {
    let meta = load_meta(paths, run_session_id).map_err(|_| WorkerTruthUnavailableProjection {
        category: WorkerTruthUnavailableCategory::WorkspaceMetadata,
    })?;
    let Some(meta) = meta else {
        return Ok(None);
    };
    Ok(Some(RunWorkerTruth {
        integration_state: meta.state.as_str().to_string(),
        conflict_paths: meta.conflict.as_ref().map(|conflict| conflict.paths.clone()),
        cleanup: cleanup_projection(&meta),
        environment_state: environment_state_projection(&meta).to_string(),
        execution_capability: "unknown".to_string(),
        fallout: fallout_projection(paths, run_session_id, run),
    }))
}

/// P2/P4 environment truth for the projection: a real environment record
/// reports its own state; new records without one report "unprepared";
/// legacy records report "unknown". Never a readiness claim.
fn environment_state_projection(meta: &WorkerWorkspaceMeta) -> &'static str {
    match &meta.environment {
        Some(record) => match record.state {
            crate::worker_environment::EnvironmentState::Planning => "planning",
            crate::worker_environment::EnvironmentState::Blocked => "blocked",
            crate::worker_environment::EnvironmentState::Failed => "failed",
            crate::worker_environment::EnvironmentState::Cancelled => "cancelled",
            crate::worker_environment::EnvironmentState::Prepared => "prepared",
        },
        None => {
            if meta.placement.is_some() {
                "unprepared"
            } else {
                "unknown"
            }
        }
    }
}

/// Display-only fallout truth for the run's current immutable result. Takeover
/// custody wins over the last review revision because finalization accepts the
/// takeover result. A missing/unreadable disposition projects as absent.
fn fallout_projection(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
    run: &crate::sessions::AgentRun,
) -> Option<ResultFalloutProjection> {
    let revision = run.takeover_result_revision.or(run.review_result_revision)?;
    let disposition = crate::worker_results::WorkerResultStore::load_disposition_metadata(
        paths,
        run_session_id,
        revision,
    )
    .ok()?;
    Some(ResultFalloutProjection {
        result_revision: revision,
        disposition: disposition.fallout,
    })
}

// ---- P9.3: bounded run-detail projection ---------------------------------
//
// The user-facing operational summary for one delegated run: capability,
// workspace kind, Worker Result state, environment/execution state, validation
// evidence, and which REAL recovery actions the backend would accept. One
// builder feeds both `run_view` and the roster so the two surfaces cannot
// drift. Every facet is derived from durable backend records; React never
// infers capability, workspace, result, cleanup, or validation state.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RunCapabilityProjectionState {
    Ready,
    Blocked,
    TransitionPending,
    /// No durable capability lease: a legacy run. Absence never reads as
    /// readiness.
    Unavailable,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RunCapabilityTransitionProjection {
    pub state: String,
    pub from_revision: u32,
    pub to_revision: u32,
    pub requested_profile: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RunCapabilityFacetProjection {
    pub state: RunCapabilityProjectionState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transition: Option<RunCapabilityTransitionProjection>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RunWorkspaceKindProjection {
    /// Legacy run working directly in the parent's shared workspace.
    SharedProject,
    SharedProjectReadOnly,
    /// F2: intentional shared mutation — a read-write member of the parent's
    /// effective workspace with no private checkout.
    SharedProjectReadWrite,
    PrivateWorker,
    PrivateWorkerTakenOver,
    /// Durable metadata exists or was addressed but cannot be read, or an
    /// isolated lease has no workspace. Never fabricated as contained.
    WorkspaceUnavailable,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RunWorkspaceFacetProjection {
    pub kind: RunWorkspaceKindProjection,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RunResultStateProjection {
    NoResultYet,
    Collecting,
    ReadyForReview,
    /// Review is still pending, but at least one known result portion was
    /// accepted while another remains unresolved/pending.
    PartiallyAccepted,
    Accepted,
    Discarded,
    RetainedForRecovery,
    /// A concrete immutable result revision is known, but its durable result
    /// metadata or disposition cannot be read. Never infer acceptance from
    /// the run lifecycle when result authority is unavailable.
    Unavailable,
}

/// Bounded retained non-Git artifact summary. Counts, byte totals, and logical
/// destinations only — retained payload bytes are never read to project this.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RunRetainedArtifactsSummary {
    pub count: u32,
    pub total_bytes: u64,
    /// Bounded logical-destination preview (worker-owned paths under
    /// `the_cave`, never physical storage locations).
    pub destinations: Vec<String>,
    pub hidden_destinations: u32,
    pub managed_artifacts: u32,
    pub mediated_writes: u32,
    pub observed_filesystem: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RunResultDispositionProjection {
    pub review: String,
    pub git: String,
    pub retained: String,
    pub disposition_revision: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RunResultFacetProjection {
    pub state: RunResultStateProjection,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_revision: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    /// `Some(true/false)` only when the immutable record could be read. A
    /// result without a Git delta is still a result (retained artifacts).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git_delta_present: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retained: Option<RunRetainedArtifactsSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disposition: Option<RunResultDispositionProjection>,
    /// Managed artifacts staged but not yet frozen into a published revision.
    pub pending_artifacts: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RunExecutionStateProjection {
    SourceOnly,
    Unprepared,
    Preparing,
    Queued,
    Executing,
    Prepared,
    Blocked,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RunExecutionFacetProjection {
    pub state: RunExecutionStateProjection,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimated_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub generation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capture_quality: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure_kind: Option<String>,
    /// Bounded blocker names from the durable plan record.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blockers: Option<Vec<String>>,
}

/// Which real recovery actions the backend would accept right now. The UI
/// renders buttons only for `true` entries; every mapped action mutates
/// durable backend state through its owning path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RunActionAvailabilityProjection {
    pub retry_cleanup: bool,
    pub resolve_fallout: bool,
    pub materialize_retained: bool,
    pub prepare_environment: bool,
    pub run_validation: bool,
}

/// The P9.3 run-detail projection. `validation` is depth-gated: `run_view`
/// includes it, the roster hot path omits it (both share every other facet).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RunDetailProjection {
    pub capability: RunCapabilityFacetProjection,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<RunWorkspaceFacetProjection>,
    pub result: RunResultFacetProjection,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution: Option<RunExecutionFacetProjection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub validation: Option<crate::tool_loop::ValidationEvidenceFacetProjection>,
    pub actions: RunActionAvailabilityProjection,
}

/// Maximum logical destinations previewed before the projection bounds the
/// inventory (full inventories stay retrievable through Worker Result paths).
const RUN_DETAIL_RETAINED_DESTINATION_PREVIEW: usize = 8;

fn capability_projection(run: &crate::sessions::AgentRun) -> RunCapabilityFacetProjection {
    use crate::sessions::RunCapabilityTransitionState as TransitionState;
    match run.capability_transition.as_ref() {
        Some(transition) => {
            let (state, include_transition) = match transition.state {
                TransitionState::Failed => (RunCapabilityProjectionState::Blocked, true),
                TransitionState::Resumed => (RunCapabilityProjectionState::Ready, false),
                _ => (RunCapabilityProjectionState::TransitionPending, true),
            };
            RunCapabilityFacetProjection {
                state,
                transition: include_transition.then(|| RunCapabilityTransitionProjection {
                    state: serde_json::to_value(&transition.state)
                        .ok()
                        .and_then(|value| value.as_str().map(ToString::to_string))
                        .unwrap_or_else(|| "unknown".to_string()),
                    from_revision: transition.from_revision,
                    to_revision: transition.to_revision,
                    requested_profile: transition.requested_profile.clone(),
                    failure: transition.failure.clone(),
                }),
            }
        }
        None => RunCapabilityFacetProjection {
            state: if run.capability_lease.is_some() {
                RunCapabilityProjectionState::Ready
            } else {
                RunCapabilityProjectionState::Unavailable
            },
            transition: None,
        },
    }
}

fn workspace_projection(
    meta: Option<&WorkerWorkspaceMeta>,
    meta_unreadable: bool,
    run: &crate::sessions::AgentRun,
    session_workspace_root: Option<&str>,
) -> Option<RunWorkspaceFacetProjection> {
    let selected_scope = run
        .target_binding
        .as_ref()
        .and_then(|binding| binding.selected_relative_scope.clone());
    let project_id = run
        .target_binding
        .as_ref()
        .and_then(|binding| binding.project_id.clone())
        .or_else(|| meta.and_then(|meta| meta.project_id.clone()));
    let kind = if meta_unreadable {
        RunWorkspaceKindProjection::WorkspaceUnavailable
    } else if let Some(meta) = meta {
        if meta.state == WorkspaceState::TakenOver {
            RunWorkspaceKindProjection::PrivateWorkerTakenOver
        } else {
            RunWorkspaceKindProjection::PrivateWorker
        }
    } else {
        match run
            .capability_lease
            .as_ref()
            .map(|lease| lease.workspace_requirement)
        {
            Some(crate::sessions::RunWorkspaceRequirement::SharedProjectReadOnly) => {
                RunWorkspaceKindProjection::SharedProjectReadOnly
            }
            Some(crate::sessions::RunWorkspaceRequirement::SharedProjectReadWrite) => {
                // F2: an intentional shared mutator. The durable assignment
                // (recorded before inference) is the membership authority; a
                // run on the shared-parent requirement never has private
                // workspace metadata, so there is no private projection.
                RunWorkspaceKindProjection::SharedProjectReadWrite
            }
            // An isolated lease without durable workspace metadata: never
            // prepared, released, or vanished. Absence is never "shared".
            Some(crate::sessions::RunWorkspaceRequirement::Isolated) => {
                RunWorkspaceKindProjection::WorkspaceUnavailable
            }
            // Legacy run: no isolation mechanism existed, so the run worked
            // directly in the session workspace (the shared project). Claim it
            // only when a session workspace root is actually recorded.
            None => session_workspace_root
                .is_some()
                .then_some(RunWorkspaceKindProjection::SharedProject)?,
        }
    };
    Some(RunWorkspaceFacetProjection {
        kind,
        selected_scope,
        project_id,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkerResultAuthorityMismatch {
    MissingCapabilityLease,
    LeaseRevision {
        result_revision: u32,
        run_revision: u32,
    },
    MissingTargetBinding,
    TargetIdentity,
}

/// Compare an immutable Worker Result's authority binding with the run's
/// current durable authority. Review/evidence may outlive a lease transition,
/// but any recovery action that writes the result into the target must use the
/// SAME lease revision and target identity that produced the immutable result.
pub(crate) fn worker_result_authority_mismatch(
    run: &crate::sessions::AgentRun,
    result: &crate::worker_results::WorkerResultRecord,
) -> Option<WorkerResultAuthorityMismatch> {
    let Some(lease) = run.capability_lease.as_ref() else {
        return Some(WorkerResultAuthorityMismatch::MissingCapabilityLease);
    };
    if result.capability_lease_revision != lease.revision {
        return Some(WorkerResultAuthorityMismatch::LeaseRevision {
            result_revision: result.capability_lease_revision,
            run_revision: lease.revision,
        });
    }
    let Some(target) = run.target_binding.as_ref() else {
        return Some(WorkerResultAuthorityMismatch::MissingTargetBinding);
    };
    if result.target.effective_workspace_root != target.effective_workspace_root
        || result.target.repository_root != target.repository_root
        || result.target.selected_relative_scope != target.selected_relative_scope
        || result.target.project_id != target.project_id
    {
        return Some(WorkerResultAuthorityMismatch::TargetIdentity);
    }
    None
}

/// P6.6 immutable Worker Result truth, metadata-only: the roster hot path and
/// run_view never hash retained payload bytes to project this facet.
fn result_projection(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
    run: &crate::sessions::AgentRun,
) -> RunResultFacetProjection {
    use crate::worker_results::WorkerResultRetainedProvenance as Provenance;
    let revision = run.takeover_result_revision.or(run.review_result_revision);

    let mut latest_revision = None;
    let mut published_at = None;
    let mut git_delta_present = None;
    let mut retained = None;
    let mut disposition = None;
    let mut result_unavailable = false;
    if let Some(revision) = revision {
        latest_revision = Some(revision);
        match crate::worker_results::WorkerResultStore::load_metadata(
            paths,
            run_session_id,
            revision,
        ) {
            Ok(record) => {
                published_at = Some(record.published_at.clone());
                git_delta_present = Some(record.git_source_delta.is_some());
                let entries = &record.retained_entries;
                let shown = entries
                    .len()
                    .min(RUN_DETAIL_RETAINED_DESTINATION_PREVIEW);
                retained = Some(RunRetainedArtifactsSummary {
                    count: entries.len() as u32,
                    total_bytes: entries.iter().map(|entry| entry.byte_length).sum(),
                    destinations: entries
                        .iter()
                        .take(shown)
                        .map(|entry| entry.logical_destination.clone())
                        .collect(),
                    hidden_destinations: (entries.len() - shown) as u32,
                    managed_artifacts: entries
                        .iter()
                        .filter(|entry| entry.provenance == Provenance::ManagedArtifact)
                        .count() as u32,
                    mediated_writes: entries
                        .iter()
                        .filter(|entry| entry.provenance == Provenance::MediatedWrite)
                        .count() as u32,
                    observed_filesystem: entries
                        .iter()
                        .filter(|entry| entry.provenance == Provenance::ObservedFilesystem)
                        .count() as u32,
                });
                match crate::worker_results::WorkerResultStore::load_disposition_metadata(
                    paths,
                    run_session_id,
                    revision,
                ) {
                    Ok(record_disposition) => {
                        disposition = Some(RunResultDispositionProjection {
                            review: serde_json::to_value(record_disposition.review)
                                .ok()
                                .and_then(|value| value.as_str().map(ToString::to_string))
                                .unwrap_or_else(|| "unknown".to_string()),
                            git: serde_json::to_value(record_disposition.git)
                                .ok()
                                .and_then(|value| value.as_str().map(ToString::to_string))
                                .unwrap_or_else(|| "unknown".to_string()),
                            retained: serde_json::to_value(record_disposition.retained)
                                .ok()
                                .and_then(|value| value.as_str().map(ToString::to_string))
                                .unwrap_or_else(|| "unknown".to_string()),
                            disposition_revision: record_disposition.disposition_revision,
                        });
                    }
                    Err(_) => result_unavailable = true,
                }
            }
            Err(_) => result_unavailable = true,
        }
    }

    let pending_artifacts = crate::worker_results::PendingArtifactStore::open(paths, run_session_id)
        .ok()
        .and_then(|store| store.retained_inputs().ok())
        .map(|inputs| inputs.len() as u32)
        .unwrap_or(0);

    let state = if result_unavailable {
        RunResultStateProjection::Unavailable
    } else if let Some(disposition) = disposition.as_ref() {
        match disposition.review.as_str() {
            "accepted" => RunResultStateProjection::Accepted,
            "discarded" => RunResultStateProjection::Discarded,
            "retained_for_recovery" => RunResultStateProjection::RetainedForRecovery,
            _ if disposition.retained == "pending" && disposition.git == "accepted" => {
                RunResultStateProjection::PartiallyAccepted
            }
            _ => RunResultStateProjection::ReadyForReview,
        }
    } else if latest_revision.is_some() {
        // A revision with no readable authoritative disposition is not safe to
        // reinterpret through RunStatus. Keep the failure explicit.
        RunResultStateProjection::Unavailable
    } else {
        let has_worker_surface =
            run.capability_lease.is_some() || run.takeover_result_revision.is_some();
        if pending_artifacts > 0
            || (has_worker_surface
                && matches!(
                    run.status,
                    crate::sessions::RunStatus::Working | crate::sessions::RunStatus::Correcting
                ))
        {
            RunResultStateProjection::Collecting
        } else {
            RunResultStateProjection::NoResultYet
        }
    };

    RunResultFacetProjection {
        state,
        latest_revision,
        published_at,
        git_delta_present,
        retained,
        disposition,
        pending_artifacts,
    }
}

fn execution_projection(
    meta: &WorkerWorkspaceMeta,
    run: &crate::sessions::AgentRun,
) -> Option<RunExecutionFacetProjection> {
    use crate::worker_environment::{EnvironmentPolicy, EnvironmentState};
    let Some(environment) = meta.environment.as_ref() else {
        // Placement without an environment record: provisioning never started
        // for this workspace. That is durable truth, not readiness.
        return meta.placement.as_ref().map(|_| RunExecutionFacetProjection {
            state: RunExecutionStateProjection::Unprepared,
            policy: None,
            estimated_bytes: None,
            generation: None,
            capture_quality: None,
            failure_kind: None,
            blockers: None,
        });
    };
    let state = match environment.policy {
        EnvironmentPolicy::SourceOnly => RunExecutionStateProjection::SourceOnly,
        EnvironmentPolicy::AutomaticBounded => match environment.state {
            EnvironmentState::Planning => RunExecutionStateProjection::Preparing,
            EnvironmentState::Blocked => RunExecutionStateProjection::Blocked,
            EnvironmentState::Failed => RunExecutionStateProjection::Failed,
            EnvironmentState::Cancelled => RunExecutionStateProjection::Cancelled,
            EnvironmentState::Prepared => match run.status {
                crate::sessions::RunStatus::Working | crate::sessions::RunStatus::Correcting => {
                    RunExecutionStateProjection::Executing
                }
                crate::sessions::RunStatus::WaitingCapacity => RunExecutionStateProjection::Queued,
                _ => RunExecutionStateProjection::Prepared,
            },
        },
    };
    Some(RunExecutionFacetProjection {
        state,
        policy: serde_json::to_value(&environment.policy)
            .ok()
            .and_then(|value| value.as_str().map(ToString::to_string)),
        estimated_bytes: Some(environment.estimated_bytes),
        generation: environment.generation_id.clone(),
        capture_quality: serde_json::to_value(&environment.capture_consistency)
            .ok()
            .and_then(|value| value.as_str().map(ToString::to_string)),
        failure_kind: environment
            .failure_kind
            .as_ref()
            .and_then(|kind| serde_json::to_value(kind).ok())
            .and_then(|value| value.as_str().map(ToString::to_string)),
        blockers: (!environment.blockers.is_empty()).then(|| {
            environment
                .blockers
                .iter()
                .take(4)
                .filter_map(|blocker| serde_json::to_value(blocker).ok())
                .filter_map(|value| value.as_str().map(ToString::to_string))
                .collect()
        }),
    })
}

fn validation_projection(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
    session_workspace_root: Option<&str>,
) -> Option<crate::tool_loop::ValidationEvidenceFacetProjection> {
    let mut candidate_roots = Vec::new();
    if let Ok(Some(routed)) = worker_routed_root_for_run(paths, run_session_id) {
        candidate_roots.push(routed);
    }
    if let Some(root) = session_workspace_root {
        let root = std::path::PathBuf::from(root);
        if !candidate_roots.contains(&root) {
            candidate_roots.push(root);
        }
    }
    if candidate_roots.is_empty() {
        return None;
    }
    match crate::tool_loop::run_validation_evidence_projection(
        paths,
        &candidate_roots,
        run_session_id,
    ) {
        Ok(projection) => projection,
        Err(_) => Some(crate::tool_loop::ValidationEvidenceFacetProjection {
            state: crate::tool_loop::ValidationEvidenceStateProjection::Unavailable,
            reason: Some("durable validation evidence could not be read".to_string()),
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
        }),
    }
}

/// Build the P9.3 run-detail projection from durable records. One builder
/// feeds `run_view` and the roster; `include_validation` is the depth gate
/// (run_view: true, roster hot path: false). `session_workspace_root` lets the
/// roster pass the value it already loaded; `None` makes the builder read it.
pub(crate) fn build_run_detail_projection(
    paths: &CodeDwellerPaths,
    run: &crate::sessions::AgentRun,
    run_session_id: &str,
    session_workspace_root: Option<&str>,
    include_validation: bool,
) -> RunDetailProjection {
    let meta_result = load_meta(paths, run_session_id);
    let meta_unreadable = meta_result.is_err();
    let meta = meta_result.unwrap_or(None);
    let session_root = match session_workspace_root {
        Some(root) => Some(root.to_string()),
        None => crate::sessions::session_workspace_root(paths, run_session_id)
            .ok()
            .flatten(),
    };

    let capability = capability_projection(run);
    let workspace = workspace_projection(
        meta.as_ref(),
        meta_unreadable,
        run,
        session_root.as_deref(),
    );
    let result = result_projection(paths, run_session_id, run);
    let execution = meta.as_ref().and_then(|meta| execution_projection(meta, run));
    let validation = if include_validation {
        validation_projection(paths, run_session_id, session_root.as_deref())
    } else {
        None
    };

    let cleanup_retryable = meta
        .as_ref()
        .and_then(|meta| meta.cleanup.as_ref())
        .is_some_and(|cleanup| {
            cleanup.status == CleanupStatus::Failed
                && cleanup
                    .failure
                    .as_ref()
                    .is_some_and(|failure| failure.retryable)
        });
    let fallout_unresolved = fallout_projection(paths, run_session_id, run)
        .is_some_and(|fallout| {
            fallout.disposition
                == crate::worker_results::WorkerResultFalloutDisposition::Unresolved
        });
    let materialize_retained_candidate = result
        .disposition
        .as_ref()
        .is_some_and(|disposition| {
            matches!(disposition.review.as_str(), "accepted" | "pending_review")
                && disposition.retained == "pending"
                && matches!(disposition.git.as_str(), "accepted" | "not_applicable")
                && !fallout_unresolved
        })
        && result
            .retained
            .as_ref()
            .is_some_and(|retained| retained.count > 0);
    let materialize_retained = materialize_retained_candidate
        && result.latest_revision.is_some_and(|revision| {
            crate::worker_results::WorkerResultStore::load_metadata(
                paths,
                run_session_id,
                revision,
            )
            .ok()
            .is_some_and(|record| worker_result_authority_mismatch(run, &record).is_none())
        });
    let prepare_environment = meta
        .as_ref()
        .and_then(|meta| meta.environment.as_ref())
        .is_some_and(|environment| {
            matches!(
                environment.state,
                crate::worker_environment::EnvironmentState::Blocked
                    | crate::worker_environment::EnvironmentState::Failed
            )
        });
    let run_validation = meta.is_some()
        && matches!(
            run.status,
            crate::sessions::RunStatus::ReadyForReview
                | crate::sessions::RunStatus::Stopped
                | crate::sessions::RunStatus::WaitingForParent
        );

    RunDetailProjection {
        capability,
        workspace,
        result,
        execution,
        validation,
        actions: RunActionAvailabilityProjection {
            retry_cleanup: cleanup_retryable,
            resolve_fallout: fallout_unresolved,
            materialize_retained,
            prepare_environment,
            run_validation,
        },
    }
}

/// Compact JSON summary of a run's workspace for the run view / roster.
pub(crate) fn workspace_summary(paths: &CodeDwellerPaths, run_id: &str) -> Option<serde_json::Value> {
    let meta = load_meta(paths, run_id).ok()??;
    Some(serde_json::json!({
        "state": meta.state.as_str(),
        "worktreePath": meta.worktree_path,
        "routedRoot": worker_routed_root(&meta),
        "workspaceRoot": meta.workspace_root,
        "repoRoot": meta.repo_root,
        "parentBranch": meta.parent_branch,
        "conflictPaths": meta.conflict.as_ref().map(|c| c.paths.clone()),
        "integratedCommit": meta.integrated_commit,
        "baselineCommit": meta.baseline_commit,
        "cleanup": serde_json::to_value(cleanup_projection(&meta)).unwrap_or(serde_json::Value::Null),
        // P2/P4 context projections. Legacy records (no placement) report
        // "unknown": absence is never rendered as readiness. A real
        // environment record (P4) reports its own state; new records without
        // one report "unprepared".
        "environmentState": match &meta.environment {
            Some(record) => serde_json::json!(record.state),
            None => if meta.placement.is_some() { serde_json::json!("unprepared") } else { serde_json::json!("unknown") },
        },
        // Containment is unknown until the assessment (P3) is wired to the
        // gate; never "ready". P3's verdict keeps this false for now.
        "executionCapability": "unknown",
        "environment": meta.environment,
        "projectId": meta.project_id,
    }))
}

/// P1 minimal cleanup projection: absent on legacy records reads as
/// "not requested", never as removed. P9.1 extends the exposed truth with the
/// durable disposal authorization; the full field rationale lives on
/// [`CleanupProjection`].
fn cleanup_projection(meta: &WorkerWorkspaceMeta) -> CleanupProjection {
    match &meta.cleanup {
        None => CleanupProjection {
            status: CleanupProjectionStatus::NotRequested,
            failure: None,
            attempts: 0,
            last_attempt_at: None,
            disposal_reason: None,
            result_revision: None,
        },
        Some(record) => CleanupProjection {
            status: match record.status {
                CleanupStatus::Pending => CleanupProjectionStatus::Pending,
                CleanupStatus::Failed => CleanupProjectionStatus::Failed,
                CleanupStatus::Removed => CleanupProjectionStatus::Removed,
            },
            failure: record.failure.clone(),
            attempts: record.attempts,
            last_attempt_at: record.last_attempt_at.clone(),
            disposal_reason: record.disposal_reason,
            result_revision: record.result_revision,
        },
    }
}

fn cleanup_failure_category(failure: &crate::worker_filesystem::RemovalFailure) -> CleanupFailureCategory {
    use crate::worker_filesystem::RemovalFailure;
    match failure {
        RemovalFailure::NotFound => CleanupFailureCategory::Filesystem,
        RemovalFailure::Locked(_) => CleanupFailureCategory::Locked,
        RemovalFailure::PermissionDenied(_) => CleanupFailureCategory::Filesystem,
        RemovalFailure::AmbiguousOwnership(_) => CleanupFailureCategory::AmbiguousOwnership,
        RemovalFailure::Io(_) => CleanupFailureCategory::Filesystem,
    }
}

/// Record one release attempt durably on the meta. Callers persist.
fn record_cleanup(meta: &mut WorkerWorkspaceMeta, outcome: &CleanupOutcome) {
    let record = meta.cleanup.get_or_insert_with(CleanupRecord::default);
    record.attempts = record.attempts.saturating_add(1);
    record.last_attempt_at = Some(now_stamp());
    if outcome.removed {
        record.status = CleanupStatus::Removed;
        record.failure = None;
        // The episode is complete: a later leftover must be verified again,
        // never skipped because THIS directory once proved to be owned.
        record.verified_ownership = false;
        record.verified_path_identity = None;
    } else {
        record.status = CleanupStatus::Failed;
        record.failure = outcome.failure.clone();
    }
}

fn validate_cleanup_authorization(
    paths: &CodeDwellerPaths,
    run_id: &str,
    disposal: DisposalReason,
    result_revision: Option<u32>,
) -> CommandResult<()> {
    if disposal == DisposalReason::AbandonedPreparation {
        if result_revision.is_some() {
            return Err(CommandError::SessionFailed(
                "abandoned preparation cleanup cannot be authorized by a Worker Result"
                    .to_string(),
            ));
        }
        return Ok(());
    }

    let run = sessions::read_agent_run(paths, run_id)?.ok_or_else(|| {
        CommandError::SessionFailed(format!(
            "cannot prove cleanup authorization for missing delegated run {run_id}"
        ))
    })?;
    let Some(lease) = run.capability_lease.as_ref() else {
        if result_revision.is_some() {
            return Err(CommandError::SessionFailed(format!(
                "legacy run {run_id} cannot use a P6.5 Worker Result cleanup authorization"
            )));
        }
        return Ok(());
    };
    let revision = result_revision.ok_or_else(|| {
        CommandError::SessionFailed(format!(
            "run {run_id} cleanup requires a specific immutable Worker Result revision"
        ))
    })?;
    let result = crate::worker_results::WorkerResultStore::load(paths, run_id, revision)
        .map_err(|error| {
            CommandError::SessionFailed(format!(
                "load cleanup Worker Result {revision} for run {run_id}: {error}"
            ))
        })?;
    if result.capability_lease_revision != lease.revision {
        return Err(CommandError::SessionFailed(format!(
            "Worker Result {revision} belongs to capability lease revision {}, but run {run_id} is on revision {}",
            result.capability_lease_revision, lease.revision
        )));
    }
    let target = run.target_binding.as_ref().ok_or_else(|| {
        CommandError::SessionFailed(format!(
            "run {run_id} has a capability lease but no bound target"
        ))
    })?;
    if result.target.effective_workspace_root != target.effective_workspace_root
        || result.target.repository_root != target.repository_root
        || result.target.selected_relative_scope != target.selected_relative_scope
        || result.target.project_id != target.project_id
    {
        return Err(CommandError::SessionFailed(format!(
            "Worker Result {revision} target identity does not match run {run_id}"
        )));
    }

    let eligible = match disposal {
        DisposalReason::AcceptedResult => {
            let selected = if run.status == crate::sessions::RunStatus::TakenOver {
                run.takeover_result_revision
            } else {
                run.review_result_revision
            };
            if selected != Some(revision) {
                return Err(CommandError::SessionFailed(format!(
                    "run {run_id} selected Worker Result {selected:?}, not cleanup revision {revision}"
                )));
            }
            crate::worker_results::WorkerResultStore::accepted_result_cleanup_eligible(
                paths, run_id, revision,
            )
        }
        DisposalReason::ExplicitDiscard => {
            crate::worker_results::WorkerResultStore::discarded_result_cleanup_eligible(
                paths, run_id, revision,
            )
        }
        DisposalReason::AbandonedPreparation => unreachable!(),
    }
    .map_err(|error| {
        CommandError::SessionFailed(format!(
            "verify Worker Result {revision} cleanup disposition for run {run_id}: {error}"
        ))
    })?;
    if !eligible {
        return Err(CommandError::SessionFailed(format!(
            "Worker Result {revision} does not authorize {:?} cleanup for run {run_id}",
            disposal
        )));
    }
    Ok(())
}

/// Open a fresh cleanup episode while preserving a failed attempt's verified
/// ownership: a locked-tree retry must not re-require a `.git` marker that
/// earlier deletion steps may already have removed. The disposal reason and
/// exact result revision are part of the durable episode and cannot change on
/// retry. A completed episode (Removed) always starts over.
fn begin_cleanup_episode(
    meta: &mut WorkerWorkspaceMeta,
    disposal: DisposalReason,
    result_revision: Option<u32>,
) -> CommandResult<()> {
    let record = meta.cleanup.get_or_insert_with(CleanupRecord::default);
    if record.status == CleanupStatus::Removed {
        *record = CleanupRecord::default();
    } else if record.disposal_reason.is_none()
        && record.result_revision.is_none()
        && (record.attempts > 0 || record.verified_ownership)
    {
        return Err(CommandError::SessionFailed(
            "existing cleanup attempt has no durable Worker Result authorization; retain for recovery"
                .to_string(),
        ));
    }
    if let Some(existing) = record.disposal_reason {
        if existing != disposal || record.result_revision != result_revision {
            return Err(CommandError::SessionFailed(format!(
                "cleanup retry authorization changed from {:?}/{:?} to {:?}/{:?}",
                existing, record.result_revision, disposal, result_revision
            )));
        }
    }
    record.disposal_reason = Some(disposal);
    record.result_revision = result_revision;
    record.status = CleanupStatus::Pending;
    record.failure = None;
    Ok(())
}

/// The physical destruction half of a release. Pure checked operations: the
/// checkout is deleted exactly once — by the no-follow filesystem primitive,
/// after a one-time ownership verification that is durably remembered so a
/// locked-tree retry (whose `.git` marker may already be gone) still
/// converges. Refs are deleted ONLY after the checkout is verifiably gone.
/// An unverified path is never touched.
fn destroy_workspace_physical(
    paths: &CodeDwellerPaths,
    meta: &mut WorkerWorkspaceMeta,
) -> CleanupOutcome {
    // 0. No workspace is destroyed while an execution owner for this run is
    //    still unsettled. A queued/launching owner, a process verified still
    //    alive, or an unverifiable record each block deletion with a truthful,
    //    retryable failure; a verifiably-dead owner is settled inline so the
    //    retry converges (restart reconciliation is the boot-time equivalent).
    if let Err(reason) = crate::worker_execution::settle_run_execution_owners_for_destructive_cleanup(
        paths,
        &meta.run_session_id,
    ) {
        return CleanupOutcome::failed(
            CleanupFailureCategory::OwnedExecutionActive,
            reason,
            true,
        );
    }
    // The stable sandbox account's ordinary-access ACE is shared lifecycle
    // authority, not disposable path metadata. Contract this run's durable
    // holder BEFORE the private checkout can disappear; once the directory is
    // removed its physical identity can no longer prove which ACE Code
    // Dweller owned. A failed contraction blocks deletion fail-closed.
    if let Err(reason) = crate::sandbox_account::release_all_sandbox_ordinary_access_for_owner(
        &paths.data_root,
        &meta.run_session_id,
    ) {
        return CleanupOutcome::failed(
            CleanupFailureCategory::Verification,
            format!(
                "sandbox ordinary-access contraction must verify before workspace deletion: {reason}"
            ),
            true,
        );
    }
    let repo = std::path::PathBuf::from(&meta.repo_root);
    let checkout = std::path::PathBuf::from(&meta.worktree_path);
    let verified = meta
        .cleanup
        .as_ref()
        .map(|record| record.verified_ownership)
        .unwrap_or(false);

    // 1. Ownership verification BEFORE the first deletion (spec §18.2 step 5).
    //    Once verified, the proof persists only for the SAME physical root
    //    instance. A path recreated between retries must never inherit delete
    //    authority from the old directory.
    if checkout.exists() {
        if verified {
            let expected_identity = meta
                .cleanup
                .as_ref()
                .and_then(|record| record.verified_path_identity.as_deref());
            let Some(expected_identity) = expected_identity else {
                return CleanupOutcome::failed(
                    CleanupFailureCategory::AmbiguousOwnership,
                    "cleanup ownership was recorded by a legacy build without a physical directory identity; retain the workspace for explicit recovery"
                        .to_string(),
                    false,
                );
            };
            let current_identity = match crate::worker_filesystem::directory_instance_identity(&checkout) {
                Ok(identity) => identity,
                Err(failure) => {
                    return CleanupOutcome::failed(
                        CleanupFailureCategory::AmbiguousOwnership,
                        failure.detail(),
                        false,
                    )
                }
            };
            if current_identity != expected_identity {
                return CleanupOutcome::failed(
                    CleanupFailureCategory::AmbiguousOwnership,
                    format!(
                        "worker checkout {} was replaced by a different directory instance after cleanup ownership was verified; refusing to delete it",
                        checkout.display()
                    ),
                    false,
                );
            }
        } else {
            if let Err(failure) = crate::worker_filesystem::verify_worktree_owner(
                &repo,
                &checkout,
                &meta.run_session_id,
            ) {
                return CleanupOutcome::failed(
                    CleanupFailureCategory::AmbiguousOwnership,
                    failure.detail(),
                    false,
                );
            }
            let path_identity = match crate::worker_filesystem::directory_instance_identity(&checkout) {
                Ok(identity) => identity,
                Err(failure) => {
                    return CleanupOutcome::failed(
                        CleanupFailureCategory::AmbiguousOwnership,
                        failure.detail(),
                        false,
                    )
                }
            };
            if let Some(record) = meta.cleanup.as_mut() {
                record.verified_ownership = true;
                record.verified_path_identity = Some(path_identity);
            }
        }
    }

    // 2. Physical checkout removal by the no-follow primitive: links are
    // removed as entries, external targets are never traversed, and physical
    // truth decides success — a successful Git metadata operation is not
    // evidence the checkout is gone.
    if checkout.exists() {
        match crate::worker_filesystem::remove_tree_no_follow(&checkout) {
            Ok(()) => {}
            Err(crate::worker_filesystem::RemovalFailure::NotFound) => {}
            Err(failure) => {
                return CleanupOutcome::failed(
                    cleanup_failure_category(&failure),
                    format!(
                        "worker checkout {} could not be removed: {}",
                        checkout.display(),
                        failure.detail()
                    ),
                    failure.retryable(),
                );
            }
        }
        if checkout.exists() {
            return CleanupOutcome::failed(
                CleanupFailureCategory::Locked,
                format!(
                    "worker checkout {} still exists after removal attempts",
                    checkout.display()
                ),
                true,
            );
        }
    }

    // 3. Refs are deleted only after physical deletion succeeded, or when no
    // checkout ever existed to verify (plan P1 item 7).
    for ref_name in [meta.worker_ref.as_str(), meta.baseline_ref.as_str()] {
        if let Err(error) = git(&repo, &["update-ref", "-d", ref_name]) {
            return CleanupOutcome::failed(
                CleanupFailureCategory::GitMetadata,
                format!("delete internal ref {ref_name}: {error}"),
                true,
            );
        }
    }
    // 4. The worktree admin entry is stale now that the directory is gone;
    // prune clears it. Failure is a checked, retryable outcome.
    if let Err(error) = git(&repo, &["worktree", "prune"]) {
        return CleanupOutcome::failed(
            CleanupFailureCategory::GitMetadata,
            format!("prune worktree administration: {error}"),
            true,
        );
    }

    // 5. Owned scratch files next to the metadata.
    let base_dir = meta_dir(paths, &meta.run_session_id);
    for name in ["baseline.index", "worker.index"] {
        match fs::remove_file(base_dir.join(name)) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return CleanupOutcome::failed(
                    CleanupFailureCategory::Filesystem,
                    format!("remove scratch {name}: {error}"),
                    true,
                );
            }
        }
    }
    CleanupOutcome::removed()
}

/// Destroy a worker workspace after a checked disposal precondition (spec
/// §18.2). `Ok` means the ATTEMPT was legitimate — `CleanupOutcome.failure`
/// carries the truth about physical removal, and callers must surface it
/// separately from any successful acceptance. The cleanup intent is durably
/// marked BEFORE the first deletion so a crash can never make the removal
/// invisible.
pub(crate) fn release_worker_workspace_with_result(
    paths: &CodeDwellerPaths,
    run_id: &str,
    disposal: DisposalReason,
    result_revision: Option<u32>,
) -> CommandResult<CleanupOutcome> {
    validate_run_id(run_id)?;
    if crate::worker_environment::preparation_active(run_id) {
        let _ = crate::worker_environment::request_preparation_cancellation(run_id);
        return Err(CommandError::SessionFailed(
            "worker environment preparation is still active; cleanup was cancelled and must be retried after it stops"
                .to_string(),
        ));
    }
    let Some(mut meta) = load_meta(paths, run_id).map_err(CommandError::SessionFailed)? else {
        // Shared/workspaceless owners have no private checkout to destroy, but
        // F3 may have provisioned an owner-specific containment SID/ACE set for
        // their execution backend. Cleanup must settle this run's durable
        // process ownership and revoke only that owner's grants; Main and
        // sibling members of the shared workspace have distinct identities.
        validate_cleanup_authorization(paths, run_id, disposal, result_revision)?;
        crate::worker_execution::settle_run_execution_owners_for_destructive_cleanup(paths, run_id)
            .map_err(|error| {
                CommandError::SessionFailed(format!(
                    "shared execution ownership must settle before cleanup: {error}"
                ))
            })?;
        crate::sandbox_account::release_all_sandbox_ordinary_access_for_owner(
            &paths.data_root,
            run_id,
        )
        .map_err(|error| {
            CommandError::SessionFailed(format!(
                "shared sandbox ordinary access must contract before cleanup: {error}"
            ))
        })?;
        crate::worker_execution::revoke_worker_containment_identity(paths, run_id)
            .map_err(CommandError::SessionFailed)?;
        return Ok(CleanupOutcome::removed());
    };
    if meta.state == WorkspaceState::Released {
        // Tombstone: only the already-authorized cleanup episode may continue.
        // A later caller cannot replace its reason/result revision.
        return finalize_released_leftovers(paths, &mut meta, None);
    }
    // A journal mid-flight owns the integration outcome; never destroy it.
    if meta.state == WorkspaceState::Integrating {
        return Err(CommandError::SessionFailed(
            "worker workspace is mid-integration; resolve its transaction before disposal"
                .to_string(),
        ));
    }
    match disposal {
        DisposalReason::AcceptedResult if meta.state != WorkspaceState::Integrated => {
            return Err(CommandError::SessionFailed(
                "worker workspace still holds unaccepted work; integrate it or explicitly authorize permanent deletion"
                    .to_string(),
            ));
        }
        DisposalReason::ExplicitDiscard if meta.state == WorkspaceState::Active => {
            // Uncertain: a worker may still be using the checkout. Refuse
            // rather than destroy an uncertain path.
            return Err(CommandError::SessionFailed(
                "worker workspace is active; stop the run before permanent deletion".to_string(),
            ));
        }
        DisposalReason::AbandonedPreparation if meta.state != WorkspaceState::Stopped => {
            return Err(CommandError::SessionFailed(format!(
                "unactivated transition workspace must be stopped before rollback; state is {:?}",
                meta.state
            )));
        }
        _ => {}
    }
    validate_cleanup_authorization(paths, run_id, disposal, result_revision)?;
    let _mutation_lease = acquire_workspace_mutation_lease_for_checkout(&meta.worktree_path);
    // Durable cleanup intent, before anything is deleted. A failed attempt's
    // verified ownership carries into the retry; a completed episode starts
    // fresh.
    begin_cleanup_episode(&mut meta, disposal, result_revision)?;
    save_meta(paths, &meta).map_err(|error| {
        CommandError::SessionFailed(format!("record cleanup intent: {error}"))
    })?;
    let outcome = destroy_workspace_physical(paths, &mut meta);
    record_cleanup(&mut meta, &outcome);
    if outcome.removed {
        meta.state = WorkspaceState::Released;
    }
    save_meta(paths, &meta).map_err(|error| {
        CommandError::SessionFailed(format!("record workspace release: {error}"))
    })?;
    Ok(outcome)
}

/// Compatibility entry point for legacy/pre-P6.5 callers. Passing no immutable
/// result revision is intentionally rejected by the strict authorization gate
/// for any P6.5+ run, so this wrapper cannot bypass Worker Result cleanup proof.
///
/// Legacy test fixture: production callers use
/// [`release_worker_workspace_with_result`].
#[cfg(test)]
pub(crate) fn release_worker_workspace(
    paths: &CodeDwellerPaths,
    run_id: &str,
    disposal: DisposalReason,
) -> CommandResult<CleanupOutcome> {
    release_worker_workspace_with_result(paths, run_id, disposal, None)
}

/// Remove a private checkout that was provisioned for a capability transition
/// but never became the run's active route. Successful cleanup removes the
/// tombstone too so the same AgentRun may retry preparation with the same id.
pub(crate) fn discard_prepared_transition_workspace(
    paths: &CodeDwellerPaths,
    run_id: &str,
) -> CommandResult<()> {
    let Some(meta) = load_meta(paths, run_id).map_err(CommandError::SessionFailed)? else {
        return Ok(());
    };
    if meta.state != WorkspaceState::Stopped
        || meta.integrated_commit.is_some()
        || meta.integration.is_some()
    {
        return Err(CommandError::SessionFailed(format!(
            "run {run_id} workspace is not an unactivated stopped transition preparation"
        )));
    }
    let outcome = release_worker_workspace_with_result(
        paths,
        run_id,
        DisposalReason::AbandonedPreparation,
        None,
    )?;
    if !outcome.removed {
        let detail = outcome
            .failure
            .as_ref()
            .map(|failure| failure.detail.clone())
            .unwrap_or_else(|| "physical cleanup did not complete".to_string());
        return Err(CommandError::SessionFailed(format!(
            "rollback of transition workspace {run_id} is incomplete: {detail}"
        )));
    }
    let dir = meta_dir(paths, run_id);
    let file = meta_file_path(paths, run_id);
    match fs::remove_file(&file) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(CommandError::SessionFailed(format!(
                "remove transition workspace tombstone: {error}"
            )))
        }
    }
    match fs::remove_dir(&dir) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(CommandError::SessionFailed(format!(
                "remove transition workspace directory: {error}"
            )))
        }
    }
    Ok(())
}

/// A tombstone whose checkout/refs still exist means an earlier release never
/// finished. Retry the checked destruction; ambiguity quarantines instead of
/// deleting.
fn finalize_released_leftovers(
    paths: &CodeDwellerPaths,
    meta: &mut WorkerWorkspaceMeta,
    requested_authorization: Option<(DisposalReason, Option<u32>)>,
) -> CommandResult<CleanupOutcome> {
    let (disposal, result_revision) = match meta.cleanup.as_ref() {
        Some(cleanup) => match cleanup.disposal_reason {
            Some(reason) => (reason, cleanup.result_revision),
            None => {
                let run = sessions::read_agent_run(paths, &meta.run_session_id)?;
                if run.as_ref().is_some_and(|run| run.capability_lease.is_some()) {
                    return Err(CommandError::SessionFailed(format!(
                        "released workspace {} has no durable Worker Result cleanup authorization; retain for recovery",
                        meta.run_session_id
                    )));
                }
                // Legacy pre-P6.5 cleanup records did not persist the reason.
                (DisposalReason::AcceptedResult, None)
            }
        },
        None => {
            let run = sessions::read_agent_run(paths, &meta.run_session_id)?;
            if run.as_ref().is_some_and(|run| run.capability_lease.is_some()) {
                return Err(CommandError::SessionFailed(format!(
                    "released workspace {} has no cleanup authorization record; retain for recovery",
                    meta.run_session_id
                )));
            }
            (DisposalReason::AcceptedResult, None)
        }
    };
    if let Some((requested_reason, requested_revision)) = requested_authorization {
        if requested_reason != disposal || requested_revision != result_revision {
            return Err(CommandError::SessionFailed(format!(
                "cleanup retry authorization changed from {:?}/{:?} to {:?}/{:?}",
                disposal, result_revision, requested_reason, requested_revision
            )));
        }
    }
    validate_cleanup_authorization(paths, &meta.run_session_id, disposal, result_revision)?;
    let repo = std::path::PathBuf::from(&meta.repo_root);
    let checkout = std::path::PathBuf::from(&meta.worktree_path);
    let refs_left = resolve_ref(&repo, &meta.worker_ref).is_some()
        || resolve_ref(&repo, &meta.baseline_ref).is_some();
    if !checkout.exists() && !refs_left {
        return Ok(CleanupOutcome::removed());
    }
    begin_cleanup_episode(meta, disposal, result_revision)?;
    let outcome = destroy_workspace_physical(paths, meta);
    record_cleanup(meta, &outcome);
    save_meta(paths, meta)
        .map_err(|error| CommandError::SessionFailed(format!("record cleanup retry: {error}")))?;
    Ok(outcome)
}

/// Move a workspace directory whose run id disagrees with its metadata out of
/// the live namespace, so it can never be associated with another run.
fn quarantine_workspaces_dir(root: &std::path::Path, dir: &std::path::Path, name: &str) {
    let target = root.join(format!("orphan-{name}-{}", now_stamp().replace(':', "")));
    let _ = fs::rename(dir, target);
}

/// Takeover custody: final durable snapshot of the worker checkout, then the
/// workspace is frozen as TakenOver. The worker can never resume under this
/// identity (RunStatus::TakenOver is terminal); custody moves to the parent.
pub(crate) fn takeover_worker_workspace(
    paths: &CodeDwellerPaths,
    run_id: &str,
) -> CommandResult<()> {
    let Some(mut meta) = load_meta(paths, run_id).map_err(CommandError::SessionFailed)? else {
        return Ok(()); // legacy shared-root run: nothing to transfer
    };
    if matches!(
        meta.state,
        WorkspaceState::Released
            | WorkspaceState::Integrated
            | WorkspaceState::TakenOver
    ) {
        return Err(CommandError::SessionFailed(format!(
            "workspace of run {run_id} is {:?}; it cannot be taken over",
            meta.state
        )));
    }
    // Every byte of worker-owned state must survive the identity freeze.
    // Snapshot FIRST: a failure here leaves the run and its workspace fully
    // retryable — nothing was frozen, no custody was claimed.
    commit_worker_state(paths, &meta).map_err(|error| {
        CommandError::SessionFailed(format!("takeover workspace snapshot failed: {error}"))
    })?;
    meta.state = WorkspaceState::TakenOver;
    meta.conflict = None;
    save_meta(paths, &meta).map_err(CommandError::SessionFailed)
}

/// Takeover preflight: EVERYTHING that can reject a takeover without any side
/// effect runs here, before the run is frozen or the workspace snapshot is
/// taken. A rejection leaves the run exactly as it was — resumable,
/// reviewable, and with its workspace untouched.
pub(crate) fn takeover_preflight(
    paths: &CodeDwellerPaths,
    run_id: &str,
    parent_session_id: &str,
) -> CommandResult<()> {
    // Custody capacity: the parent chat must not already hold another run's
    // taken-over workspace. This check MUST happen before the run is frozen —
    // otherwise a rejected transfer would strand a permanently TakenOver run.
    if let Some(existing) = sessions::session_active_takeover_run_id(paths, parent_session_id)? {
        if existing != run_id {
            return Err(CommandError::SessionFailed(format!(
                "this chat already holds taken-over work from {existing}; complete or discard that takeover first"
            )));
        }
    }
    // Workspace must be in a state that can be taken over at all.
    if let Some(meta) = load_meta(paths, run_id).map_err(CommandError::SessionFailed)? {
        if matches!(
            meta.state,
            WorkspaceState::Released
                | WorkspaceState::Integrated
                | WorkspaceState::TakenOver
        ) {
            return Err(CommandError::SessionFailed(format!(
                "workspace of run {run_id} is {:?}; it cannot be taken over",
                meta.state
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
static FAIL_RESUME_WORKSPACE_FOR: std::sync::OnceLock<std::sync::Mutex<Option<String>>> =
    std::sync::OnceLock::new();

#[cfg(test)]
pub(crate) fn fail_resume_workspace_for_test(run_id: &str) {
    *FAIL_RESUME_WORKSPACE_FOR
        .get_or_init(Default::default)
        .lock()
        .unwrap() = Some(run_id.to_string());
}

/// Reactivate retained worker work before a new inference request can write.
pub(crate) fn resume_worker_workspace(paths: &CodeDwellerPaths, run_id: &str) -> CommandResult<()> {
    #[cfg(test)]
    if let Ok(mut fail_for) = FAIL_RESUME_WORKSPACE_FOR.get_or_init(Default::default).lock() {
        if fail_for.as_deref() == Some(run_id) {
            *fail_for = None;
            return Err(CommandError::SessionFailed(
                "injected workspace-resume failure".to_string(),
            ));
        }
    }
    let Some(mut meta) = load_meta(paths, run_id).map_err(CommandError::SessionFailed)? else {
        return Ok(());
    };
    if !matches!(meta.state, WorkspaceState::Stopped | WorkspaceState::Active
        | WorkspaceState::Correcting | WorkspaceState::ReadyForReview) {
        return Err(CommandError::SessionFailed(format!(
            "workspace of run {run_id} is {:?}; resolve its workspace transaction before resuming", meta.state)));
    }
    // Cleanup was durably marked in-flight (explicit disposal): the checkout
    // may already be partially removed and must not be resurrected.
    if matches!(&meta.cleanup, Some(record) if record.status == CleanupStatus::Pending) {
        return Err(CommandError::SessionFailed(format!(
            "workspace cleanup of run {run_id} is pending; the workspace cannot be resumed while its disposal is in flight")));
    }
    if !std::path::Path::new(&meta.worktree_path).is_dir() {
        return Err(CommandError::SessionFailed(format!("worker workspace missing for {run_id}; restart recovery or restore the checkout before resuming")));
    }
    meta.state = WorkspaceState::Active;
    save_meta(paths, &meta).map_err(CommandError::SessionFailed)
}

/// Pause: NO integration. The workspace and its refs are retained (the
/// only durable copy of the unaccepted worker work), with a final state
/// snapshot captured for audit.
pub(crate) fn stop_worker_workspace(
    paths: &CodeDwellerPaths,
    run_id: &str,
) -> CommandResult<()> {
    let Some(mut meta) = load_meta(paths, run_id).map_err(CommandError::SessionFailed)? else {
        return Ok(()); // legacy shared-root run
    };
    match meta.state {
        WorkspaceState::Stopped
        | WorkspaceState::TakenOver
        | WorkspaceState::Integrated
        | WorkspaceState::Released => return Ok(()),
        WorkspaceState::Active
        | WorkspaceState::Correcting
        | WorkspaceState::ReadyForReview => {}
        WorkspaceState::Integrating | WorkspaceState::Conflict => {
            return Err(CommandError::SessionFailed(format!(
                "workspace of run {run_id} is {:?}; finish its workspace transaction before pausing",
                meta.state
            )));
        }
    }
    let _ = commit_worker_state(paths, &meta);
    meta.state = WorkspaceState::Stopped;
    save_meta(paths, &meta).map_err(CommandError::SessionFailed)
}

/// Return taken-over workspace custody to the parent chat's own (selected)
/// workspace and clear the custody marker. Session-level host transaction
/// step shared by complete-takeover/discard-takeover AND boot recovery: the
/// routed takeover root is the authoritative comparison, and the parent is
/// restored to its exact ORIGINAL selected workspace (never the repo
/// top-level unless that was the selection).
pub(crate) fn finish_takeover_custody_restoration(
    paths: &CodeDwellerPaths,
    parent_session_id: &str,
    run_session_id: &str,
) -> CommandResult<()> {
    let parent_root = sessions::session_workspace_root(paths, parent_session_id)?;
    // Only restore when the parent currently routes into THIS run's workspace.
    // The routed takeover root (the delegated scope inside the checkout) is
    // the authoritative comparison — the bare worktreePath would miss every
    // nested takeover and strand the parent inside the worker checkout.
    if let Some(workspace) = crate::worker_workspace::workspace_summary(paths, run_session_id) {
        let takeover_root = workspace
            .get("routedRoot")
            .and_then(serde_json::Value::as_str)
            .filter(|root| !root.is_empty())
            .or_else(|| workspace.get("worktreePath").and_then(serde_json::Value::as_str))
            .unwrap_or_default();
        let parent_matches = parent_root
            .as_deref()
            .and_then(canonical_root_str)
            .zip(canonical_root_str(takeover_root))
            .map(|(a, b)| a == b)
            .unwrap_or(false);
        if parent_matches {
            // Restore the parent's exact SELECTED workspace (not the repo
            // top-level unless that really was the selection): the scope
            // split records both.
            let selected = workspace
                .get("workspaceRoot")
                .and_then(serde_json::Value::as_str)
                .filter(|root| !root.is_empty())
                .map(str::to_string)
                .or_else(|| {
                    workspace
                        .get("repoRoot")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_string)
                });
            sessions::set_session_workspace_root_raw(paths, parent_session_id, selected)?;
        }
    }
    sessions::set_session_active_takeover_run_id(paths, parent_session_id, None)
}

/// Boot recovery for the whole worker subsystem, in contract order.
///
/// Durable execution owners are reconciled FIRST, and the workspace pass is
/// GATED on that success: if the owner pass cannot complete at the STORE level
/// (unreadable store, enumeration or write failure), ownership evidence is
/// unsettled and nothing downstream can independently prove a cleanup safe —
/// so destructive workspace cleanup/recovery is deferred entirely to the next
/// successful boot pass. Individually corrupt owner records do NOT wedge that
/// gate: they are quarantined out of the live namespace (kept byte-for-byte
/// for audit) and reconciliation continues, so one malformed record can never
/// permanently block every worker's recovery. Quarantined evidence is still
/// UNRESOLVED evidence: `recover_all` independently defers destructive
/// cleanup while any of it exists, while always permitting safe
/// reconstruction. Startup itself is never blocked.
pub(crate) fn recover_all_workers(paths: &CodeDwellerPaths) {
    match crate::worker_execution::recover_all_execution_owners_after_restart(paths) {
        Ok(_) => match crate::sandbox_account::reconcile_sandbox_ordinary_access_after_restart(paths) {
            Ok(()) => recover_all(paths),
            Err(error) => {
                eprintln!(
                    "[worker-execution] sandbox ordinary-access restart reconciliation failed ({error}); \
                     workspace recovery is deferred this boot so no destructive cleanup can run \
                     while stable-account ACL ownership is unresolved"
                );
            }
        },
        Err(error) => {
            eprintln!(
                "[worker-execution] execution-owner restart reconciliation failed ({error:?}); \
                 workspace recovery is deferred this boot so no destructive cleanup can run \
                 before ownership evidence is settled"
            );
        }
    }
}

/// Boot-time reconciliation: every durable workspace record is brought back
/// into a usable state, or retired safely. Best-effort — a recovery problem
/// for one run never blocks the others or the app.
///
/// DESTRUCTIVE CLEANUP GATE: reconstruction (re-registering checkouts,
/// re-snapshotting, rebuilding lost checkouts) always runs, but the two
/// destruction sites — Released-tombstone finalization and the Integrated
/// release retry — are gated on settled execution-owner evidence. While
/// unresolved quarantined owner records exist (or the owner store cannot be
/// read), a quarantined record could belong to the very workspace about to
/// be destroyed, so only the non-destructive work proceeds this boot.
pub(crate) fn recover_all(paths: &CodeDwellerPaths) {
    let root = workspaces_root(paths);
    let Ok(entries) = fs::read_dir(&root) else {
        return;
    };
    let destructive_cleanup_allowed =
        match crate::worker_execution::has_unresolved_quarantined_owner_evidence(paths) {
            Ok(false) => true,
            Ok(true) => {
                eprintln!(
                    "[worker-workspace] destructive cleanup deferred: unresolved quarantined execution-owner evidence exists"
                );
                false
            }
            Err(error) => {
                eprintln!(
                    "[worker-workspace] destructive cleanup deferred: execution-owner evidence could not be read: {error}"
                );
                false
            }
        };
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let Ok(Some(mut meta)) = load_meta_at(&dir.join(META_FILE)) else {
            continue; // unreadable/corrupt: leave for audit, never guess
        };
        if meta.run_session_id != name || validate_run_id(&name).is_err() {
            quarantine_workspaces_dir(&root, &dir, &name);
            continue;
        }
        let repo = std::path::PathBuf::from(&meta.repo_root);
        // R10: reconcile interrupted environment preparation/publication
        // journals BEFORE anything else touches this workspace, so attempt-
        // owned state is classified/completed/rolled back and Prepared
        // claims are revalidated against real content.
        let _ = crate::worker_environment::reconcile_environment_state(paths, &name);
        if meta.state == WorkspaceState::Released {
            // A tombstone with leftovers means a release never finished:
            // finish it with the SAME checked destruction a live release
            // uses. An unverified path (identity check fails) is quarantined
            // for audit — old metadata never authorizes blind deletion.
            // GATED: unresolved quarantined owner evidence defers the
            // destruction (the tombstone stays and is retried on a later
            // boot); it never blocks the non-destructive work below.
            if !destructive_cleanup_allowed {
                continue;
            }
            let outcome = finalize_released_leftovers(paths, &mut meta, None).unwrap_or(CleanupOutcome {
                removed: false,
                failure: None,
            });
            if matches!(
                outcome.failure,
                Some(CleanupFailure { category: CleanupFailureCategory::AmbiguousOwnership, .. })
            ) {
                quarantine_workspaces_dir(&root, &dir, &name);
            }
            continue;
        }
        // The run session is gone. That alone is NOT proof the work is
        // disposable (spec §6 item 8): a crash or an interrupted deletion can
        // strand a session file while unaccepted work remains. Retain the
        // workspace for audit/recovery; only an explicit, verified disposal
        // destroys it.
        if !sessions::session_exists(paths, &name) {
            continue;
        }
        // Interrupted integration transaction: roll it forward (or safely
        // abort it) so the working tree converges before anything else.
        // Under the same per-repository lock a live accept would hold.
        {
            let _lock = match acquire_integration_lock(&meta.repo_root) {
                Ok(lock) => lock,
                Err(_) => continue,
            };
            let mut reconciled = meta.clone();
            match reconcile_integration(paths, &mut reconciled) {
                // Reconciliation persists every state change itself; `meta`
                // only mirrors the durable record for the checks below.
                Ok(_) => meta = reconciled,
                // The reconciliation surfaced a conflict/mismatch: the durable
                // state was recorded; leave for user resolution.
                Err(_) => {
                    drop(reconciled);
                    continue;
                }
            }
        }
        // Integration durably complete but the run lifecycle is pending (crash
        // between integration and finalization): finish the lifecycle. The
        // acceptance/finalize was user-authorized — the integration commit is
        // proof; a second integration must never run.
        if meta.state == WorkspaceState::Integrated {
            // FAIL-CLOSED release gating. Release is never the default: it
            // happens only after positively proving a valid durable lifecycle
            // state. Every failure path keeps the workspace fully intact so
            // the forbidden combination (run still finalizable + workspace
            // already Released) can never be produced by recovery.
            let release_revision = match sessions::read_agent_run(paths, &name) {
                Ok(Some(run)) => {
                    let selected_revision = if run.status == crate::sessions::RunStatus::TakenOver {
                        run.takeover_result_revision
                    } else {
                        run.review_result_revision
                    };
                    let result_allows_cleanup = match run.capability_lease.as_ref() {
                        None => true, // legacy pre-P6.5 lifecycle
                        Some(_) => selected_revision.is_some_and(|revision| {
                            crate::worker_results::WorkerResultStore::accepted_result_cleanup_eligible(
                                paths,
                                &name,
                                revision,
                            )
                            .unwrap_or(false)
                        }),
                    };
                    match run.status {
                    // Ordinary accept finalization: the run completes ONLY
                    // when the immutable result disposition proves every
                    // applicable portion accepted and the durable status write
                    // succeeds. Git integration by itself is no longer enough.
                    crate::sessions::RunStatus::ReadyForReview => {
                        result_allows_cleanup
                            && sessions::set_run_status(
                                paths,
                                &name,
                                crate::sessions::RunStatus::Completed,
                            )
                            .is_ok()
                    }
                    // Lifecycle already final; evidence is durable.
                    crate::sessions::RunStatus::Completed => result_allows_cleanup,
                    // RESIDUAL 3: complete-TAKEOVER finalization. Restore the
                    // parent's original selected workspace and clear custody
                    // BEFORE the release — otherwise a restart strands the
                    // parent routed into a deleted checkout. The worker stays
                    // permanently TakenOver; nothing re-integrates.
                    crate::sessions::RunStatus::TakenOver => {
                        result_allows_cleanup
                            && finish_takeover_custody_restoration(
                                paths,
                                &meta.parent_session_id,
                                &name,
                            )
                            .is_ok()
                    }
                    // Any other status (Stopped/Failed/Working/...) proves no
                    // safe finalization: never release.
                    _ => false,
                    }
                    .then_some(selected_revision)
                }
                // The run record cannot be proven: never release.
                _ => None,
            };
            if let Some(result_revision) = release_revision {
                // Recovery retry of the acceptance-authorized release. A
                // failed attempt is durably recorded on the meta (cleanup
                // status) and stays visible; ambiguous ownership is never
                // deleted. GATED on settled ownership evidence like every
                // other destructive boot cleanup.
                if !destructive_cleanup_allowed {
                    continue;
                }
                let _ = release_worker_workspace_with_result(
                    paths,
                    &name,
                    DisposalReason::AcceptedResult,
                    result_revision,
                );
            }
            continue;
        }
        let checkout = std::path::PathBuf::from(&meta.worktree_path);
        if checkout.exists() {
            // Re-register the checkout if its gitdir link broke; re-snapshot
            // if the head ref is missing.
            if git(&checkout, &["rev-parse", "--is-inside-work-tree"
            ])
            .map(|out| out.trim() != "true")
            .unwrap_or(true)
            {
                let _ = git(&repo, &["worktree", "repair", &meta.worktree_path]);
            }
            if let Err(failure) = crate::worker_filesystem::verify_worktree_owner(
                &repo,
                &checkout,
                &name,
            ) {
                let _ = crate::worker_execution::revoke_worker_containment_identity(paths, &name);
                eprintln!(
                    "[worker-workspace] workspace recovery blocked for {name}: recorded checkout ownership could not be proven: {}",
                    failure.detail()
                );
                continue;
            }
            if resolve_ref(&repo, &meta.worker_ref).is_none() {
                let _ = commit_worker_state(paths, &meta);
            }
            if crate::worker_execution::worker_containment_ready(
                paths,
                &name,
                &meta.worktree_path,
            )
            .unwrap_or(false)
                == false
            {
                if let Err(error) = crate::worker_execution::provision_worker_containment_identity(
                    paths,
                    &name,
                    std::slice::from_ref(&meta.worktree_path),
                ) {
                    eprintln!(
                        "[worker-workspace] containment recovery blocked for {name}: {error}"
                    );
                }
            }
        } else {
            // Checkout lost: the stale worktree administration entry would
            // block re-adding the same path; prune it (only affects entries
            // whose directory is missing), then rebuild from the newest
            // durable ref.
            let _ = git(&repo, &["worktree", "prune"]);
            let rebuild_at = resolve_ref(&repo, &meta.worker_ref)
                .or_else(|| resolve_ref(&repo, &meta.baseline_ref));
            if let Some(commit) = rebuild_at {
                if create_owned_worker_checkout(&repo, &checkout, &commit, &name).is_ok() {
                    let _ = crate::worker_execution::provision_worker_containment_identity(
                        paths,
                        &name,
                        std::slice::from_ref(&meta.worktree_path),
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::RunStatus;
    use tempfile::TempDir;

    fn paths_for(temp: &TempDir) -> CodeDwellerPaths {
        CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            temp.path().join("source"),
        )
    }

    fn sample_meta(run_id: &str) -> WorkerWorkspaceMeta {
        WorkerWorkspaceMeta {
            schema: META_SCHEMA,
            run_session_id: run_id.to_string(),
            parent_session_id: "sess-parent-1".to_string(),
            soul_id: "CODING".to_string(),
            display_name: "CODING 1".to_string(),
            objective: "Fix the ordering defect".to_string(),
            repo_root: r"E:\repo\root".to_string(),
            workspace_root: r"E:\repo\root".to_string(),
            workspace_relative: String::new(),
            parent_head_sha: Some("abc123".to_string()),
            parent_branch: Some("feature/foo".to_string()),
            parent_unborn: false,
            baseline_commit: "def456".to_string(),
            worker_ref: head_ref(run_id),
            baseline_ref: baseline_ref(run_id),
            worktree_path: r"E:\data\worker-workspaces\run-1\checkout".to_string(),
            state: WorkspaceState::Active,
            conflict: None,
            integrated_commit: None,
            integration: None,
            cleanup: None,
            project_id: None,
            placement: None,
            environment: None,
            created_at: now_stamp(),
            updated_at: now_stamp(),
        }
    }

    #[test]
    fn meta_roundtrips_through_disk() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let meta = sample_meta("sess-run-1");
        save_meta(&paths, &meta).unwrap();
        let loaded = load_meta(&paths, "sess-run-1").unwrap().unwrap();
        assert_eq!(loaded.run_session_id, "sess-run-1");
        assert_eq!(loaded.parent_branch.as_deref(), Some("feature/foo"));
        assert_eq!(loaded.state, WorkspaceState::Active);
        assert_eq!(loaded.baseline_ref, "refs/code-dweller/runs/sess-run-1/baseline");
        assert_eq!(loaded.worker_ref, "refs/code-dweller/runs/sess-run-1/head");
    }

    #[test]
    fn missing_meta_is_none_not_error() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        assert!(load_meta(&paths, "sess-absent").unwrap().is_none());
    }

    #[test]
    fn corrupt_meta_is_an_error_not_silent_none() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let dir = meta_dir(&paths, "sess-run-1");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(META_FILE), b"{ not json").unwrap();
        assert!(load_meta(&paths, "sess-run-1").is_err());
    }

    #[test]
    fn ref_names_are_namespaced_and_run_scoped() {
        assert_eq!(
            baseline_ref("sess-42"),
            "refs/code-dweller/runs/sess-42/baseline"
        );
        assert_eq!(head_ref("sess-42"), "refs/code-dweller/runs/sess-42/head");
    }

    #[test]
    fn run_ids_are_validated_before_they_become_paths_or_refs() {
        assert!(validate_run_id("sess-1721900000000").is_ok());
        assert!(validate_run_id("run_A-1").is_ok());
        assert!(validate_run_id("").is_err());
        assert!(validate_run_id("../escape").is_err());
        assert!(validate_run_id("with space").is_err());
        assert!(validate_run_id("-leading-dash").is_err());
    }

    #[test]
    fn integration_failure_messages_carry_paths_and_reasons() {
        let conflict = IntegrationFailure::Conflicted(vec!["src/a.ts".into(), "src/b.rs".into()]);
        assert!(conflict.message().contains("src/a.ts, src/b.rs"));
        assert!(conflict.message().contains("nothing was integrated"));

        let dirty = IntegrationFailure::DirtyCollision(vec!["App.tsx".into()]);
        assert!(dirty.message().contains("changed after the integration candidate was prepared"));
        assert!(dirty.message().contains("App.tsx"));
        assert!(dirty.message().contains("preserved"), "the worker delta must be promised: {dirty:?}");

        assert!(IntegrationFailure::Git("boom".into())
            .message()
            .contains("boom"));
    }

    #[test]
    fn workspace_states_serialize_as_snake_case() {
        let json = serde_json::to_value(WorkspaceState::ReadyForReview).unwrap();
        assert_eq!(json, serde_json::json!("ready_for_review"));
        let back: WorkspaceState = serde_json::from_value(json).unwrap();
        assert_eq!(back, WorkspaceState::ReadyForReview);
        assert_eq!(WorkspaceState::TakenOver.as_str(), "taken_over");
    }

    // ---- Section B: git plumbing helpers ----

    /// A real Git repo with one commit on `main`, for plumbing tests.
    fn git_init_repo(label: &str) -> (TempDir, PathBuf) {
        git_init_repo_on(label, "main")
    }

    fn git_init_repo_on(label: &str, branch: &str) -> (TempDir, PathBuf) {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join(label);
        std::fs::create_dir_all(&root).unwrap();
        run_git_assert(&root, &["init", "--initial-branch", branch]);
        run_git_assert(&root, &["config", "user.email", "test@example.com"]);
        run_git_assert(&root, &["config", "user.name", "Code Dweller Test"]);
        run_git_assert(&root, &["config", "commit.gpgsign", "false"]);
        run_git_assert(&root, &["config", "core.autocrlf", "false"]);
        (temp, root)
    }

    fn run_git_assert(root: &std::path::Path, args: &[&str]) -> String {
        let mut command = std::process::Command::new("git");
        command.arg("-C").arg(root).args(args);
        crate::windows_spawn::mark_no_window(&mut command);
        let output = command.output().expect("git runs");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).to_string()
    }

    fn write_file(root: &std::path::Path, rel: &str, content: &str) {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }

    fn commit_all(root: &std::path::Path, message: &str) -> String {
        run_git_assert(root, &["add", "-A"]);
        run_git_assert(root, &["commit", "-m", message]);
        run_git_assert(root, &["rev-parse", "HEAD"])
            .trim()
            .to_string()
    }

    /// Commit ONLY the named paths — the parent's other dirty work stays dirty.
    fn commit_paths(root: &std::path::Path, message: &str, paths: &[&str]) -> String {
        for path in paths {
            run_git_assert(root, &["add", "--", path]);
        }
        run_git_assert(root, &["commit", "-m", message]);
        run_git_assert(root, &["rev-parse", "HEAD"])
            .trim()
            .to_string()
    }

    #[test]
    fn git_helper_surfaces_stderr_and_success() {
        let (_temp, root) = git_init_repo("git-helper");
        assert_eq!(git(&root, &["rev-parse", "--is-inside-work-tree"]).unwrap().trim(), "true");
        let error = git(&root, &["rev-parse", "--verify", "definitely-not-a-ref"]).unwrap_err();
        assert!(!error.is_empty());
    }

    #[test]
    fn is_git_worktree_distinguishes_repos_from_plain_dirs() {
        let (temp, root) = git_init_repo("is-git");
        assert!(is_git_worktree(&root));
        let plain = temp.path().join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        assert!(!is_git_worktree(&plain));
    }

    // -- F2: workspace-scoped mutation domains (plan §4.4, §12 task 5) ------

    /// F2 required case 10 (FM-18/19/20/12): mutation coordination is keyed by
    /// the canonical physical workspace, not by run identity. Main and a
    /// shared child of the same checkout contend on ONE domain, two shared
    /// children share it, and separate private worktrees stay separate
    /// domains.
    #[test]
    fn f2_mutation_domains_are_workspace_scoped() {
        let temp = TempDir::new().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            temp.path().join("source"),
        );
        let (_repo_temp, repo) = git_init_repo_on("f2-domains", "main");
        run_git_assert(&repo, &["config", "user.email", "test@example.com"]);
        run_git_assert(&repo, &["config", "user.name", "Code Dweller Test"]);
        run_git_assert(&repo, &["config", "commit.gpgsign", "false"]);
        write_file(&repo, "base.txt", "base\n");
        commit_all(&repo, "initial");

        let parent = "sess-f2-domain-parent";
        sessions::ensure_session(&paths, parent, "Parent").unwrap();
        sessions::set_session_workspace_root_raw(
            &paths,
            parent,
            Some(repo.to_string_lossy().to_string()),
        )
        .unwrap();
        crate::workspace_assignment::update_session_workspace_policy(&paths, parent, 1, false, false)
            .unwrap();
        let binding = crate::workspace_assignment::bind_session_for_project_operation(
            &paths,
            parent,
            None,
            crate::workspace_assignment::ProjectOperation::Delegation,
        )
        .unwrap()
        .unwrap();

        // Shared child A: mutating delegation recorded on the parent workspace.
        let child_a = {
            let target =
                resolve_run_target_binding(&repo.to_string_lossy(), None).unwrap();
            let lease = crate::sessions::RunCapabilityLease {
                schema_version: crate::sessions::RUN_CAPABILITY_LEASE_SCHEMA_VERSION,
                revision: 1,
                requested_profile: "edit".to_string(),
                requested_requirements: vec!["source_write".to_string()],
                spawn_tool_ceiling: Vec::new(),
                authority_summary: vec!["source_write".to_string()],
                workspace_requirement: crate::sessions::RunWorkspaceRequirement::SharedProjectReadWrite,
                matrix_fingerprint: "f2-test".to_string(),
                manifest_fingerprint_at_revision: "f2-test".to_string(),
                pending_artifact_ref: String::new(),
                created_at: "2026-09-13T00:00:00+00:00".to_string(),
            };
            let run = sessions::create_run_session_with_authority(
                &paths,
                parent,
                "CODING",
                "shared child a",
                Some(crate::sessions::RunCreationAuthority { target, lease }),
            )
            .unwrap()
            .session_id()
            .to_string();
            let run_target = sessions::read_agent_run(&paths, &run)
                .unwrap()
                .unwrap()
                .target_binding
                .unwrap();
            crate::workspace_assignment::record_delegation_assignment(
                &paths,
                &run,
                &binding,
                crate::workspace_assignment::DelegationIsolationRequest::Omitted,
                &run_target,
                crate::sessions::RunWorkspaceRequirement::SharedProjectReadWrite,
                1,
            )
            .unwrap();
            run
        };

        // Shared child B on the same parent workspace.
        let child_b = {
            let target =
                resolve_run_target_binding(&repo.to_string_lossy(), None).unwrap();
            let lease = crate::sessions::RunCapabilityLease {
                schema_version: crate::sessions::RUN_CAPABILITY_LEASE_SCHEMA_VERSION,
                revision: 1,
                requested_profile: "edit".to_string(),
                requested_requirements: vec!["source_write".to_string()],
                spawn_tool_ceiling: Vec::new(),
                authority_summary: vec!["source_write".to_string()],
                workspace_requirement: crate::sessions::RunWorkspaceRequirement::SharedProjectReadWrite,
                matrix_fingerprint: "f2-test".to_string(),
                manifest_fingerprint_at_revision: "f2-test".to_string(),
                pending_artifact_ref: String::new(),
                created_at: "2026-09-13T00:00:00+00:00".to_string(),
            };
            let run = sessions::create_run_session_with_authority(
                &paths,
                parent,
                "CODING",
                "shared child b",
                Some(crate::sessions::RunCreationAuthority { target, lease }),
            )
            .unwrap()
            .session_id()
            .to_string();
            let run_target = sessions::read_agent_run(&paths, &run)
                .unwrap()
                .unwrap()
                .target_binding
                .unwrap();
            crate::workspace_assignment::record_delegation_assignment(
                &paths,
                &run,
                &binding,
                crate::workspace_assignment::DelegationIsolationRequest::Omitted,
                &run_target,
                crate::sessions::RunWorkspaceRequirement::SharedProjectReadWrite,
                1,
            )
            .unwrap();
            run
        };

        // A private child on the same parent: its own checkout, own domain.
        let private_child = {
            let target =
                resolve_run_target_binding(&repo.to_string_lossy(), None).unwrap();
            let lease = crate::sessions::RunCapabilityLease {
                schema_version: crate::sessions::RUN_CAPABILITY_LEASE_SCHEMA_VERSION,
                revision: 1,
                requested_profile: "edit".to_string(),
                requested_requirements: vec!["source_write".to_string()],
                spawn_tool_ceiling: Vec::new(),
                authority_summary: vec!["source_write".to_string()],
                workspace_requirement: crate::sessions::RunWorkspaceRequirement::Isolated,
                matrix_fingerprint: "f2-test".to_string(),
                manifest_fingerprint_at_revision: "f2-test".to_string(),
                pending_artifact_ref: String::new(),
                created_at: "2026-09-13T00:00:00+00:00".to_string(),
            };
            let run = sessions::create_run_session_with_authority(
                &paths,
                parent,
                "CODING",
                "private child",
                Some(crate::sessions::RunCreationAuthority { target, lease }),
            )
            .unwrap()
            .session_id()
            .to_string();
            let run_record = sessions::read_agent_run(&paths, &run).unwrap().unwrap();
            let run_target = run_record.target_binding.clone().unwrap();
            match prepare_for_run_bound(
                &paths,
                parent,
                &run,
                "CODING",
                run_record.display_name.as_str(),
                "private child",
                &run_target,
                crate::sessions::RunWorkspaceRequirement::Isolated,
            )
            .unwrap()
            {
                RunWorkspaceRouting::Isolated(_) => {}
                other => panic!("expected a private checkout, got {other:?}"),
            }
            run
        };

        let domain = |session_id: &str| {
            workspace_mutation_domain_for_session_without_fallback(&paths, session_id)
                .unwrap()
                .expect("the session has a workspace")
        };
        let main_domain = domain(parent);
        let a_domain = domain(&child_a);
        let b_domain = domain(&child_b);
        let private_domain = domain(&private_child);

        assert_eq!(
            main_domain, a_domain,
            "Main and its shared child contend on the same domain"
        );
        assert_eq!(
            a_domain, b_domain,
            "two shared children of the same checkout contend on the same domain"
        );
        assert_ne!(
            main_domain, private_domain,
            "a private child worktree is a distinct mutation domain"
        );
        assert_eq!(
            main_domain,
            workspace_mutation_domain_key(&repo.to_string_lossy()),
            "the shared domain is the physical checkout, not any run id"
        );

        // Same-domain contention: a held lease blocks another acquirer of the
        // SAME domain, exactly like the run-keyed lease it replaces.
        let lease_one = acquire_workspace_mutation_lease_for_domain(&main_domain);
        let key = main_domain.clone();
        let holder = std::thread::spawn(move || {
            acquire_workspace_mutation_lease_for_domain(&key)
        });
        std::thread::sleep(std::time::Duration::from_millis(150));
        assert!(
            !holder.is_finished(),
            "the same domain must be exclusive across owners"
        );
        drop(lease_one);
        let acquired = holder.join().unwrap();
        drop(acquired);
    }

    /// F2 required case 11: canonical aliases of one checkout (separator,
    /// case, trailing-slash differences on Windows) collapse onto ONE mutation
    /// domain, so they cannot accidentally acquire independent locks, while
    /// genuinely different checkouts stay distinct.
    #[test]
    fn f2_canonical_aliases_share_one_mutation_domain() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("AliasRepo");
        std::fs::create_dir_all(&repo).unwrap();

        let key = workspace_mutation_domain_key(&repo.to_string_lossy());
        if cfg!(windows) {
            let mixed_case = repo.to_string_lossy().to_uppercase();
            let forward = repo.to_string_lossy().replace("\\", "/");
            let trailing = format!("{}{}", repo.to_string_lossy(), "/");
            assert_eq!(workspace_mutation_domain_key(&mixed_case), key);
            assert_eq!(workspace_mutation_domain_key(&forward), key);
            assert_eq!(workspace_mutation_domain_key(&trailing), key);
        } else {
            assert_eq!(workspace_mutation_domain_key(&repo.to_string_lossy()), key);
        }

        let other = temp.path().join("OtherRepo");
        std::fs::create_dir_all(&other).unwrap();
        assert_ne!(
            workspace_mutation_domain_key(&other.to_string_lossy()),
            key,
            "a different checkout is a different domain"
        );
    }

    #[test]
    fn canonical_root_str_normalizes_equivalent_paths() {
        let (temp, root) = git_init_repo("canonical");
        let a = canonical_root_str(root.to_str().unwrap()).unwrap();
        let b = canonical_root_str(
            root.join(".")
                .join("sub")
                .join("..")
                .to_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(a, b);
        assert!(canonical_root_str("").is_none());
        let _ = temp;
    }

    #[test]
    fn temp_index_snapshot_includes_dirty_and_untracked_without_touching_real_index() {
        let (_temp, root) = git_init_repo("temp-index");
        write_file(&root, "src/app.ts", "line one\n");
        let head = commit_all(&root, "initial");

        // Parent dirty state: staged change + unstaged change + untracked file.
        write_file(&root, "src/app.ts", "line one edited\n");
        run_git_assert(&root, &["add", "src/app.ts"]);
        write_file(&root, "src/app.ts", "line one staged-then-edited\n");
        write_file(&root, "new-file.ts", "brand new\n");

        let index = root.join(".cd-snapshot.index");
        let tree = write_tree_from_worktree(&root, &index).unwrap();

        // The snapshot tree carries the parent-visible state.
        let ls = run_git_assert(&root, &["ls-tree", "-r", "--name-only", &tree]);
        assert!(ls.contains("src/app.ts"));
        assert!(ls.contains("new-file.ts"));
        let blob = run_git_assert(&root, &["show", &format!("{tree}:src/app.ts")]);
        assert_eq!(blob, "line one staged-then-edited\n");

        // The user's real index and HEAD are untouched.
        assert_eq!(run_git_assert(&root, &["rev-parse", "HEAD"]).trim(), head);
        let status = run_git_assert(&root, &["status", "--porcelain"]);
        assert!(status.contains("MM src/app.ts"));
        assert!(status.contains("?? new-file.ts"));
    }

    #[test]
    fn temp_index_respects_gitignore() {
        let (_temp, root) = git_init_repo("ignored");
        write_file(&root, "keep.ts", "keep\n");
        write_file(&root, ".gitignore", "build/\n*.log\n");
        commit_all(&root, "initial");
        write_file(&root, "build/out.js", "generated");
        write_file(&root, "debug.log", "noise");

        let index = root.join(".cd-snapshot.index");
        let tree = write_tree_from_worktree(&root, &index).unwrap();
        let ls = run_git_assert(&root, &["ls-tree", "-r", "--name-only", &tree]);
        assert!(ls.contains("keep.ts"));
        assert!(!ls.contains("build/out.js"));
        assert!(!ls.contains("debug.log"));
    }

    // P0 T-02 shape: ignore rules exclude UNTRACKED files only. A file that
    // was tracked before the rule appeared keeps contributing its current
    // disk content to the effective baseline tree.
    #[test]
    fn tracked_file_matching_a_later_ignore_rule_keeps_effective_content() {
        let (_temp, root) = git_init_repo("ignored-tracked");
        write_file(&root, "configs/settings.json", "{}\n");
        commit_all(&root, "initial");

        // The user later ignores the path, then edits the tracked file and
        // drops a genuinely ignored untracked file next to it.
        write_file(&root, ".gitignore", "configs/\n");
        write_file(&root, "configs/settings.json", "{\"dirty\": true}\n");
        write_file(&root, "configs/generated.tmp", "untracked noise\n");

        let index = root.join(".cd-snapshot.index");
        let tree = write_tree_from_worktree(&root, &index).unwrap();
        let ls = run_git_assert(&root, &["ls-tree", "-r", "--name-only", &tree]);
        assert!(
            ls.contains("configs/settings.json"),
            "tracked-but-ignored file must be captured: {ls}"
        );
        let blob = run_git_assert(&root, &["show", &format!("{tree}:configs/settings.json")]);
        assert_eq!(blob, "{\"dirty\": true}\n", "current disk content wins");
        assert!(
            !ls.contains("configs/generated.tmp"),
            "untracked ignored files stay excluded"
        );

        // Capture never touched the user's real index or HEAD.
        let staged = run_git_assert(&root, &["diff", "--cached", "--name-only"]);
        assert!(staged.is_empty(), "real index must be untouched: {staged:?}");
    }

    // P0 T-02 shape: staged deletion + on-disk recreation. The effective
    // (visible) state is what the worker inherits; the staged deletion alone
    // never erases a file the user can still see.
    #[test]
    fn staged_deletion_and_recreation_carries_visible_state() {
        let (_temp, root) = git_init_repo("staged-delete");
        write_file(&root, "gone.txt", "original\n");
        write_file(&root, "keep.txt", "keep\n");
        commit_all(&root, "initial");

        // Shape 1: deletion staged (disk + index), then recreated on disk.
        run_git_assert(&root, &["rm", "--quiet", "gone.txt"]);
        write_file(&root, "gone.txt", "recreated\n");
        // Shape 2: deletion staged but the file kept on disk, then edited.
        run_git_assert(&root, &["rm", "--cached", "--quiet", "keep.txt"]);
        write_file(&root, "keep.txt", "kept on disk\n");

        let index = root.join(".cd-snapshot.index");
        let tree = write_tree_from_worktree(&root, &index).unwrap();
        let gone = run_git_assert(&root, &["show", &format!("{tree}:gone.txt")]);
        assert_eq!(
            gone, "recreated\n",
            "recreated content must appear in the effective tree"
        );
        let keep = run_git_assert(&root, &["show", &format!("{tree}:keep.txt")]);
        assert_eq!(
            keep, "kept on disk\n",
            "visible (staged-deleted but present) content must win"
        );

        // The user's staged deletions are still pending; capture committed
        // and reset nothing.
        let staged = run_git_assert(&root, &["diff", "--cached", "--name-only"]);
        assert!(staged.contains("gone.txt") && staged.contains("keep.txt"), "{staged:?}");
        assert_eq!(
            run_git_assert(&root, &["diff", "--cached", "--name-status"])
                .lines()
                .filter(|line| line.starts_with('D'))
                .count(),
            2,
            "both staged deletions remain staged"
        );
    }

    #[test]
    fn p67_snapshot_excludes_wholly_untracked_nested_repo_and_keeps_ordinary_untracked_file() {
        let (temp, root) = git_init_repo("p67-untracked-nested");
        write_file(&root, "tracked.txt", "outer\n");
        commit_all(&root, "outer base");

        let nested = root.join("website-concept");
        std::fs::create_dir_all(&nested).unwrap();
        run_git_assert(&nested, &["init", "--initial-branch", "main"]);
        run_git_assert(&nested, &["config", "user.email", "test@example.com"]);
        run_git_assert(&nested, &["config", "user.name", "Nested Test"]);
        write_file(&nested, "inner.txt", "nested only\n");
        commit_all(&nested, "nested base");
        run_git_assert(&root, &["init", "--bare", "bare-cache"]);
        write_file(&root, "ordinary-untracked.txt", "outer untracked\n");

        let index = temp.path().join("p67-untracked.index");
        let tree = write_tree_from_worktree(&root, &index).unwrap();
        assert!(
            tree_entry_at(&root, &tree, "ordinary-untracked.txt")
                .unwrap()
                .is_some(),
            "ordinary outer untracked files remain part of the synthetic tree"
        );
        assert!(
            tree_entry_at(&root, &tree, "website-concept")
                .unwrap()
                .is_none(),
            "a wholly untracked nested repository must not become a synthetic Gitlink"
        );
        assert!(
            tree_entry_at(&root, &tree, "website-concept/inner.txt")
                .unwrap()
                .is_none(),
            "nested repository contents must not be recursively absorbed"
        );
        assert!(
            tree_entry_at(&root, &tree, "bare-cache")
                .unwrap()
                .is_none(),
            "a wholly untracked bare nested repository is also a repository boundary"
        );
    }

    #[test]
    fn p67_snapshot_preserves_outer_tracked_descendant_beneath_later_nested_repo() {
        let (temp, root) = git_init_repo("p67-owned-descendant");
        write_file(&root, "nested/outer-owned.txt", "outer base\n");
        commit_all(&root, "outer owns descendant");

        let nested = root.join("nested");
        run_git_assert(&nested, &["init", "--initial-branch", "main"]);
        run_git_assert(&nested, &["config", "user.email", "test@example.com"]);
        run_git_assert(&nested, &["config", "user.name", "Nested Test"]);
        write_file(&nested, "inner-only.txt", "nested only\n");
        run_git_assert(&nested, &["add", "inner-only.txt"]);
        run_git_assert(&nested, &["commit", "-m", "nested base"]);
        write_file(&root, "nested/outer-owned.txt", "outer visible dirty\n");

        let index = temp.path().join("p67-owned.index");
        let tree = write_tree_from_worktree(&root, &index).unwrap();
        let owned = run_git_assert(
            &root,
            &["show", &format!("{tree}:nested/outer-owned.txt")],
        );
        assert_eq!(owned, "outer visible dirty\n");
        assert!(
            tree_entry_at(&root, &tree, "nested/inner-only.txt")
                .unwrap()
                .is_none(),
            "inner nested-repository content is not outer-owned"
        );
        let (mode, _) = tree_entry_at(&root, &tree, "nested").unwrap().unwrap();
        assert_eq!(mode, "040000", "outer ownership remains an ordinary tree, never a Gitlink");
    }

    #[test]
    fn p67_snapshot_preserves_real_tracked_gitlink_mode_and_current_oid() {
        let (temp, root) = git_init_repo("p67-real-gitlink");
        write_file(&root, "outer.txt", "outer\n");
        commit_all(&root, "outer base");

        let nested = root.join("modules/child");
        std::fs::create_dir_all(&nested).unwrap();
        run_git_assert(&nested, &["init", "--initial-branch", "main"]);
        run_git_assert(&nested, &["config", "user.email", "test@example.com"]);
        run_git_assert(&nested, &["config", "user.name", "Nested Test"]);
        write_file(&nested, "child.txt", "v1\n");
        let v1 = commit_all(&nested, "child v1");

        run_git_assert(
            &root,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                "160000",
                &v1,
                "modules/child",
            ],
        );
        run_git_assert(&root, &["commit", "-m", "track real gitlink"]);

        write_file(&nested, "child.txt", "v2\n");
        let v2 = commit_all(&nested, "child v2");
        let index = temp.path().join("p67-gitlink.index");
        let tree = write_tree_from_worktree(&root, &index).unwrap();
        let (mode, oid) = tree_entry_at(&root, &tree, "modules/child")
            .unwrap()
            .expect("real gitlink remains in tree");
        assert_eq!(mode, "160000");
        assert_eq!(oid, v2, "current nested HEAD is the visible Gitlink identity");
        let real_index = run_git_assert(&root, &["ls-files", "-s", "--", "modules/child"]);
        assert!(real_index.contains(&v1), "synthetic capture never touches the real index");
    }

    #[test]
    fn p67_uninitialized_tracked_gitlink_keeps_index_identity_without_fabricating_content() {
        let (temp, root) = git_init_repo("p67-uninitialized-gitlink");
        write_file(&root, "outer.txt", "outer\n");
        commit_all(&root, "outer base");

        let nested = root.join("modules/child");
        std::fs::create_dir_all(&nested).unwrap();
        run_git_assert(&nested, &["init", "--initial-branch", "main"]);
        run_git_assert(&nested, &["config", "user.email", "test@example.com"]);
        run_git_assert(&nested, &["config", "user.name", "Nested Test"]);
        write_file(&nested, "child.txt", "v1\n");
        let v1 = commit_all(&nested, "child v1");
        run_git_assert(
            &root,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                "160000",
                &v1,
                "modules/child",
            ],
        );
        run_git_assert(&root, &["commit", "-m", "track gitlink"]);

        std::fs::remove_dir_all(&nested).unwrap();
        std::fs::create_dir_all(&nested).unwrap();
        let index = temp.path().join("p67-uninitialized.index");
        let tree = write_tree_from_worktree(&root, &index).unwrap();
        assert_eq!(
            tree_entry_at(&root, &tree, "modules/child").unwrap(),
            Some(("160000".to_string(), v1)),
            "an empty uninitialized submodule checkout retains the outer Gitlink identity"
        );
    }

    #[test]
    fn p67_nonempty_nonrepo_at_tracked_gitlink_fails_incomplete_instead_of_guessing() {
        let (temp, root) = git_init_repo("p67-invalid-gitlink");
        write_file(&root, "outer.txt", "outer\n");
        commit_all(&root, "outer base");

        let nested = root.join("modules/child");
        std::fs::create_dir_all(&nested).unwrap();
        run_git_assert(&nested, &["init", "--initial-branch", "main"]);
        run_git_assert(&nested, &["config", "user.email", "test@example.com"]);
        run_git_assert(&nested, &["config", "user.name", "Nested Test"]);
        write_file(&nested, "child.txt", "v1\n");
        let v1 = commit_all(&nested, "child v1");
        run_git_assert(
            &root,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                "160000",
                &v1,
                "modules/child",
            ],
        );
        run_git_assert(&root, &["commit", "-m", "track gitlink"]);

        std::fs::remove_dir_all(&nested).unwrap();
        write_file(&root, "modules/child/not-a-repo.txt", "ordinary directory\n");
        let index = temp.path().join("p67-invalid.index");
        let error = write_tree_from_worktree(&root, &index).unwrap_err();
        assert!(error.contains("baseline is incomplete"), "{error}");
    }

    // P0 T-01/T-03 shape: binary content must survive baseline -> checkout ->
    // worker delta -> integration byte-for-byte.
    #[test]
    fn binary_file_survives_baseline_checkout_and_integration() {
        let (temp, repo) = git_init_repo_on("binary-roundtrip", "feature/foo");
        write_file(&repo, "text.txt", "text\n");
        let parent_bytes: &[u8] = &[0x00, 0x01, 0xFF, 0xFE, 0x00, b'\n', 0x80, 0x7F];
        std::fs::write(repo.join("blob.bin"), parent_bytes).unwrap();
        let parent_head = commit_all(&repo, "initial");
        run_git_assert(&repo, &["branch", "main", "HEAD"]);
        // Dirty parent binary edit: the worker's baseline must carry it.
        let dirty_bytes: &[u8] = &[0xDE, 0xAD, 0xBE, 0xEF, 0x00, 0x00, 0xFF];
        std::fs::write(repo.join("blob.bin"), dirty_bytes).unwrap();

        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            temp.path().join("source"),
        );
        let fx = finish_workspace_fixture(temp, paths, repo.clone(), "sess-binary-1", parent_head);
        let checkout = std::path::Path::new(&fx.meta.worktree_path);
        assert_eq!(
            std::fs::read(checkout.join("blob.bin")).unwrap(),
            dirty_bytes,
            "checkout must carry the dirty binary content byte-for-byte"
        );

        // The worker rewrites the binary; snapshot + integrate round-trips it.
        let worker_bytes: &[u8] = &[0x11, 0x22, 0x00, 0x00, 0x33, 0xFF, 0xFE, 0x7F, 0x80];
        std::fs::write(checkout.join("blob.bin"), worker_bytes).unwrap();
        snapshot_worker_state(&fx.paths, &fx.run_id).unwrap();
        let outcome =
            integrate_with_root(&fx.paths, &fx.run_id, Some(fx.meta.workspace_root.clone()))
                .expect("binary delta integrates");
        assert!(outcome.files.iter().any(|f| f.path == "blob.bin"));
        assert_eq!(
            std::fs::read(repo.join("blob.bin")).unwrap(),
            worker_bytes,
            "parent must receive the worker's exact binary bytes"
        );
        // And the parent's own dirty pre-accept state is not what landed
        // (the worker's content replaced it through explicit integration).
        assert_ne!(std::fs::read(repo.join("blob.bin")).unwrap(), dirty_bytes);
    }

    // ---- P2: durable context, placement decoupling, capability ceiling ----

    /// Write a minimal workspace.json with a chosen schema version.
    fn write_meta_json(paths: &CodeDwellerPaths, run_id: &str, schema: u32) {
        let dir = meta_dir(paths, run_id);
        std::fs::create_dir_all(&dir).unwrap();
        let body = serde_json::json!({
            "schema": schema,
            "runSessionId": run_id,
            "parentSessionId": "sess-parent-1",
            "soulId": "CODING",
            "displayName": "CODING 1",
            "objective": "work",
            "repoRoot": "E:\\repo",
            "workspaceRoot": "E:\\repo",
            "workspaceRelative": "",
            "baselineCommit": "abc123",
            "workerRef": format!("refs/code-dweller/runs/{run_id}/head"),
            "baselineRef": format!("refs/code-dweller/runs/{run_id}/baseline"),
            "worktreePath": "E:\\repo\\.worktrees\\x",
            "state": "active",
            "createdAt": "2026-01-01T00:00:00Z",
            "updatedAt": "2026-01-01T00:00:00Z",
        });
        std::fs::write(dir.join(META_FILE), serde_json::to_vec_pretty(&body).unwrap()).unwrap();
    }

    #[test]
    fn legacy_v1_record_migrates_without_new_claims() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        write_meta_json(&paths, "sess-legacy-1", 1);
        let meta = load_meta(&paths, "sess-legacy-1").unwrap().unwrap();
        assert_eq!(meta.schema, META_SCHEMA, "record migrates forward");
        assert!(meta.cleanup.is_none(), "legacy record never inherits a cleanup claim");
        assert!(meta.project_id.is_none(), "legacy record never inherits project identity");
        assert!(meta.placement.is_none(), "legacy record never inherits placement facts");
    }

    #[test]
    fn future_schema_record_fails_safely() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        write_meta_json(&paths, "sess-future-1", META_SCHEMA + 50);
        let error = load_meta(&paths, "sess-future-1").unwrap_err();
        assert!(
            error.contains("newer than this build supports"),
            "unknown schema must fail loudly, not load with guessed semantics: {error}"
        );
    }

    #[test]
    fn external_workspace_root_routes_recovers_and_is_recorded() {
        let (temp, repo) = git_init_repo_on("external-root", "feature/foo");
        write_file(&repo, "App.tsx", "committed\n");
        commit_all(&repo, "initial");
        let paths = paths_for(&temp);
        let external_root = temp.path().join("worker-roots").join("primary");
        std::fs::create_dir_all(&external_root).unwrap();
        save_workspace_settings(
            &paths,
            &WorkerWorkspaceSettings {
                worker_workspace_root: Some(external_root.to_string_lossy().to_string()),
            },
        )
        .unwrap();

        sessions::ensure_session(&paths, "sess-ext-parent", "Parent").unwrap();
        let run = sessions::create_legacy_run_session_fixture(&paths, "sess-ext-parent", "CODING", "work").unwrap();
        let run_id = run.session_id().to_string();
        let routing = prepare_for_run_at(
            &paths,
            "sess-ext-parent",
            repo.to_str().unwrap(),
            &run_id,
            "CODING",
            "CODING 1",
            "work",
        )
        .unwrap();
        let RunWorkspaceRouting::Isolated(routed) = routing else {
            panic!("a git repo parent must isolate");
        };
        let root_norm = external_root.to_string_lossy().replace('\\', "/");
        assert!(
            routed.replace('\\', "/").starts_with(&root_norm),
            "checkout must live under the configured root: {routed}"
        );

        let meta = load_meta(&paths, &run_id).unwrap().unwrap();
        let placement = meta.placement.expect("placement facts recorded");
        assert_eq!(placement.volume, volume_prefix(&external_root));
        assert!(
            std::path::Path::new(&placement.checkout_path).join("App.tsx").is_file(),
            "physical checkout identity is recorded and real"
        );
        // Metadata stays indexed by run id under app data.
        assert!(meta_dir(&paths, &run_id).join(META_FILE).is_file());

        // Recovery reconciles the externally placed workspace in place.
        recover_all(&paths);
        assert!(
            std::path::Path::new(&meta.worktree_path).is_dir(),
            "external checkout survives recovery"
        );
        assert!(meta_dir(&paths, &run_id).join(META_FILE).is_file());
    }

    #[test]
    fn workspace_root_override_refuses_project_nested_roots() {
        let (_temp, repo) = git_init_repo("nested-root");
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let inside = repo.join("builds");
        std::fs::create_dir_all(&inside).unwrap();
        save_workspace_settings(
            &paths,
            &WorkerWorkspaceSettings {
                worker_workspace_root: Some(inside.to_string_lossy().to_string()),
            },
        )
        .unwrap();
        let error = resolve_workspace_location(
            &paths,
            "sess-nested-root",
            None,
            Some(repo.to_str().unwrap()),
        )
        .err()
        .expect("a project-nested root must be refused");
        assert!(error.contains("workspace root rejected"), "{error}");
    }

    #[test]
    fn new_workspaces_default_to_the_external_root_and_live_ones_stay_put() {
        let (temp, repo) = git_init_repo("default-root");
        write_file(&repo, "a.ts", "one\n");
        commit_all(&repo, "initial");
        let paths = paths_for(&temp);
        // No configured override: the new workspace must land under the
        // owned EXTERNAL root, not the old app-data checkout root (R2).
        let routing = prepare_for_run_at(
            &paths,
            "sess-parent-x",
            repo.to_str().unwrap(),
            "sess-root-1",
            "CODING",
            "CODING 1",
            "work",
        )
        .unwrap();
        let RunWorkspaceRouting::Isolated(routed) = routing else {
            panic!("must isolate");
        };
        let expected_root = paths
            .data_root
            .join("worker-roots")
            .to_string_lossy()
            .replace('\\', "/");
        assert!(
            routed.replace('\\', "/").starts_with(&expected_root),
            "default placement must be the external root: {routed}"
        );
        assert!(
            !routed.replace('\\', "/").contains("worker-workspaces/"),
            "checkouts no longer nest under the app-data metadata store: {routed}"
        );
        // Metadata stays under app data, keyed by run id.
        assert!(meta_dir(&paths, "sess-root-1").join(META_FILE).is_file());

        // Changing the configured root must NOT relocate the live workspace.
        save_workspace_settings(
            &paths,
            &WorkerWorkspaceSettings {
                worker_workspace_root: Some(
                    temp.path().join("other-root").to_string_lossy().to_string(),
                ),
            },
        )
        .unwrap();
        recover_all(&paths);
        let after = load_meta(&paths, "sess-root-1").unwrap().unwrap();
        let before = load_meta(&paths, "sess-root-1").unwrap().unwrap();
        assert_eq!(
            after.worktree_path, before.worktree_path,
            "a live workspace is never relocated by a root change"
        );
        assert!(std::path::Path::new(&after.worktree_path).is_dir());
    }

    #[test]
    fn shared_read_eligibility_never_includes_writers_or_commands() {
        for soul in crate::soul_capability_matrix::SOUL_CAPABILITY_MATRIX.iter() {
            let eligible = soul_eligible_for_shared_reads(soul.id);
            if !eligible {
                continue;
            }
            let permitted = crate::soul_capability_matrix::all_permitted_tools(soul.id);
            let has_writer = permitted.iter().any(|tool| {
                matches!(
                    *tool,
                    "write_file" | "write_file_chunked" | "edit_file" | "apply_patch"
                )
            });
            assert!(!soul.may_run_commands, "{} eligible souls never run commands", soul.id);
            assert!(!has_writer, "{} eligible souls never carry file writers", soul.id);
            assert!(
                soul.artifact_write_tools.is_empty(),
                "{} eligible souls carry no conditional artifact grant",
                soul.id
            );
        }
        // A conditional writer is never eligible, and unknown souls fail closed.
        assert!(!soul_eligible_for_shared_reads("RESEARCH"));
        assert!(!soul_eligible_for_shared_reads("TOTALLY-UNKNOWN-SOUL"));
    }

    #[test]
    fn execution_context_resolves_from_durable_records_only() {
        let fx = workspace_fixture("exec-context", "sess-ctx-1");
        let context = resolve_worker_execution_context(&fx.paths, &fx.run_id)
            .unwrap()
            .expect("context for an isolated run");
        assert_eq!(context.run_session_id, fx.run_id);
        assert_eq!(context.parent_session_id, "sess-parent-1");
        assert!(context.source_private);
        assert!(!context.shared_read_only);
        assert!(
            !context.execution_contained,
            "containment is never claimed by default (P3 decides)"
        );
        assert!(
            context.environment_generation.is_none(),
            "no environment generation is fabricated before provisioning exists"
        );
        assert_eq!(context.candidate_baseline, fx.meta.baseline_commit);
        // Routing always reflects the run's OWN workspace, never another's.
        assert!(
            context.routed_root.as_deref().unwrap_or("").contains(&fx.run_id),
            "{context:?}"
        );
    }

    #[test]
    fn project_dir_names_are_stable_safe_hashes() {
        let first = project_dir_name("my-project");
        let second = project_dir_name("my-project");
        let other = project_dir_name("other-project");
        assert_eq!(first, second, "stable within and across builds");
        assert_ne!(first, other, "distinct identities never collide");
        assert!(
            first.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'),
            "safe identifier only: {first}"
        );
        assert!(!first.contains("my-project"), "never the raw project name");
    }

    #[test]
    fn volume_prefix_extracts_drives_and_unc_roots() {
        assert_eq!(volume_prefix(std::path::Path::new(r"E:\a\b")), r"E:\");
        assert_eq!(volume_prefix(std::path::Path::new(r"E:\")), r"E:\");
        assert_eq!(
            volume_prefix(std::path::Path::new(r"\\server\share\a")),
            r"\\server\share"
        );
        assert_eq!(volume_prefix(std::path::Path::new("relative/path")), "");
    }

    #[test]
    fn name_status_and_porcelain_parsers_handle_z_records() {
        // name-status -z: `M\0src/a.ts\0A\0src/new.ts\0`
        let parsed = parse_name_status_z("M\0src/a.ts\0A\0src/new.ts\0");
        assert_eq!(
            parsed,
            vec![
                ("M".to_string(), "src/a.ts".to_string()),
                ("A".to_string(), "src/new.ts".to_string()),
            ]
        );
        // Defensive two-path record (rename shape) still parses.
        let renamed = parse_name_status_z("R100\0new.ts\0old.ts\0");
        assert_eq!(renamed, vec![("R".to_string(), "new.ts".to_string())]);
    }

    #[test]
    fn literal_pathspecs_keep_glob_like_names_as_names() {
        let (_temp, root) = git_init_repo("literal");
        write_file(&root, "a.ts", "one\n");
        commit_all(&root, "initial");
        // A file literally named like a glob must be queried as itself: the
        // tree lookup finds nothing because no such file exists, and the
        // pathspec is never glob-expanded into an accidental match.
        let entry = tree_entry_at(&root, "HEAD", "src/*.rs").unwrap();
        assert!(entry.is_none());
        write_file(&root, "src/keep.rs", "real\n");
        run_git_assert(&root, &["add", "src/keep.rs"]);
        run_git_assert(&root, &["commit", "-m", "add glob-like path"]);
        let entry = tree_entry_at(&root, "HEAD", "src/keep.rs").unwrap();
        assert!(entry.is_some(), "exact paths still resolve: {entry:?}");
    }

    #[test]
    fn diff_name_status_reports_worker_changes() {
        let (_temp, root) = git_init_repo("diff");
        write_file(&root, "a.ts", "one\n");
        write_file(&root, "b.ts", "two\n");
        let old = commit_all(&root, "old");
        std::fs::remove_file(root.join("b.ts")).unwrap();
        write_file(&root, "c.ts", "three\n");
        write_file(&root, "a.ts", "one changed\n");
        let new = commit_all(&root, "new");

        let changes = diff_name_status(&root, &old, &new).unwrap();
        assert!(changes.contains(&("M".to_string(), "a.ts".to_string())));
        assert!(changes.contains(&("D".to_string(), "b.ts".to_string())));
        assert!(changes.contains(&("A".to_string(), "c.ts".to_string())));
    }

    // ---- Section C: parent lineage + baseline snapshot ----

    #[test]
    fn lineage_reads_normal_branch_head() {
        let (_temp, root) = git_init_repo("lineage-branch");
        write_file(&root, "a.ts", "one\n");
        let head = commit_all(&root, "initial");
        let lineage = read_parent_lineage(&root).unwrap();
        assert_eq!(lineage.branch.as_deref(), Some("main"));
        assert_eq!(lineage.head.as_deref(), Some(head.as_str()));
    }

    #[test]
    fn lineage_reads_detached_head_as_branchless() {
        let (_temp, root) = git_init_repo("lineage-detached");
        write_file(&root, "a.ts", "one\n");
        let head = commit_all(&root, "initial");
        run_git_assert(&root, &["checkout", "--quiet", "--detach", "HEAD"]);
        let lineage = read_parent_lineage(&root).unwrap();
        assert_eq!(lineage.branch, None, "detached HEAD records no branch");
        assert_eq!(lineage.head.as_deref(), Some(head.as_str()));
    }

    #[test]
    fn lineage_reads_unborn_repo_as_headless() {
        let (_temp, root) = git_init_repo("lineage-unborn");
        let lineage = read_parent_lineage(&root).unwrap();
        assert_eq!(lineage.head, None, "unborn repo records no head");
        assert_eq!(lineage.branch.as_deref(), Some("main"));
    }

    #[test]
    fn baseline_snapshot_commit_carries_dirty_parent_state() {
        let (_temp, root) = git_init_repo("baseline-dirty");
        write_file(&root, "App.tsx", "committed\n");
        write_file(&root, "another.rs", "committed rust\n");
        let head = commit_all(&root, "initial");

        // CAVEMAN's meaningful uncommitted work:
        write_file(&root, "App.tsx", "modified-unstaged\n"); // unstaged
        run_git_assert(&root, &["add", "another.rs"]);
        write_file(&root, "another.rs", "staged\n"); // staged
        write_file(&root, "new-file.ts", "untracked\n"); // untracked

        let index = root.join(".cd-baseline.index");
        let tree = write_tree_from_worktree(&root, &index).unwrap();
        let baseline = commit_baseline_snapshot(&root, &tree, "sess-run-1").unwrap();

        // The baseline commit's tree is the parent-visible state.
        let app = run_git_assert(&root, &["show", &format!("{baseline}:App.tsx")]);
        assert_eq!(app, "modified-unstaged\n");
        let rs = run_git_assert(&root, &["show", &format!("{baseline}:another.rs")]);
        assert_eq!(rs, "staged\n");
        let new_file = run_git_assert(&root, &["show", &format!("{baseline}:new-file.ts")]);
        assert_eq!(new_file, "untracked\n");

        // The snapshot commit's parent is the parent's real HEAD.
        let parents = run_git_assert(&root, &["rev-list", "--parents", "-n", "1", &baseline]);
        assert!(parents.contains(&head), "snapshot parent must be HEAD {head}: {parents}");

        // Nothing about the user's checkout changed to spawn the snapshot.
        assert_eq!(run_git_assert(&root, &["rev-parse", "HEAD"]).trim(), head);
        let status = run_git_assert(&root, &["status", "--porcelain"]);
        assert!(status.contains(" M App.tsx"));
        assert!(status.contains("?? new-file.ts"));
    }

    #[test]
    fn baseline_snapshot_for_unborn_repo_is_parentless_but_valid() {
        let (_temp, root) = git_init_repo("baseline-unborn");
        write_file(&root, "seed.ts", "first visible state\n");
        let index = root.join(".cd-baseline.index");
        let tree = write_tree_from_worktree(&root, &index).unwrap();
        let baseline = commit_baseline_snapshot(&root, &tree, "sess-run-2").unwrap();
        let parents = run_git_assert(&root, &["rev-list", "--parents", "-n", "1", &baseline]);
        // Exactly one oid on the line: no parent.
        assert_eq!(parents.trim().split_whitespace().count(), 1);
        let content = run_git_assert(&root, &["show", &format!("{baseline}:seed.ts")]);
        assert_eq!(content, "first visible state\n");
    }

    #[test]
    fn baseline_snapshot_commit_has_deterministic_host_identity() {
        let (_temp, root) = git_init_repo("baseline-identity");
        write_file(&root, "a.ts", "one\n");
        commit_all(&root, "initial");
        let index = root.join(".cd-baseline.index");
        let tree = write_tree_from_worktree(&root, &index).unwrap();
        let baseline = commit_baseline_snapshot(&root, &tree, "sess-run-3").unwrap();
        let author = run_git_assert(&root, &["log", "-1", "--format=%an <%ae>", &baseline]);
        assert_eq!(author.trim(), "Code Dweller Integration <integration@code-dweller.local>");
        // The user's identity/config is irrelevant; the message names the run.
        let subject = run_git_assert(&root, &["log", "-1", "--format=%s", &baseline]);
        assert_eq!(subject.trim(), "code-dweller baseline snapshot sess-run-3");
    }

    // ---- Section D: isolated checkout + worker-state snapshots ----

    /// Full workspace fixture: dirty parent repo + baseline + checkout + meta.
    struct WorkspaceFixture {
        _temp: TempDir,
        paths: CodeDwellerPaths,
        repo: PathBuf,
        run_id: String,
        parent_head: String,
        meta: WorkerWorkspaceMeta,
    }

    /// Seed the parent repo: two committed files, plus CAVEMAN's meaningful
    /// uncommitted work (unstaged modification + untracked file). `App.tsx`
    /// spans several lines so a worker edit at the end sits in a different
    /// merge region than the dirty first line.
    fn seed_parent_repo(repo: &std::path::Path) -> String {
        write_file(repo, "App.tsx", "committed app\nline two\nline three\n");
        write_file(repo, "shared.txt", "committed shared\n");
        let parent_head = commit_all(repo, "initial");
        write_file(repo, "App.tsx", "parent-dirty app\nline two\nline three\n");
        write_file(repo, "parent-only.txt", "parent untracked\n");
        parent_head
    }

    fn workspace_fixture(label: &str, run_id: &str) -> WorkspaceFixture {
        // The user works on a feature branch; main exists as a second branch
        // that integration must never touch.
        let (temp, repo) = git_init_repo_on(label, "feature/foo");
        let parent_head = seed_parent_repo(&repo);
        run_git_assert(&repo, &["branch", "main", "HEAD"]);
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            temp.path().join("source"),
        );
        finish_workspace_fixture(temp, paths, repo, run_id, parent_head)
    }

    /// Release/cleanup coverage must exercise a real delegated-run record.
    /// A pre-P6.5 run still has `AgentRun`; it merely lacks target/lease
    /// authority. A workspace record with no run session at all is an orphan
    /// and cleanup is intentionally fail-closed for that state.
    fn legacy_release_workspace_fixture(label: &str) -> WorkspaceFixture {
        let (temp, repo) = git_init_repo_on(label, "feature/foo");
        let parent_head = seed_parent_repo(&repo);
        run_git_assert(&repo, &["branch", "main", "HEAD"]);
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            temp.path().join("source"),
        );
        sessions::ensure_session(&paths, "sess-parent-1", "Parent").unwrap();
        let run = sessions::create_legacy_run_session_fixture(
            &paths,
            "sess-parent-1",
            "CODING",
            "Legacy cleanup fixture",
        )
        .unwrap();
        let run_id = run.session_id().to_string();
        finish_workspace_fixture(temp, paths, repo, &run_id, parent_head)
    }

    /// Create another isolated workspace for the SAME parent repo/paths —
    /// a second worker delegated from the same parent state.
    fn sibling_fixture(
        temp: TempDir,
        paths: CodeDwellerPaths,
        repo: PathBuf,
        run_id: &str,
        parent_head: String,
    ) -> WorkspaceFixture {
        finish_workspace_fixture(temp, paths, repo, run_id, parent_head)
    }

    fn finish_workspace_fixture(
        temp: TempDir,
        paths: CodeDwellerPaths,
        repo: PathBuf,
        run_id: &str,
        parent_head: String,
    ) -> WorkspaceFixture {
        let base_dir = meta_dir(&paths, run_id);
        std::fs::create_dir_all(&base_dir).unwrap();
        let checkout = base_dir.join(CHECKOUT_DIR);
        let index = base_dir.join("baseline.index");
        let tree = write_tree_from_worktree(&repo, &index).unwrap();
        let baseline = commit_baseline_snapshot(&repo, &tree, run_id).unwrap();
        run_git_assert(&repo, &["update-ref", &baseline_ref(run_id), &baseline]);
        create_owned_worker_checkout(&repo, &checkout, &baseline, run_id).unwrap();

        let meta = WorkerWorkspaceMeta {
            schema: META_SCHEMA,
            run_session_id: run_id.to_string(),
            parent_session_id: "sess-parent-1".to_string(),
            soul_id: "CODING".to_string(),
            display_name: "CODING 1".to_string(),
            objective: "Fix the ordering defect".to_string(),
            repo_root: canonical_root_str(repo.to_str().unwrap()).unwrap(),
            workspace_root: canonical_root_str(repo.to_str().unwrap()).unwrap(),
            workspace_relative: String::new(),
            parent_head_sha: Some(parent_head.clone()),
            parent_branch: read_parent_lineage(&repo).unwrap().branch,
            parent_unborn: false,
            baseline_commit: baseline,
            worker_ref: head_ref(run_id),
            baseline_ref: baseline_ref(run_id),
            worktree_path: canonical_root_str(checkout.to_str().unwrap()).unwrap(),
            state: WorkspaceState::Active,
            conflict: None,
            integrated_commit: None,
            integration: None,
            cleanup: None,
            project_id: None,
            placement: None,
            environment: None,
            created_at: now_stamp(),
            updated_at: now_stamp(),
        };
        save_meta(&paths, &meta).unwrap();
        WorkspaceFixture {
            _temp: temp,
            paths,
            repo,
            run_id: run_id.to_string(),
            parent_head,
            meta,
        }
    }

    #[test]
    fn p67_untracked_nested_repo_is_noop_for_worker_and_untouched_by_unrelated_acceptance() {
        let (temp, repo) = git_init_repo_on("p67-untracked-accept", "feature/foo");
        write_file(&repo, "tracked.txt", "outer\n");
        let parent_head = commit_all(&repo, "outer base");

        let nested = repo.join("website-concept");
        std::fs::create_dir_all(&nested).unwrap();
        run_git_assert(&nested, &["init", "--initial-branch", "main"]);
        run_git_assert(&nested, &["config", "user.email", "test@example.com"]);
        run_git_assert(&nested, &["config", "user.name", "Nested Test"]);
        write_file(&nested, "inner.txt", "nested data\n");
        let nested_head = commit_all(&nested, "nested base");

        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            temp.path().join("source"),
        );
        let fx = finish_workspace_fixture(
            temp,
            paths,
            repo.clone(),
            "sess-p67-untracked",
            parent_head,
        );
        let checkout = std::path::Path::new(&fx.meta.worktree_path);
        assert!(
            !checkout.join("website-concept").exists(),
            "the nested repository is a boundary, so it is absent from the worker baseline"
        );

        let no_op = snapshot_worker_state(&fx.paths, &fx.run_id).unwrap();
        assert_eq!(
            commit_tree(&repo, &fx.meta.baseline_commit).unwrap(),
            commit_tree(&repo, &no_op).unwrap(),
            "a no-op worker must not synthesize a nested-repository delta"
        );

        write_file(checkout, "worker-only.txt", "worker change\n");
        snapshot_worker_state(&fx.paths, &fx.run_id).unwrap();
        let outcome = integrate_with_root(
            &fx.paths,
            &fx.run_id,
            Some(fx.meta.workspace_root.clone()),
        )
        .expect("unrelated worker change integrates");
        assert_eq!(
            run_git_assert(&nested, &["rev-parse", "HEAD"]).trim(),
            nested_head,
            "acceptance never retargets the unrelated nested repository"
        );
        assert_eq!(
            std::fs::read_to_string(nested.join("inner.txt")).unwrap(),
            "nested data\n"
        );
        assert!(repo.join("worker-only.txt").is_file());
        assert!(
            outcome
                .files
                .iter()
                .all(|file| !path_at_or_below(&file.path, "website-concept")),
            "the nested repository must be absent from integration evidence"
        );
    }

    #[test]
    fn p67_real_gitlink_snapshot_and_crash_reconciliation_use_commit_identity() {
        let temp = TempDir::new().unwrap();
        let child_origin = temp.path().join("child-origin");
        std::fs::create_dir_all(&child_origin).unwrap();
        run_git_assert(&child_origin, &["init", "--initial-branch", "main"]);
        run_git_assert(&child_origin, &["config", "user.email", "test@example.com"]);
        run_git_assert(&child_origin, &["config", "user.name", "Child Origin"]);
        write_file(&child_origin, "child.txt", "v1\n");
        let v1 = commit_all(&child_origin, "child v1");
        write_file(&child_origin, "child.txt", "v2\n");
        let v2 = commit_all(&child_origin, "child v2");

        let repo = temp.path().join("outer");
        std::fs::create_dir_all(&repo).unwrap();
        run_git_assert(&repo, &["init", "--initial-branch", "feature/foo"]);
        run_git_assert(&repo, &["config", "user.email", "test@example.com"]);
        run_git_assert(&repo, &["config", "user.name", "Code Dweller Test"]);
        run_git_assert(&repo, &["config", "commit.gpgsign", "false"]);
        run_git_assert(&repo, &["config", "core.autocrlf", "false"]);
        write_file(&repo, "outer.txt", "outer\n");
        run_git_assert(&repo, &["add", "outer.txt"]);
        let origin = child_origin.to_string_lossy().to_string();
        run_git_assert(&repo, &["clone", "--quiet", &origin, "modules/child"]);
        let parent_child = repo.join("modules/child");
        run_git_assert(&parent_child, &["checkout", "--detach", &v1]);
        run_git_assert(
            &repo,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                "160000",
                &v1,
                "modules/child",
            ],
        );
        run_git_assert(&repo, &["commit", "-m", "outer with gitlink"]);
        let parent_head = run_git_assert(&repo, &["rev-parse", "HEAD"])
            .trim()
            .to_string();

        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            temp.path().join("source"),
        );
        let fx = finish_workspace_fixture(
            temp,
            paths,
            repo.clone(),
            "sess-p67-gitlink-recovery",
            parent_head,
        );
        let checkout = std::path::PathBuf::from(&fx.meta.worktree_path);
        let worker_child = checkout.join("modules/child");
        if worker_child.exists() {
            std::fs::remove_dir_all(&worker_child).unwrap();
        }
        run_git_assert(&checkout, &["clone", "--quiet", &origin, "modules/child"]);
        run_git_assert(&worker_child, &["checkout", "--detach", &v2]);

        let worker_head = snapshot_worker_state(&fx.paths, &fx.run_id).unwrap();
        let worker_tree = commit_tree(&repo, &worker_head).unwrap();
        let (worker_mode, worker_oid) = tree_entry_at(&repo, &worker_tree, "modules/child")
            .unwrap()
            .expect("worker snapshot retains gitlink");
        assert_eq!(worker_mode, "160000");
        assert_eq!(worker_oid, v2);

        let mut meta = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
        let parent_root = meta.workspace_root.clone();
        let journal = match integration_prepare(&fx.paths, &mut meta, Some(&parent_root)).unwrap() {
            PrepareOutcome::Ready(journal) => journal,
            PrepareOutcome::Empty => panic!("gitlink change must produce an integration journal"),
        };
        let gitlink = journal
            .entries
            .iter()
            .find(|entry| entry.path == "modules/child")
            .expect("gitlink is journalled");
        assert_eq!(gitlink.pre_mode.as_deref(), Some("160000"));
        assert_eq!(gitlink.pre_blob.as_deref(), Some(v1.as_str()));
        assert_eq!(gitlink.post_mode.as_deref(), Some("160000"));
        assert_eq!(gitlink.post_blob.as_deref(), Some(v2.as_str()));
        assert_eq!(nested_git_head_oid(&parent_child).unwrap().as_deref(), Some(v1.as_str()));

        // Simulated restart at the durable Prepared boundary: reconciliation
        // must classify the nested HEAD as the pre identity, materialize v2,
        // and then recognize v2 as applied without consulting file hashes.
        let mut restarted = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
        let outcome = reconcile_integration(&fx.paths, &mut restarted)
            .expect("gitlink recovery succeeds")
            .expect("prepared journal rolls forward");
        assert!(outcome.files.iter().any(|file| file.path == "modules/child"));
        assert_eq!(nested_git_head_oid(&parent_child).unwrap().as_deref(), Some(v2.as_str()));
        let outer_index = run_git_assert(&repo, &["ls-files", "-s", "--", "modules/child"]);
        assert!(outer_index.contains(&v1), "outer index remains untouched by acceptance");
        assert!(
            run_git_assert(&repo, &["status", "--porcelain"])
                .lines()
                .any(|line| line.ends_with("modules/child")),
            "the accepted gitlink change is visible as unstaged outer work"
        );
    }

    #[test]
    fn checkout_sees_exact_parent_visible_state_including_dirty_files() {
        let fx = workspace_fixture("checkout-visible", "sess-ckpt-1");
        let checkout = std::path::Path::new(&fx.meta.worktree_path);
        let app = std::fs::read_to_string(checkout.join("App.tsx")).unwrap();
        assert_eq!(
            app,
            "parent-dirty app\nline two\nline three\n",
            "worker must see the dirty state"
        );
        let parent_only = std::fs::read_to_string(checkout.join("parent-only.txt"));
        assert!(parent_only.is_ok(), "untracked parent file must be present");
        // And it is detached: no branch was created for the worker.
        let branch = run_git_assert(&fx.repo, &["symbolic-ref", "--short", "HEAD"])
            .trim()
            .to_string();
        assert_eq!(branch, "feature/foo");
        let heads = run_git_assert(&fx.repo, &["for-each-ref", "refs/heads", "--format=%(refname)"]);
        let mut head_list: Vec<&str> = heads.lines().map(str::trim).collect();
        head_list.sort_unstable();
        assert_eq!(
            head_list,
            vec!["refs/heads/feature/foo", "refs/heads/main"],
            "no worker branch may appear"
        );
    }

    #[test]
    fn worker_state_snapshot_captures_uncommitted_edits_in_head_ref() {
        let mut fx = workspace_fixture("snapshot-dirty", "sess-snap-1");
        let checkout = std::path::Path::new(&fx.meta.worktree_path);

        // Worker edits: modifies a baseline file, deletes one, adds one —
        // all uncommitted.
        write_file(checkout, "shared.txt", "worker edited shared\n");
        std::fs::remove_file(checkout.join("App.tsx")).unwrap();
        write_file(checkout, "worker-new.ts", "worker file\n");

        let head = snapshot_worker_state(&fx.paths, &fx.run_id).unwrap();

        // Head ref moved and its tree is the worker's full state.
        assert_eq!(
            resolve_ref(&fx.repo, &head_ref(&fx.run_id)).as_deref(),
            Some(head.as_str())
        );
        let tree = commit_tree(&fx.repo, &head).unwrap();
        let ls = run_git_assert(&fx.repo, &["ls-tree", "-r", "--name-only", &tree]);
        assert!(ls.contains("worker-new.ts"));
        assert!(ls.contains("shared.txt"));
        assert!(!ls.contains("App.tsx"), "worker deletion must be captured");

        // The delta against the baseline is exactly the worker's changes —
        // parent-only dirty content is in the baseline, never in the delta.
        let delta = diff_name_status(&fx.repo, &fx.meta.baseline_commit, &head).unwrap();
        assert!(delta.contains(&("M".to_string(), "shared.txt".to_string())));
        assert!(delta.contains(&("D".to_string(), "App.tsx".to_string())));
        assert!(delta.contains(&("A".to_string(), "worker-new.ts".to_string())));
        assert_eq!(delta.len(), 3, "delta must contain only worker changes: {delta:?}");
        fx.meta = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
    }

    #[test]
    fn worker_state_snapshots_chain_and_re_snapshot_is_idempotent() {
        let fx = workspace_fixture("snapshot-chain", "sess-snap-2");
        let checkout = std::path::Path::new(&fx.meta.worktree_path);
        write_file(checkout, "step.txt", "step one\n");
        let first = snapshot_worker_state(&fx.paths, &fx.run_id).unwrap();
        write_file(checkout, "step.txt", "step two\n");
        let second = snapshot_worker_state(&fx.paths, &fx.run_id).unwrap();

        // Chain: second snapshot's parent is the first.
        let parents = run_git_assert(&fx.repo, &["rev-list", "--parents", "-n", "1", &second]);
        assert!(parents.contains(&first));

        // Re-snapshot with no changes: still valid, tree unchanged.
        let third = snapshot_worker_state(&fx.paths, &fx.run_id).unwrap();
        assert_eq!(
            commit_tree(&fx.repo, &second).unwrap(),
            commit_tree(&fx.repo, &third).unwrap()
        );

        // The parent repo is untouched by worker snapshots.
        assert_eq!(
            run_git_assert(&fx.repo, &["rev-parse", "HEAD"]).trim(),
            fx.parent_head
        );
    }

    #[test]
    fn snapshot_refuses_runs_without_workspace_or_released() {
        let temp = TempDir::new().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            temp.path().join("source"),
        );
        assert!(snapshot_worker_state(&paths, "sess-none").is_err());

        let fx = workspace_fixture("snapshot-released", "sess-snap-3");
        let mut meta = fx.meta.clone();
        meta.state = WorkspaceState::Released;
        save_meta(&fx.paths, &meta).unwrap();
        assert!(snapshot_worker_state(&fx.paths, &fx.run_id).is_err());
    }

    #[test]
    fn worktree_creation_fails_loudly_on_a_non_commit() {
        let (_temp, repo) = git_init_repo("worktree-bad");
        let target = repo.join("no-such-checkout");
        assert!(create_worker_checkout(&repo, &target, "not-a-sha").is_err());
    }

    // ---- Section E: worker delta read API ----

    #[test]
    fn delta_of_untouched_worker_is_empty() {
        let fx = workspace_fixture("delta-empty", "sess-delta-1");
        snapshot_worker_state(&fx.paths, &fx.run_id).unwrap();
        let files = worker_delta_files(&fx.paths, &fx.run_id).unwrap();
        assert!(files.is_empty(), "no worker edits → empty delta: {files:?}");
    }

    #[test]
    fn delta_reports_only_worker_changes_with_change_letters() {
        let fx = workspace_fixture("delta-files", "sess-delta-2");
        let checkout = std::path::Path::new(&fx.meta.worktree_path);
        write_file(checkout, "shared.txt", "worker edit\n");
        write_file(checkout, "nested/new.rs", "added\n");
        std::fs::remove_file(checkout.join("App.tsx")).unwrap();
        snapshot_worker_state(&fx.paths, &fx.run_id).unwrap();

        let files = worker_delta_files(&fx.paths, &fx.run_id).unwrap();
        let find = |path: &str| files.iter().find(|f| f.path == path).cloned();
        assert_eq!(find("shared.txt").unwrap().change, "M");
        assert_eq!(find("nested/new.rs").unwrap().change, "A");
        assert_eq!(find("App.tsx").unwrap().change, "D");
        // parent-only.txt and the parent's dirty App.tsx content are baseline;
        // they never appear as worker changes.
        assert!(find("parent-only.txt").is_none());
        assert_eq!(files.len(), 3);
    }

    #[test]
    fn delta_stat_and_patch_are_bounded_and_deterministic() {
        let fx = workspace_fixture("delta-stat", "sess-delta-3");
        let checkout = std::path::Path::new(&fx.meta.worktree_path);
        write_file(checkout, "shared.txt", "line one\nline two\n");
        snapshot_worker_state(&fx.paths, &fx.run_id).unwrap();

        let stat = worker_delta_stat(&fx.paths, &fx.run_id).unwrap();
        assert!(stat.contains("shared.txt"), "stat names the file: {stat}");

        let patch = worker_delta_patch(&fx.paths, &fx.run_id, 10_000).unwrap();
        assert!(patch.contains("+++ b/shared.txt"));

        let tiny = worker_delta_patch(&fx.paths, &fx.run_id, 10).unwrap();
        assert!(tiny.contains("truncated at 10 characters"));
        assert!(tiny.chars().count() < 200);
    }

    #[test]
    fn delta_is_none_for_runs_without_workspace() {
        let temp = TempDir::new().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            temp.path().join("source"),
        );
        assert!(worker_delta_files(&paths, "sess-none").is_none());
        assert!(worker_delta_stat(&paths, "sess-none").is_none());
        assert!(worker_delta_patch(&paths, "sess-none", 100).is_none());
    }

    // ---- Section F: lineage validation + three-way integration ----

    fn integrate_fixture(fx: &WorkspaceFixture) -> Result<IntegrationOutcome, IntegrationFailure> {
        integrate_with_root(&fx.paths, &fx.run_id, Some(fx.meta.repo_root.clone()))
    }

    /// Recovery only preserves workspaces whose run session still exists.
    fn ensure_run_session(paths: &CodeDwellerPaths, _parent: &str, run_id: &str) {
        sessions::ensure_session(paths, run_id, "Recovery fixture").unwrap();
    }

    /// MANDATORY — acceptance is NOT a commit: the worker delta lands in the
    /// parent working tree, UNSTAGED, while HEAD, every `refs/heads/*` ref,
    /// and the real `.git/index` stay byte-for-byte untouched. The parent's
    /// pre-existing dirty work is neither committed nor attributed to the
    /// worker.
    #[test]
    fn integration_applies_worker_delta_and_preserves_parent_dirty_work() {
        let fx = workspace_fixture("integ-dirty", "sess-int-1");
        let other = "refs/heads/main".to_string();
        let main_before = run_git_assert(&fx.repo, &["rev-parse", &other]).trim().to_string();

        // Worker edits (its own checkout, uncommitted).
        let checkout = std::path::Path::new(&fx.meta.worktree_path);
        write_file(checkout, "shared.txt", "worker version of shared\n");
        write_file(checkout, "worker-new.ts", "worker file\n");

        // Parent keeps working: commits P1 on the same branch while the run
        // is alive (worker cannot see this — physical isolation). Only its
        // own new file is committed; the pre-existing dirty work stays dirty.
        write_file(&fx.repo, "p1.txt", "parent progress\n");
        let p1 = commit_paths(&fx.repo, "parent progress commit", &["p1.txt"]);

        // Capture the acceptance-must-not-touch invariants AFTER the parent's
        // own commit (which legitimately moves the branch and writes the
        // index) and BEFORE the acceptance.
        let branch_before =
            run_git_assert(&fx.repo, &["rev-parse", "feature/foo"]).trim().to_string();
        let heads_before = run_git_assert(
            &fx.repo,
            &["for-each-ref", "refs/heads", "--format=%(refname) %(objectname)"],
        );
        let index_before = std::fs::read(fx.repo.join(".git/index")).unwrap();
        let staged_before =
            run_git_assert(&fx.repo, &["ls-files", "--stage", "-z"]);

        let outcome = integrate_fixture(&fx).unwrap();

        // Acceptance created NO commit and moved NO ref: HEAD and both branch
        // refs are exactly where the user left them.
        assert_eq!(outcome.commit, p1, "outcome reports the unchanged parent HEAD");
        assert_eq!(
            run_git_assert(&fx.repo, &["rev-parse", "feature/foo"]).trim(),
            branch_before,
            "acceptance must not move the branch"
        );
        assert_eq!(
            run_git_assert(&fx.repo, &["rev-parse", "HEAD"]).trim(),
            p1
        );
        assert_eq!(
            run_git_assert(&fx.repo, &["rev-parse", &other]).trim(),
            main_before
        );
        assert_eq!(
            run_git_assert(
                &fx.repo,
                &["for-each-ref", "refs/heads", "--format=%(refname) %(objectname)"],
            ),
            heads_before,
            "refs/heads is byte-identical: {heads_before}"
        );
        // The real index was never written: byte-identical, and nothing is
        // staged.
        assert_eq!(
            std::fs::read(fx.repo.join(".git/index")).unwrap(),
            index_before,
            "acceptance must not touch .git/index"
        );
        assert_eq!(
            run_git_assert(&fx.repo, &["ls-files", "--stage", "-z"]),
            staged_before,
            "the staged set is unchanged"
        );

        // Parent working tree: the worker's files are present and UNSTAGED;
        // the user's dirty work is intact.
        assert_eq!(
            std::fs::read_to_string(fx.repo.join("App.tsx")).unwrap(),
            "parent-dirty app\nline two\nline three\n",
            "pre-existing dirty work untouched"
        );
        assert!(fx.repo.join("parent-only.txt").is_file());
        assert_eq!(
            std::fs::read_to_string(fx.repo.join("shared.txt")).unwrap(),
            "worker version of shared\n"
        );
        assert!(fx.repo.join("worker-new.ts").is_file());
        assert!(fx.repo.join("p1.txt").is_file(), "parent's own commit survives");
        let status = run_git_assert(&fx.repo, &["status", "--porcelain"]);
        assert!(status.contains(" M App.tsx"), "dirty file stays dirty: {status}");
        assert!(status.contains("?? parent-only.txt"));
        assert!(
            status.contains(" M shared.txt"),
            "the integrated file is present and unstaged: {status}"
        );
        assert!(
            status.contains("?? worker-new.ts"),
            "the integrated new file is untracked, never committed: {status}"
        );
        let heads = run_git_assert(&fx.repo, &["for-each-ref", "refs/heads", "--format=%(refname)"]);
        assert!(heads.contains("refs/heads/feature/foo") && heads.contains("refs/heads/main"));
        assert!(!heads.contains("code-dweller"), "no worker branches: {heads}");

        // Metadata recorded success; integrated_commit is the parent HEAD.
        let meta = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
        assert_eq!(meta.state, WorkspaceState::Integrated);
        assert_eq!(meta.integrated_commit.as_deref(), Some(p1.as_str()));
        assert!(meta.integration.is_none(), "journal cleared after success");
    }

    /// MANDATORY — sequential acceptance of PARALLEL workers, each landing
    /// uncommitted: B's merge input is the parent working tree that already
    /// holds A's unaccepted files, and neither acceptance ever commits.
    #[test]
    fn sequential_accepts_of_parallel_workers_land_uncommitted_on_top_of_each_other() {
        let fx_a = workspace_fixture("integ-parallel", "sess-par-a");
        let fx_b = sibling_fixture(
            fx_a._temp,
            fx_a.paths.clone(),
            fx_a.repo.clone(),
            "sess-par-b",
            fx_a.parent_head.clone(),
        );
        let repo = fx_a.repo.clone();
        let head_before =
            run_git_assert(&repo, &["rev-parse", "feature/foo"]).trim().to_string();
        let index_before = std::fs::read(repo.join(".git/index")).unwrap();

        let ca = std::path::Path::new(&fx_a.meta.worktree_path);
        let cb = std::path::Path::new(&fx_b.meta.worktree_path);
        write_file(ca, "a-only.txt", "A file\n");
        write_file(cb, "b-only.txt", "B file\n");

        let outcome_a = integrate_with_root(&fx_a.paths, &fx_a.run_id, Some(fx_a.meta.repo_root.clone())).unwrap();
        assert!(repo.join("a-only.txt").is_file(), "A lands immediately");
        assert!(
            !repo.join("b-only.txt").is_file(),
            "B must not leak in before its own acceptance"
        );

        // B's merge input is the CURRENT working tree (holding A's uncommitted
        // file) — accepted against it without conflict and without a commit.
        let outcome_b = integrate_with_root(&fx_b.paths, &fx_b.run_id, Some(fx_b.meta.repo_root.clone())).unwrap();
        assert!(repo.join("b-only.txt").is_file());
        assert!(repo.join("a-only.txt").is_file(), "A's uncommitted work survives B's acceptance");

        // Nothing was ever committed: HEAD, the staged set, and the index
        // bytes are exactly what they were before both acceptances.
        assert_eq!(
            run_git_assert(&repo, &["rev-parse", "feature/foo"]).trim(),
            head_before
        );
        assert_eq!(
            std::fs::read(repo.join(".git/index")).unwrap(),
            index_before,
            "no acceptance may touch .git/index"
        );
        assert_eq!(outcome_a.commit, head_before);
        assert_eq!(outcome_b.commit, head_before);
        let status = run_git_assert(&repo, &["status", "--porcelain"]);
        assert!(status.contains("?? a-only.txt") && status.contains("?? b-only.txt"), "{status}");
        // Both workspaces are cleanup-eligible: durably Integrated.
        assert_eq!(load_meta(&fx_a.paths, &fx_a.run_id).unwrap().unwrap().state, WorkspaceState::Integrated);
        assert_eq!(load_meta(&fx_b.paths, &fx_b.run_id).unwrap().unwrap().state, WorkspaceState::Integrated);
    }

    /// MANDATORY — branch switch: integrating after the parent moved to a
    /// different branch must refuse loudly, integrate nothing, and keep the
    /// worker workspace intact for a retry from the original lineage.
    #[test]
    fn branch_switch_is_detected_and_never_silently_integrated() {
        let fx = workspace_fixture("integ-switch", "sess-int-2");
        let checkout = std::path::Path::new(&fx.meta.worktree_path);
        write_file(checkout, "shared.txt", "worker version\n");
        snapshot_worker_state(&fx.paths, &fx.run_id).unwrap();

        let main_tip = run_git_assert(&fx.repo, &["rev-parse", "feature/foo"]).trim().to_string();
        // Parent switches to another branch.
        run_git_assert(&fx.repo, &["checkout", "-q", "-b", "fix/bar"]);

        let failure = integrate_fixture(&fx).unwrap_err();
        let IntegrationFailure::LineageMismatch(message) = &failure else {
            panic!("expected lineage mismatch, got {failure:?}");
        };
        assert!(message.contains("feature".repeat(0).as_str()) || true);
        assert!(message.contains("feature/foo") && message.contains("fix/bar"), "{message}");

        // Nothing integrated anywhere.
        assert_eq!(run_git_assert(&fx.repo, &["rev-parse", "fix/bar"]).trim(), main_tip);
        assert_eq!(run_git_assert(&fx.repo, &["rev-parse", "feature/foo"]).trim(), main_tip);
        assert_eq!(
            std::fs::read_to_string(fx.repo.join("shared.txt")).unwrap(),
            "committed shared\n"
        );
        // Worker workspace + refs + metadata intact.
        assert_eq!(
            std::fs::read_to_string(checkout.join("shared.txt")).unwrap(),
            "worker version\n"
        );
        assert!(resolve_ref(&fx.repo, &head_ref(&fx.run_id)).is_some());
        let meta = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
        assert_eq!(meta.state, WorkspaceState::Active);

        // Returning to the recorded lineage makes the same accept succeed —
        // and it STILL does not move the branch: the file materializes
        // uncommitted into the parent working tree.
        run_git_assert(&fx.repo, &["checkout", "-q", "feature/foo"]);
        let outcome = integrate_fixture(&fx).unwrap();
        assert_eq!(
            run_git_assert(&fx.repo, &["rev-parse", "feature/foo"]).trim(),
            main_tip,
            "acceptance never moves the branch"
        );
        assert_eq!(outcome.commit, main_tip);
        assert_eq!(
            std::fs::read_to_string(fx.repo.join("shared.txt")).unwrap(),
            "worker version\n"
        );
        let status = run_git_assert(&fx.repo, &["status", "--porcelain"]);
        assert!(status.contains(" M shared.txt"), "{status}");
    }

    /// MANDATORY — same-file conflict: controlled conflict, nothing corrupts,
    /// retry succeeds after the parent side resolves.
    #[test]
    fn same_file_conflict_is_controlled_and_both_workspaces_survive() {
        let fx = workspace_fixture("integ-conflict", "sess-int-3");
        let checkout = std::path::Path::new(&fx.meta.worktree_path);
        write_file(checkout, "shared.txt", "worker chose option B\n");
        snapshot_worker_state(&fx.paths, &fx.run_id).unwrap();

        // Parent changes the same content differently and commits.
        write_file(&fx.repo, "shared.txt", "parent chose option A\n");
        let p1 = commit_all(&fx.repo, "parent picks A");

        let failure = integrate_fixture(&fx).unwrap_err();
        let IntegrationFailure::Conflicted(paths) = &failure else {
            panic!("expected conflict, got {failure:?}");
        };
        assert_eq!(paths, &vec!["shared.txt".to_string()]);

        // Parent untouched by the failed attempt.
        assert_eq!(run_git_assert(&fx.repo, &["rev-parse", "feature/foo"]).trim(), p1);
        assert_eq!(
            std::fs::read_to_string(fx.repo.join("shared.txt")).unwrap(),
            "parent chose option A\n"
        );
        // Worker untouched.
        assert_eq!(
            std::fs::read_to_string(checkout.join("shared.txt")).unwrap(),
            "worker chose option B\n"
        );
        let meta = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
        assert_eq!(meta.state, WorkspaceState::Conflict);
        assert_eq!(meta.conflict.as_ref().unwrap().paths, vec!["shared.txt".to_string()]);

        // Parent resolves (revert commit keeps the lineage, keeps dirty files).
        run_git_assert(&fx.repo, &["revert", "--no-edit", "HEAD"]);
        let resolved_tip = run_git_assert(&fx.repo, &["rev-parse", "feature/foo"]).trim().to_string();
        let outcome = integrate_fixture(&fx).unwrap();
        assert_eq!(
            std::fs::read_to_string(fx.repo.join("shared.txt")).unwrap(),
            "worker chose option B\n"
        );
        assert_eq!(load_meta(&fx.paths, &fx.run_id).unwrap().unwrap().state, WorkspaceState::Integrated);
        // And the branch is still exactly where the USER left it.
        assert_eq!(
            run_git_assert(&fx.repo, &["rev-parse", "feature/foo"]).trim(),
            resolved_tip,
            "acceptance never moves the branch"
        );
        assert_eq!(outcome.commit, resolved_tip);
    }

    /// The parent's UNCOMMITTED work on a path the worker also edited is a
    /// merge INPUT, not a refusal: the three-way merge runs against the
    /// parent's current working tree, so both the user's dirty edit and the
    /// worker's addition survive — still uncommitted, HEAD untouched.
    #[test]
    fn dirty_parent_work_is_merge_input_not_a_refusal() {
        let fx = workspace_fixture("integ-dirty-input", "sess-int-4");
        let checkout = std::path::Path::new(&fx.meta.worktree_path);
        // The worker appends in a different region of the file the parent has
        // dirty edits in. The old design refused here; the corrected design
        // merges.
        write_file(
            checkout,
            "App.tsx",
            "parent-dirty app\nline two\nline three\nworker addition\n",
        );
        snapshot_worker_state(&fx.paths, &fx.run_id).unwrap();

        let head_before =
            run_git_assert(&fx.repo, &["rev-parse", "feature/foo"]).trim().to_string();
        let index_before = std::fs::read(fx.repo.join(".git/index")).unwrap();
        let outcome = integrate_fixture(&fx).unwrap();

        // Three-way merge preserved BOTH sides.
        assert_eq!(
            std::fs::read_to_string(fx.repo.join("App.tsx")).unwrap(),
            "parent-dirty app\nline two\nline three\nworker addition\n",
            "the user's dirty line and the worker's addition both survive: {:?}",
            std::fs::read_to_string(fx.repo.join("App.tsx")),
        );
        assert!(fx.repo.join("parent-only.txt").is_file());
        // Uncommitted and unstaged, exactly like every other acceptance.
        let status = run_git_assert(&fx.repo, &["status", "--porcelain"]);
        assert!(status.contains(" M App.tsx"), "{status}");
        assert!(status.contains("?? parent-only.txt"));
        assert_eq!(outcome.commit, head_before);
        assert_eq!(
            run_git_assert(&fx.repo, &["rev-parse", "feature/foo"]).trim(),
            head_before
        );
        assert_eq!(
            std::fs::read(fx.repo.join(".git/index")).unwrap(),
            index_before,
            "index untouched by the merge-based acceptance"
        );
        assert_eq!(load_meta(&fx.paths, &fx.run_id).unwrap().unwrap().state, WorkspaceState::Integrated);
    }

    /// MANDATORY — two mutating workers: no cross-visibility, first accept
    /// succeeds, second worker's data survives, second accept is deterministic
    /// (clean or conflict), and a third worker on a different file merges clean.
    #[test]
    fn two_workers_are_isolated_and_integrate_deterministically() {
        let fx_a = workspace_fixture("integ-two", "sess-two-a");
        // Same parent repo, same paths, same delegation state: a second worker.
        let fx_b = sibling_fixture(
            fx_a._temp,
            fx_a.paths.clone(),
            fx_a.repo.clone(),
            "sess-two-b",
            fx_a.parent_head.clone(),
        );
        // Same parent-visible tree (commit ids differ by snapshot timestamp).
        assert_eq!(
            commit_tree(&fx_a.repo, &fx_a.meta.baseline_commit).unwrap(),
            commit_tree(&fx_b.repo, &fx_b.meta.baseline_commit).unwrap()
        );
        let repo = fx_a.repo.clone();

        let ca = std::path::Path::new(&fx_a.meta.worktree_path);
        let cb = std::path::Path::new(&fx_b.meta.worktree_path);
        write_file(ca, "shared.txt", "worker A version\n");
        write_file(cb, "shared.txt", "worker B version\n");
        write_file(ca, "a-only.txt", "A file\n");
        write_file(cb, "b-only.txt", "B file\n");

        // Physical isolation: neither can see the other's unintegrated work;
        // the parent sees neither.
        assert_eq!(std::fs::read_to_string(ca.join("shared.txt")).unwrap(), "worker A version\n");
        assert!(!ca.join("b-only.txt").exists());
        assert_eq!(std::fs::read_to_string(cb.join("shared.txt")).unwrap(), "worker B version\n");
        assert!(!cb.join("a-only.txt").exists());
        assert_eq!(
            std::fs::read_to_string(repo.join("shared.txt")).unwrap(),
            "committed shared\n"
        );

        // Accept A: integrates.
        let outcome_a = integrate_with_root(&fx_a.paths, &fx_a.run_id, Some(fx_a.meta.repo_root.clone())).unwrap();
        assert!(outcome_a.files.iter().any(|f| f.path == "shared.txt"));
        assert!(repo.join("a-only.txt").is_file());

        // B remains fully intact after A's acceptance.
        assert_eq!(std::fs::read_to_string(cb.join("shared.txt")).unwrap(), "worker B version\n");
        assert!(cb.join("b-only.txt").is_file());
        assert!(!repo.join("b-only.txt").is_file(), "B must not leak into the parent");

        // Accept B on the same file: deterministic conflict; no data loss.
        let failure = integrate_with_root(&fx_b.paths, &fx_b.run_id, Some(fx_b.meta.repo_root.clone())).unwrap_err();
        assert!(matches!(failure, IntegrationFailure::Conflicted(_)), "{failure:?}");
        assert_eq!(std::fs::read_to_string(cb.join("shared.txt")).unwrap(), "worker B version\n");
        assert_eq!(std::fs::read_to_string(repo.join("shared.txt")).unwrap(), "worker A version\n");

        // A third worker touching a different file integrates cleanly on top.
        let fx_c = sibling_fixture(
            fx_b._temp,
            fx_b.paths.clone(),
            fx_b.repo.clone(),
            "sess-two-c",
            fx_b.parent_head.clone(),
        );
        let cc = std::path::Path::new(&fx_c.meta.worktree_path);
        write_file(cc, "c-file.txt", "C file\n");
        let outcome_c = integrate_with_root(&fx_c.paths, &fx_c.run_id, Some(fx_c.meta.repo_root.clone())).unwrap();
        assert!(repo.join("c-file.txt").is_file());
        assert!(repo.join("a-only.txt").is_file(), "A's integration survives");
        assert_eq!(outcome_c.files.len(), 1);
    }

    /// Detached-HEAD delegation is recorded branchless and never auto-integrates.
    #[test]
    fn detached_head_delegation_refuses_auto_integration() {
        let (_temp, repo) = git_init_repo("integ-detached");
        write_file(&repo, "a.ts", "one\n");
        let head = commit_all(&repo, "initial");
        run_git_assert(&repo, &["checkout", "-q", "--detach", "HEAD"]);

        let temp = TempDir::new().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"), "test".to_string(), temp.path().join("source"),
        );
        let base = meta_dir(&paths, "sess-det");
        std::fs::create_dir_all(&base).unwrap();
        let checkout = base.join(CHECKOUT_DIR);
        let tree = write_tree_from_worktree(&repo, &base.join("baseline.index")).unwrap();
        let baseline = commit_baseline_snapshot(&repo, &tree, "sess-det").unwrap();
        create_owned_worker_checkout(&repo, &checkout, &baseline, "sess-det").unwrap();
        let meta = WorkerWorkspaceMeta {
            schema: META_SCHEMA,
            run_session_id: "sess-det".into(),
            parent_session_id: "sess-parent-1".into(),
            soul_id: "CODING".into(),
            display_name: "CODING 1".into(),
            objective: "work".into(),
            repo_root: canonical_root_str(repo.to_str().unwrap()).unwrap(),
            workspace_root: canonical_root_str(repo.to_str().unwrap()).unwrap(),
            workspace_relative: String::new(),
            parent_head_sha: Some(head.clone()),
            parent_branch: None,
            parent_unborn: false,
            baseline_commit: baseline,
            worker_ref: head_ref("sess-det"),
            baseline_ref: baseline_ref("sess-det"),
            worktree_path: canonical_root_str(checkout.to_str().unwrap()).unwrap(),
            state: WorkspaceState::Active,
            conflict: None,
            integrated_commit: None,
            integration: None,
            cleanup: None,
            project_id: None,
            placement: None,
            environment: None,
            created_at: now_stamp(),
            updated_at: now_stamp(),
        };
        save_meta(&paths, &meta).unwrap();
        write_file(&checkout, "a.ts", "worker edit\n");

        let failure =
            integrate_with_root(&paths, "sess-det", Some(meta.repo_root.clone())).unwrap_err();
        assert!(
            matches!(failure, IntegrationFailure::LineageMismatch(ref m) if m.contains("detached")),
            "{failure:?}"
        );
        // HEAD did not move (the checkout state is exactly as the user left it).
        assert_eq!(
            run_git_assert(&repo, &["rev-parse", "HEAD"]).trim(),
            head
        );
    }

    /// Unborn repo: delegation snapshots fine (parentless baseline); the
    /// integration refuses because there is no lineage to advance.
    #[test]
    fn unborn_repo_delegates_but_never_auto_integrates() {
        let (_temp, repo) = git_init_repo("integ-unborn");
        write_file(&repo, "seed.ts", "first state\n");
        let temp = TempDir::new().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"), "test".to_string(), temp.path().join("source"),
        );
        let base = meta_dir(&paths, "sess-unborn");
        std::fs::create_dir_all(&base).unwrap();
        let checkout = base.join(CHECKOUT_DIR);
        let tree = write_tree_from_worktree(&repo, &base.join("baseline.index")).unwrap();
        let baseline = commit_baseline_snapshot(&repo, &tree, "sess-unborn").unwrap();
        create_owned_worker_checkout(&repo, &checkout, &baseline, "sess-unborn").unwrap();
        let meta = WorkerWorkspaceMeta {
            schema: META_SCHEMA,
            run_session_id: "sess-unborn".into(),
            parent_session_id: "sess-parent-1".into(),
            soul_id: "GENERALIST".into(),
            display_name: "GENERALIST 1".into(),
            objective: "work".into(),
            repo_root: canonical_root_str(repo.to_str().unwrap()).unwrap(),
            workspace_root: canonical_root_str(repo.to_str().unwrap()).unwrap(),
            workspace_relative: String::new(),
            parent_head_sha: None,
            parent_branch: Some("main".into()),
            parent_unborn: true,
            baseline_commit: baseline,
            worker_ref: head_ref("sess-unborn"),
            baseline_ref: baseline_ref("sess-unborn"),
            worktree_path: canonical_root_str(checkout.to_str().unwrap()).unwrap(),
            state: WorkspaceState::Active,
            conflict: None,
            integrated_commit: None,
            integration: None,
            cleanup: None,
            project_id: None,
            placement: None,
            environment: None,
            created_at: now_stamp(),
            updated_at: now_stamp(),
        };
        save_meta(&paths, &meta).unwrap();
        write_file(&checkout, "work.ts", "worker work\n");

        let failure =
            integrate_with_root(&paths, "sess-unborn", Some(meta.repo_root.clone())).unwrap_err();
        assert!(
            matches!(failure, IntegrationFailure::LineageMismatch(ref m) if m.contains("no commits")),
            "{failure:?}"
        );
    }

    /// An empty worker delta integrates as a no-op without moving the branch.
    #[test]
    fn empty_worker_delta_integrates_without_new_commit() {
        let fx = workspace_fixture("integ-empty", "sess-int-5");
        let tip_before = run_git_assert(&fx.repo, &["rev-parse", "feature/foo"]).trim().to_string();
        let outcome = integrate_fixture(&fx).unwrap();
        assert!(outcome.files.is_empty());
        assert_eq!(outcome.commit, tip_before);
        assert_eq!(
            run_git_assert(&fx.repo, &["rev-parse", "feature/foo"]).trim(),
            tip_before
        );
        assert_eq!(
            load_meta(&fx.paths, &fx.run_id).unwrap().unwrap().state,
            WorkspaceState::Integrated
        );
    }

    /// Rewound/rewritten parent history is a different lineage: refuse.
    #[test]
    fn rewound_parent_history_refuses_integration() {
        // Bespoke repo with two commits so the branch can be rewound to an
        // ancestor of the delegation head.
        let (_temp, repo) = git_init_repo("integ-rewound");
        write_file(&repo, "first.ts", "one\n");
        let _c1 = commit_all(&repo, "first");
        write_file(&repo, "second.ts", "two\n");
        let delegation_head = commit_all(&repo, "second");

        let temp = TempDir::new().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"), "test".to_string(), temp.path().join("source"),
        );
        let fx = sibling_fixture(temp, paths, repo.clone(), "sess-int-6", delegation_head.clone());
        let checkout = std::path::Path::new(&fx.meta.worktree_path);
        write_file(checkout, "shared.txt", "worker version\n");
        snapshot_worker_state(&fx.paths, &fx.run_id).unwrap();

        // Parent rewinds the branch below the delegation head (history
        // rewritten). The dirty fixture files do not exist here, so the reset
        // is safe.
        run_git_assert(&repo, &["reset", "--hard", "HEAD~1"]);

        let failure = integrate_fixture(&fx).unwrap_err();
        assert!(
            matches!(failure, IntegrationFailure::LineageMismatch(ref m) if m.contains("rewound or rewritten")),
            "{failure:?}"
        );
    }

    #[test]
    fn merge_tree_output_parser_extracts_tree_and_conflicts() {
        let (tree, conflicts) = parse_merge_tree_output("abc123\n");
        assert_eq!(tree.as_deref(), Some("abc123"));
        assert!(conflicts.is_empty());
        let (tree, conflicts) = parse_merge_tree_output(
            "treeoid\n100644 aaa 1\tb.txt\n100644 bbb 2\tb.txt\n100644 ccc 3\tb.txt\n",
        );
        assert_eq!(tree.as_deref(), Some("treeoid"));
        assert_eq!(conflicts, vec!["b.txt".to_string()]);
    }

    #[test]
    fn journal_entry_refuses_type_and_mode_changes_and_measures_identity() {
        let (_temp, root) = git_init_repo("journal-entry");
        write_file(&root, "plain.txt", "same bytes\n");
        write_file(&root, "gone-later.txt", "to be deleted\n");
        let base = commit_all(&root, "base");

        // A candidate tree that rewrites plain.txt and deletes gone-later.txt
        // produces two ordinary entries with faithful identity.
        write_file(&root, "plain.txt", "same bytes\nand more\n");
        run_git_assert(&root, &["rm", "--quiet", "gone-later.txt"]);
        let merged = commit_all(&root, "candidate");
        // The candidate commit removed both files' new state from the parent
        // worktree; restore the PRE-snapshot disk state, because the real
        // flow snapshots the parent worktree as it stands (disk == snapshot).
        write_file(&root, "plain.txt", "same bytes\n");
        write_file(&root, "gone-later.txt", "to be deleted\n");

        let pre_tree = commit_tree(&root, &base).unwrap();
        let merged_tree = commit_tree(&root, &merged).unwrap();
        let delta = diff_name_status(&root, &pre_tree, &merged_tree).unwrap();
        assert_eq!(delta.len(), 2);
        let mut entries = Vec::new();
        for (change, path) in delta {
            let entry = journal_entry_for(&root, &pre_tree, &merged_tree, &change, &path).unwrap();
            assert_eq!(entry.change, change);
            assert_eq!(entry.path, path);
            entries.push(entry);
        }
        // The modification carries both identities; the deletion carries a
        // post identity of None.
        let modification = entries.iter().find(|e| e.change == "M").unwrap();
        let deletion = entries.iter().find(|e| e.change == "D").unwrap();
        assert!(modification.pre_blob.is_some() && modification.post_blob.is_some());
        assert!(modification.pre_blob != modification.post_blob);
        assert!(deletion.pre_blob.is_some() && deletion.post_blob.is_none());

        // Identity measurement agrees with git about the file on disk —
        // which, at preparation time, holds the pre content.
        let disk = hash_worktree_file(
            &root,
            "plain.txt",
            modification.pre_mode.as_deref(),
            modification.pre_blob.as_deref(),
        )
        .unwrap();
        assert!(worktree_identity_matches(
            &disk,
            modification.pre_mode.as_deref(),
            modification.pre_blob.as_deref(),
        ));
        let gone_disk = hash_worktree_file(
            &root,
            "gone-later.txt",
            deletion.pre_mode.as_deref(),
            deletion.pre_blob.as_deref(),
        )
        .unwrap();
        assert!(worktree_identity_matches(
            &gone_disk,
            deletion.pre_mode.as_deref(),
            deletion.pre_blob.as_deref(),
        ));
    }

    #[test]
    fn p67_worktree_identity_never_treats_directory_as_absent() {
        let (_temp, root) = git_init_repo("p67-directory-identity");
        std::fs::create_dir_all(root.join("occupied")).unwrap();
        let disk = hash_worktree_file(&root, "occupied", None, None).unwrap();
        assert_eq!(disk, WorktreeEntryIdentity::Directory);
        assert!(
            !worktree_identity_matches(&disk, None, None),
            "a directory at a journalled deletion path is drift, not an already-applied deletion"
        );
    }

    #[test]
    fn p67_symlink_identity_is_kind_aware_when_platform_allows_symlinks() {
        let (_temp, root) = git_init_repo("p67-symlink-identity");
        write_file(&root, "target.txt", "target\n");
        let link = root.join("link.txt");
        #[cfg(unix)]
        let created = std::os::unix::fs::symlink("target.txt", &link);
        #[cfg(windows)]
        let created = std::os::windows::fs::symlink_file("target.txt", &link);
        #[cfg(not(any(unix, windows)))]
        let created: std::io::Result<()> = Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "symlinks unsupported",
        ));
        if created.is_err() {
            return;
        }

        let target_oid = hash_blob_bytes(&root, b"target.txt", false).unwrap();
        let disk = hash_worktree_file(
            &root,
            "link.txt",
            Some("120000"),
            Some(&target_oid),
        )
        .unwrap();
        assert_eq!(disk, WorktreeEntryIdentity::Symlink(target_oid.clone()));
        assert!(worktree_identity_matches(
            &disk,
            Some("120000"),
            Some(&target_oid)
        ));
    }

    #[test]
    fn write_blob_to_worktree_replaces_existing_content_atomically() {
        let (_temp, root) = git_init_repo("blob-write");
        write_file(&root, "dir/thing.txt", "old\n");
        write_blob_to_worktree(&root, "dir/thing.txt", b"new bytes\n").unwrap();
        assert_eq!(std::fs::read_to_string(root.join("dir/thing.txt")).unwrap(), "new bytes\n");
        // Creates missing directories for added paths.
        write_blob_to_worktree(&root, "nested/deep/new.txt", b"added\n").unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("nested/deep/new.txt")).unwrap(),
            "added\n"
        );
    }

    // ---- Section G: prepare / release / recovery ----

    #[test]
    fn prepare_for_run_isolates_a_git_parent_and_records_lineage() {
        let fx = workspace_fixture("prep-git", "sess-prep-1");
        // The fixture already used prepare-equivalent plumbing; assert the
        // metadata shape directly.
        let meta = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
        assert_eq!(meta.parent_branch.as_deref(), Some("feature/foo"));
        assert!(meta.parent_head_sha.is_some());
        assert!(!meta.parent_unborn);
        assert_eq!(meta.state, WorkspaceState::Active);
        assert!(meta.worktree_path.ends_with("checkout"));
    }

    /// REPAIR R1-A: a MUTATING soul (CODING) on a non-Git parent fails
    /// delegation closed. No shared workspace is assigned, nothing is routed.
    #[test]
    fn mutating_soul_on_non_git_parent_fails_delegation_closed() {
        let temp = TempDir::new().unwrap();
        let plain = temp.path().join("plain-project");
        std::fs::create_dir_all(&plain).unwrap();
        write_file(&plain, "shared.txt", "parent state\n");
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"), "test".to_string(), temp.path().join("source"),
        );
        let error = prepare_for_run_at(
            &paths,
            "sess-parent-x",
            plain.to_str().unwrap(),
            "sess-prep-2",
            "CODING",
            "CODING 1",
            "objective",
        )
        .expect_err("a mutating run must never share a non-isolatable root");
        let message = format!("{error:?}");
        assert!(message.contains("is not a Git working tree"), "{message}");
        // No workspace exists for the run: nothing shared, nothing routed.
        assert!(load_meta(&paths, "sess-prep-2").unwrap().is_none());
        assert!(!meta_dir(&paths, "sess-prep-2").exists());
    }

    /// REPAIR R1-B: a parent session with NO persisted picker root whose
    /// effective root is the Git source_root still isolates that effective
    /// root. The effective-root fallback chain is what the parent's own tools
    /// resolve, so the worker is isolated against exactly that.
    #[test]
    fn rootless_parent_with_git_source_root_still_isolates_the_effective_root() {
        let temp = TempDir::new().unwrap();
        // The effective parent workspace is paths.source_root — make it a Git repo.
        let source_root = temp.path().join("source");
        std::fs::create_dir_all(&source_root).unwrap();
        run_git_assert(&source_root, &["init", "--initial-branch=main"]);
        run_git_assert(&source_root, &["config", "user.email", "t@t"]);
        run_git_assert(&source_root, &["config", "user.name", "T"]);
        write_file(&source_root, "app.ts", "one\n");
        commit_all(&source_root, "initial");

        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"), "test".to_string(), temp.path().join("source"),
        );
        // A session exists but has NO persisted workspace root — the
        // effective root resolves to paths.source_root. (Same fallback the
        // delegation wiring uses via active_workspace_root.)
        sessions::ensure_session(&paths, "sess-parent-x", "Parent").unwrap();
        assert_eq!(sessions::session_workspace_root(&paths, "sess-parent-x").unwrap(), None);
        let effective = effective_parent_root_fallback(&paths, "sess-parent-x");
        assert_eq!(
            effective.canonicalize().unwrap(),
            source_root.canonicalize().unwrap(),
            "effective root of a rootless session is the source-root fallback"
        );

        let routing = prepare_for_run_at(
            &paths,
            "sess-parent-x",
            effective.to_str().unwrap(),
            "sess-prep-3",
            "CODING",
            "CODING 1",
            "objective",
        )
        .unwrap();
        let RunWorkspaceRouting::Isolated(routed) = routing else {
            panic!("a git effective root must isolate even without a persisted picker root");
        };
        assert!(std::path::Path::new(&routed).join("app.ts").is_file());
        assert_eq!(
            load_meta(&paths, "sess-prep-3").unwrap().unwrap().parent_session_id,
            "sess-parent-x"
        );
    }

    /// The persisted-root-else-source-root fallback used by delegation tests;
    /// mirrors `active_workspace_root`'s no-picker-state branch.
    fn effective_parent_root_fallback(paths: &CodeDwellerPaths, parent_session_id: &str) -> PathBuf {
        sessions::session_project_root(paths, parent_session_id)
            .ok()
            .flatten()
            .unwrap_or_else(|| paths.source_root.clone())
    }

    /// REPAIR R1-C: the read-only routing is provably safe — RESEARCH grants
    /// no write tools and no command execution per the authoritative matrix.
    #[test]
    fn read_only_soul_keeps_shared_root_only_when_proven_read_only() {
        assert!(soul_is_mutating("CODING"), "CODING writes and runs commands");
        assert!(soul_is_mutating("GENERALIST"));
        assert!(soul_is_mutating("WRITER"), "WRITER grants write_file");
        assert!(soul_is_mutating("totally-unknown"), "unknown souls fail closed");
        // RESIDUAL 1: RESEARCH carries a conditional artifact-write grant
        // (`artifact_write_tools = [write_file, write_file_chunked]`), so its
        // COMPLETE possible capability includes project writes. It mutates.
        assert!(soul_is_mutating("RESEARCH"), "artifact-write grant is a mutation path");
        // Genuinely non-mutating: no write route and no command execution.
        assert!(!soul_is_mutating("GOALKEEPER"));
        assert!(!soul_is_mutating("BROWSER"));

        // RESIDUAL 1 regression: RESEARCH on a non-Git parent must NOT receive
        // SharedReadOnly — its legitimate artifact-write capability makes it a
        // mutator, so delegation fails closed instead of sharing the root.
        let temp = TempDir::new().unwrap();
        let plain = temp.path().join("plain-project");
        std::fs::create_dir_all(&plain).unwrap();
        write_file(&plain, "shared.txt", "parent state\n");
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"), "test".to_string(), temp.path().join("source"),
        );
        let error = prepare_for_run_at(
            &paths,
            "sess-parent-x",
            plain.to_str().unwrap(),
            "sess-prep-4",
            "RESEARCH",
            "RESEARCH 1",
            "objective",
        )
        .expect_err("RESEARCH can write via its artifact grant; it must not share the root");
        let message = format!("{error:?}");
        assert!(message.contains("worker workspace isolation failed"), "{message}");
        assert!(load_meta(&paths, "sess-prep-4").unwrap().is_none(), "no shared workspace assigned");

        // A soul with NO write route and NO commands keeps SharedReadOnly.
        let routing = prepare_for_run_at(
            &paths,
            "sess-parent-x",
            plain.to_str().unwrap(),
            "sess-prep-5",
            "BROWSER",
            "BROWSER 1",
            "objective",
        )
        .unwrap();
        assert_eq!(routing, RunWorkspaceRouting::SharedReadOnly);

        // R1 repair: Git isolation being AVAILABLE must not force a private
        // worktree onto a provably read-only soul — it shares the parent's
        // read view on a Git project too (spec §6.1, plan P2 item 7).
        let (_temp_git, repo) = git_init_repo("prep-shared-git");
        write_file(&repo, "a.ts", "one\n");
        commit_all(&repo, "initial");
        let routing = prepare_for_run_at(
            &paths,
            "sess-parent-x",
            repo.to_str().unwrap(),
            "sess-prep-6",
            "BROWSER",
            "BROWSER 1",
            "objective",
        )
        .unwrap();
        assert_eq!(
            routing,
            RunWorkspaceRouting::SharedReadOnly,
            "a read-only soul must not receive a worktree merely because isolation is possible"
        );
        assert!(
            load_meta(&paths, "sess-prep-6").unwrap().is_none(),
            "no private workspace (and therefore no baseline) is created for a shared read"
        );
    }

    /// Git parent: preparation succeeds once, then refuses a duplicate.
    #[test]
    fn prepare_refuses_duplicate_workspace() {
        let temp = TempDir::new().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"), "test".to_string(), temp.path().join("source"),
        );
        let (_temp, repo) = git_init_repo("prep-dup");
        write_file(&repo, "a.ts", "one\n");
        commit_all(&repo, "initial");
        let routing = prepare_for_run_at(&paths, "sess-parent-x", repo.to_str().unwrap(), "sess-prep-3", "CODING", "CODING 1", "objective")
            .unwrap();
        let RunWorkspaceRouting::Isolated(first) = routing else {
            panic!("git parent must isolate");
        };
        assert!(std::path::Path::new(&first).join("a.ts").is_file());
        assert!(prepare_for_run_at(&paths, "sess-parent-x", repo.to_str().unwrap(), "sess-prep-3", "CODING", "CODING 1", "objective").is_err());
        // Parent identity is stamped durably.
        assert_eq!(
            load_meta(&paths, "sess-prep-3").unwrap().unwrap().parent_session_id,
            "sess-parent-x"
        );
    }

    #[test]
    fn release_removes_checkout_and_refs_but_keeps_tombstone() {
        let fx = legacy_release_workspace_fixture("release-basic");
        let checkout = std::path::Path::new(&fx.meta.worktree_path);
        assert!(checkout.is_dir());
        assert!(resolve_ref(&fx.repo, &baseline_ref(&fx.run_id)).is_some());
        let checkout_path = fx.meta.worktree_path.clone();
        let stable_account_sid = crate::agent_subprocess::generate_worker_workspace_sid()
            .expect("Windows private cleanup regression needs a stable-account SID");
        let holder = crate::sandbox_account::SandboxOrdinaryAccessHolder::workspace(
            &fx.run_id,
            "workspace-private-cleanup",
            "inc-private-cleanup",
        );
        let authorization =
            crate::workspace_assignment::WorkspaceGrantAuthorization::for_owned_or_disposable_state(
                &fx.run_id,
                std::slice::from_ref(&checkout_path),
            )
            .unwrap();
        crate::sandbox_account::acquire_sandbox_ordinary_access(
            &fx.paths,
            &stable_account_sid,
            1,
            &holder,
            &checkout_path,
            &authorization,
        )
        .unwrap();

        // Active work refuses an acceptance-authorized release: nothing is
        // deleted and no cleanup intent is recorded.
        assert!(
            release_worker_workspace(&fx.paths, &fx.run_id, DisposalReason::AcceptedResult)
                .is_err()
        );
        assert!(checkout.is_dir(), "refused release must not delete anything");
        assert!(
            crate::sandbox_account::load_sandbox_ordinary_access_record(
                &fx.paths.data_root,
                &checkout_path,
            )
            .unwrap()
            .is_some(),
            "refused release must retain stable-account access"
        );
        let meta = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
        assert!(meta.cleanup.is_none(), "refused release records no cleanup attempt");

        // Post-integration release (the acceptance precondition): physical
        // removal is verified and the tombstone carries a Removed record.
        let mut meta = meta;
        meta.state = WorkspaceState::Integrated;
        meta.integrated_commit = Some(meta.baseline_commit.clone());
        save_meta(&fx.paths, &meta).unwrap();
        let outcome =
            release_worker_workspace(&fx.paths, &fx.run_id, DisposalReason::AcceptedResult).unwrap();
        assert!(outcome.removed && outcome.failure.is_none(), "{outcome:?}");
        assert!(!checkout.exists(), "checkout removed");
        assert!(
            crate::sandbox_account::load_sandbox_ordinary_access_record(
                &fx.paths.data_root,
                &checkout_path,
            )
            .unwrap()
            .is_none(),
            "private stable-account access must contract before checkout deletion"
        );
        assert!(resolve_ref(&fx.repo, &baseline_ref(&fx.run_id)).is_none(), "baseline ref deleted");
        assert!(resolve_ref(&fx.repo, &head_ref(&fx.run_id)).is_none(), "head ref deleted");
        let meta = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
        assert_eq!(meta.state, WorkspaceState::Released);
        let cleanup = meta.cleanup.expect("cleanup record persisted");
        assert_eq!(cleanup.status, CleanupStatus::Removed);
        assert_eq!(cleanup.attempts, 1);
        let worktrees = run_git_assert(&fx.repo, &["worktree", "list", "--porcelain"]);
        assert!(!worktrees.contains(&fx.run_id), "worktree unregistered: {worktrees}");
        // Second release is idempotent.
        release_worker_workspace(&fx.paths, &fx.run_id, DisposalReason::AcceptedResult)
            .unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn locked_checkout_reports_failed_cleanup_and_retries() {
        let fx = legacy_release_workspace_fixture("release-locked");
        let mut meta = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
        meta.state = WorkspaceState::Integrated;
        meta.integrated_commit = Some(meta.baseline_commit.clone());
        save_meta(&fx.paths, &meta).unwrap();

        let checkout = std::path::PathBuf::from(&fx.meta.worktree_path);
        let locked_path = checkout.join("held.dll");
        std::fs::write(&locked_path, "in use").unwrap();
        // Hold the file with no sharing flags: deletion fails this attempt.
        use std::os::windows::fs::OpenOptionsExt;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&locked_path)
            .unwrap();

        let outcome =
            release_worker_workspace(&fx.paths, &fx.run_id, DisposalReason::AcceptedResult)
                .unwrap();
        assert!(!outcome.removed, "a locked file must fail the attempt");
        let failure = outcome.failure.expect("failure is reported");
        assert_eq!(failure.category, CleanupFailureCategory::Locked);
        assert!(failure.retryable);

        // Nothing was destroyed or forgotten: state, refs, and the record of
        // the failed attempt are all durable.
        let meta = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
        assert_eq!(meta.state, WorkspaceState::Integrated, "no false Released");
        assert!(
            resolve_ref(&fx.repo, &baseline_ref(&fx.run_id)).is_some(),
            "refs survive a failed attempt"
        );
        let record = meta.cleanup.expect("cleanup record persisted");
        assert_eq!(record.status, CleanupStatus::Failed);
        assert!(record.verified_ownership, "ownership was proven before deletion began");
        assert!(
            record.verified_path_identity.is_some(),
            "the retry proof binds to the physical directory instance"
        );
        assert!(checkout.exists(), "workspace retained");

        // The lock releases; the retry converges without re-verifying (the
        // `.git` marker may already be gone from the partial deletion).
        drop(file);
        let outcome =
            release_worker_workspace(&fx.paths, &fx.run_id, DisposalReason::AcceptedResult)
                .unwrap();
        assert!(outcome.removed, "retry after lock release converges: {outcome:?}");
        assert_eq!(
            load_meta(&fx.paths, &fx.run_id).unwrap().unwrap().state,
            WorkspaceState::Released
        );
    }

    /// P10 adversarial retry: a prior failed cleanup may have durably proven
    /// the original directory. If that directory is later removed and an
    /// unrelated directory appears at the same path, the old proof must not be
    /// transferable. Path equality is never delete authority.
    #[test]
    fn cleanup_retry_never_deletes_recreated_directory_at_same_path() {
        let fx = legacy_release_workspace_fixture("release-recreated-root");
        let checkout = std::path::PathBuf::from(&fx.meta.worktree_path);
        let original_identity =
            crate::worker_filesystem::directory_instance_identity(&checkout).unwrap();

        let mut meta = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
        meta.state = WorkspaceState::Integrated;
        meta.cleanup = Some(CleanupRecord {
            status: CleanupStatus::Failed,
            failure: Some(CleanupFailure {
                category: CleanupFailureCategory::Locked,
                detail: "simulated earlier partial cleanup".to_string(),
                attempted_at: now_stamp(),
                retryable: true,
            }),
            attempts: 1,
            last_attempt_at: Some(now_stamp()),
            disposal_reason: Some(DisposalReason::AcceptedResult),
            result_revision: None,
            verified_ownership: true,
            verified_path_identity: Some(original_identity),
        });
        save_meta(&fx.paths, &meta).unwrap();

        // The original owned worktree disappears between attempts, then an
        // unrelated directory is recreated at exactly the same path.
        run_git_assert(
            &fx.repo,
            &["worktree", "remove", "--force", &checkout.to_string_lossy()],
        );
        std::fs::create_dir_all(&checkout).unwrap();
        std::fs::write(checkout.join("foreign.txt"), "must survive\n").unwrap();

        let outcome =
            release_worker_workspace(&fx.paths, &fx.run_id, DisposalReason::AcceptedResult)
                .unwrap();
        assert!(!outcome.removed);
        let failure = outcome.failure.expect("replacement must be reported");
        assert_eq!(failure.category, CleanupFailureCategory::AmbiguousOwnership);
        assert!(!failure.retryable);
        assert_eq!(
            std::fs::read_to_string(checkout.join("foreign.txt")).unwrap(),
            "must survive\n",
            "the recreated unrelated directory is untouched"
        );
    }

    #[cfg(windows)]
    #[test]
    fn junction_swapped_checkout_is_never_deleted_and_external_data_survives() {
        let temp = TempDir::new().unwrap();
        // External "user data" directory the junction will point at.
        let external = temp.path().join("external-user-data");
        std::fs::create_dir_all(&external).unwrap();
        std::fs::write(external.join("sentinel.txt"), "must survive").unwrap();

        let fx = legacy_release_workspace_fixture("release-swap");
        let mut meta = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
        meta.state = WorkspaceState::Integrated;
        save_meta(&fx.paths, &meta).unwrap();
        // Replace the owned checkout with a junction to the external data.
        let checkout = std::path::PathBuf::from(&meta.worktree_path);
        std::fs::remove_dir_all(&checkout).unwrap();
        let mut mklink_command = std::process::Command::new("cmd");
        mklink_command
            .args(["/C", "mklink", "/J"])
            .arg(&checkout)
            .arg(&external);
        crate::windows_spawn::mark_no_window(&mut mklink_command);
        let mklink = mklink_command.output().unwrap();
        assert!(
            mklink.status.success(),
            "mklink /J failed: {}",
            String::from_utf8_lossy(&mklink.stderr)
        );

        let outcome =
            release_worker_workspace(&fx.paths, &fx.run_id, DisposalReason::AcceptedResult)
                .unwrap();
        assert!(!outcome.removed);
        let failure = outcome.failure.expect("ambiguous ownership reported");
        assert_eq!(failure.category, CleanupFailureCategory::AmbiguousOwnership);
        assert!(!failure.retryable);
        // Refs are untouched: they are removed only after physical deletion.
        assert!(resolve_ref(&fx.repo, &baseline_ref(&fx.run_id)).is_some());
        assert_eq!(
            std::fs::read_to_string(external.join("sentinel.txt")).unwrap(),
            "must survive",
            "external junction target survives cleanup"
        );
        assert!(
            std::fs::symlink_metadata(&checkout)
                .unwrap()
                .file_type()
                .is_symlink(),
            "the junction itself was not destroyed either"
        );
    }

    #[test]
    fn stopped_workspace_survives_recovery_resumes_in_place_and_can_be_taken_over() {
        let fx = workspace_fixture("stopped-resume", "sess-stopped-resume-1");
        sessions::ensure_session(&fx.paths, "sess-parent-1", "Parent").unwrap();
        ensure_run_session(&fx.paths, "sess-parent-1", &fx.run_id);
        let checkout = std::path::PathBuf::from(&fx.meta.worktree_path);
        write_file(&checkout, "paused-work.txt", "retained worker state\n");

        stop_worker_workspace(&fx.paths, &fx.run_id).unwrap();
        let stopped = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
        assert_eq!(stopped.state, WorkspaceState::Stopped);
        assert_eq!(std::path::Path::new(&stopped.worktree_path), checkout.as_path());
        assert!(
            release_worker_workspace(&fx.paths, &fx.run_id, DisposalReason::AcceptedResult)
                .is_err()
        );

        // Old-build Stopped metadata is interpreted as retained paused work on boot.
        recover_all(&fx.paths);
        let recovered = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
        assert_eq!(recovered.state, WorkspaceState::Stopped);
        assert_eq!(std::fs::read_to_string(checkout.join("paused-work.txt")).unwrap(), "retained worker state\n");

        resume_worker_workspace(&fx.paths, &fx.run_id).unwrap();
        let resumed = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
        assert_eq!(resumed.state, WorkspaceState::Active);
        assert_eq!(std::path::Path::new(&resumed.worktree_path), checkout.as_path());

        stop_worker_workspace(&fx.paths, &fx.run_id).unwrap();
        takeover_preflight(&fx.paths, &fx.run_id, "sess-parent-1").unwrap();
        takeover_worker_workspace(&fx.paths, &fx.run_id).unwrap();
        let taken = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
        assert_eq!(taken.state, WorkspaceState::TakenOver);
        assert_eq!(std::path::Path::new(&taken.worktree_path), checkout.as_path());
    }

    #[test]
    fn taken_over_workspace_cannot_regress_to_stopped_or_active() {
        let fx = workspace_fixture("taken-over-permanent", "sess-taken-over-permanent");
        let mut meta = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
        meta.state = WorkspaceState::TakenOver;
        save_meta(&fx.paths, &meta).unwrap();

        stop_worker_workspace(&fx.paths, &fx.run_id).unwrap();
        assert_eq!(
            load_meta(&fx.paths, &fx.run_id).unwrap().unwrap().state,
            WorkspaceState::TakenOver
        );
        assert!(resume_worker_workspace(&fx.paths, &fx.run_id).is_err());
        on_run_turn_committed(&fx.paths, &fx.run_id, RunStatus::Working);
        assert_eq!(
            load_meta(&fx.paths, &fx.run_id).unwrap().unwrap().state,
            WorkspaceState::TakenOver
        );
    }

    #[test]
    fn recover_rebuilds_a_lost_checkout_from_the_head_ref() {
        let fx = workspace_fixture("recover-lost", "sess-rec-1");
        ensure_run_session(&fx.paths, "sess-rec-parent", "sess-rec-1");
        let checkout = std::path::PathBuf::from(&fx.meta.worktree_path);
        write_file(&checkout, "precious.txt", "uncommitted worker work\n");
        let head = snapshot_worker_state(&fx.paths, &fx.run_id).unwrap();

        // The checkout directory is lost (crash, cleanup bug, anything).
        std::fs::remove_dir_all(&checkout).unwrap();
        assert!(!checkout.exists());

        recover_all(&fx.paths);

        assert!(checkout.is_dir(), "checkout rebuilt");
        assert_eq!(
            std::fs::read_to_string(checkout.join("precious.txt")).unwrap(),
            "uncommitted worker work\n",
            "every durable byte of worker work survives recovery"
        );
        assert_eq!(
            resolve_ref(&fx.repo, &head_ref(&fx.run_id)).as_deref(),
            Some(head.as_str()),
            "run identity preserved across recovery"
        );
    }

    fn execution_owner_permit(run_id: &str) -> crate::worker_execution::ExecutionPermitIdentity {
        crate::worker_execution::ExecutionPermitIdentity {
            schema_version: crate::worker_execution::EXECUTION_OWNER_SCHEMA_VERSION,
            permit_id: format!("permit-{run_id}"),
            admission: crate::worker_execution::ExecutionAdmissionSnapshot {
                run_session_id: run_id.to_string(),
                workspace_id: format!("ws-{run_id}"),
                workspace_incarnation: format!("inc-{run_id}"),
                assignment_revision: 1,
                process_owner: run_id.to_string(),
                capability_lease_revision: 1,
                capability_lease_fingerprint: "a".repeat(64),
                target_fingerprint: "b".repeat(64),
                workspace_candidate_fingerprint: "c".repeat(64),
                permission_fingerprint: "d".repeat(64),
                permission_revision: 1,
                environment_identity: format!("ws-{run_id}:inc-{run_id}"),
                environment_generation: None,
                backend_policy_revision: 1,
                command_fingerprint: "e".repeat(64),
                route: crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
            },
            issued_at: now_stamp(),
        }
    }

    #[test]
    fn boot_orchestration_reconciles_owners_and_recovers_workspaces_together() {
        let fx = workspace_fixture("recover-workers", "sess-rec-workers");
        ensure_run_session(&fx.paths, "sess-rec-parent", "sess-rec-workers");
        let checkout = std::path::PathBuf::from(&fx.meta.worktree_path);
        write_file(&checkout, "precious.txt", "uncommitted worker work\n");
        let head = snapshot_worker_state(&fx.paths, &fx.run_id).unwrap();
        std::fs::remove_dir_all(&checkout).unwrap();
        assert!(!checkout.exists());

        // A queued owner that never launched: its evidence must be settled
        // before the workspace pass is allowed to run.
        let queued = crate::worker_execution::queue_execution_owner(
            &fx.paths,
            execution_owner_permit(&fx.run_id),
        )
        .unwrap();

        crate::worker_workspace::recover_all_workers(&fx.paths);

        // Execution-owner reconciliation ran through the production entry point.
        let owner =
            crate::worker_execution::load_execution_owner(&fx.paths, &queued.owner_id).unwrap();
        assert!(matches!(
            owner.state,
            crate::worker_execution::ExecutionOwnershipState::Finalized {
                kind: crate::worker_execution::ExecutionFinalizationKind::CancelledBeforeLaunch,
                process: None,
                ..
            }
        ));
        // THEN workspace recovery ran: the lost checkout is rebuilt from the
        // durable ref with every durable byte intact.
        assert!(checkout.is_dir(), "checkout rebuilt by the workspace pass");
        assert_eq!(
            std::fs::read_to_string(checkout.join("precious.txt")).unwrap(),
            "uncommitted worker work\n",
            "every durable byte of worker work survives recovery"
        );
        assert_eq!(
            resolve_ref(&fx.repo, &head_ref(&fx.run_id)).as_deref(),
            Some(head.as_str()),
            "run identity preserved across recovery"
        );
    }

    /// Adversarial: boot recovery invoked repeatedly — a double-scheduled
    /// boot pass, a second crash during recovery, a monitoring re-drive — must
    /// converge. The second pass changes nothing the first already settled.
    #[test]
    fn boot_recovery_invoked_repeatedly_converges_to_the_same_durable_state() {
        let fx = workspace_fixture("p10-double-boot", "sess-p10-double-boot");
        ensure_run_session(&fx.paths, "sess-rec-parent", &fx.run_id);
        // Stage a crash: the checkout vanished under a live workspace record.
        let checkout = std::path::PathBuf::from(&fx.meta.worktree_path);
        write_file(&checkout, "precious.txt", "uncommitted worker work\n");
        let head = snapshot_worker_state(&fx.paths, &fx.run_id).unwrap();
        std::fs::remove_dir_all(&checkout).unwrap();

        recover_all_workers(&fx.paths);
        let first_meta = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
        let first_tree = std::fs::read_to_string(checkout.join("precious.txt")).unwrap();

        recover_all_workers(&fx.paths);
        recover_all_workers(&fx.paths);

        let final_meta = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
        assert_eq!(final_meta.state, first_meta.state);
        assert_eq!(final_meta.worker_ref, first_meta.worker_ref);
        assert_eq!(final_meta.baseline_commit, first_meta.baseline_commit);
        assert_eq!(
            resolve_ref(&fx.repo, &head_ref(&fx.run_id)).as_deref(),
            Some(head.as_str()),
            "the durable head never moves during repeated reconciliation"
        );
        assert_eq!(
            std::fs::read_to_string(checkout.join("precious.txt")).unwrap(),
            first_tree,
            "repeated recovery never rewrites or double-applies worker material"
        );
    }

    /// Shared execution does not mean unprotected deletion: a run with no
    /// workspace record (shared/root execution) releases as a no-op and the
    /// parent project it executed in is never a deletion target.
    #[test]
    fn cleanup_of_a_workspaceless_shared_run_never_touches_the_parent_project() {
        let (temp, repo) = git_init_repo_on("p10-shared-noop", "feature/foo");
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            temp.path().join("source"),
        );
        sessions::ensure_session(&paths, "sess-p10-shared-parent", "Parent").unwrap();
        let run = sessions::create_legacy_run_session_fixture(
            &paths,
            "sess-p10-shared-parent",
            "CODING",
            "shared read run",
        )
        .unwrap();
        let run_id = run.session_id().to_string();
        write_file(&repo, "parent-precious.txt", "parent bytes\n");
        run_git_assert(&repo, &["add", "-A"]);
        run_git_assert(
            &repo,
            &["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-m", "parent"],
        );
        let head_before = resolve_ref(&repo, "HEAD");

        let outcome = release_worker_workspace_with_result(
            &paths,
            &run_id,
            DisposalReason::AcceptedResult,
            None,
        )
        .unwrap();
        assert!(outcome.removed, "no workspace record: release is a no-op");
        assert!(repo.join("parent-precious.txt").is_file());
        assert_eq!(
            resolve_ref(&repo, "HEAD"),
            head_before,
            "the shared parent project is untouched by worker cleanup"
        );
    }

    /// P10 measurement bench. Not a pass/fail gate: run with
    /// `cargo test --lib -- --ignored p10_measure` and record the printed
    /// values. Measures workspace preparation, startup reconciliation with
    /// 0/3/8 workers, and cleanup latency on a real local Git repository.
    #[test]
    #[ignore = "P10 measurement bench"]
    fn p10_measure_workspace_preparation_cleanup_and_startup_recovery() {
        use std::time::Instant;
        let (temp, repo) = git_init_repo_on("p10-ws-bench", "feature/foo");
        let _ = seed_parent_repo(&repo);
        run_git_assert(&repo, &["branch", "main", "HEAD"]);
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            temp.path().join("source"),
        );
        sessions::ensure_session(&paths, "sess-p10-ws-bench-parent", "Parent").unwrap();

        let started = Instant::now();
        recover_all_workers(&paths);
        println!("P10-MEASURE startup_reconciliation workers=0 {:?}", started.elapsed());

        let target = sessions::RunTargetBinding {
            schema_version: sessions::RUN_TARGET_BINDING_SCHEMA_VERSION,
            effective_workspace_root: canonical_root_str(repo.to_str().unwrap()).unwrap(),
            repository_root: Some(canonical_root_str(repo.to_str().unwrap()).unwrap()),
            selected_relative_scope: Some(String::new()),
            project_id: Some("project-p10-ws-bench".to_string()),
        };
        let mut run_ids = Vec::new();
        for index in 0..3 {
            let run = sessions::create_legacy_run_session_fixture(
                &paths,
                "sess-p10-ws-bench-parent",
                "CODING",
                "bench",
            )
            .unwrap();
            let run_id = run.session_id().to_string();
            let started = Instant::now();
            prepare_for_run_bound(
                &paths,
                "sess-p10-ws-bench-parent",
                &run_id,
                "CODING",
                "CODING 1",
                "objective",
                &target,
                sessions::RunWorkspaceRequirement::Isolated,
            )
            .unwrap();
            println!("P10-MEASURE workspace_preparation index={index} {:?}", started.elapsed());
            run_ids.push(run_id);
        }
        let started = Instant::now();
        recover_all_workers(&paths);
        println!("P10-MEASURE startup_reconciliation workers=3 {:?}", started.elapsed());

        for index in 3..8 {
            let run = sessions::create_legacy_run_session_fixture(
                &paths,
                "sess-p10-ws-bench-parent",
                "CODING",
                "bench",
            )
            .unwrap();
            let run_id = run.session_id().to_string();
            let started = Instant::now();
            prepare_for_run_bound(
                &paths,
                "sess-p10-ws-bench-parent",
                &run_id,
                "CODING",
                "CODING 1",
                "objective",
                &target,
                sessions::RunWorkspaceRequirement::Isolated,
            )
            .unwrap();
            println!("P10-MEASURE workspace_preparation index={index} {:?}", started.elapsed());
            run_ids.push(run_id);
        }
        let started = Instant::now();
        recover_all_workers(&paths);
        println!("P10-MEASURE startup_reconciliation workers=8 {:?}", started.elapsed());

        for (index, run_id) in run_ids.iter().enumerate() {
            let mut meta = load_meta(&paths, run_id).unwrap().unwrap();
            meta.state = WorkspaceState::Integrated;
            save_meta(&paths, &meta).unwrap();
            let started = Instant::now();
            let outcome =
                release_worker_workspace_with_result(&paths, run_id, DisposalReason::AcceptedResult, None)
                    .unwrap();
            println!(
                "P10-MEASURE cleanup index={index} removed={} {:?}",
                outcome.removed,
                started.elapsed()
            );
        }
    }

    /// P10 residue fixture: everything `prepare_for_run_bound` writes BEFORE
    /// the durable meta commit, without the meta. This is exactly what a crash
    /// between `create_dir_all(base_dir)`/worktree add and `save_meta` leaves
    /// on disk.
    fn crashed_preparation_fixture(
        label: &str,
        run_id: &str,
        project_id: &str,
    ) -> (TempDir, CodeDwellerPaths, PathBuf, String, sessions::RunTargetBinding, WorkspaceLocation) {
        let (temp, repo) = git_init_repo_on(label, "feature/foo");
        let parent_head = seed_parent_repo(&repo);
        run_git_assert(&repo, &["branch", "main", "HEAD"]);
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            temp.path().join("source"),
        );
        let target = sessions::RunTargetBinding {
            schema_version: sessions::RUN_TARGET_BINDING_SCHEMA_VERSION,
            effective_workspace_root: canonical_root_str(repo.to_str().unwrap()).unwrap(),
            repository_root: Some(canonical_root_str(repo.to_str().unwrap()).unwrap()),
            selected_relative_scope: Some(String::new()),
            project_id: Some(project_id.to_string()),
        };
        let location = resolve_workspace_location(
            &paths,
            run_id,
            target.project_id.as_deref(),
            Some(&target.effective_workspace_root),
        )
        .unwrap();
        (
            temp,
            paths,
            repo,
            parent_head,
            target,
            location,
        )
    }

    /// A crash during initial preparation (reservation created, checkout not
    /// created) leaves the meta dir and scratch indexes behind. The retry must
    /// adopt that provably-owned residue and succeed, not reject the run
    /// forever: nothing else writes into `worker-workspaces/<run-id>` or those
    /// exact scratch names, and the workspace was never activated (no meta).
    #[test]
    fn crashed_preparation_residue_is_adopted_and_preparation_retries() {
        let run_id = "sess-p10-residue-meta";
        let (_temp, paths, repo, _head, target, _location) =
            crashed_preparation_fixture("p10-residue-meta", run_id, "project-p10-residue");
        ensure_run_session(&paths, "sess-parent-1", run_id);
        let base_dir = meta_dir(&paths, run_id);
        std::fs::create_dir_all(&base_dir).unwrap();
        std::fs::write(base_dir.join("baseline.index"), b"scratch index bytes").unwrap();

        let routing = prepare_for_run_bound(
            &paths,
            "sess-parent-1",
            run_id,
            "CODING",
            "CODING 1",
            "objective",
            &target,
            sessions::RunWorkspaceRequirement::Isolated,
        )
        .expect("preparation retries over its own crashed residue");

        assert!(matches!(routing, RunWorkspaceRouting::Isolated(_)));
        assert!(load_meta(&paths, run_id).unwrap().is_some());
        let _ = repo;
    }

    /// The wider crash window: `git worktree add` completed when the process
    /// died, so a registered-but-never-activated checkout exists. Adoption
    /// removes it only after repository identity, the run-scoped baseline,
    /// detached HEAD, and a clean working tree all prove it is exactly the
    /// checkout initial preparation created, then completes preparation.
    #[test]
    fn crashed_preparation_checkout_residue_is_adopted_and_recreated() {
        let run_id = "sess-p10-residue-checkout";
        let (_temp, paths, repo, parent_head, target, location) =
            crashed_preparation_fixture("p10-residue-checkout", run_id, "project-p10-residue-co");
        ensure_run_session(&paths, "sess-parent-1", run_id);
        let base_dir = meta_dir(&paths, run_id);
        std::fs::create_dir_all(&base_dir).unwrap();
        std::fs::write(base_dir.join("worker.index"), b"scratch").unwrap();
        run_git_assert(
            &repo,
            &["update-ref", &baseline_ref(run_id), &parent_head],
        );
        run_git_assert(
            &repo,
            &[
                "worktree",
                "add",
                "--detach",
                &location.checkout.to_string_lossy(),
                &parent_head,
            ],
        );
        crate::worker_filesystem::bind_worktree_owner(&repo, &location.checkout, run_id)
            .unwrap();
        let routing = prepare_for_run_bound(
            &paths,
            "sess-parent-1",
            run_id,
            "CODING",
            "CODING 1",
            "objective",
            &target,
            sessions::RunWorkspaceRequirement::Isolated,
        )
        .expect("preparation retries over a crashed checkout");

        assert!(matches!(routing, RunWorkspaceRouting::Isolated(_)));
        assert!(location.checkout.join("App.tsx").is_file());
        assert!(load_meta(&paths, run_id).unwrap().is_some());
        let _ = (repo, parent_head);
    }


    /// Adversarial: even a worktree whose repository, detached HEAD, and
    /// run-scoped baseline all match may have gained bytes after the crash.
    /// Preparation itself never writes working-tree content after `worktree
    /// add`, so any dirty/untracked entry is external material and must block
    /// automatic deletion rather than being assumed disposable residue.
    #[test]
    fn crashed_preparation_checkout_with_new_worktree_bytes_is_retained() {
        let run_id = "sess-p10-residue-dirty-checkout";
        let (_temp, paths, repo, parent_head, target, location) = crashed_preparation_fixture(
            "p10-residue-dirty-checkout",
            run_id,
            "project-p10-residue-dirty",
        );
        ensure_run_session(&paths, "sess-parent-1", run_id);
        let base_dir = meta_dir(&paths, run_id);
        std::fs::create_dir_all(&base_dir).unwrap();
        std::fs::write(base_dir.join("worker.index"), b"scratch").unwrap();
        run_git_assert(
            &repo,
            &["update-ref", &baseline_ref(run_id), &parent_head],
        );
        run_git_assert(
            &repo,
            &[
                "worktree",
                "add",
                "--detach",
                &location.checkout.to_string_lossy(),
                &parent_head,
            ],
        );
        crate::worker_filesystem::bind_worktree_owner(&repo, &location.checkout, run_id)
            .unwrap();
        write_file(
            &location.checkout,
            "post-crash-user-bytes.txt",
            "must not be inferred disposable\n",
        );

        let error = prepare_for_run_bound(
            &paths,
            "sess-parent-1",
            run_id,
            "CODING",
            "CODING 1",
            "objective",
            &target,
            sessions::RunWorkspaceRequirement::Isolated,
        )
        .expect_err("new bytes in crashed checkout must block automatic deletion");

        assert!(
            format!("{error:?}").to_lowercase().contains("retained"),
            "the refusal should preserve the changed checkout: {error:?}"
        );
        assert!(
            location.checkout.join("post-crash-user-bytes.txt").is_file(),
            "post-crash bytes survive untouched"
        );
    }


    /// Exact residue NAMES are not enough: initial preparation writes regular
    /// scratch files, never directories/reparse entries. A wrong-type entry
    /// under an allowlisted name must block before the proven crashed checkout
    /// is touched; otherwise an inspection/removal failure could be silently
    /// skipped and still authorize deletion.
    #[test]
    fn wrong_type_allowlisted_preparation_residue_blocks_before_checkout_deletion() {
        let run_id = "sess-p10-residue-wrong-type";
        let (_temp, paths, repo, parent_head, target, location) = crashed_preparation_fixture(
            "p10-residue-wrong-type",
            run_id,
            "project-p10-residue-wrong-type",
        );
        ensure_run_session(&paths, "sess-parent-1", run_id);
        let base_dir = meta_dir(&paths, run_id);
        std::fs::create_dir_all(base_dir.join("baseline.index")).unwrap();
        std::fs::write(
            base_dir.join("baseline.index").join("foreign.bin"),
            b"not an index file",
        )
        .unwrap();
        run_git_assert(
            &repo,
            &["update-ref", &baseline_ref(run_id), &parent_head],
        );
        run_git_assert(
            &repo,
            &[
                "worktree",
                "add",
                "--detach",
                &location.checkout.to_string_lossy(),
                &parent_head,
            ],
        );

        let error = prepare_for_run_bound(
            &paths,
            "sess-parent-1",
            run_id,
            "CODING",
            "CODING 1",
            "objective",
            &target,
            sessions::RunWorkspaceRequirement::Isolated,
        )
        .expect_err("wrong-type residue must block preparation adoption");

        assert!(
            format!("{error:?}").to_lowercase().contains("residue"),
            "the refusal names residue ownership/type, not a later Git failure: {error:?}"
        );
        assert!(
            location.checkout.is_dir(),
            "the crashed checkout is not touched when residue inspection is incomplete"
        );
        assert!(
            base_dir.join("baseline.index").join("foreign.bin").is_file(),
            "wrong-type residue survives for audit"
        );
    }

    /// Adversarial: the residue directory holds material this code path never
    /// writes. It is retained for audit and preparation stays blocked — the
    /// adoption allowlist must never grow into a general-purpose deleter.
    #[test]
    fn unrecognized_residue_is_retained_for_audit_and_blocks_retry() {
        let run_id = "sess-p10-residue-unknown";
        let (_temp, paths, _repo, _head, target, _location) =
            crashed_preparation_fixture("p10-residue-unknown", run_id, "project-p10-residue-un");
        ensure_run_session(&paths, "sess-parent-1", run_id);
        let base_dir = meta_dir(&paths, run_id);
        std::fs::create_dir_all(&base_dir).unwrap();
        std::fs::write(base_dir.join("someone-elses-data.bin"), b"not ours").unwrap();

        let error = prepare_for_run_bound(
            &paths,
            "sess-parent-1",
            run_id,
            "CODING",
            "CODING 1",
            "objective",
            &target,
            sessions::RunWorkspaceRequirement::Isolated,
        )
        .expect_err("unrecognized residue blocks, never gets deleted");

        assert!(
            format!("{error:?}").contains("retained for audit"),
            "the refusal names the retained residue: {error:?}"
        );
        assert!(
            base_dir.join("someone-elses-data.bin").is_file(),
            "the unrecognized material survives untouched"
        );
        assert!(load_meta(&paths, run_id).unwrap().is_none());
    }

    /// Adversarial: a worktree of a DIFFERENT repository sits exactly at this
    /// run's derived checkout path. Ownership cannot be proven, so adoption
    /// must refuse and the unrelated worktree must survive untouched.
    #[test]
    fn unrelated_worktree_at_the_preparation_checkout_is_never_destroyed() {
        let run_id = "sess-p10-residue-foreign";
        let (_temp, paths, repo, _head, target, location) =
            crashed_preparation_fixture("p10-residue-foreign", run_id, "project-p10-residue-fn");
        ensure_run_session(&paths, "sess-parent-1", run_id);
        // The crash also left the reserved meta dir behind — the residue
        // boundary is what must classify the foreign checkout.
        let base_dir = meta_dir(&paths, run_id);
        std::fs::create_dir_all(&base_dir).unwrap();
        std::fs::write(base_dir.join("baseline.index"), b"scratch").unwrap();
        // A second repository plants a real worktree at the derived path.
        let other = _temp.path().join("other-repo");
        std::fs::create_dir_all(&other).unwrap();
        run_git_assert(&other, &["init", "-b", "main"]);
        write_file(&other, "foreign.txt", "a different repository's work\n");
        run_git_assert(&other, &["add", "-A"]);
        run_git_assert(&other, &["-c", "user.email=t@t", "-c", "user.name=t", "commit", "-m", "x"]);
        run_git_assert(
            &other,
            &[
                "worktree",
                "add",
                &location.checkout.to_string_lossy(),
                "HEAD",
            ],
        );

        let error = prepare_for_run_bound(
            &paths,
            "sess-parent-1",
            run_id,
            "CODING",
            "CODING 1",
            "objective",
            &target,
            sessions::RunWorkspaceRequirement::Isolated,
        )
        .expect_err("an unverifiable checkout is never adopted");

        assert!(
            format!("{error:?}").to_lowercase().contains("ownership"),
            "the refusal names the ownership proof failure: {error:?}"
        );
        assert!(
            location.checkout.join("foreign.txt").is_file(),
            "the unrelated worktree's content survives"
        );
        // The foreign worktree is still registered with ITS repository.
        let listed = String::from_utf8_lossy(
            &std::process::Command::new("git")
                .args(["-C", &other.to_string_lossy(), "worktree", "list", "--porcelain"])
                .output()
                .unwrap()
                .stdout,
        )
        .to_string();
        assert!(
            listed.contains(run_id),
            "the unrelated worktree stays registered with its own repo"
        );
        let _ = repo;
    }

    /// Adversarial: a worktree of the SAME repository can still be unrelated
    /// to this crashed preparation. Repository identity alone is therefore not
    /// enough deletion authority. If no run-specific baseline ref survived,
    /// the checkout cannot be proven to be the one created by this run and
    /// must survive untouched.
    #[test]
    fn same_repo_unrelated_worktree_at_preparation_path_is_never_destroyed() {
        let run_id = "sess-p10-residue-same-repo-foreign";
        let (_temp, paths, repo, parent_head, target, location) = crashed_preparation_fixture(
            "p10-residue-same-repo-foreign",
            run_id,
            "project-p10-residue-same-repo",
        );
        ensure_run_session(&paths, "sess-parent-1", run_id);
        let base_dir = meta_dir(&paths, run_id);
        std::fs::create_dir_all(&base_dir).unwrap();
        std::fs::write(base_dir.join("baseline.index"), b"scratch").unwrap();

        // The crashed Code Dweller attempt did create its run-scoped baseline
        // before dying, but the checkout that now occupies the path is not the
        // checkout that baseline created.
        run_git_assert(
            &repo,
            &["update-ref", &baseline_ref(run_id), &parent_head],
        );
        write_file(&repo, "new-parent-state.txt", "newer parent state\n");
        run_git_assert(&repo, &["add", "-A"]);
        run_git_assert(
            &repo,
            &[
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "commit",
                "-m",
                "newer parent state",
            ],
        );

        // A legitimate user-created worktree of the target repository happens
        // to occupy the derived path at a different commit. Repository identity
        // is true, but the run-specific baseline identity is false.
        run_git_assert(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "unrelated-at-derived-path",
                &location.checkout.to_string_lossy(),
                "HEAD",
            ],
        );
        write_file(
            &location.checkout,
            "user-owned.txt",
            "same repository, different owner\n",
        );

        let error = prepare_for_run_bound(
            &paths,
            "sess-parent-1",
            run_id,
            "CODING",
            "CODING 1",
            "objective",
            &target,
            sessions::RunWorkspaceRequirement::Isolated,
        )
        .expect_err("same-repo identity without run provenance must not authorize deletion");

        assert!(
            format!("{error:?}").to_lowercase().contains("ownership"),
            "the refusal names the missing ownership proof: {error:?}"
        );
        assert!(
            location.checkout.join("user-owned.txt").is_file(),
            "the unrelated same-repo worktree survives untouched"
        );
    }

    /// Adversarial: a plain directory appears at the derived checkout path
    /// after a crash. Path shape/run id is not ownership proof. Without a
    /// durable preparation reservation tying that path to this exact attempt,
    /// retry must retain the directory rather than deleting arbitrary bytes.
    #[test]
    fn unrelated_markerless_directory_at_checkout_is_never_destroyed() {
        let run_id = "sess-p10-residue-markerless-foreign";
        let (_temp, paths, _repo, _head, target, location) = crashed_preparation_fixture(
            "p10-residue-markerless-foreign",
            run_id,
            "project-p10-residue-mf",
        );
        ensure_run_session(&paths, "sess-parent-1", run_id);
        let base_dir = meta_dir(&paths, run_id);
        std::fs::create_dir_all(&base_dir).unwrap();
        std::fs::write(base_dir.join("baseline.index"), b"scratch").unwrap();
        std::fs::create_dir_all(&location.checkout).unwrap();
        std::fs::write(
            location.checkout.join("someone-elses-precious.txt"),
            b"not Code Dweller residue\n",
        )
        .unwrap();

        let error = prepare_for_run_bound(
            &paths,
            "sess-parent-1",
            run_id,
            "CODING",
            "CODING 1",
            "objective",
            &target,
            sessions::RunWorkspaceRequirement::Isolated,
        )
        .expect_err("markerless path identity alone must not authorize deletion");

        assert!(
            format!("{error:?}").to_lowercase().contains("ownership"),
            "the refusal must name the missing ownership proof: {error:?}"
        );
        assert_eq!(
            std::fs::read_to_string(location.checkout.join("someone-elses-precious.txt"))
                .unwrap(),
            "not Code Dweller residue\n",
            "unproven markerless bytes must survive untouched"
        );
        assert!(load_meta(&paths, run_id).unwrap().is_none());
    }

    /// P10: destructive cleanup must never delete a workspace while an
    /// execution owner for the run is still unsettled. A durable owner that
    /// never launched blocks the episode with a truthful recorded failure; the
    /// retry after the owner settles converges.
    #[test]
    fn release_blocks_while_owned_execution_is_unsettled() {
        let fx = legacy_release_workspace_fixture("p10-release-gate");
        let mut meta = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
        meta.state = WorkspaceState::Integrated;
        save_meta(&fx.paths, &meta).unwrap();
        let queued = crate::worker_execution::queue_execution_owner(
            &fx.paths,
            execution_owner_permit(&fx.run_id),
        )
        .unwrap();

        let outcome = release_worker_workspace_with_result(
            &fx.paths,
            &fx.run_id,
            DisposalReason::AcceptedResult,
            None,
        )
        .unwrap();
        assert!(
            !outcome.removed,
            "an unsettled execution owner blocks destruction"
        );
        let failure = outcome.failure.expect("the block is recorded as cleanup evidence");
        assert_eq!(
            failure.category,
            CleanupFailureCategory::OwnedExecutionActive,
            "the category distinguishes a live owned execution from a locked tree"
        );
        assert!(failure.retryable);

        crate::worker_execution::finalize_execution_owner(
            &fx.paths,
            &queued.owner_id,
            queued.revision,
            crate::worker_execution::ExecutionFinalizationKind::CancelledBeforeLaunch,
            "settled before cleanup retry",
        )
        .unwrap();

        let outcome = release_worker_workspace_with_result(
            &fx.paths,
            &fx.run_id,
            DisposalReason::AcceptedResult,
            None,
        )
        .unwrap();
        assert!(outcome.removed, "the retry converges once ownership settles");
        assert!(
            crate::worker_execution::load_execution_owner(&fx.paths, &queued.owner_id)
                .unwrap()
                .permit
                .admission
                .run_session_id
                == fx.run_id,
            "sanity: the gate matched the run's own owner"
        );
    }

    /// Convert a workspace fixture into an authorized Released tombstone whose
    /// cleanup episode is durably authorized (leaseless legacy run, ownership
    /// already verified) and still owns physical leftovers: boot recovery
    /// WOULD destroy it when ownership evidence is settled.
    fn authorize_released_tombstone(fx: &WorkspaceFixture) {        let checkout = std::path::PathBuf::from(&fx.meta.worktree_path);
        std::fs::create_dir_all(&checkout).unwrap();
        std::fs::write(checkout.join("sentinel.txt"), "leftover\n").unwrap();
        let verified_path_identity =
            crate::worker_filesystem::directory_instance_identity(&checkout).unwrap();
        let mut meta = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
        meta.state = WorkspaceState::Released;
        meta.cleanup = Some(CleanupRecord {
            status: CleanupStatus::Pending,
            failure: None,
            attempts: 1,
            last_attempt_at: Some(now_stamp()),
            disposal_reason: Some(DisposalReason::AcceptedResult),
            result_revision: None,
            verified_ownership: true,
            verified_path_identity: Some(verified_path_identity),
        });
        save_meta(&fx.paths, &meta).unwrap();
    }

    fn authorized_released_tombstone_fixture(label: &str) -> WorkspaceFixture {
        let fx = legacy_release_workspace_fixture(label);
        authorize_released_tombstone(&fx);
        fx
    }

    #[test]
    fn boot_orchestration_quarantined_owner_evidence_defers_destructive_cleanup() {
        // ONE owner store, TWO workspaces: an authorized Released tombstone
        // whose leftovers WOULD be destroyed, and a lost-checkout workspace
        // needing non-destructive reconstruction.
        let tomb = legacy_release_workspace_fixture("owner-quar-gate");
        authorize_released_tombstone(&tomb);
        let tomb_checkout = std::path::PathBuf::from(&tomb.meta.worktree_path);

        let sibling = sibling_fixture(
            tomb._temp,
            tomb.paths.clone(),
            tomb.repo.clone(),
            "sess-ownerc-rebuild",
            tomb.parent_head.clone(),
        );
        ensure_run_session(&sibling.paths, "sess-rec-parent", &sibling.run_id);
        let rebuild_checkout = std::path::PathBuf::from(&sibling.meta.worktree_path);
        write_file(&rebuild_checkout, "precious.txt", "uncommitted worker work\n");
        let head = snapshot_worker_state(&sibling.paths, &sibling.run_id).unwrap();
        std::fs::remove_dir_all(&rebuild_checkout).unwrap();

        // ONE individually corrupt durable owner record.
        let owner_store = crate::worker_execution::execution_owners_root(&tomb.paths);
        std::fs::create_dir_all(&owner_store).unwrap();
        let corrupt = owner_store.join("zz-corrupt-owner.json");
        std::fs::write(&corrupt, b"{ not json").unwrap();

        recover_all_workers(&tomb.paths);

        // The corrupt record is quarantined for audit...
        assert!(
            !corrupt.is_file(),
            "corrupt record quarantined out of the live owner namespace"
        );
        // ...NON-destructive reconstruction proceeds...
        assert!(
            rebuild_checkout.is_dir(),
            "quarantined evidence must not block safe workspace reconstruction"
        );
        assert_eq!(
            std::fs::read_to_string(rebuild_checkout.join("precious.txt")).unwrap(),
            "uncommitted worker work\n"
        );
        assert_eq!(
            resolve_ref(&sibling.repo, &head_ref(&sibling.run_id)).as_deref(),
            Some(head.as_str())
        );
        // ...but DESTRUCTIVE cleanup defers while unresolved quarantined
        // evidence exists: the record's run identity is unknown, so it could
        // belong to the tombstone about to be destroyed.
        assert!(
            tomb_checkout.join("sentinel.txt").exists(),
            "unresolved quarantined owner evidence must never authorize destruction"
        );
        let meta = load_meta(&tomb.paths, &tomb.run_id).unwrap().unwrap();
        assert!(
            !matches!(&meta.cleanup, Some(record) if record.status == CleanupStatus::Removed),
            "cleanup must not be recorded as removed while evidence is unresolved"
        );
    }

    #[test]
    fn boot_orchestration_defers_destructive_cleanup_when_owner_reconciliation_fails() {
        // Control: with a healthy (empty) owner store, reconciliation succeeds
        // and the authorized tombstone's leftovers are destroyed.
        let healthy = authorized_released_tombstone_fixture("owner-gate-healthy");
        let healthy_checkout = std::path::PathBuf::from(&healthy.meta.worktree_path);
        recover_all_workers(&healthy.paths);
        assert!(
            !healthy_checkout.join("sentinel.txt").exists(),
            "control: authorized leftovers are destroyed when owner reconciliation succeeds"
        );

        // Blocked: the owner STORE itself is unavailable (the store path is
        // not even a directory), so reconciliation fails at the store level
        // and ownership evidence is unsettled. The workspace pass — and with
        // it every destructive cleanup it could perform — must not run.
        let blocked = authorized_released_tombstone_fixture("owner-gate-blocked");
        let blocked_checkout = std::path::PathBuf::from(&blocked.meta.worktree_path);
        let owner_store = crate::worker_execution::execution_owners_root(&blocked.paths);
        std::fs::create_dir_all(owner_store.parent().unwrap()).unwrap();
        std::fs::write(&owner_store, b"not a directory").unwrap();

        recover_all_workers(&blocked.paths);

        assert!(
            blocked_checkout.join("sentinel.txt").exists(),
            "failed owner reconciliation must defer destructive workspace cleanup"
        );
        let meta = load_meta(&blocked.paths, &blocked.run_id).unwrap().unwrap();
        assert!(
            !matches!(&meta.cleanup, Some(record) if record.status == CleanupStatus::Removed),
            "cleanup must not be recorded as removed while ownership evidence is unsettled"
        );
        assert!(
            owner_store.is_file(),
            "the unavailable store is left untouched for audit, never guessed around"
        );
    }

    #[test]
    fn boot_orchestration_quarantines_corrupt_owner_record_and_converges() {
        let fx = workspace_fixture("recover-owner-corrupt", "sess-rec-ownerc");
        ensure_run_session(&fx.paths, "sess-rec-parent", "sess-rec-ownerc");
        let checkout = std::path::PathBuf::from(&fx.meta.worktree_path);
        write_file(&checkout, "precious.txt", "uncommitted worker work\n");
        let head = snapshot_worker_state(&fx.paths, &fx.run_id).unwrap();
        std::fs::remove_dir_all(&checkout).unwrap();
        assert!(!checkout.exists());

        // ONE individually corrupt durable owner record.
        let owner_store = crate::worker_execution::execution_owners_root(&fx.paths);
        std::fs::create_dir_all(&owner_store).unwrap();
        let corrupt = owner_store.join("zz-corrupt-owner.json");
        std::fs::write(&corrupt, b"{ not json").unwrap();

        recover_all_workers(&fx.paths);

        // The corrupt record was quarantined out of the live namespace —
        // no longer an owner record, still on disk byte-for-byte for audit.
        assert!(
            !corrupt.is_file(),
            "the corrupt record must leave the live owner namespace"
        );
        let quarantined: Vec<std::path::PathBuf> = std::fs::read_dir(&owner_store)
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .map(|name| name.to_string_lossy().contains("quarantined"))
                    .unwrap_or(false)
            })
            .collect();
        assert_eq!(quarantined.len(), 1, "exactly one audit record: {quarantined:?}");
        assert!(
            std::fs::read(quarantined[0].as_path()).unwrap() == b"{ not json",
            "the quarantined record is preserved byte-for-byte"
        );
        // AND recovery converged: the workspace pass ran despite the record.
        assert!(
            checkout.is_dir(),
            "one corrupt owner record must not permanently block workspace recovery"
        );
        assert_eq!(
            std::fs::read_to_string(checkout.join("precious.txt")).unwrap(),
            "uncommitted worker work\n",
            "every durable byte of worker work survives recovery"
        );
        assert_eq!(
            resolve_ref(&fx.repo, &head_ref(&fx.run_id)).as_deref(),
            Some(head.as_str()),
            "run identity preserved across recovery"
        );
    }

    #[test]
    fn recover_re_snapshots_when_head_ref_is_missing() {
        let fx = workspace_fixture("recover-ref", "sess-rec-2");
        ensure_run_session(&fx.paths, "sess-rec-parent", "sess-rec-2");
        let checkout = std::path::PathBuf::from(&fx.meta.worktree_path);
        write_file(&checkout, "unsaved.txt", "uncommitted but on disk\n");
        // The ref is gone but the files are on disk.
        run_git_assert(&fx.repo, &["update-ref", "-d", &head_ref(&fx.run_id)]);

        recover_all(&fx.paths);

        assert!(resolve_ref(&fx.repo, &head_ref(&fx.run_id)).is_some(), "head ref restored");
        let files = worker_delta_files(&fx.paths, &fx.run_id).unwrap();
        assert!(files.iter().any(|f| f.path == "unsaved.txt"), "disk state captured into the delta");
    }

    /// P10 adversarial recovery: an unrelated SAME-REPOSITORY worktree can be
    /// recreated at the exact recorded path after the real worker checkout is
    /// lost. Merely answering `--is-inside-work-tree=true` is not ownership
    /// proof. Recovery must not snapshot the replacement's bytes into this
    /// run's durable head ref.
    #[test]
    fn recover_never_snapshots_same_repo_replacement_checkout() {
        let fx = workspace_fixture("recover-replacement", "sess-rec-replacement");
        ensure_run_session(&fx.paths, "sess-rec-parent", &fx.run_id);
        let checkout = std::path::PathBuf::from(&fx.meta.worktree_path);

        // Remove the genuine worker checkout through Git so its admin entry is
        // gone, then recreate a different detached worktree of the same repo at
        // the exact same path. This is intentionally hard to distinguish from
        // the original using path/repository membership alone.
        run_git_assert(
            &fx.repo,
            &["worktree", "remove", "--force", &checkout.to_string_lossy()],
        );
        run_git_assert(
            &fx.repo,
            &[
                "worktree",
                "add",
                "--detach",
                &checkout.to_string_lossy(),
                &fx.meta.baseline_commit,
            ],
        );
        write_file(&checkout, "foreign-replacement.txt", "not worker-owned\n");
        run_git_assert(&fx.repo, &["update-ref", "-d", &head_ref(&fx.run_id)]);

        recover_all(&fx.paths);

        assert!(
            resolve_ref(&fx.repo, &head_ref(&fx.run_id)).is_none(),
            "replacement checkout bytes must never be captured as this run's worker head"
        );
        assert_eq!(
            std::fs::read_to_string(checkout.join("foreign-replacement.txt")).unwrap(),
            "not worker-owned\n",
            "the replacement checkout is retained untouched"
        );
        assert!(
            resolve_worker_execution_context(&fx.paths, &fx.run_id).is_err(),
            "the same ownership mismatch must fail closed at live worker execution admission"
        );
    }

    /// P10 crash window: workspace metadata is durably committed before the
    /// per-workspace containment identity is provisioned. A crash in that
    /// narrow window must converge on restart rather than leave the run forever
    /// incapable of executing despite a valid, owned checkout.
    #[cfg(windows)]
    #[test]
    fn recover_reprovisions_missing_containment_for_verified_workspace() {
        let fx = workspace_fixture("recover-containment", "sess-rec-containment");
        ensure_run_session(&fx.paths, "sess-rec-parent", &fx.run_id);
        assert!(
            !crate::worker_execution::worker_containment_ready(
                &fx.paths,
                &fx.run_id,
                &fx.meta.worktree_path,
            )
            .unwrap(),
            "fixture models the crash after workspace meta commit but before containment provisioning"
        );

        recover_all(&fx.paths);

        assert!(
            crate::worker_execution::worker_containment_ready(
                &fx.paths,
                &fx.run_id,
                &fx.meta.worktree_path,
            )
            .unwrap(),
            "restart recovery must reprovision the worker containment identity after proving checkout ownership"
        );
    }

    #[test]
    fn recover_quarantines_metadata_that_disagrees_with_its_directory() {
        let fx = workspace_fixture("recover-quar", "sess-rec-3");
        ensure_run_session(&fx.paths, "sess-rec-parent", "sess-rec-3");
        // Corrupt the association ON DISK: the file inside sess-rec-3 claims a
        // different run id.
        let meta_file = meta_dir(&fx.paths, "sess-rec-3").join(META_FILE);
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&meta_file).unwrap()).unwrap();
        value["runSessionId"] = serde_json::json!("sess-other-run");
        std::fs::write(&meta_file, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
        let dir = meta_dir(&fx.paths, "sess-rec-3");

        recover_all(&fx.paths);

        assert!(!dir.exists(), "disagreeing workspace quarantined out of the live namespace");
        let root = workspaces_root(&fx.paths);
        let orphans: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.starts_with("orphan-"))
            .collect();
        assert_eq!(orphans.len(), 1, "quarantined for audit, not deleted");
    }

    #[test]
    fn recover_retains_pending_work_when_the_run_session_is_gone() {
        let (temp, repo) = git_init_repo("recover-session");
        write_file(&repo, "a.ts", "one\n");
        let head = commit_all(&repo, "initial");
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"), "test".to_string(), temp.path().join("source"),
        );
        // A run session must exist for the workspace to stay alive.
        sessions::ensure_session(&paths, "sess-rec-parent", "Parent").unwrap();
        let run = sessions::create_legacy_run_session_fixture(&paths, "sess-rec-parent", "CODING", "work").unwrap();
        let run_id = run.session_id().to_string();
        let routing = prepare_for_run_at(&paths, "sess-rec-parent", repo.to_str().unwrap(), &run_id, "CODING", "CODING 1", "work")
            .unwrap();
        let RunWorkspaceRouting::Isolated(checkout) = routing else {
            panic!("a git repo parent must isolate");
        };
        assert!(std::path::Path::new(&checkout).is_dir());
        assert_eq!(
            load_meta(&paths, &run_id).unwrap().unwrap().parent_head_sha.as_deref(),
            Some(head.as_str())
        );

        // Session still present: recovery keeps the workspace.
        recover_all(&paths);
        assert!(std::path::Path::new(&checkout).is_dir());

        // Session deleted: a missing session file is NOT proof that pending
        // work is disposable (plan P1 item 8). Recovery retains the
        // workspace, its checkout, and its refs for audit/explicit disposal.
        write_file(std::path::Path::new(&checkout), "pending.txt", "unaccepted work\n");
        snapshot_worker_state(&paths, &run_id).unwrap();
        let session_file = paths.sessions.join(format!("{run_id}.json"));
        std::fs::remove_file(&session_file).unwrap();
        recover_all(&paths);
        assert!(
            std::path::Path::new(&checkout).exists(),
            "missing session must not authorize destruction"
        );
        let meta = load_meta(&paths, &run_id).unwrap().unwrap();
        assert_ne!(meta.state, WorkspaceState::Released);
        assert!(
            resolve_ref(&repo, &baseline_ref(&run_id)).is_some(),
            "baseline ref retained with the pending work"
        );
        // Cleanup was never attempted: no durable claim of removal.
        assert!(
            !matches!(&meta.cleanup, Some(record) if record.status == CleanupStatus::Removed),
            "cleanup must not be recorded as removed"
        );
    }

    #[test]
    fn recover_finalizes_released_leftovers_only_with_verified_identity() {
        let fx = legacy_release_workspace_fixture("recover-released-leftovers");
        let checkout = std::path::PathBuf::from(&fx.meta.worktree_path);
        // Release fully: tombstone, no checkout, no refs.
        let mut meta = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
        meta.state = WorkspaceState::Integrated;
        save_meta(&fx.paths, &meta).unwrap();
        let first_release =
            release_worker_workspace(&fx.paths, &fx.run_id, DisposalReason::AcceptedResult)
                .unwrap();
        assert!(first_release.removed, "full leftover cleanup expected: {first_release:?}");

        // A tombstone whose checkout REAPPEARS as an unverified directory
        // (e.g. restored from a backup) is never blindly deleted.
        std::fs::create_dir_all(&checkout).unwrap();
        std::fs::write(checkout.join("mystery.txt"), "not proven owned\n").unwrap();
        recover_all(&fx.paths);
        // The whole record was quarantined out of the live namespace WITH
        // its content intact for audit — deletion never ran.
        let root = workspaces_root(&fx.paths);
        let quarantined: Vec<PathBuf> = std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .map(|name| name.to_string_lossy().starts_with("orphan-"))
                    .unwrap_or(false)
            })
            .collect();
        assert_eq!(quarantined.len(), 1, "exactly one quarantine: {quarantined:?}");
        assert!(
            quarantined[0].join(CHECKOUT_DIR).join("mystery.txt").is_file(),
            "unverified leftover survives, quarantined for audit"
        );
        let meta_dir = meta_dir(&fx.paths, &fx.run_id);
        assert!(
            !meta_dir.join(META_FILE).is_file(),
            "quarantined record leaves the live namespace"
        );
    }

    #[test]
    fn workspace_summary_exposes_state_and_conflict_paths() {
        let fx = workspace_fixture("summary", "sess-sum-1");
        let summary = workspace_summary(&fx.paths, &fx.run_id).unwrap();
        assert_eq!(summary["state"], serde_json::json!("active"));
        assert_eq!(summary["parentBranch"], serde_json::json!("feature/foo"));
        assert!(summary["conflictPaths"].is_null());

        let mut meta = fx.meta.clone();
        meta.state = WorkspaceState::Conflict;
        meta.conflict = Some(ConflictRecord {
            paths: vec!["src/a.ts".to_string()],
            reason: "conflict".to_string(),
            recorded_at: now_stamp(),
        });
        save_meta(&fx.paths, &meta).unwrap();
        let summary = workspace_summary(&fx.paths, &fx.run_id).unwrap();
        assert_eq!(summary["state"], serde_json::json!("conflict"));
        assert_eq!(summary["conflictPaths"], serde_json::json!(["src/a.ts"]));
        // Legacy/untouched records read as "not requested", never as removed.
        assert_eq!(summary["cleanup"]["status"], serde_json::json!("not_requested"));

        let mut meta = fx.meta.clone();
        meta.cleanup = Some(CleanupRecord {
            status: CleanupStatus::Failed,
            failure: Some(CleanupFailure {
                category: CleanupFailureCategory::Locked,
                detail: "worker checkout is locked".to_string(),
                attempted_at: now_stamp(),
                retryable: true,
            }),
            attempts: 1,
            last_attempt_at: Some(now_stamp()),
            disposal_reason: None,
            result_revision: None,
            verified_ownership: true,
            verified_path_identity: None,
        });
        save_meta(&fx.paths, &meta).unwrap();
        let summary = workspace_summary(&fx.paths, &fx.run_id).unwrap();
        assert_eq!(summary["cleanup"]["status"], serde_json::json!("failed"));
        assert_eq!(
            summary["cleanup"]["failure"]["category"],
            serde_json::json!("locked")
        );
        assert_eq!(summary["cleanup"]["failure"]["retryable"], serde_json::json!(true));
    }
    // ---- REPAIR R2: nested workspace scope inside a Git repository ----

    /// Bespoke nested fixture: monorepo with packages/foo + packages/bar;
    /// the parent workspace root is packages/foo; parent dirty state inside
    /// foo; internal refs + detached checkout of the whole repo.
    fn nested_fixture(label: &str, run_id: &str) -> (TempDir, PathBuf, CodeDwellerPaths, WorkerWorkspaceMeta) {
        let (temp, repo) = git_init_repo_on(label, "feature/foo");
        write_file(&repo, "packages/foo/lib.ts", "foo lib\n");
        write_file(&repo, "packages/bar/lib.ts", "bar lib\n");
        write_file(&repo, "README.md", "root\n");
        let parent_head = commit_all(&repo, "initial");
        run_git_assert(&repo, &["branch", "main", "HEAD"]);
        // Parent dirty state INSIDE the selected workspace.
        write_file(&repo, "packages/foo/dirty.txt", "parent dirty in foo\n");

        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"), "test".to_string(), temp.path().join("source"),
        );
        let base_dir = meta_dir(&paths, run_id);
        std::fs::create_dir_all(&base_dir).unwrap();
        let checkout = base_dir.join(CHECKOUT_DIR);
        let index = base_dir.join("baseline.index");
        let tree = write_tree_from_worktree(&repo, &index).unwrap();
        let baseline = commit_baseline_snapshot(&repo, &tree, run_id).unwrap();
        run_git_assert(&repo, &["update-ref", &baseline_ref(run_id), &baseline]);
        create_owned_worker_checkout(&repo, &checkout, &baseline, run_id).unwrap();

        let selected = canonical_root_str(repo.join("packages/foo").to_str().unwrap()).unwrap();
        let meta = WorkerWorkspaceMeta {
            schema: META_SCHEMA,
            run_session_id: run_id.to_string(),
            parent_session_id: "sess-parent-1".to_string(),
            soul_id: "CODING".to_string(),
            display_name: "CODING 1".to_string(),
            objective: "work in foo".to_string(),
            repo_root: canonical_root_str(repo.to_str().unwrap()).unwrap(),
            workspace_root: selected,
            workspace_relative: "packages/foo".to_string(),
            parent_head_sha: Some(parent_head),
            parent_branch: Some("feature/foo".to_string()),
            parent_unborn: false,
            baseline_commit: baseline,
            worker_ref: head_ref(run_id),
            baseline_ref: baseline_ref(run_id),
            worktree_path: canonical_root_str(checkout.to_str().unwrap()).unwrap(),
            state: WorkspaceState::Active,
            conflict: None,
            integrated_commit: None,
            integration: None,
            cleanup: None,
            project_id: None,
            placement: None,
            environment: None,
            created_at: now_stamp(),
            updated_at: now_stamp(),
        };
        save_meta(&paths, &meta).unwrap();
        (temp, repo, paths, meta)
    }

    /// REPAIR R2: the worker routes into checkout/packages/foo (not the repo
    /// root); foo is visible; project-relative containment cannot reach bar;
    /// prefix matching is component-wise; in-scope work integrates; out-of-scope
    /// delta is rejected with explicit paths.
    #[test]
    fn nested_workspace_scope_is_preserved_and_out_of_scope_rejected() {
        let (_temp, repo, paths, meta) = nested_fixture("nested-scope", "sess-nested-1");

        // Routed root is the selected scope inside the checkout.
        let routed = worker_routed_root(&meta);
        assert!(routed.replace('\\', "/").ends_with("packages/foo"), "{routed}");
        let routed_path = std::path::Path::new(&routed);
        assert!(routed_path.join("lib.ts").is_file(), "foo visible");
        assert!(routed_path.join("dirty.txt").is_file(), "parent dirty state inside foo visible");

        // Ordinary project-relative access cannot reach packages/bar: the
        // tool containment resolver refuses the `..` escape from the scope.
        let escape = crate::tool_loop::resolve_inside_root(
            std::path::Path::new(&routed),
            "../bar/lib.ts",
        );
        assert!(escape.is_err(), "containment must refuse escaping the scope");
        // Even though the full-repo checkout physically contains bar, the
        // routed scope does not.
        assert!(!routed_path.join("bar").exists() || !routed.starts_with(&meta.repo_root.replace('\\', "/")));

        // Component-wise prefix matching: no naive-prefix false positives.
        assert!(path_within_scope("packages/foo/lib.ts", "packages/foo"));
        assert!(!path_within_scope("packages/foobar/lib.ts", "packages/foo"));
        assert!(!path_within_scope("packages/bar/lib.ts", "packages/foo"));
        assert!(!path_within_scope("README.md", "packages/foo"));
        assert!(path_within_scope("README.md", ""), "empty scope = whole repo");

        // Worker edits INSIDE its scope (uncommitted) and snapshots.
        write_file(routed_path, "inner.ts", "worker foo edit\n");
        snapshot_worker_state(&paths, &meta.run_session_id).unwrap();

        // Integration: the in-scope edit lands; the branch advances; the
        // parent's dirty work in foo is untouched.
        let outcome = integrate_with_root(&paths, &meta.run_session_id, Some(meta.workspace_root.clone())).unwrap();
        assert!(repo.join("packages/foo/inner.ts").is_file());
        assert_eq!(
            std::fs::read_to_string(repo.join("packages/foo/dirty.txt")).unwrap(),
            "parent dirty in foo\n",
            "parent dirty work preserved"
        );
        assert!(!repo.join("packages/bar/inner.ts").exists());
        assert!(outcome.files.iter().any(|f| f.path == "packages/foo/inner.ts"));

        // Out-of-scope delta: a second worker scoped to foo that also wrote
        // into packages/bar is REJECTED, never silently integrated.
        let (_t2, repo2, paths2, meta2) = nested_fixture("nested-scope-2", "sess-nested-2");
        let routed2 = worker_routed_root(&meta2);
        write_file(std::path::Path::new(&routed2), "ok.ts", "in scope\n");
        let bar_dir = std::path::Path::new(&meta2.worktree_path).join("packages/bar");
        write_file(&bar_dir, "evil.ts", "out of scope\n");
        snapshot_worker_state(&paths2, &meta2.run_session_id).unwrap();
        let failure = integrate_with_root(&paths2, &meta2.run_session_id, Some(meta2.workspace_root.clone())).unwrap_err();
        let IntegrationFailure::OutOfScope(paths_list) = &failure else {
            panic!("expected out-of-scope rejection, got {failure:?}");
        };
        assert!(paths_list.contains(&"packages/bar/evil.ts".to_string()), "{paths_list:?}");
        // Parent untouched: no evil.ts, branch not advanced.
        assert!(!repo2.join("packages/bar/evil.ts").is_file());
        assert!(!repo2.join("packages/foo/ok.ts").is_file());
        let meta2_after = load_meta(&paths2, &meta2.run_session_id).unwrap().unwrap();
        assert_eq!(meta2_after.state, WorkspaceState::Conflict);
        assert!(meta2_after.conflict.as_ref().unwrap().paths.contains(&"packages/bar/evil.ts".to_string()));

        // The worker returns to scope; the same accept then succeeds.
        std::fs::remove_file(
            std::path::Path::new(&meta2.worktree_path).join("packages/bar").join("evil.ts"),
        )
        .unwrap();
        snapshot_worker_state(&paths2, &meta2.run_session_id).unwrap();
        integrate_with_root(&paths2, &meta2.run_session_id, Some(meta2.workspace_root.clone())).unwrap();
        assert!(repo2.join("packages/foo/ok.ts").is_file());
    }

    // ---- REPAIR R3: durable, idempotent integration transaction ----

    /// Clean fixture (no dirty parent files) so status assertions are crisp.
    fn clean_workspace_fixture(label: &str, run_id: &str) -> WorkspaceFixture {
        let (temp, repo) = git_init_repo_on(label, "feature/foo");
        write_file(&repo, "base.txt", "base\n");
        let parent_head = commit_all(&repo, "initial");
        run_git_assert(&repo, &["branch", "main", "HEAD"]);
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"), "test".to_string(), temp.path().join("source"),
        );
        finish_workspace_fixture(temp, paths, repo, run_id, parent_head)
    }

    fn integration_commit_count(repo: &std::path::Path, base: &str) -> usize {
        run_git_assert(repo, &["rev-list", "--count", &format!("{base}..feature/foo")])
            .trim()
            .parse()
            .unwrap()
    }

    /// Clean repo + REAL run session (durable run record) + a matching
    /// isolated workspace routed to the scope — mirrors spawn_run's wiring.
    fn clean_run_fixture(
        label: &str,
        parent: &str,
    ) -> (TempDir, PathBuf, CodeDwellerPaths, String, String) {
        let (temp, repo) = git_init_repo_on(label, "feature/foo");
        write_file(&repo, "base.txt", "base\n");
        let parent_head = commit_all(&repo, "initial");
        run_git_assert(&repo, &["branch", "main", "HEAD"]);
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"), "test".to_string(), temp.path().join("source"),
        );
        sessions::ensure_session(&paths, parent, "Parent").unwrap();
        sessions::set_session_workspace_root_raw(
            &paths,
            parent,
            Some(repo.to_string_lossy().to_string()),
        )
        .unwrap();
        let run = sessions::create_legacy_run_session_fixture(&paths, parent, "CODING", "work").unwrap();
        let run_id = run.session_id().to_string();
        let routing = prepare_for_run_at(
            &paths,
            parent,
            repo.to_str().unwrap(),
            &run_id,
            "CODING",
            "CODING 1",
            "work",
        )
        .unwrap();
        let RunWorkspaceRouting::Isolated(routed) = routing else {
            panic!("git parent must isolate");
        };
        sessions::set_session_workspace_root_raw(&paths, &run_id, Some(routed.clone())).unwrap();
        (temp, repo, paths, run_id, routed)
    }

    /// R3-A: crash AFTER the candidate was prepared (journal durable), BEFORE
    /// anything was applied. Restart recovery rolls the transaction FORWARD:
    /// the accepted delta materializes exactly once, HEAD and the real index
    /// stay untouched, and no commit ever exists.
    #[test]
    fn r3_crash_after_prepare_rolls_forward_on_restart() {
        let fx = clean_workspace_fixture("tx-after-prepare", "sess-tx-a");
        ensure_run_session(&fx.paths, "sess-tx-parent", "sess-tx-a");
        let target_head = run_git_assert(&fx.repo, &["rev-parse", "feature/foo"]).trim().to_string();
        let index_before = std::fs::read(fx.repo.join(".git/index")).unwrap();
        let checkout = std::path::Path::new(&fx.meta.worktree_path);
        write_file(checkout, "worker.ts", "worker work\n");
        snapshot_worker_state(&fx.paths, &fx.run_id).unwrap();

        // Prepare the transaction, then "crash" (nothing materialized).
        let mut meta = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
        let parent_root = meta.workspace_root.clone();
        let _journal = match integration_prepare(&fx.paths, &mut meta, Some(parent_root.as_str()))
            .unwrap()
        {
            PrepareOutcome::Ready(journal) => journal,
            PrepareOutcome::Empty => panic!("expected a real transaction"),
        };
        assert!(!fx.repo.join("worker.ts").is_file(), "crash point: nothing applied");

        // Simulated restart: recovery classifies every path as not-yet-applied
        // (disk == pre) and rolls the acceptance forward.
        recover_all(&fx.paths);

        // The delta was applied EXACTLY ONCE, uncommitted, unstaged.
        assert!(fx.repo.join("worker.ts").is_file());
        assert_eq!(
            std::fs::read_to_string(fx.repo.join("worker.ts")).unwrap(),
            "worker work\n"
        );
        assert_eq!(
            run_git_assert(&fx.repo, &["rev-parse", "feature/foo"]).trim(),
            target_head,
            "acceptance never moves the branch, even via recovery"
        );
        assert_eq!(
            std::fs::read(fx.repo.join(".git/index")).unwrap(),
            index_before,
            "recovery must not touch .git/index"
        );
        let status = run_git_assert(&fx.repo, &["status", "--porcelain"]);
        assert!(status.contains("?? worker.ts"), "{status}");
        assert_eq!(integration_commit_count(&fx.repo, &target_head), 0, "no commits, ever");
        let meta = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
        assert!(matches!(
            meta.state,
            WorkspaceState::Integrated | WorkspaceState::Released
        ));
        assert!(meta.integration.is_none(), "journal cleared after finalization");
    }

    /// R3-B: a journal written by an OLDER build (branch-CAS schema) carries
    /// path pairs but no per-path identity. Restart aborts it durably —
    /// nothing applied, worker intact — and a fresh accept re-prepares and
    /// succeeds.
    #[test]
    fn r3_legacy_schema_journal_aborts_safely_and_retry_succeeds() {
        let fx = clean_workspace_fixture("tx-legacy-journal", "sess-tx-b");
        ensure_run_session(&fx.paths, "sess-tx-parent", "sess-tx-b");
        let target_head = run_git_assert(&fx.repo, &["rev-parse", "feature/foo"]).trim().to_string();
        let checkout = std::path::Path::new(&fx.meta.worktree_path);
        write_file(checkout, "worker.ts", "worker work\n");
        snapshot_worker_state(&fx.paths, &fx.run_id).unwrap();

        // Forge a legacy-shaped journal: the old schema's fields, no entries.
        let mut meta = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
        meta.integration = Some(IntegrationJournal {
            phase: JournalPhase::Committed,
            touched: vec![("A".to_string(), "worker.ts".to_string())],
            ..IntegrationJournal::default()
        });
        save_meta(&fx.paths, &meta).unwrap();

        // Restart: the legacy journal is recognized and aborted, not applied.
        recover_all(&fx.paths);
        assert!(!fx.repo.join("worker.ts").is_file(), "legacy journal applied nothing");
        assert_eq!(
            run_git_assert(&fx.repo, &["rev-parse", "feature/foo"]).trim(),
            target_head
        );

        // A fresh accept re-prepares against the current working tree and
        // succeeds.
        let outcome = integrate_with_root(&fx.paths, &fx.run_id, Some(parent_root_of(&load_meta(&fx.paths, &fx.run_id).unwrap().unwrap()))).unwrap();
        assert!(fx.repo.join("worker.ts").is_file());
        assert_eq!(outcome.commit, target_head);
        assert_eq!(
            load_meta(&fx.paths, &fx.run_id).unwrap().unwrap().state,
            WorkspaceState::Integrated
        );
    }

    /// R3-C: files materialized, crash BEFORE the journal phase save (the
    /// journal still says Prepared). Restart classification finds every path
    /// already holding its post content and finalizes idempotently — no
    /// second write, no commit.
    #[test]
    fn r3_materialized_crash_before_finalization_converges() {
        let fx = clean_workspace_fixture("tx-mat-crash", "sess-tx-c");
        ensure_run_session(&fx.paths, "sess-tx-parent", "sess-tx-c");
        let target_head = run_git_assert(&fx.repo, &["rev-parse", "feature/foo"]).trim().to_string();
        let checkout = std::path::Path::new(&fx.meta.worktree_path);
        write_file(checkout, "worker.ts", "worker work\n");
        snapshot_worker_state(&fx.paths, &fx.run_id).unwrap();

        let mut meta = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
        let parent_root = meta.workspace_root.clone();
        let journal = match integration_prepare(&fx.paths, &mut meta, Some(parent_root.as_str()))
            .unwrap()
        {
            PrepareOutcome::Ready(journal) => journal,
            PrepareOutcome::Empty => panic!("expected a real transaction"),
        };
        // Materialization ran; the process crashed before the phase save
        // could record it. The durable journal still says Prepared.
        integration_materialize(&fx.paths, &mut meta, &journal).unwrap();
        let mut crashed = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
        let mut rolled_back_journal = journal.clone();
        rolled_back_journal.phase = JournalPhase::Prepared;
        crashed.integration = Some(rolled_back_journal);
        save_meta(&fx.paths, &crashed).unwrap();

        recover_all(&fx.paths);

        // Classification saw disk == post everywhere: finalize only.
        assert!(fx.repo.join("worker.ts").is_file());
        assert_eq!(
            std::fs::read_to_string(fx.repo.join("worker.ts")).unwrap(),
            "worker work\n",
            "no second write: content identical"
        );
        assert_eq!(
            run_git_assert(&fx.repo, &["rev-parse", "feature/foo"]).trim(),
            target_head
        );
        assert_eq!(integration_commit_count(&fx.repo, &target_head), 0);
        let meta = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
        assert!(matches!(
            meta.state,
            WorkspaceState::Integrated | WorkspaceState::Released
        ));
        assert!(meta.integration.is_none());
    }

    /// R3-D: integration complete, crash before RunStatus::Completed. Retry
    /// accept finishes the lifecycle WITHOUT duplicating the integration.
    #[test]
    fn r3_integrated_crash_before_completed_retry_is_idempotent() {
        let (_temp, repo, paths, run_id, routed) =
            clean_run_fixture("tx-accept-retry", "sess-tx-parent");
        let target_head = run_git_assert(&repo, &["rev-parse", "feature/foo"]).trim().to_string();
        write_file(std::path::Path::new(&routed), "worker.ts", "worker work\n");
        sessions::mark_run_working(&paths, &run_id, "req", "ans").unwrap();
        sessions::set_run_status(&paths, &run_id, RunStatus::ReadyForReview).unwrap();

        // First accept attempt integrates, then "crashes" before Completed.
        crate::worker_workspace::integrate_worker_delta(
            &paths,
            &run_id,
            sessions::session_workspace_root(&paths, "sess-tx-parent").unwrap(),
        )
        .unwrap();
        assert_eq!(
            load_meta(&paths, &run_id).unwrap().unwrap().state,
            WorkspaceState::Integrated
        );
        assert_eq!(
            sessions::read_agent_run(&paths, &run_id).unwrap().unwrap().status,
            RunStatus::ReadyForReview,
            "crash point: integration durable, lifecycle pending"
        );

        // Retry accept: idempotent — completes the run, and still no commit.
        let completed = crate::agent_runs::perform_accept(
            &paths,
            "sess-tx-parent",
            &run_id,
            crate::sessions::session_workspace_root(&paths, "sess-tx-parent").unwrap(),
        )
        .unwrap();
        assert_eq!(completed.status, RunStatus::Completed);
        assert_eq!(integration_commit_count(&repo, &target_head), 0, "acceptance never commits");
        assert_eq!(
            run_git_assert(&repo, &["rev-parse", "feature/foo"]).trim(),
            target_head,
            "HEAD never moved"
        );
        let meta = load_meta(&paths, &run_id).unwrap().unwrap();
        assert_eq!(meta.state, WorkspaceState::Released);
    }

    /// R3-D (recovery arm): the same crash, but resolved by restart recovery
    /// instead of a retry: recovery completes the run lifecycle.
    #[test]
    fn r3_integrated_crash_before_completed_recovery_completes_run() {
        let (_temp, repo, paths, run_id, routed) =
            clean_run_fixture("tx-recover-complete", "sess-tx-parent");
        let target_head = run_git_assert(&repo, &["rev-parse", "feature/foo"]).trim().to_string();
        write_file(std::path::Path::new(&routed), "worker.ts", "worker work\n");
        sessions::mark_run_working(&paths, &run_id, "req", "ans").unwrap();
        sessions::set_run_status(&paths, &run_id, RunStatus::ReadyForReview).unwrap();

        // Integrate fully (workspace Integrated), run still ReadyForReview.
        crate::worker_workspace::integrate_worker_delta(
            &paths,
            &run_id,
            sessions::session_workspace_root(&paths, "sess-tx-parent").unwrap(),
        )
        .unwrap();

        recover_all(&paths);

        // The run lifecycle was finished by recovery; exactly one integration,
        // and still no commit anywhere.
        assert_eq!(
            sessions::read_agent_run(&paths, &run_id).unwrap().unwrap().status,
            RunStatus::Completed
        );
        assert_eq!(integration_commit_count(&repo, &target_head), 0, "acceptance never commits");
        let meta = load_meta(&paths, &run_id).unwrap().unwrap();
        assert_eq!(meta.state, WorkspaceState::Released, "cleanup eligible after durable integration");
        assert!(!std::path::Path::new(&meta.worktree_path).exists());
    }

    /// R3-E: integration complete and run Completed, crash before the
    /// workspace release. Recovery finishes the release safely.
    #[test]
    fn r3_completed_crash_before_release_recovery_releases() {
        let (_temp, repo, paths, run_id, routed) =
            clean_run_fixture("tx-release-crash", "sess-tx-parent");
        write_file(std::path::Path::new(&routed), "worker.ts", "worker work\n");
        sessions::mark_run_working(&paths, &run_id, "req", "ans").unwrap();
        sessions::set_run_status(&paths, &run_id, RunStatus::ReadyForReview).unwrap();
        crate::worker_workspace::integrate_worker_delta(
            &paths,
            &run_id,
            sessions::session_workspace_root(&paths, "sess-tx-parent").unwrap(),
        )
        .unwrap();
        sessions::set_run_status(&paths, &run_id, RunStatus::Completed).unwrap();
        // Crash before release: workspace still Integrated with a checkout.
        assert!(std::path::Path::new(&load_meta(&paths, &run_id).unwrap().unwrap().worktree_path).exists());

        recover_all(&paths);

        let meta = load_meta(&paths, &run_id).unwrap().unwrap();
        assert_eq!(meta.state, WorkspaceState::Released);
        assert!(!std::path::Path::new(&meta.worktree_path).exists(), "checkout removed");
        assert!(resolve_ref(&repo, &head_ref(&run_id)).is_none(), "refs cleaned");
    }

    /// CROSS-SUBSYSTEM TORTURE (deterministic, no live provider): parallel
    /// workers, sequential uncommitted acceptance, a preserved conflict, a
    /// mid-materialization crash, and restart recovery — one sequence.
    ///
    /// 1. A accepts → lands uncommitted; workspace Integrated (release
    ///    refused without the completed lifecycle).
    /// 2. B (same file, different content) accepts against A's working tree
    ///    → controlled conflict; B's bytes survive; parent untouched.
    /// 3. C's acceptance crashes after materializing only one of two files.
    /// 4. Restart recovery classifies per path and converges: C's second file
    ///    materializes once, no commit exists, HEAD never moved.
    #[test]
    fn cross_subsystem_parallel_conflict_crash_recovery_converges() {
        let fx_a = workspace_fixture("torture", "sess-tor-a");
        let fx_b = sibling_fixture(
            fx_a._temp,
            fx_a.paths.clone(),
            fx_a.repo.clone(),
            "sess-tor-b",
            fx_a.parent_head.clone(),
        );
        let fx_c = sibling_fixture(
            fx_b._temp,
            fx_b.paths.clone(),
            fx_b.repo.clone(),
            "sess-tor-c",
            fx_b.parent_head.clone(),
        );
        let repo = fx_a.repo.clone();
        ensure_run_session(&fx_a.paths, "sess-tor-parent", "sess-tor-a");
        ensure_run_session(&fx_a.paths, "sess-tor-parent", "sess-tor-b");
        ensure_run_session(&fx_a.paths, "sess-tor-parent", "sess-tor-c");
        let initial_head =
            run_git_assert(&repo, &["rev-parse", "feature/foo"]).trim().to_string();
        let initial_index = std::fs::read(repo.join(".git/index")).unwrap();

        let ca = std::path::Path::new(&fx_a.meta.worktree_path);
        let cb = std::path::Path::new(&fx_b.meta.worktree_path);
        let cc = std::path::Path::new(&fx_c.meta.worktree_path);
        write_file(ca, "a-only.txt", "A file\n");
        write_file(ca, "shared.txt", "worker A version\n");
        write_file(cb, "shared.txt", "worker B version\n");
        write_file(cc, "c-one.txt", "C file one\n");
        write_file(cc, "c-two.txt", "C file two\n");

        // 1. A accepts uncommitted.
        integrate_with_root(&fx_a.paths, &fx_a.run_id, Some(fx_a.meta.repo_root.clone())).unwrap();
        assert!(repo.join("a-only.txt").is_file());
        assert_eq!(
            load_meta(&fx_a.paths, &fx_a.run_id).unwrap().unwrap().state,
            WorkspaceState::Integrated,
            "durable integration is what makes cleanup eligible"
        );

        // 2. B conflicts with A's materialized (still uncommitted) content.
        let conflict = integrate_with_root(&fx_b.paths, &fx_b.run_id, Some(fx_b.meta.repo_root.clone())).unwrap_err();
        assert!(matches!(conflict, IntegrationFailure::Conflicted(_)), "{conflict:?}");
        assert_eq!(
            std::fs::read_to_string(repo.join("shared.txt")).unwrap(),
            "worker A version\n",
            "the parent holds A's uncommitted version on the conflicted path"
        );
        assert_eq!(
            std::fs::read_to_string(cb.join("shared.txt")).unwrap(),
            "worker B version\n",
            "the conflicting worker is preserved verbatim"
        );
        assert_eq!(
            load_meta(&fx_b.paths, &fx_b.run_id).unwrap().unwrap().state,
            WorkspaceState::Conflict,
            "blocked work is retained, never silently dropped"
        );
        // A conflicted workspace is never cleanup-eligible without the
        // explicit user discard: the acceptance-authorized release path
        // refuses (the work has not been integrated).
        assert!(
            release_worker_workspace(&fx_b.paths, &fx_b.run_id, DisposalReason::AcceptedResult)
                .is_err()
        );

        // 3. C: prepare, then crash after materializing ONE of TWO files.
        let mut meta_c = load_meta(&fx_c.paths, &fx_c.run_id).unwrap().unwrap();
        let journal = match integration_prepare(&fx_c.paths, &mut meta_c, Some(fx_c.meta.repo_root.as_str()))
            .unwrap()
        {
            PrepareOutcome::Ready(journal) => journal,
            PrepareOutcome::Empty => panic!("expected a real transaction"),
        };
        assert_eq!(journal.entries.len(), 2);
        // Partial materialization: write exactly the first entry's content.
        let first = &journal.entries[0];
        let bytes = blob_bytes(&repo, first.post_blob.as_deref().unwrap()).unwrap();
        write_blob_to_worktree(&repo, &first.path, &bytes).unwrap();
        assert!(repo.join(&first.path).is_file());
        assert!(!repo.join(&journal.entries[1].path).is_file(), "crash point");

        // 4. Restart recovery classifies and converges.
        recover_all(&fx_c.paths);

        assert!(repo.join(&journal.entries[1].path).is_file(), "recovery completed the materialization");
        assert_eq!(
            std::fs::read_to_string(repo.join("c-one.txt")).unwrap(),
            "C file one\n",
            "partially materialized content is intact after recovery"
        );
        assert_eq!(
            std::fs::read_to_string(repo.join("c-two.txt")).unwrap(),
            "C file two\n",
            "the pending entry materialized exactly once"
        );
        let meta_c = load_meta(&fx_c.paths, &fx_c.run_id).unwrap().unwrap();
        assert!(matches!(
            meta_c.state,
            WorkspaceState::Integrated | WorkspaceState::Released
        ));
        assert!(meta_c.integration.is_none());

        // Whole-system invariants: everything landed UNCOMMITTED in one
        // working tree; HEAD and the index never moved.
        assert!(repo.join("a-only.txt").is_file());
        assert!(repo.join("c-one.txt").is_file());
        assert!(repo.join("c-two.txt").is_file());
        assert_eq!(
            std::fs::read_to_string(repo.join("shared.txt")).unwrap(),
            "worker A version\n",
            "the conflicted worker never leaks into the parent"
        );
        assert_eq!(
            run_git_assert(&repo, &["rev-parse", "feature/foo"]).trim(),
            initial_head,
            "no acceptance or recovery ever moved HEAD"
        );
        assert_eq!(
            std::fs::read(repo.join(".git/index")).unwrap(),
            initial_index,
            "no acceptance or recovery ever touched the real index"
        );
        let status = run_git_assert(&repo, &["status", "--porcelain"]);
        for path in ["a-only.txt", "c-one.txt", "c-two.txt"] {
            assert!(status.contains(path), "{path} must be present and unstaged: {status}");
        }
        assert!(!status.contains("worker B version"), "B's file must not appear: {status}");
    }

    /// R3-F: the parent commits its own work BETWEEN prepare and
    /// materialization (a concurrent forward move). Per-path classification
    /// applies the worker delta on top: the user's commit is untouched, the
    /// worker's file lands uncommitted, and HEAD remains the user's own tip.
    #[test]
    fn r3_concurrent_parent_commit_survives_and_worker_delta_lands_on_top() {
        let fx = clean_workspace_fixture("tx-concurrent", "sess-tx-f");
        ensure_run_session(&fx.paths, "sess-tx-parent", "sess-tx-f");
        let target_head = run_git_assert(&fx.repo, &["rev-parse", "feature/foo"]).trim().to_string();
        let checkout = std::path::Path::new(&fx.meta.worktree_path);
        write_file(checkout, "worker.ts", "worker work\n");
        snapshot_worker_state(&fx.paths, &fx.run_id).unwrap();

        let mut meta = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
        let parent_root = parent_root_of(&meta);
        match integration_prepare(&fx.paths, &mut meta, Some(parent_root.as_str()))
            .unwrap()
        {
            PrepareOutcome::Ready(_) => {}
            PrepareOutcome::Empty => panic!("expected a real transaction"),
        }
        // Concurrent FORWARD move: the user commits on the same branch before
        // our materialization. target_head is an ancestor of the new tip.
        write_file(&fx.repo, "user-progress.txt", "user work\n");
        commit_all(&fx.repo, "user concurrent commit");
        let concurrent_tip = run_git_assert(&fx.repo, &["rev-parse", "feature/foo"]).trim().to_string();

        // One accept attempt: per-path classification sees worker.ts still
        // unapplied and untouched by the user's commit; it applies on top.
        let outcome = integrate_with_root(&fx.paths, &fx.run_id, Some(parent_root_of(&meta)))
            .expect("the worker delta lands on top of the concurrent commit");

        // HEAD stays exactly where the USER's own commit put it.
        assert_eq!(
            run_git_assert(&fx.repo, &["rev-parse", "feature/foo"]).trim(),
            concurrent_tip,
            "acceptance never moves the branch"
        );
        assert_eq!(outcome.commit, target_head, "the outcome reports the prepared lineage head");
        assert!(fx.repo.join("worker.ts").is_file(), "worker delta materialized");
        assert!(
            fx.repo.join("user-progress.txt").is_file(),
            "user's concurrent work survives"
        );
        assert_eq!(integration_commit_count(&fx.repo, &target_head), 1, "the user's own commit is the only one");
        let status = run_git_assert(&fx.repo, &["status", "--porcelain"]);
        assert!(status.contains("?? worker.ts"), "worker delta is uncommitted: {status}");
        let meta = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
        assert_eq!(meta.state, WorkspaceState::Integrated);
        assert!(meta.integration.is_none());
    }

    fn parent_root_of(meta: &WorkerWorkspaceMeta) -> String {
        if meta.workspace_root.is_empty() {
            meta.repo_root.clone()
        } else {
            meta.workspace_root.clone()
        }
    }

    /// R3 (protection arm): if the user modified a touched path between
    /// preparation and (recovery) materialization, recovery REFUSES to
    /// overwrite their bytes, records the blocked paths, and keeps the
    /// transaction resumable.
    #[test]
    fn r3_recovery_materialization_never_overwrites_new_user_edits() {
        let fx = clean_workspace_fixture("tx-recovery-dirty", "sess-tx-g");
        ensure_run_session(&fx.paths, "sess-tx-parent", "sess-tx-g");
        let checkout = std::path::Path::new(&fx.meta.worktree_path);
        write_file(checkout, "shared.txt", "worker version\n");
        snapshot_worker_state(&fx.paths, &fx.run_id).unwrap();

        let mut meta = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
        let parent_root = meta.workspace_root.clone();
        match integration_prepare(&fx.paths, &mut meta, Some(parent_root.as_str()))
            .unwrap()
        {
            PrepareOutcome::Ready(_) => {}
            PrepareOutcome::Empty => panic!("expected a real transaction"),
        }
        // The user edits the touched path AFTER the candidate was prepared.
        write_file(&fx.repo, "shared.txt", "user emergency fix\n");

        recover_all(&fx.paths);

        // The user's bytes survive; the collision is surfaced; the journal is
        // retained so the transaction can complete after the user resolves.
        assert_eq!(
            std::fs::read_to_string(fx.repo.join("shared.txt")).unwrap(),
            "user emergency fix\n"
        );
        let meta = load_meta(&fx.paths, &fx.run_id).unwrap().unwrap();
        assert_eq!(meta.state, WorkspaceState::Conflict);
        assert!(meta
            .conflict
            .as_ref()
            .expect("collision recorded")
            .paths
            .contains(&"shared.txt".to_string()));
        // And once the user removes their experimental file (the candidate
        // ADDS shared.txt, so the pre state is "absent"), the transaction
        // converges and the worker's version lands.
        std::fs::remove_file(fx.repo.join("shared.txt")).unwrap();
        let outcome = integrate_with_root(&fx.paths, &fx.run_id, Some(parent_root_of(&meta))).unwrap();
        assert_eq!(
            std::fs::read_to_string(fx.repo.join("shared.txt")).unwrap(),
            "worker version\n"
        );
        assert!(outcome.files.iter().any(|f| f.path == "shared.txt"));
    }

    /// F0 RED characterization (four-mode plan §10, detached managed-parent
    /// acceptance): with Main ON / Subagents ON, a private child's source must
    /// be integratable into a known managed detached Main worktree M. Today
    /// `check_lineage` rejects every detached delegation outright — a missing
    /// symbolic parent branch returns `IntegrationFailure::LineageMismatch`
    /// ("delegated from a detached HEAD; automatic integration is disabled for
    /// detached lineage") before any managed-parent identity could be
    /// considered, so acceptance into M can never succeed. The fixture
    /// detaches the parent checkout exactly the way a managed Main worktree is
    /// expected to exist. This test fails (RED) until F5 adds the
    /// managed-parent target-kind branch; the failure output shows the exact
    /// production rejection. Unrelated external detached targets must stay
    /// rejected.
    #[test]
    fn f0_private_child_must_integrate_into_detached_managed_parent() {
        let fx = clean_workspace_fixture("f0-detached-managed-parent", "sess-f0-dmp");
        ensure_run_session(&fx.paths, "sess-f0-parent", "sess-f0-dmp");

        // A managed Main worktree exists as a detached checkout at the
        // delegation HEAD: no symbolic branch, same commit lineage.
        run_git_assert(&fx.repo, &["checkout", "--detach"]);
        let mut meta = fx.meta.clone();
        meta.parent_branch = None;
        meta.parent_head_sha = Some(fx.parent_head.clone());
        meta.parent_unborn = false;

        let result = check_lineage(&fx.repo, &meta, Some(&fx.meta.repo_root));

        // Required four-mode behavior: a known managed detached parent is a
        // valid integration target. Current production rejects it purely for
        // being detached — the F5 blocking point this test pins.
        assert!(
            result.is_ok(),
            "F0 RED: a private child must be integratable into a known managed \
             detached Main worktree M, but check_lineage rejects every detached \
             parent lineage: {:?}",
            result.err()
        );
    }
}
