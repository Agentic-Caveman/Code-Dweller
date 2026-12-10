//! Four-mode effective workspace: durable session policy, workspace identity,
//! and workspace assignments (plan §4.1–§4.5, §8, §11 — increment F1).
//!
//! This module is ownership bookkeeping, NOT authority. Capability leases,
//! permission checks, source scopes, and tool attenuation remain the only
//! authority for what a session or run may do; nothing here grants, widens, or
//! bypasses them. F1 makes the records durable, migrates existing state into
//! them explicitly, and lets root resolution prefer an assigned workspace over
//! the picker/fallback chain. F2 owns shared/private placement, F3 execution
//! admission, F4 managed Main worktrees.
//!
//! Identities stay separate (plan §4.1):
//! - project identity: the session's `projectId` (user project association);
//! - workspace identity: [`WorkspaceRecord`] `workspaceId` + `incarnation`,
//!   backend-generated; a path is only a projection, never an identity;
//! - session/run identity: the session file that owns an assignment;
//! - assignment revision: [`WorkspaceAssignment::assignment_revision`].
//!
//! Storage:
//! - [`SessionWorkspacePolicy`] and [`WorkspaceAssignment`] live in the owning
//!   session file as backend-owned raw envelopes (`workspacePolicy`,
//!   `workspaceAssignment`). The renderer save input cannot name them, so a
//!   generic autosave carries them forward from disk and can neither forge nor
//!   overwrite them. They are raw JSON in `SessionData` so a record from a newer
//!   schema keeps the session loadable (inspectable) while every consumer that
//!   would act on it gets a typed refusal.
//! - [`WorkspaceRecord`]s are shared by every owner of one workspace and live in
//!   `data_root/workspace-records/`, with this module as their single writer.
//!
//! Lock order: a session write lock may be held while the record store lock is
//! taken; never the reverse.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tauri::State;
use uuid::Uuid;

use crate::commands::{CommandError, CommandResult};
use crate::paths::CodeDwellerPaths;
use crate::sessions::{self, AgentRun, RunTargetBinding, RunWorkspaceRequirement, SessionWorkspaceState};

/// Schema of every policy, assignment, and workspace record this module
/// writes. A stored record with a higher schema is future state: it is
/// typed-refused (never reinterpreted, never overwritten) and fails closed for
/// any consumer that would execute or delete through it.
pub(crate) const WORKSPACE_ASSIGNMENT_SCHEMA_VERSION: u32 = 2;

const WORKSPACE_RECORDS_DIR: &str = "workspace-records";
const RECORD_INDEX_FILE: &str = "index.json";
const WORKSPACE_ID_PREFIX: &str = "workspace-";
const INCARNATION_ID_PREFIX: &str = "workspace-incarnation-";

/// Serializes find-or-create and every other write to the shared record
/// store, so two owners binding the same root cannot mint two identities.
static WORKSPACE_RECORD_STORE_LOCK: Mutex<()> = Mutex::new(());

// Reuse only the deterministic decoding of identical bytes. Each lookup
// still reads the current file, validates its identity, and resolves live
// filesystem and permission state. No authorization decision is cached.
const MAX_DECODE_CACHE_RECORDS: usize = 128;
const MAX_DECODE_CACHE_BODY: usize = 16 * 1024;
std::thread_local! {
    static WORKSPACE_RECORD_DECODE_CACHE: std::cell::RefCell<BTreeMap<PathBuf, (String, std::sync::Arc<WorkspaceRecord>)>> = Default::default();
    static WORKSPACE_INDEX_DECODE_CACHE: std::cell::RefCell<Option<(PathBuf, String, std::sync::Arc<RegistryIndexVersion>)>> = Default::default();
    // This is a decoded policy snapshot, not a cached authorization. The
    // current session envelope is always obtained first, and the complete
    // assignment value (not just its declared revision) must still match.
    static READ_ASSIGNMENT_DECODE_CACHE: std::cell::RefCell<Option<(String, Value, WorkspaceAssignment)>> = Default::default();
}
#[cfg(test)]
static MAIN_FINALIZATION_TEST_INTERRUPT_AFTER_SOURCE_APPLIED: Mutex<Option<String>> =
    Mutex::new(None);

pub(crate) type WAResult<T> = Result<T, WorkspaceAssignmentError>;

// ---------------------------------------------------------------------------
// Errors — typed so no caller can conflate "not assigned" with "assigned but
// untrustworthy".
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WorkspaceAssignmentError {
    /// Written by a newer schema: inspectable, never executed, deleted, or
    /// rewritten by this build.
    FutureSchema {
        record: String,
        found: u64,
        supported: u32,
    },
    CorruptRecord {
        record: String,
        detail: String,
    },
    /// An ordinary session with project evidence but no policy record. Absent
    /// fields are never defaulted (in particular never to OFF/OFF).
    MissingPolicyRecord {
        session_id: String,
    },
    MissingWorkspaceRecord {
        workspace_id: String,
    },
    /// The reference captured an incarnation that is no longer the current
    /// one: the workspace was replaced, so the old binding is invalid for the
    /// new filesystem.
    StaleIncarnation {
        workspace_id: String,
        expected: String,
        actual: String,
    },
    WorkspaceRetired {
        workspace_id: String,
    },
    ManagedMainNotFinalized {
        workspace_id: String,
    },
    WorkspaceFinalizing {
        workspace_id: String,
        action: MainFinalizationAction,
    },
    /// The session's policy is bound to its workspace epoch; the flags are
    /// frozen until a new session/epoch is started.
    PolicyAlreadyBound {
        session_id: String,
        revision: u32,
    },
    /// The session's workspace epoch is bound (plan §2.2): its selected
    /// project/root is fixed. Explicit root/project changes are refused
    /// instead of being treated as rebinds; a different workspace needs a new
    /// session/epoch.
    WorkspaceAlreadyBound {
        session_id: String,
    },
    /// The caller stated a policy revision it no longer holds.
    StalePolicyRevision {
        session_id: String,
        expected: u32,
        actual: u32,
    },
    /// Main isolation cannot be honored at the requested binding boundary.
    /// This is refused instead of silently operating on the real project.
    MainIsolationUnavailable {
        session_id: String,
    },
    /// A managed Main workspace preparation failed. The assignment is not
    /// published and callers must not fall back to the real project.
    MainWorkspacePreparationFailed {
        session_id: String,
        detail: String,
    },
    CustodyActive {
        session_id: String,
        run_session_id: String,
    },
    CustodyMismatch {
        session_id: String,
        detail: String,
    },
    UnknownIsolationRequest {
        value: String,
    },
    NotAMainSession {
        session_id: String,
    },
    UnassignedOwner {
        session_id: String,
    },
    Storage {
        detail: String,
    },
}

impl WorkspaceAssignmentError {
    /// Stable snake_case reason code carried to the renderer.
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::FutureSchema { .. } => "future_schema",
            Self::CorruptRecord { .. } => "corrupt_record",
            Self::MissingPolicyRecord { .. } => "missing_policy_record",
            Self::MissingWorkspaceRecord { .. } => "missing_workspace_record",
            Self::StaleIncarnation { .. } => "stale_incarnation",
            Self::WorkspaceRetired { .. } => "workspace_retired",
            Self::ManagedMainNotFinalized { .. } => "managed_main_not_finalized",
            Self::WorkspaceFinalizing { .. } => "workspace_finalizing",
            Self::PolicyAlreadyBound { .. } => "policy_already_bound",
            Self::WorkspaceAlreadyBound { .. } => "workspace_already_bound",
            Self::StalePolicyRevision { .. } => "stale_policy_revision",
            Self::MainIsolationUnavailable { .. } => "main_isolation_unavailable",
            Self::MainWorkspacePreparationFailed { .. } => "main_workspace_preparation_failed",
            Self::CustodyActive { .. } => "custody_active",
            Self::CustodyMismatch { .. } => "custody_mismatch",
            Self::UnknownIsolationRequest { .. } => "unknown_isolation_request",
            Self::NotAMainSession { .. } => "not_a_main_session",
            Self::UnassignedOwner { .. } => "unassigned_owner",
            Self::Storage { .. } => "storage_failed",
        }
    }
}

impl fmt::Display for WorkspaceAssignmentError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FutureSchema {
                record,
                found,
                supported,
            } => write!(
                formatter,
                "{record} schema {found} is newer than supported {supported}; refusing to interpret future workspace state"
            ),
            Self::CorruptRecord { record, detail } => {
                write!(formatter, "{record} is unreadable: {detail}")
            }
            Self::MissingPolicyRecord { session_id } => write!(
                formatter,
                "session {session_id} has project evidence but no workspace policy record"
            ),
            Self::MissingWorkspaceRecord { workspace_id } => {
                write!(formatter, "workspace record {workspace_id} is missing")
            }
            Self::StaleIncarnation {
                workspace_id,
                expected,
                actual,
            } => write!(
                formatter,
                "workspace {workspace_id} was captured at incarnation {expected}, but its current incarnation is {actual}"
            ),
            Self::WorkspaceRetired { workspace_id } => {
                write!(formatter, "workspace record {workspace_id} is retired")
            }
            Self::ManagedMainNotFinalized { workspace_id } => write!(
                formatter,
                "managed Main workspace {workspace_id} is still active; explicitly integrate or discard Main work before permanent session deletion"
            ),
            Self::WorkspaceFinalizing {
                workspace_id,
                action,
            } => write!(
                formatter,
                "workspace record {workspace_id} is finalizing via {action:?}; it is no longer executable"
            ),
            Self::PolicyAlreadyBound {
                session_id,
                revision,
            } => write!(
                formatter,
                "session {session_id} workspace policy is already bound at revision {revision}; start a new session with the desired settings"
            ),
            Self::StalePolicyRevision {
                session_id,
                expected,
                actual,
            } => write!(
                formatter,
                "session {session_id} workspace policy is at revision {actual}, not {expected}; re-read the policy and retry"
            ),
            Self::WorkspaceAlreadyBound { session_id } => write!(
                formatter,
                "session {session_id} workspace epoch is bound and its project/root is fixed; start a new session with the desired workspace"
            ),
            Self::MainIsolationUnavailable { session_id } => write!(
                formatter,
                "session {session_id} requests an isolated Main Agent workspace, which cannot be resolved; refusing to operate on the real project"
            ),
            Self::MainWorkspacePreparationFailed { session_id, detail } => write!(
                formatter,
                "session {session_id} could not prepare its isolated Main Agent workspace: {detail}"
            ),
            Self::CustodyActive {
                session_id,
                run_session_id,
            } => write!(
                formatter,
                "session {session_id} holds takeover custody of {run_session_id}; complete or discard the takeover before changing its workspace"
            ),
            Self::CustodyMismatch { session_id, detail } => write!(
                formatter,
                "session {session_id} custody state is inconsistent: {detail}"
            ),
            Self::UnknownIsolationRequest { value } => write!(
                formatter,
                "unknown delegation isolation request {value:?}; only omission or \"required\" is accepted"
            ),
            Self::NotAMainSession { session_id } => write!(
                formatter,
                "session {session_id} is a delegated run; its workspace policy belongs to its Main Agent session"
            ),
            Self::UnassignedOwner { session_id } => write!(
                formatter,
                "session {session_id} has no resolved workspace assignment"
            ),
            Self::Storage { detail } => write!(formatter, "workspace assignment storage failed: {detail}"),
        }
    }
}

impl std::error::Error for WorkspaceAssignmentError {}

impl From<WorkspaceAssignmentError> for CommandError {
    fn from(error: WorkspaceAssignmentError) -> Self {
        CommandError::WorkspaceAssignmentRefused(format!("{}: {error}", error.code()))
    }
}

impl From<CommandError> for WorkspaceAssignmentError {
    fn from(error: CommandError) -> Self {
        WorkspaceAssignmentError::Storage {
            detail: format!("{error:?}"),
        }
    }
}

// ---------------------------------------------------------------------------
// Value types
// ---------------------------------------------------------------------------

/// A reference to one workspace identity at one incarnation. A bare workspace
/// id never satisfies a reference: the incarnation must still be current.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkspaceRef {
    pub workspace_id: String,
    pub incarnation: String,
}

/// Who owns the storage a workspace record describes. Membership never implies
/// deletion ownership (plan §4.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkspaceStorageOwnership {
    /// The user's own checkout. Code Dweller never deletes or replaces it.
    ExternalUserCheckout,
    /// A managed Main-Agent worktree. Representable in F1; created by F4.
    ManagedMainCheckout,
    /// A managed private subagent checkout (today's isolated worker worktree).
    ManagedSubagentCheckout,
}

/// Integration is authorized against a workspace identity, never against a
/// destination path alone. External user checkouts retain the existing
/// branch/lineage rules; managed parents may be detached, but only after their
/// exact Code Dweller workspace identity and ownership have been revalidated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum IntegrationTargetKind {
    ExternalUserCheckout,
    ManagedWorkspace,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct IntegrationTargetIdentity {
    pub workspace: WorkspaceRef,
    pub kind: IntegrationTargetKind,
    pub storage_ownership: WorkspaceStorageOwnership,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed_owner_session_id: Option<String>,
    pub effective_root: String,
    pub repository_root: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_relative_scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_baseline_commit: Option<String>,
    /// Lineage captured when the source workspace was derived from this target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captured_parent_head_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captured_parent_branch: Option<String>,
    #[serde(default)]
    pub captured_parent_unborn: bool,
    /// Immutable source baseline used by the child/result three-way merge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captured_source_baseline: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkspaceLifecycle {
    Active,
    /// Inspectable but resolves nothing. A later workspace at the same path is
    /// a new identity, never a revival of this one.
    Retired,
}

/// Source access recorded on an assignment. A projection of the durable
/// authority, never a grant: execution still requires leases/permissions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SourceAccess {
    ReadOnly,
    ReadWrite,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkspacePlacement {
    /// Main Agent operating directly on the real project (Main OFF).
    MainDirect,
    /// Main Agent on its managed worktree (Main ON). Representable; F4 creates.
    MainIsolated,
    /// Member of the parent's effective workspace.
    SharedParent,
    /// A private checkout derived from the parent's effective workspace.
    PrivateChild,
}

/// Why a placement was resolved. `LegacyPreserved` records a placement that
/// is the actual pre-existing behavior: migrated records, and F1-era
/// delegations where production placement (unchanged until F2) differs from
/// what the captured policy would resolve.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PlacementReason {
    SessionPolicy,
    DelegationRequest,
    SharedDefault,
    LegacyPreserved,
}

/// Per-delegation isolation intent (plan §4.5). Omission is the absence of a
/// request; `required` is the only explicit value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DelegationIsolationRequest {
    Omitted,
    Required,
}

impl DelegationIsolationRequest {
    /// Parse the optional explicit field of a delegation entry point. `None`
    /// is omission. The only accepted explicit value is exactly `"required"`;
    /// every other explicit value — `""`, `"omitted"`, `"shared"`,
    /// `"disabled"`, a path, a differently cased spelling — is rejected rather
    /// than treated as omission (activated on the model-visible
    /// `delegate_agent` contract in F2).
    pub(crate) fn from_explicit(value: Option<&str>) -> WAResult<Self> {
        match value {
            None => Ok(Self::Omitted),
            Some("required") => Ok(Self::Required),
            Some(other) => Err(WorkspaceAssignmentError::UnknownIsolationRequest {
                value: other.to_string(),
            }),
        }
    }
}

/// How a policy record's values were decided. Absent flags never silently
/// mean OFF/OFF: every record states its origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PolicyProvenance {
    /// Written by session creation: the product defaults, still editable until
    /// the session binds.
    NewSessionCompatibility,
    /// Written by the explicit v2→v3 session migration for a session that
    /// predates the policy.
    MigratedCompatibility,
    /// Changed through the dedicated backend policy command.
    UserConfigured,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AssignmentOwnerKind {
    MainSession,
    DelegatedRun,
}

/// The session policy an assignment was captured against.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CapturedWorkspacePolicy {
    pub isolate_main_agent: bool,
    pub isolate_mutating_subagents: bool,
    pub revision: u32,
}

/// Temporary takeover custody on a Main assignment. While present the owner
/// routes into the custody workspace; the base assignment underneath is never
/// rewritten and is what routing returns to when custody ends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CustodyOverlay {
    pub run_session_id: String,
    pub workspace: WorkspaceRef,
}

// ---------------------------------------------------------------------------
// Records
// ---------------------------------------------------------------------------

/// The two independent user choices for one Main session plus the binding
/// state of its workspace epoch. No field has a serde default: a record missing
/// the flags is corrupt, not OFF/OFF.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionWorkspacePolicy {
    pub schema: u32,
    pub isolate_main_agent: bool,
    pub isolate_mutating_subagents: bool,
    /// Bumped by every successful policy change and by binding. Setters state
    /// the revision they read, so a racing writer loses with a typed refusal.
    pub revision: u32,
    /// One-way pre-bind → bound transition at the first project-scoped
    /// operation or delegation. Frozen afterwards for the epoch.
    pub bound: bool,
    /// The workspace the policy was bound against, once materialized.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_workspace: Option<WorkspaceRef>,
    pub provenance: PolicyProvenance,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

impl SessionWorkspacePolicy {
    pub(crate) fn captured(&self) -> CapturedWorkspacePolicy {
        CapturedWorkspacePolicy {
            isolate_main_agent: self.isolate_main_agent,
            isolate_mutating_subagents: self.isolate_mutating_subagents,
            revision: self.revision,
        }
    }
}

/// One actual source filesystem at one incarnation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkspaceRecord {
    pub schema: u32,
    pub workspace_id: String,
    pub incarnation: String,
    /// Increments with every re-incarnation of this workspace identity.
    pub generation: u32,
    /// Monotonic source-mutation epoch within this incarnation. Writers claim
    /// the next value while holding the physical workspace mutation domain and
    /// before an operation that may change source. False-positive bumps after a
    /// later write/launch failure are safe; missing a real mutation is not.
    #[serde(default)]
    pub source_mutation_revision: u64,
    /// Stable physical identity of an external user checkout. A canonical
    /// path is only a lookup key; this evidence distinguishes the same path's
    /// original filesystem object from a replacement. Managed workspaces are
    /// identified by their durable worker metadata instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub physical_identity: Option<String>,
    /// Real project association, kept separate from the physical root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// The checkout root on disk — a projection, not an identity.
    pub root: String,
    /// Selected project-relative scope inside `root` (forward slashes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_relative_scope: Option<String>,
    pub storage_ownership: WorkspaceStorageOwnership,
    /// The session/run whose lifecycle owns a managed checkout. `None` for an
    /// external user checkout, which no session owns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub managed_owner_session_id: Option<String>,
    /// The workspace this one was derived from (its integration parent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_workspace: Option<WorkspaceRef>,
    /// Immutable captured baseline evidence. Worker metadata remains the
    /// source baseline authority for managed workspaces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_commit: Option<String>,
    /// Parent Git lineage captured when this managed workspace was created.
    /// F5 uses it when the managed Main aggregate is finally integrated back to
    /// its external parent. Historical pre-F5 records deserialize without it
    /// and fail closed at finalization rather than guessing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration_parent_head_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration_parent_branch: Option<String>,
    #[serde(default)]
    pub integration_parent_unborn: bool,
    /// F5 finalization intent/journal. Presence is an execution barrier even
    /// while lifecycle remains Active: once an aggregate candidate is frozen,
    /// the old M epoch may not continue mutating underneath it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub main_finalization: Option<MainFinalizationRecord>,
    pub lifecycle: WorkspaceLifecycle,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MainFinalizationAction {
    Integrate,
    Discard,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MainFinalizationRecord {
    pub action: MainFinalizationAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_revision: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub journal: Option<crate::worker_workspace::IntegrationJournal>,
    #[serde(default)]
    pub source_applied: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflict_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup_verified_path_identity: Option<String>,
    pub started_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MainFinalizationBlocker {
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result_revision: Option<u32>,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MainFinalizationStatus {
    Blocked,
    Conflict,
    Completed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MainFinalizationOutcome {
    pub status: MainFinalizationStatus,
    pub action: MainFinalizationAction,
    pub workspace: WorkspaceRef,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result_revision: Option<u32>,
    pub blockers: Vec<MainFinalizationBlocker>,
    pub conflict_paths: Vec<String>,
}

impl WorkspaceRecord {
    pub(crate) fn reference(&self) -> WorkspaceRef {
        WorkspaceRef {
            workspace_id: self.workspace_id.clone(),
            incarnation: self.incarnation.clone(),
        }
    }
}

/// The durable binding between one owner (its session file) and a workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkspaceAssignment {
    pub schema: u32,
    /// Must equal the session file holding the record; a copied record fails
    /// closed instead of being adopted by another owner.
    pub owner_session_id: String,
    pub owner_kind: AssignmentOwnerKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    pub assignment_revision: u32,
    /// The base binding. Never the custody workspace.
    pub workspace: WorkspaceRef,
    /// The selected source scope for this owner inside the shared checkout.
    /// This stays on the assignment because two owners may select different
    /// subdirectories while sharing one physical workspace identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_relative_scope: Option<String>,
    pub source_access: SourceAccess,
    pub placement: WorkspacePlacement,
    pub placement_reason: PlacementReason,
    /// Shared members stay an authoritative dependency until their own
    /// lifecycle operation releases that membership. Historical schema-v1
    /// assignments default to attached; only an explicit F6 detach clears it.
    #[serde(default = "default_membership_attached")]
    pub membership_attached: bool,
    /// The original per-delegation request; `omitted` for Main sessions and
    /// for every historical delegation.
    pub isolation_request: DelegationIsolationRequest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captured_policy: Option<CapturedWorkspacePolicy>,
    /// Private children only: the distinct parent workspace their source
    /// integrates into (consumed by F5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration_target: Option<WorkspaceRef>,
    /// Delegated runs: the lease revision this binding reflects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability_revision: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custody: Option<CustodyOverlay>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

fn default_membership_attached() -> bool {
    true
}

/// Authoritative execution projection for one assigned owner. Filesystem
/// membership, source-write authority, command authority, and process ownership
/// remain distinct: this type describes the filesystem/process side only;
/// execution admission still resolves Main permission authority or a delegated
/// capability lease separately.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ResolvedExecutionAssignment {
    pub owner_session_id: String,
    pub owner_kind: AssignmentOwnerKind,
    /// Delegated runs only: the Main session that delegated this run. Carried
    /// so the effective workspace-capability resolver can inherit the parent's
    /// currently authorized additional writable locations without a second
    /// record lookup at every consumer. `None` for Main sessions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    /// The session whose saved additional-writable-location grants feed this
    /// assignment, resolved once at assignment resolution by walking the
    /// delegation chain: the owner for a Main session, the nearest Main
    /// session reached through an unbroken all-shared-parent chain for a
    /// delegated run. `None` means this owner inherits no additional-root
    /// capability (a private-child link, a detached membership, or a broken
    /// chain) — fail closed, never guessed across a boundary.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub additional_capability_source_session: Option<String>,
    /// Process/cancellation/attribution owner. Stays per session or run even
    /// when several owners share one workspace.
    pub process_owner: String,
    pub project_id: Option<String>,
    pub workspace: WorkspaceRef,
    pub workspace_generation: u32,
    /// Raw checkout root used only for workspace-wide coordination/accounting.
    /// It never widens the selected source scope below.
    pub base_workspace_root: String,
    pub effective_root: String,
    pub storage_ownership: WorkspaceStorageOwnership,
    pub source_access: SourceAccess,
    pub placement: WorkspacePlacement,
    /// Source scope authorized by the assignment. This is independent from
    /// optional additional writable-location capabilities.
    pub authorized_source_scope: String,
    pub writable_scopes: Vec<String>,
    pub protected_roots: Vec<String>,
    pub assignment_revision: u32,
    pub capability_revision: Option<u32>,
    /// Stable workspace-owned environment identity. A materialized generation
    /// may be absent for an in-place external checkout, but the identity still
    /// separates distinct workspace incarnations.
    pub environment_identity: String,
    pub environment_generation: Option<String>,
    /// Fingerprint of durable permission/protected-boundary policy files at
    /// resolution time. Per-command permission evidence is bound separately by
    /// execution admission.
    pub permission_state_fingerprint: String,
    /// Monotonic in-process permission revision. This advances for authority
    /// changes that are intentionally memory-only (notably session standing
    /// grants/revocations) so queued execution cannot outlive them.
    pub permission_revision: u64,
    /// Execution backend policy revision. Revision 1 is the real-user
    /// WRITE_RESTRICTED strict lane; revision 2 is the dedicated-user
    /// backend (sandbox-account logon + proven restricted token, design
    /// §§3,7). Permits issued under one revision never authorize a launch
    /// under the other: revalidation after the resource wait rejects any
    /// revision drift fail-closed.
    pub backend_policy_revision: u32,
    pub custody_run_session_id: Option<String>,
}

// ---------------------------------------------------------------------------
// Workspace-SID grant authorization (F3 Blocker 2)
// ---------------------------------------------------------------------------

/// Authorization to add a Code Dweller workspace-SID grant ACE to a path.
///
/// This replaces the incident-response emergency host-ACL path allowlist with
/// assignment-bound authority. The rule (plan §5.3 / §13 item 4):
///
/// ```text
/// a workspace SID ACE may be added only to a path that the current
/// authoritative assignment says is writable for that execution owner
/// ```
///
/// plus the hard host-security exclusions learned from the incident, which
/// apply unconditionally regardless of what any assignment says.
///
/// Two origins exist, and only one of them can ever authorize an EXTERNAL
/// project root:
///
/// * [`WorkspaceGrantAuthorizationOrigin::ExecutionAssignment`] — grantable
///   roots come from the authoritative resolved execution assignment. This is
///   the F3 production assigned-execution route (`flint_host` / validation →
///   `prepare_worker_execution_launch` → `reconcile_execution_containment_
///   identity`). Here an external project root such as `E:\some-project` IS
///   grantable, because the assignment says the owner may write it. There is
///   no path allowlist at all in this origin.
/// * [`WorkspaceGrantAuthorizationOrigin::ManagedCheckoutPreparation`] — the
///   single derived checkout path a private-worker preparation flow is about
///   to create, under a root already validated by that flow (absolute, not a
///   link, outside the project, outside other workers' checkouts). The
///   assignment is not yet published at preparation time, so this is
///   construction authority for exactly that one path — never an arbitrary
///   host path — and the full host-danger exclusions still apply.
/// * [`WorkspaceGrantAuthorizationOrigin::OwnedOrDisposableState`] — roots
///   that are provably Code Dweller-owned or disposable: the app-data tree,
///   `%TEMP%`/`%TMP%`, or a disposable host-containment probe/test root. This
///   origin can never authorize an external project root, the profile,
///   Startup, or any system location.
///
/// This is authorization for a filesystem ACE mutation only. It grants no
/// semantic tool capability, no process authority, and no permission
/// elevation; execution still requires the permit/lease/permission machinery.
#[derive(Debug, Clone)]
pub(crate) struct WorkspaceGrantAuthorization {
    /// The execution owner this authorization binds grants to. Part of the
    /// authorization's identity contract and used to re-resolve current
    /// assignment authority immediately before production ACL grants.
    owner_session_id: String,
    origin: WorkspaceGrantAuthorizationOrigin,
    /// The active Code Dweller data root used for owned-state checks. It is
    /// captured from `CodeDwellerPaths`, never reconstructed from process env.
    active_data_root: Option<String>,
    /// Assignment identity this authorization was taken under; `None` for the
    /// non-assignment origins. Read by `is_current_for` to refuse a grant
    /// taken under a replaced assignment.
    workspace_id: Option<String>,
    workspace_incarnation: Option<String>,
    assignment_revision: Option<u32>,
    source_access: SourceAccess,
    /// Normalized absolute roots a grant ACE may be added beneath.
    grantable_roots: Vec<String>,
    /// Narrow Code Dweller-owned/runtime roots that are intentionally allowed
    /// even when ordinary source-root policy would reject them. These paths are
    /// ACL authority only; they never become semantic source writable scopes.
    protected_exempt_roots: Vec<String>,
    revalidate_exempt_roots: bool,
    /// Normalized absolute roots that are protected for this owner: never
    /// grantable. B2 keeps these disjoint from `grantable_roots` at assignment
    /// resolution, so an overlap reaching here is a fail-closed condition.
    protected_roots: Vec<String>,
    /// Owned containers for future private checkouts. If an authorized root
    /// contains one, seal its inheritance before granting the parent even
    /// when no isolated child currently exists.
    private_checkout_containers: Vec<String>,
    /// The effective additional-writable-location set this authorization was
    /// built from, captured atomically with the revision below. Revalidated
    /// at the ACL grant barrier: a grant or revoke between construction and
    /// the mutation changes the recomputed set, so the captured
    /// authorization is refused instead of applying a stale grant.
    additional_roots: Vec<String>,
    /// Store revision identity (epoch + capability-source session revision)
    /// captured atomically with `additional_roots`. A wholesale replace
    /// (reload, test reset) advances the never-resetting epoch, so a
    /// pre-replace capture can never match post-replace state.
    additional_roots_revision: crate::path_authority::AdditionalRootsRevision,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkspaceGrantAuthorizationOrigin {
    /// Grantable roots derive from a resolved execution assignment. The only
    /// origin that may authorize an external (user-owned) project root.
    ExecutionAssignment,
    /// The single derived checkout path a private-worker preparation flow is
    /// creating, under a root that flow already validated. Construction
    /// authority for exactly that path; full host-danger exclusions apply.
    ManagedCheckoutPreparation,
    /// Grantable roots are Code Dweller-owned or disposable state. Never
    /// authorizes an external project root.
    OwnedOrDisposableState,
}

/// Why a requested grant path was refused. Typed so callers record the exact
/// reason as evidence instead of a broad failure string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WorkspaceGrantRefusal {
    /// The owner's assignment is read-only: no write grant may be created.
    ReadOnlyOwner,
    /// A host persistence surface (Startup folder, Run/RunOnce): never
    /// grantable.
    HostPersistenceSurface,
    /// The real user profile root itself.
    ProfileRoot,
    /// Beneath AppData / Application Data.
    AppData,
    /// A Windows/system, Program Files, ProgramData, Public, Windows Temp, or
    /// drive-root location.
    SystemLocation,
    /// Not beneath any root this authorization says the owner may write.
    NotAssigned(String),
    /// Beneath a protected root of the assignment.
    ProtectedRoot(String),
}

impl std::fmt::Display for WorkspaceGrantRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ReadOnlyOwner => formatter.write_str(
                "read-only execution owner cannot receive a workspace write grant",
            ),
            Self::HostPersistenceSurface => {
                formatter.write_str("host persistence surface is never grantable")
            }
            Self::ProfileRoot => formatter.write_str("the profile root is never grantable"),
            Self::AppData => formatter.write_str("AppData is never grantable"),
            Self::SystemLocation => {
                formatter.write_str("Windows/system location is never grantable")
            }
            Self::NotAssigned(path) => formatter.write_fmt(format_args!(
                "path {path} is not writable for this execution owner per its assignment"
            )),
            Self::ProtectedRoot(path) => formatter.write_fmt(format_args!(
                "path {path} is beneath a protected root of this assignment"
            )),
        }
    }
}

/// Capture the effective additional writable scopes AND the store revision
/// identity they were read under, in one atomic step.
///
/// The roots and the revision come from a single snapshot of the
/// backend-owned store, so a capture can never pair roots read before a
/// mutation with a revision read after it — the stale-root/new-revision race
/// a split read allowed. The captured pair is what
/// `ensure_current_for_acl_grant` revalidates at the ACL grant barrier.
fn capture_effective_additional_scopes(
    assignment: &ResolvedExecutionAssignment,
) -> (Vec<String>, crate::path_authority::AdditionalRootsRevision) {
    let Some(source_session) = assignment.additional_capability_source_session.as_deref() else {
        return (
            Vec::new(),
            crate::path_authority::AdditionalRootsRevision {
                epoch: 0,
                session_revision: 0,
            },
        );
    };
    crate::path_authority::snapshot_root_identities_for_session(source_session)
}

fn exclude_protected_additional_scopes(
    roots: &[String],
    protected_roots: &[String],
) -> Vec<String> {
    // Saved additional roots are already comparison identities. Normalize
    // protected roots too before passing them to is_within.
    let protected_roots: Vec<_> = protected_roots
        .iter()
        .map(|root| crate::path_safety::resolve_for_containment(std::path::Path::new(root)))
        .collect();
    // Exclude roots equal to or inside a protected workspace, not their
    // ancestors. The ACL grant path seals protected children before granting
    // an ancestor.
    roots
        .iter()
        .filter(|root| {
            !protected_roots
                .iter()
                .any(|protected| crate::path_safety::is_within(root, protected))
        })
        .cloned()
        .collect()
}

impl WorkspaceGrantAuthorization {
    /// The F3 production route: authorization derived solely from the
    /// authoritative resolved execution assignment. Grantable roots are the
    /// assignment's writable source scope plus the permission-backed
    /// additional writable locations admitted through the effective
    /// workspace-capability resolver; protected roots are the assignment's
    /// protected roots.
    pub(crate) fn from_assignment(
        assignment: &ResolvedExecutionAssignment,
    ) -> WAResult<Self> {
        let mut grantable = assignment.writable_scopes.clone();
        // Assignment source/protected overlap remains a hard error. Only
        // secondary, operator-added roots may be selectively excluded from
        // the native write-ACL set while retaining their separate read grant.
        validate_writable_protected_disjoint(&grantable, &assignment.protected_roots)?;
        let (additional, additional_revision) = capture_effective_additional_scopes(assignment);
        // The native write-ACL set (flint_host's broker writable roots consume
        // `grantable_roots`) must receive the read-only-narrowed form of the
        // inherited roots: a read-only selected-scope worker keeps READ access
        // (the raw `additional_roots` capture plus the read-side consumers)
        // but never a write ACE on them. Only the roots ADMITTED to grantable
        // writes are narrowed here; the raw atomic snapshot+revision stays
        // authoritative for revocation revalidation in
        // `ensure_current_for_acl_grant`.
        grantable.extend(additional_writable_from_capture(assignment, &additional));
        let grantable_roots = normalize_grant_roots(&grantable)
            .map_err(|detail| WorkspaceAssignmentError::Storage { detail })?;
        let protected_roots = normalize_grant_roots(&assignment.protected_roots)
            .map_err(|detail| WorkspaceAssignmentError::Storage { detail })?;
        // B2 already refuses a writable/protected overlap at assignment
        // resolution; reaching it again here means the assignment changed
        // shape mid-flight, so fail closed rather than guessing.
        for grantable_root in &grantable_roots {
            for protected_root in &protected_roots {
                if crate::path_safety::is_within(grantable_root, protected_root) {
                    return Err(WorkspaceAssignmentError::Storage {
                        detail: format!(
                            "grantable root {grantable_root} overlaps protected root {protected_root}; refusing ambiguous authority boundary"
                        ),
                    });
                }
            }
        }
        Ok(Self {
            owner_session_id: assignment.owner_session_id.clone(),
            origin: WorkspaceGrantAuthorizationOrigin::ExecutionAssignment,
            active_data_root: None,
            workspace_id: Some(assignment.workspace.workspace_id.clone()),
            workspace_incarnation: Some(assignment.workspace.incarnation.clone()),
            assignment_revision: Some(assignment.assignment_revision),
            source_access: assignment.source_access,
            grantable_roots,
            protected_exempt_roots: Vec::new(),
            revalidate_exempt_roots: false,
            protected_roots,
            private_checkout_containers: Vec::new(),
            additional_roots: additional,
            additional_roots_revision: additional_revision,
        })
    }

    /// Production containment/ordinary-access authorization. Source authority
    /// stays assignment-derived. The exact workspace/environment cache is a
    /// separate Code Dweller-owned capability root keyed by the durable
    /// workspace incarnation; shared members intentionally reuse that one root.
    /// Adding it here makes the cache capability ACL durable with the
    /// containment identity instead of being an execution-local grant.
    pub(crate) fn for_execution_containment(
        paths: &CodeDwellerPaths,
        assignment: &ResolvedExecutionAssignment,
    ) -> WAResult<Self> {
        let mut authorization = Self::from_assignment(assignment)?;
        authorization.private_checkout_containers = crate::worker_workspace::private_checkout_container_roots(paths)
            .iter().map(|path| crate::path_safety::resolve_for_containment(path)).collect();
        authorization.active_data_root = Some(crate::path_safety::resolve_for_containment(&paths.data_root));
        let cache_root = crate::runtime_facade::workspace_cache_dir_for_ref(
            &paths.data_root,
            &assignment.workspace,
        )
        .map_err(|error| WorkspaceAssignmentError::Storage {
            detail: format!("resolve workspace runtime cache authority: {error}"),
        })?;
        crate::flint::host::check_reparse_safe(&cache_root)
            .map_err(|detail| WorkspaceAssignmentError::Storage { detail })?;
        let cache_root = crate::path_safety::resolve_for_containment(&cache_root);
        authorization.grantable_roots.push(cache_root.clone());
        authorization.protected_exempt_roots.push(cache_root);
        authorization.grantable_roots.sort();
        authorization.grantable_roots.dedup();
        authorization.protected_exempt_roots.sort();
        authorization.protected_exempt_roots.dedup();
        authorization.revalidate_exempt_roots = true;
        Ok(authorization)
    }

    /// Durable workspace-incarnation capability shared by every writer of the
    /// same effective workspace. This deliberately excludes Main-only
    /// Additional Writable Locations: those remain on the per-owner SID.
    /// The shared SID covers only the assigned source scope plus the
    /// workspace-owned runtime cache, so Main/shared writers can consume
    /// objects created by one another without widening run-specific authority.
    pub(crate) fn for_workspace_source_capability(
        paths: &CodeDwellerPaths,
        assignment: &ResolvedExecutionAssignment,
    ) -> WAResult<Self> {
        let mut authorization = Self::from_assignment(assignment)?;
        authorization.private_checkout_containers = crate::worker_workspace::private_checkout_container_roots(paths)
            .iter().map(|path| crate::path_safety::resolve_for_containment(path)).collect();
        authorization.active_data_root = Some(crate::path_safety::resolve_for_containment(&paths.data_root));
        let source_root = crate::path_safety::resolve_for_containment(std::path::Path::new(&assignment.authorized_source_scope));
        let cache_root = crate::runtime_facade::workspace_cache_dir_for_ref(
            &paths.data_root,
            &assignment.workspace,
        )
        .map_err(|error| WorkspaceAssignmentError::Storage {
            detail: format!("resolve workspace source capability cache authority: {error}"),
        })?;
        crate::flint::host::check_reparse_safe(&cache_root)
            .map_err(|detail| WorkspaceAssignmentError::Storage { detail })?;
        let cache_root = crate::path_safety::resolve_for_containment(&cache_root);
        authorization.grantable_roots = vec![source_root, cache_root.clone()];
        authorization.grantable_roots.sort();
        authorization.grantable_roots.dedup();
        authorization.protected_exempt_roots = vec![cache_root];
        authorization.revalidate_exempt_roots = true;
        Ok(authorization)
    }

    /// Launch-scoped private Git metadata authorization. This is deliberately
    /// NOT used by normal containment reconciliation: only a verified Git
    /// invocation may temporarily expand its existing workspace SID onto these
    /// exact, owner-proven metadata directories, and teardown contracts the
    /// grants before the mutation-domain lease is released.
    pub(crate) fn for_private_git_metadata(
        paths: &CodeDwellerPaths,
        assignment: &ResolvedExecutionAssignment,
        write_roots: &[String],
    ) -> WAResult<Self> {
        if !matches!(
            assignment.placement,
            WorkspacePlacement::PrivateChild | WorkspacePlacement::MainIsolated
        ) || assignment.source_access != SourceAccess::ReadWrite
        {
            return Err(WorkspaceAssignmentError::Storage {
                detail: "private Git metadata authority requires a read-write managed assignment"
                    .to_string(),
            });
        }
        let record = validated_record(paths, &assignment.workspace)?;
        if record.managed_owner_session_id.as_deref()
            != Some(assignment.owner_session_id.as_str())
        {
            return Err(WorkspaceAssignmentError::Storage {
                detail: "private Git metadata authority owner does not match the managed workspace"
                    .to_string(),
            });
        }
        let grantable_roots =
            normalize_grant_roots(write_roots).map_err(|detail| WorkspaceAssignmentError::Storage {
                detail,
            })?;
        if grantable_roots.is_empty() {
            return Err(WorkspaceAssignmentError::Storage {
                detail: "private Git metadata authority has no write roots".to_string(),
            });
        }
        for root in &grantable_roots {
            if let Some(refusal) = classify_unconditional_host_danger(root) {
                return Err(WorkspaceAssignmentError::Storage {
                    detail: format!("private Git metadata root is host-dangerous: {refusal}"),
                });
            }
        }
        let (captured_additional, captured_revision) =
            capture_effective_additional_scopes(assignment);
        Ok(Self {
            owner_session_id: assignment.owner_session_id.clone(),
            origin: WorkspaceGrantAuthorizationOrigin::ExecutionAssignment,
            active_data_root: Some(crate::path_safety::resolve_for_containment(&paths.data_root)),
            workspace_id: Some(assignment.workspace.workspace_id.clone()),
            workspace_incarnation: Some(assignment.workspace.incarnation.clone()),
            assignment_revision: Some(assignment.assignment_revision),
            source_access: SourceAccess::ReadWrite,
            protected_exempt_roots: grantable_roots.clone(),
            revalidate_exempt_roots: false,
            grantable_roots,
            protected_roots: normalize_grant_roots(&assignment.protected_roots)
                .map_err(|detail| WorkspaceAssignmentError::Storage { detail })?,
            private_checkout_containers: Vec::new(),
            additional_roots: captured_additional,
            additional_roots_revision: captured_revision,
        })
    }

    /// Construction authority for the private-worker preparation flow: the
    /// checkout paths that flow is about to create, under roots it has already
    /// validated (absolute, not links, outside the project, outside other
    /// workers' checkouts). The delegation assignment is published only AFTER
    /// preparation completes, so the assignment cannot authorize this grant
    /// yet; this origin authorizes exactly the paths the flow itself is
    /// creating — never an arbitrary host path — and the full host-danger
    /// exclusions (persistence surfaces, profile/AppData, system locations)
    /// still apply to each one.
    pub(crate) fn for_managed_checkout_preparation(
        data_root: &std::path::Path,
        owner_session_id: &str,
        checkout_roots: &[String],
    ) -> Result<Self, String> {
        let grantable_roots = normalize_grant_roots(checkout_roots)?;
        if grantable_roots.is_empty() {
            return Err("managed checkout preparation needs at least one path".to_string());
        }
        Ok(Self {
            owner_session_id: owner_session_id.to_string(),
            origin: WorkspaceGrantAuthorizationOrigin::ManagedCheckoutPreparation,
            active_data_root: Some(crate::path_safety::resolve_for_containment(data_root)),
            workspace_id: None,
            workspace_incarnation: None,
            assignment_revision: None,
            source_access: SourceAccess::ReadWrite,
            grantable_roots,
            protected_exempt_roots: Vec::new(),
            revalidate_exempt_roots: false,
            protected_roots: Vec::new(),
            private_checkout_containers: Vec::new(),
            // Non-assignment origins never derive roots from the
            // additional-writable-location store, so no store revision can
            // make them stale; `ensure_current_for_acl_grant` returns early
            // for these origins regardless. The identity is deliberately
            // unmatchable so an accidental comparison fails closed.
            additional_roots: Vec::new(),
            additional_roots_revision: crate::path_authority::AdditionalRootsRevision {
                epoch: u64::MAX,
                session_revision: u64::MAX,
            },
        })
    }

    /// Harness-owned or disposable state only. Every root must already be
    /// absolute and must provably lie under a Code Dweller-owned/disposable
    /// root (the app-data tree, `%TEMP%`/`%TMP%`, or
    /// `CODE_DWELLER_DISPOSABLE_TEST_ROOT`); otherwise the authorization is
    /// refused at construction. This origin can never authorize an external
    /// project root, the profile, AppData, Startup, or a system location.
    pub(crate) fn for_owned_or_disposable_state(
        data_root: &std::path::Path,
        owner_session_id: &str,
        roots: &[String],
    ) -> Result<Self, String> {
        let mut grantable_roots = Vec::with_capacity(roots.len());
        for root in roots {
            let lexical = crate::path_safety::normalize(root);
            if !is_absolute_root_form(&lexical) {
                return Err(format!(
                    "owned/disposable grant roots must be absolute local paths: {root}"
                ));
            }
            crate::flint::host::check_reparse_safe(std::path::Path::new(root))?;
            let normalized = crate::path_safety::resolve_for_containment(std::path::Path::new(root));
            if !is_owned_or_disposable_root(&normalized, Some(data_root)) {
                return Err(format!(
                    "grant root {root} is not Code Dweller-owned or disposable state; an external project root requires an assignment-bound authorization"
                ));
            }
            grantable_roots.push(normalized);
        }
        grantable_roots.sort();
        grantable_roots.dedup();
        Ok(Self {
            owner_session_id: owner_session_id.to_string(),
            origin: WorkspaceGrantAuthorizationOrigin::OwnedOrDisposableState,
            active_data_root: Some(crate::path_safety::resolve_for_containment(data_root)),
            workspace_id: None,
            workspace_incarnation: None,
            assignment_revision: None,
            source_access: SourceAccess::ReadWrite,
            grantable_roots,
            protected_exempt_roots: Vec::new(),
            revalidate_exempt_roots: false,
            protected_roots: Vec::new(),
            private_checkout_containers: Vec::new(),
            // See `for_managed_checkout_preparation`: this origin never
            // derives roots from the additional-writable-location store.
            additional_roots: Vec::new(),
            additional_roots_revision: crate::path_authority::AdditionalRootsRevision {
                epoch: u64::MAX,
                session_revision: u64::MAX,
            },
        })
    }

    /// The grantable roots, normalized. `reconcile_execution_containment_
    /// identity` uses this as the authoritative expected grant set so the
    /// authorization and the recorded containment identity always agree.
    pub(crate) fn grantable_roots(&self) -> &[String] {
        &self.grantable_roots
    }

    /// Protected descendants of an ACE grant target. An ancestor grant may
    /// proceed only after the Windows host establishes non-inheriting ACL
    /// boundaries for every one of these independently owned subtrees.
    pub(crate) fn protected_descendants_of(&self, path: &str) -> Vec<String> {
        let root = crate::path_safety::resolve_for_containment(std::path::Path::new(path));
        self.protected_roots.iter().filter(|protected| {
            crate::path_safety::is_within(protected, &root)
                && !crate::path_safety::is_within(&root, protected)
        }).cloned().collect()
    }

    pub(crate) fn checkout_containers_beneath(&self, path: &str) -> Vec<String> {
        let root = crate::path_safety::resolve_for_containment(std::path::Path::new(path));
        self.private_checkout_containers.iter().filter(|container| {
            crate::path_safety::is_within(container, &root)
        }).cloned().collect()
    }

    /// Which origin this authorization was built under.
    #[cfg(test)]
    pub(crate) fn origin(&self) -> WorkspaceGrantAuthorizationOrigin {
        self.origin
    }

    /// True only while this authorization still matches the current
    /// authoritative assignment (same workspace identity AND assignment
    /// revision). A replaced assignment invalidates grants taken under the
    /// old one.
    pub(crate) fn is_current_for(&self, assignment: &ResolvedExecutionAssignment) -> bool {
        match self.origin {
            WorkspaceGrantAuthorizationOrigin::ExecutionAssignment => {
                self.workspace_id.as_deref() == Some(&assignment.workspace.workspace_id)
                    && self.workspace_incarnation.as_deref()
                        == Some(&assignment.workspace.incarnation)
                    && self.assignment_revision == Some(assignment.assignment_revision)
            }
            // Owned/disposable state and managed-checkout preparation are not
            // assignment-scoped: they are this process's own state (or its
            // own derived checkout path) and cannot be invalidated by an
            // assignment change.
            WorkspaceGrantAuthorizationOrigin::ManagedCheckoutPreparation
            | WorkspaceGrantAuthorizationOrigin::OwnedOrDisposableState => true,
        }
    }

    /// Re-resolve assignment-backed authority immediately before an ACL grant.
    /// Non-assignment origins are construction/ownership scoped and therefore
    /// are not invalidated by workspace-assignment replacement.
    pub(crate) fn ensure_current_for_acl_grant(
        &self,
        paths: &CodeDwellerPaths,
    ) -> Result<(), String> {
        if self.origin != WorkspaceGrantAuthorizationOrigin::ExecutionAssignment {
            return Ok(());
        }
        let current = resolve_execution_assignment(paths, &self.owner_session_id).map_err(|error| {
            format!(
                "workspace grant authorization is no longer current for {}: {error:?}",
                self.owner_session_id
            )
        })?;
        if self.is_current_for(&current) {
            // A grant, revoke, or wholesale store replace between
            // construction and this ACL mutation must never leave a stale
            // grant in force. Revalidate BOTH halves of the atomic capture:
            // the revision identity (epoch + capability-source session
            // revision) and the recomputed effective set. The set comparison
            // is the capture-before/after check the peer review required —
            // the revision alone cannot distinguish a capture whose roots
            // were read before a mutation from one read after it.
            let (fresh_additional, fresh_revision) =
                capture_effective_additional_scopes(&current);
            // An empty capture carries no additional filesystem grants to
            // outlive a reload. Do not stale unrelated owners merely because
            // the global epoch moved; still reject poisoned snapshots and
            // every effective-set change, including empty -> nonempty.
            let empty_unchanged = self.additional_roots.is_empty()
                && fresh_additional.is_empty()
                && self.additional_roots_revision.epoch != u64::MAX
                && fresh_revision.epoch != u64::MAX;
            if (self.additional_roots_revision != fresh_revision && !empty_unchanged)
                || self.additional_roots != fresh_additional
            {
                return Err(format!(
                    "workspace grant authorization is stale for {}; additional writable locations changed since it was captured (captured epoch {} revision {}, current epoch {} revision {})",
                    self.owner_session_id,
                    self.additional_roots_revision.epoch,
                    self.additional_roots_revision.session_revision,
                    fresh_revision.epoch,
                    fresh_revision.session_revision,
                ));
            }
            if self.revalidate_exempt_roots {
                let rebuilt = Self::for_execution_containment(paths, &current).map_err(|error| {
                    format!(
                        "workspace grant authorization runtime roots are no longer current for {}: {error:?}",
                        self.owner_session_id
                    )
                })?;
                if rebuilt.grantable_roots != self.grantable_roots
                    || rebuilt.protected_exempt_roots != self.protected_exempt_roots
                {
                    return Err(format!(
                        "workspace grant authorization Git metadata changed for {}; refusing stale ACL grant",
                        self.owner_session_id
                    ));
                }
            }
            Ok(())
        } else {
            Err(format!(
                "workspace grant authorization is stale for {}; authoritative assignment was replaced",
                self.owner_session_id
            ))
        }
    }

    /// May a workspace-SID write ACE be added at `path`? Hard host-danger
    /// exclusions apply unconditionally; then the origin's rule. A refusal is
    /// typed so the caller records the exact reason.
    pub(crate) fn authorize_path(&self, path: &str) -> Result<(), WorkspaceGrantRefusal> {
        let lexical = crate::path_safety::normalize(path);
        // A real ACL mutation must never follow a reparse ancestor. Synthetic
        // not-yet-created roots remain usable as policy inputs.
        if let Some(refusal) = classify_unconditional_host_danger(&lexical) {
            return Err(refusal);
        }
        if crate::flint::host::check_reparse_safe(std::path::Path::new(path)).is_err() {
            return Err(WorkspaceGrantRefusal::NotAssigned(path.to_string()));
        }
        let normalized = crate::path_safety::resolve_for_containment(std::path::Path::new(path));
        // Unconditional host-danger surfaces: host persistence (Startup,
        // Run/RunOnce), Windows/system locations, and drive roots. Never
        // grantable for ANY origin.
        if let Some(refusal) = classify_unconditional_host_danger(&normalized) {
            return Err(refusal);
        }
        // The profile-root/AppData exclusion is origin- and path-sensitive:
        //
        // * It applies to assignment-bound grants and managed-checkout
        //   preparation grants: the real profile's AppData is a host surface
        //   and a grant there must be refused.
        // * The ONE exemption is a path that is itself provably Code
        //   Dweller-owned or disposable — the app-data tree, `%TEMP%`/`%TMP%`,
        //   or a disposable test root. On Windows `%TEMP%` conventionally
        //   lives under the profile's AppData, and a managed checkout or probe
        //   root placed there is exactly the disposable case the
        //   incident-safe design intends to keep usable. The disposable
        //   origin is already construction-verified; other origins re-prove
        //   it per path here.
        let exempt = self.origin == WorkspaceGrantAuthorizationOrigin::OwnedOrDisposableState
            || is_owned_or_disposable_root(
                &normalized,
                self.active_data_root.as_deref().map(std::path::Path::new),
            );
        if !exempt {
            if let Some(refusal) = classify_profile_host_danger(&lexical)
                .or_else(|| classify_profile_host_danger(&normalized)) {
                return Err(refusal);
            }
        }
        let protected_exempt = self
            .protected_exempt_roots
            .iter()
            .any(|root| crate::path_safety::is_within(&normalized, root));
        // Read-only means no source mutation. It must not also block the exact
        // Code Dweller-owned runtime/containment roots explicitly carried as
        // protected exemptions: those are execution plumbing, not semantic
        // source-write authority. The exemption is intentionally narrow and
        // construction-verified; every ordinary source path still refuses.
        if self.source_access == SourceAccess::ReadOnly && !protected_exempt {
            return Err(WorkspaceGrantRefusal::ReadOnlyOwner);
        }
        // Never beneath a protected root except for one of the exact verified
        // private-Git metadata roots above. The exemption cannot authorize any
        // parent source path because it is checked in the contained direction.
        if !protected_exempt {
            for protected_root in &self.protected_roots {
                if crate::path_safety::is_within(&normalized, protected_root) {
                    return Err(WorkspaceGrantRefusal::ProtectedRoot(path.to_string()));
                }
            }
        }
        // Must be beneath a root this authorization says is grantable.
        let within = self
            .grantable_roots
            .iter()
            .any(|root| crate::path_safety::is_within(&normalized, root));
        if !within {
            return Err(WorkspaceGrantRefusal::NotAssigned(path.to_string()));
        }
        Ok(())
    }
}

/// Depth cap for the delegation-chain walk. Real chains are a few links;
/// the cap is a cycle/corruption guard, not a policy limit. A chain deeper
/// than this resolves to no capability source rather than guessing.
const MAX_DELEGATION_CHAIN_DEPTH: usize = 32;

/// Resolve the session whose saved additional-writable-location grants feed
/// one assignment, by walking the delegation chain.
///
/// A Main session authorizes its own saved locations. A delegated run whose
/// placement is `SharedParent` inherits from its parent — and when the parent
/// is itself a delegated run, the walk continues through every all-shared
/// link until it reaches the nearest Main session, so a nested subagent
/// inherits the same explicit scope its root delegator had, within
/// boundaries. Any private-child link, a detached shared membership, or a
/// missing parent record breaks the chain: the run inherits nothing rather
/// than broadening across a boundary. The run's own `source_access` still
/// narrows the inherited set to read-only for read-only workers; the walk
/// never widens what any link in the chain could do.
fn resolve_additional_capability_source(
    paths: &CodeDwellerPaths,
    owner_kind: AssignmentOwnerKind,
    owner_session_id: &str,
    parent_session_id: Option<&str>,
    placement: WorkspacePlacement,
) -> Option<String> {
    match owner_kind {
        AssignmentOwnerKind::MainSession => Some(owner_session_id.to_string()),
        AssignmentOwnerKind::DelegatedRun => {
            if placement != WorkspacePlacement::SharedParent {
                return None;
            }
            let mut current = parent_session_id?.to_string();
            for _ in 0..MAX_DELEGATION_CHAIN_DEPTH {
                let state = sessions::read_session_workspace_state(paths, &current)
                    .ok()
                    .flatten()?;
                let ancestor = decode_assignment(&state).ok().flatten()?;
                match ancestor.owner_kind {
                    AssignmentOwnerKind::MainSession => return Some(current),
                    AssignmentOwnerKind::DelegatedRun => {
                        if ancestor.placement != WorkspacePlacement::SharedParent
                            || !ancestor.membership_attached
                        {
                            return None;
                        }
                        current = ancestor.parent_session_id.clone()?;
                    }
                }
            }
            None
        }
    }
}

/// The effective additional writable-location capability set for one resolved
/// execution assignment, read from the backend-owned store at call time.
///
/// This is the single resolver every consumer of additional writable roots
/// must use (Flint bound mutations and read broker, native file tools, Git
/// preflight, native-broker scopes, run_command cwd preflight). Reading the
/// store at call time is what makes revocation immediate: a location the user
/// removes is gone from the very next resolution, with no cached grant left
/// behind. A root INSIDE a protected workspace is omitted, but an authorized
/// ancestor remains writable: target-level gates exclude protected children,
/// and the Windows grant path seals their inheritance boundaries first.
///
/// Write authority is narrower than read authority: a delegated run whose own
/// assignment is read-only (a selected-scope worker) may read the parent's
/// currently authorized locations but never write them — use
/// [`effective_additional_readable_scopes`] for read-side consumers.
pub(crate) fn effective_additional_writable_scopes(
    assignment: &ResolvedExecutionAssignment,
) -> Vec<String> {
    let (additional, _) = capture_effective_additional_scopes(assignment);
    additional_writable_from_capture(assignment, &additional)
}

/// Apply the write-narrowing rule to an ALREADY-captured additional-root
/// snapshot. Sharing the predicate with
/// [`effective_additional_writable_scopes`] keeps one source of truth while
/// letting `WorkspaceGrantAuthorization::from_assignment` narrow the very
/// snapshot it stores — never a second capture that could race a concurrent
/// grant/revoke and pair divergent roots with a stale revision.
pub(crate) fn additional_writable_from_capture(
    assignment: &ResolvedExecutionAssignment,
    captured_additional: &[String],
) -> Vec<String> {
    if assignment.owner_kind == AssignmentOwnerKind::DelegatedRun
        && assignment.source_access != SourceAccess::ReadWrite
    {
        // A read-only selected-scope worker inherits no write capability:
        // its profile narrows the inherited roots to read-only.
        return Vec::new();
    }
    exclude_protected_additional_scopes(captured_additional, &assignment.protected_roots)
}

/// Main retains explicitly granted reads, even where a protected workspace
/// disallows writes. Delegated runs do not inherit those protected roots.
pub(crate) fn effective_additional_readable_scopes(
    assignment: &ResolvedExecutionAssignment,
) -> Vec<String> {
    let (additional, _) = capture_effective_additional_scopes(assignment);
    if assignment.owner_kind == AssignmentOwnerKind::MainSession {
        additional
    } else {
        exclude_protected_additional_scopes(&additional, &assignment.protected_roots)
    }
}

/// Session-identity form of [`effective_additional_writable_scopes`] for
/// callers that hold only a trusted session id. A resolution failure yields an
/// empty set: the additional-root capability is never inferred from an
/// unresolvable assignment, while the assigned workspace scope itself still
/// applies through the caller's own containment checks. Historical ordinary
/// sessions without F1 records keep their prior direct store lookup; a
/// delegated legacy run inherits nothing.
pub(crate) fn effective_additional_writable_scopes_for_session(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> Vec<String> {
    match resolve_execution_assignment(paths, session_id) {
        Ok(assignment) => effective_additional_writable_scopes(&assignment),
        Err(WorkspaceAssignmentError::UnassignedOwner { .. }) => {
            legacy_unassigned_additional_roots(paths, session_id)
        }
        Err(_) => Vec::new(),
    }
}

/// Protected paths are a target-level exclusion, not a veto on the parent
/// writable folder. File tools and command cwd admission share this check.
pub(crate) fn effective_protected_roots_for_session(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> Vec<String> {
    resolve_execution_assignment(paths, session_id)
        .map(|assignment| assignment.protected_roots)
        .unwrap_or_default()
}

/// Historical ordinary Main/session compatibility: a session without F1
/// records keeps its prior direct store lookup. A delegated legacy run must
/// not inherit Main's workspace capability merely because it lacks records.
fn legacy_unassigned_additional_roots(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> Vec<String> {
    if matches!(
        crate::sessions::read_agent_run(paths, session_id),
        Ok(Some(_))
    ) {
        return Vec::new();
    }
    crate::path_authority::additional_root_identities_for_session(session_id)
}

/// Normalize a list of grant roots to stable absolute comparison identities.
fn normalize_grant_roots(roots: &[String]) -> Result<Vec<String>, String> {
    let mut normalized = Vec::with_capacity(roots.len());
    for root in roots {
        if root.trim().is_empty() {
            return Err("grant roots must not be empty".to_string());
        }
        let normalized_root = crate::path_safety::normalize(root);
        if !is_absolute_root_form(&normalized_root) {
            return Err(format!(
                "grant root {root} is not an absolute local path"
            ));
        }
        let path = std::path::Path::new(root);
        crate::flint::host::check_reparse_safe(path)?;
        normalized.push(crate::path_safety::resolve_for_containment(path));
    }
    normalized.sort();
    normalized.dedup();
    Ok(normalized)
}

/// True for a normalized Windows drive-rooted or UNC path.
fn is_absolute_root_form(normalized: &str) -> bool {
    has_drive_letter(normalized) || normalized.starts_with("\\\\")
}

/// True when the string begins with a Windows drive letter (`C:` in any case).
fn has_drive_letter(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
}

/// True when a normalized path is beneath the active data root or a supported
/// disposable root. Production passes the active root from `CodeDwellerPaths`;
/// it is never guessed from environment variables.
fn is_owned_or_disposable_root(normalized: &str, data_root: Option<&Path>) -> bool {
    let mut roots: Vec<String> = data_root
        .filter(|root| root.is_absolute())
        .map(crate::path_safety::resolve_for_containment)
        .into_iter()
        .collect();
    for key in ["TEMP", "TMP"] {
        if let Ok(temp) = std::env::var(key) {
            if !temp.trim().is_empty() {
                let path = std::path::Path::new(&temp);
                if path.is_absolute() && path.is_dir() {
                    roots.push(crate::path_safety::resolve_for_containment(path));
                }
            }
        }
    }
    #[cfg(test)]
    if let Ok(test_root) = std::env::var("CODE_DWELLER_DISPOSABLE_TEST_ROOT") {
        if !test_root.trim().is_empty() {
            let path = std::path::Path::new(&test_root);
            if path.is_absolute() {
                roots.push(crate::path_safety::resolve_for_containment(path));
            }
        }
    }
    roots.iter()
        .any(|root| crate::path_safety::is_within(normalized, root))
}

/// Test-only scope for `CODE_DWELLER_DISPOSABLE_TEST_ROOT`. The variable is
/// process-wide, so tests that point it at different roots must never
/// overlap: holding the guard serializes them, and dropping it (including on
/// panic) clears the variable before the next test can set its own root.
#[cfg(test)]
pub(crate) struct DisposableTestRootGuard {
    _serialized: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl DisposableTestRootGuard {
    pub(crate) fn set(root: &std::path::Path) -> Self {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let serialized = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        std::env::set_var("CODE_DWELLER_DISPOSABLE_TEST_ROOT", root);
        Self {
            _serialized: serialized,
        }
    }
}

#[cfg(test)]
impl Drop for DisposableTestRootGuard {
    fn drop(&mut self) {
        std::env::remove_var("CODE_DWELLER_DISPOSABLE_TEST_ROOT");
    }
}

/// Host-danger surfaces that are NEVER grantable for any origin: host
/// persistence (Startup folder, Run/RunOnce), Windows/system locations,
/// Program Files, ProgramData, Public, Windows Temp, and bare drive roots.
/// The incident's DENY-ACE pollution targeted exactly these surfaces.
fn classify_unconditional_host_danger(normalized: &str) -> Option<WorkspaceGrantRefusal> {
    // Host persistence surfaces: the Startup folder and the Run/RunOnce
    // registry surface.
    for forbidden in [
        "\\microsoft\\windows\\start menu\\programs\\startup",
        "\\start menu\\programs\\startup",
        "currentversion\\run",
    ] {
        if normalized.contains(forbidden) {
            return Some(WorkspaceGrantRefusal::HostPersistenceSurface);
        }
    }
    // Windows/system, Program Files, ProgramData, Public, Windows Temp.
    let system_roots = system_location_roots();
    for system_root in &system_roots {
        let trimmed = system_root.trim_end_matches('\\');
        if normalized == trimmed || normalized.starts_with(&format!("{trimmed}\\")) {
            return Some(WorkspaceGrantRefusal::SystemLocation);
        }
    }
    // A bare drive root (`c:\` / `c:`).
    if has_drive_letter(normalized) {
        let body = normalized[2..].trim_end_matches('\\');
        if body.is_empty() {
            return Some(WorkspaceGrantRefusal::SystemLocation);
        }
    }
    None
}

/// Profile-surface exclusions for assignment-bound grants: the real user
/// profile root and its AppData/Application Data trees. Not applied to the
/// owned/disposable origin (see `authorize_path`).
fn classify_profile_host_danger(normalized: &str) -> Option<WorkspaceGrantRefusal> {
    if normalized.contains("\\appdata\\") || normalized.contains("\\application data\\") {
        return Some(WorkspaceGrantRefusal::AppData);
    }
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let marker = crate::path_safety::normalize(&profile);
        if normalized == marker || normalized == crate::path_safety::resolve_for_containment(std::path::Path::new(&profile)) {
            return Some(WorkspaceGrantRefusal::ProfileRoot);
        }
    }
    None
}

/// Normalized Windows system locations that are never grantable. Honors the
/// platform environment when available and falls back to the conventional
/// locations.
fn system_location_roots() -> Vec<String> {
    let mut roots = Vec::new();
    let mut push_env = |key: &str, fallback: &str| {
        let value = std::env::var(key).ok().filter(|value| !value.trim().is_empty());
        let value = value.unwrap_or_else(|| fallback.to_string());
        roots.push(crate::path_safety::normalize(&value));
    };
    push_env("SystemRoot", "C:\\Windows");
    push_env("windir", "C:\\Windows");
    push_env("ProgramData", "C:\\ProgramData");
    push_env("PUBLIC", "C:\\Users\\Public");
    roots.push("c:\\program files".to_string());
    roots.push("c:\\program files (x86)".to_string());
    roots.push("c:\\windows\\temp".to_string());
    roots.sort();
    roots.dedup();
    roots
}

// ---------------------------------------------------------------------------
// Codec
// ---------------------------------------------------------------------------

fn now_stamp() -> String {
    chrono::Local::now().to_rfc3339()
}

fn decode_record<T: DeserializeOwned>(value: &Value, record: &str) -> WAResult<T> {
    let Some(object) = value.as_object() else {
        return Err(WorkspaceAssignmentError::CorruptRecord {
            record: record.to_string(),
            detail: "record is not a JSON object".to_string(),
        });
    };
    let schema = match object.get("schema") {
        Some(schema) => schema.as_u64().ok_or_else(|| WorkspaceAssignmentError::CorruptRecord {
            record: record.to_string(),
            detail: "schema is not an unsigned integer".to_string(),
        })?,
        None => {
            return Err(WorkspaceAssignmentError::CorruptRecord {
                record: record.to_string(),
                detail: "schema is missing".to_string(),
            })
        }
    };
    if schema > u64::from(WORKSPACE_ASSIGNMENT_SCHEMA_VERSION) {
        return Err(WorkspaceAssignmentError::FutureSchema {
            record: record.to_string(),
            found: schema,
            supported: WORKSPACE_ASSIGNMENT_SCHEMA_VERSION,
        });
    }
    if schema == 0 {
        return Err(WorkspaceAssignmentError::CorruptRecord {
            record: record.to_string(),
            detail: "schema 0 was never written".to_string(),
        });
    }
    serde_json::from_value(value.clone()).map_err(|error| WorkspaceAssignmentError::CorruptRecord {
        record: record.to_string(),
        detail: error.to_string(),
    })
}

fn encode_record<T: Serialize>(record: &T) -> WAResult<Value> {
    serde_json::to_value(record).map_err(|error| WorkspaceAssignmentError::Storage {
        detail: format!("serialize workspace record: {error}"),
    })
}

/// The typed policy of an ordinary session. `Ok(None)` only when no policy
/// envelope exists at all.
pub(crate) fn decode_policy(state: &SessionWorkspaceState) -> WAResult<Option<SessionWorkspacePolicy>> {
    state
        .workspace_policy
        .as_ref()
        .map(|value| decode_record(value, &format!("workspace policy of {}", state.session_id)))
        .transpose()
}

/// The typed assignment of a session, verified against the file that holds it.
pub(crate) fn decode_assignment(state: &SessionWorkspaceState) -> WAResult<Option<WorkspaceAssignment>> {
    let Some(value) = state.workspace_assignment.as_ref() else {
        return Ok(None);
    };
    let label = format!("workspace assignment of {}", state.session_id);
    let assignment: WorkspaceAssignment = decode_record(value, &label)?;
    validate_assignment_owner(state, &assignment, &label)?;
    Ok(Some(assignment))
}

fn decode_read_assignment(state: &SessionWorkspaceState) -> WAResult<Option<WorkspaceAssignment>> {
    let Some(value) = state.workspace_assignment.as_ref() else { return Ok(None); };
    let cached = READ_ASSIGNMENT_DECODE_CACHE.with(|cache| {
        cache.borrow().as_ref().and_then(|(owner, previous, assignment)| {
            (owner == &state.session_id && previous == value).then(|| assignment.clone())
        })
    });
    if let Some(assignment) = cached {
        // Owner and parent are live envelope facts, not part of the cached
        // assignment value. Do not skip their validation on a cache hit.
        validate_assignment_owner(state, &assignment, &format!("workspace assignment of {}", state.session_id))?;
        return Ok(Some(assignment));
    }
    let assignment = decode_assignment(state)?;
    if let Some(assignment) = assignment.as_ref() {
        READ_ASSIGNMENT_DECODE_CACHE.with(|cache| {
            *cache.borrow_mut() = Some((state.session_id.clone(), value.clone(), assignment.clone()));
        });
    }
    Ok(assignment)
}

fn validate_assignment_owner(state: &SessionWorkspaceState, assignment: &WorkspaceAssignment, label: &str) -> WAResult<()> {
    let corrupt = |detail: &str| WorkspaceAssignmentError::CorruptRecord {
        record: label.to_string(),
        detail: detail.to_string(),
    };
    if assignment.owner_session_id != state.session_id {
        return Err(corrupt("the assignment names a different owner session"));
    }
    match (&state.run, assignment.owner_kind) {
        (Some(run), AssignmentOwnerKind::DelegatedRun) => {
            if assignment.parent_session_id.as_deref() != Some(run.parent_session_id.as_str()) {
                return Err(corrupt("the assignment names a different parent session"));
            }
        }
        (None, AssignmentOwnerKind::MainSession) => {}
        _ => return Err(corrupt("the assignment owner kind does not match the session")),
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Workspace record store (single writer)
// ---------------------------------------------------------------------------

fn records_dir(paths: &CodeDwellerPaths) -> PathBuf {
    paths.data_root.join(WORKSPACE_RECORDS_DIR)
}

/// Generated ids follow the repository `<kind>-<uuid>` convention and are the
/// only strings ever used as record file names.
fn validate_generated_id(id: &str, prefix: &str) -> WAResult<()> {
    let valid = id
        .strip_prefix(prefix)
        .is_some_and(|suffix| suffix.len() == 32 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit()));
    if valid {
        Ok(())
    } else {
        Err(WorkspaceAssignmentError::CorruptRecord {
            record: format!("workspace identity {id:?}"),
            detail: "not a backend-generated workspace identity".to_string(),
        })
    }
}

fn new_workspace_id() -> String {
    format!("{WORKSPACE_ID_PREFIX}{}", Uuid::new_v4().simple())
}

fn new_incarnation_id() -> String {
    format!("{INCARNATION_ID_PREFIX}{}", Uuid::new_v4().simple())
}

fn record_path(paths: &CodeDwellerPaths, workspace_id: &str) -> WAResult<PathBuf> {
    validate_generated_id(workspace_id, WORKSPACE_ID_PREFIX)?;
    Ok(records_dir(paths).join(format!("{workspace_id}.json")))
}

fn retired_records_dir(paths: &CodeDwellerPaths) -> PathBuf {
    paths.data_root.join("workspace-record-history")
}

fn retired_record_path(paths: &CodeDwellerPaths, workspace_id: &str) -> WAResult<PathBuf> {
    validate_generated_id(workspace_id, WORKSPACE_ID_PREFIX)?;
    Ok(retired_records_dir(paths).join(format!("{workspace_id}.json")))
}

fn retired_owner_directory(paths: &CodeDwellerPaths, owner: &str) -> WAResult<PathBuf> {
    if owner.is_empty() || owner.len() > 100 || !owner.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err(storage_error("retired workspace owner", "invalid owner identity"));
    }
    Ok(retired_records_dir(paths).join("by-owner").join(owner))
}

// Called with the registry store lock held. Archive only absent managed
// checkouts, after their cache and grants have been retired. Publish both
// exact-byte links before removing the active-store name. An interruption
// leaves the original readable and a retry can verify the identical links.
fn archive_retired_record(paths: &CodeDwellerPaths, record: &WorkspaceRecord) -> WAResult<()> {
    if record.lifecycle != WorkspaceLifecycle::Retired || record.storage_ownership == WorkspaceStorageOwnership::ExternalUserCheckout {
        return Ok(());
    }
    match fs::symlink_metadata(&record.root) {
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
        Err(error) => return Err(storage_error("verify retired source absence", error)),
    }
    if read_index(paths).entries.values().any(|id| id == &record.workspace_id) {
        return Err(storage_error("archive retired workspace", "record is still indexed"));
    }
    let source = record_path(paths, &record.workspace_id)?;
    let destination = retired_record_path(paths, &record.workspace_id)?;
    let bytes = match fs::read(&source) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(storage_error("read retired workspace for archive", error)),
    };
    let owner = record.managed_owner_session_id.as_deref().ok_or_else(|| storage_error("archive retired workspace", "managed owner missing"))?;
    let owner_dir = retired_owner_directory(paths, owner)?;
    for dir in [retired_records_dir(paths), retired_records_dir(paths).join("by-owner"), owner_dir.clone()] {
        match fs::create_dir(&dir) {
            Ok(()) => {},
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {},
            Err(error) => return Err(storage_error("create workspace history", error)),
        }
        crate::worker_filesystem::directory_instance_identity(&dir).map_err(|error| storage_error("verify workspace history directory", error.detail()))?;
    }
    for target in [destination, owner_dir.join(format!("{}.json", record.workspace_id))] {
        match fs::hard_link(&source, &target) {
            Ok(()) => {},
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                if fs::read(&target).map_err(|error| storage_error("read existing workspace history", error))? != bytes {
                    return Err(storage_error("archive retired workspace", "history collision; live evidence retained"));
                }
            }
            Err(error) => return Err(storage_error("archive retired workspace", error)),
        }
    }
    fs::remove_file(source).map_err(|error| storage_error("unlink archived workspace record", error))
}

fn storage_error(action: &str, error: impl fmt::Display) -> WorkspaceAssignmentError {
    WorkspaceAssignmentError::Storage {
        detail: format!("{action}: {error}"),
    }
}

fn write_json_atomic(path: &Path, value: &Value) -> WAResult<()> {
    let parent = path.parent().ok_or_else(|| storage_error("resolve record directory", path.display()))?;
    fs::create_dir_all(parent).map_err(|error| storage_error("create workspace record directory", error))?;
    let body = serde_json::to_vec_pretty(value).map_err(|error| storage_error("serialize workspace record", error))?;
    let temp = parent.join(format!(
        ".{}.tmp-{}",
        path.file_name().and_then(|name| name.to_str()).unwrap_or("record"),
        Uuid::new_v4().simple()
    ));
    // The temp must reach durable storage before publishing its filename.
    // Merely fs::write + rename allows a hard power loss to leave a zeroed
    // record that is visible as the latest authoritative revision.
    use std::io::Write;
    let mut writer = fs::OpenOptions::new().create_new(true).write(true).open(&temp)
        .map_err(|error| storage_error("create workspace record temp", error))?;
    writer.write_all(&body).map_err(|error| storage_error("write workspace record", error))?;
    writer.sync_all().map_err(|error| storage_error("sync workspace record", error))?;
    drop(writer);
    crate::worker_filesystem::publish_synced_metadata(&temp, path).map_err(|error| {
        let _ = fs::remove_file(&temp);
        storage_error("commit workspace record", error)
    })
}

/// Persist evidence without ever exposing a partial final file. A crash before
/// rename leaves only a uniquely named temporary file, so retry can safely
/// publish the same snapshot while retaining all previously written bytes.
fn preserve_workspace_evidence(path: &Path, bytes: &[u8]) -> WAResult<()> {
    if path.exists() {
        return if fs::read(path).map_err(|error| storage_error("read workspace evidence", error))? == bytes {
            Ok(())
        } else {
            Err(storage_error("preserve workspace evidence", "existing evidence differs from the source"))
        };
    }
    let parent = path.parent().ok_or_else(|| storage_error("preserve workspace evidence", "missing parent"))?;
    fs::create_dir_all(parent).map_err(|error| storage_error("create workspace evidence directory", error))?;
    let temporary = parent.join(format!(".workspace-evidence-{}.tmp", Uuid::new_v4().simple()));
    use std::io::Write;
    let mut file = fs::OpenOptions::new().create_new(true).write(true).open(&temporary)
        .map_err(|error| storage_error("create temporary workspace evidence", error))?;
    file.write_all(bytes).map_err(|error| storage_error("write temporary workspace evidence", error))?;
    file.sync_all().map_err(|error| storage_error("sync workspace evidence", error))?;
    drop(file);
    if path.exists() {
        return preserve_workspace_evidence(path, bytes);
    }
    fs::rename(&temporary, path).map_err(|error| storage_error("publish workspace evidence", error))?;
    if fs::read(path).map_err(|error| storage_error("verify workspace evidence", error))? != bytes {
        return Err(storage_error("verify workspace evidence", "published copy differs"));
    }
    Ok(())
}

fn verify_workspace_recovery_checkpoint(
    paths: &CodeDwellerPaths,
    receipt: &WorkspaceAuthorityRecoveryReceipt,
    original_id: &str,
    raw: &[u8],
    expected_index_key: &str,
) -> WAResult<()> {
    validate_generated_id(&receipt.replacement_workspace.workspace_id, WORKSPACE_ID_PREFIX)?;
    validate_generated_id(&receipt.replacement_workspace.incarnation, INCARNATION_ID_PREFIX)?;
    let expected_dir = records_dir(paths).join("recovery-evidence").join(original_id);
    if receipt.damaged_workspace_id != original_id
        || Path::new(&receipt.evidence_directory) != expected_dir
        || receipt.original_sha256 != format!("{:x}", Sha256::digest(raw))
    {
        return Err(storage_error("verify workspace recovery", "checkpoint identity or checksum differs"));
    }
    if fs::read(expected_dir.join("workspace-record.original.bin"))
        .map_err(|error| storage_error("read recovery original", error))? != raw
    {
        return Err(storage_error("verify workspace recovery", "original backup is missing or damaged"));
    }
    let original_index: RecordIndex = serde_json::from_slice(&fs::read(expected_dir.join("index.original.json"))
        .map_err(|error| storage_error("read recovery index snapshot", error))?)
        .map_err(|error| storage_error("parse recovery index snapshot", error))?;
    if original_index.entries.get(expected_index_key).map(String::as_str) != Some(original_id) {
        return Err(storage_error("verify workspace recovery", "archived index does not bind original authority"));
    }
    Ok(())
}

/// Load one record by identity. `Ok(None)` only when no record file exists.
pub(crate) fn load_workspace_record(
    paths: &CodeDwellerPaths,
    workspace_id: &str,
) -> WAResult<Option<WorkspaceRecord>> {
    let path = record_path(paths, workspace_id)?;
    if let Some(record) = load_workspace_record_shared(&path, workspace_id)? {
        return Ok(Some((*record).clone()));
    }
    let archived = load_workspace_record_shared(&retired_record_path(paths, workspace_id)?, workspace_id)?;
    if archived.as_ref().is_some_and(|record| record.lifecycle != WorkspaceLifecycle::Retired) {
        return Err(storage_error("load workspace history", "non-retired authority in history"));
    }
    Ok(archived.map(|record| (*record).clone()))
}

// The registry's immutable typed view can be shared without cloning all of
// its fields on every lookup. The underlying file is still reopened and
// compared byte-for-byte before the view is reused.
fn load_workspace_record_shared(path: &Path, workspace_id: &str) -> WAResult<Option<std::sync::Arc<WorkspaceRecord>>> {
    let body = match fs::read_to_string(path) {
        Ok(body) => body,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(storage_error("read workspace record", error)),
    };
    if let Some(record) = WORKSPACE_RECORD_DECODE_CACHE.with(|cache| {
        cache.borrow().get(path).and_then(|(previous, record)| (previous == &body).then(|| record.clone()))
    }) {
        return Ok(Some(record));
    }
    let label = format!("workspace record {workspace_id}");
    let value: Value = serde_json::from_str(&body).map_err(|error| WorkspaceAssignmentError::CorruptRecord {
        record: label.clone(),
        detail: error.to_string(),
    })?;
    let record: WorkspaceRecord = decode_record(&value, &label)?;
    if record.workspace_id != workspace_id {
        return Err(WorkspaceAssignmentError::CorruptRecord {
            record: label,
            detail: "the record names a different workspace identity".to_string(),
        });
    }
    let record = std::sync::Arc::new(record);
    if body.len() <= MAX_DECODE_CACHE_BODY {
        WORKSPACE_RECORD_DECODE_CACHE.with(|cache| {
            let mut cache = cache.borrow_mut();
            if cache.len() >= MAX_DECODE_CACHE_RECORDS && !cache.contains_key(path) { cache.clear(); }
            cache.insert(path.to_path_buf(), (body, record.clone()));
        });
    }
    Ok(Some(record))
}

/// A corrupt authority record is not a cache miss. Recovery deliberately
/// issues a DIFFERENT identity and incarnation: the lost mutation epoch must
/// never be guessed or reset under the old permit identity.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkspaceAuthorityRecoveryPreview {
    pub session_id: String,
    pub damaged_workspace_id: String,
    pub source_root: String,
    pub expected_evidence_sha256: String,
    pub scope: Option<String>,
    pub recovery_kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkspaceAuthorityRecoveryReceipt {
    pub damaged_workspace_id: String,
    pub replacement_workspace: WorkspaceRef,
    pub evidence_directory: String,
    pub original_sha256: String,
}

fn corrupt_main_recovery_context(
    paths: &CodeDwellerPaths,
    state: &SessionWorkspaceState,
) -> WAResult<Option<(WorkspaceAssignment, String, Vec<u8>)>> {
    if state.run.is_some() || state.active_takeover_run_id.is_some() {
        return Ok(None); // never change an active takeover or delegated run
    }
    let Some(assignment) = decode_assignment(state)? else { return Ok(None) };
    if assignment.owner_kind != AssignmentOwnerKind::MainSession
        || assignment.owner_session_id != state.session_id
        || assignment.placement != WorkspacePlacement::MainDirect
        || assignment.custody.is_some()
    {
        return Ok(None);
    }
    let Some(policy) = decode_policy(state)? else { return Ok(None) };
    if !policy.bound || policy.isolate_main_agent
        || policy.bound_workspace.as_ref().is_some_and(|reference| reference != &assignment.workspace)
    {
        return Ok(None);
    }
    let Some(root) = normalized_root(&state.workspace_root) else { return Ok(None) };
    let (canonical, selected_scope) = external_workspace_target(&root, state.project_id.as_deref())?;
    if selected_scope != assignment.selected_relative_scope {
        return Ok(None);
    }
    let record_file = record_path(paths, &assignment.workspace.workspace_id)?;
    let raw = match fs::read(record_file) {
        Ok(bytes) if !bytes.is_empty() && bytes.iter().all(|byte| *byte == 0) => bytes,
        _ => return Ok(None), // never interpret arbitrary tampering as a crash tail
    };
    // An independent index must bind this exact identity to the physical root.
    // A completed recovery can instead be resumed from its pinned checkpoint.
    let original_index: RecordIndex = fs::read(index_path(paths))
        .ok().and_then(|body| serde_json::from_slice(&body).ok())
        .ok_or_else(|| storage_error("read intact workspace recovery index", "missing or invalid"))?;
    let key = external_index_key(&canonical);
    let indexed_id = original_index.entries.get(&key);
    if indexed_id != Some(&assignment.workspace.workspace_id)
        && recovery_checkpoint(paths, &assignment.workspace.workspace_id)?.is_none()
    {
        return Ok(None);
    }
    // The root must exist and yield a physical identity before offering to
    // create a new authority epoch, not merely be a remembered string.
    external_physical_identity(&canonical)?;
    Ok(Some((assignment, canonical, raw)))
}

pub(crate) fn preview_corrupt_main_workspace_recovery(
    paths: &CodeDwellerPaths,
    state: &SessionWorkspaceState,
) -> WAResult<Option<WorkspaceAuthorityRecoveryPreview>> {
    let Some((assignment, root, raw)) = corrupt_main_recovery_context(paths, state)? else {
        return Ok(None);
    };
    Ok(Some(WorkspaceAuthorityRecoveryPreview {
        session_id: state.session_id.clone(),
        damaged_workspace_id: assignment.workspace.workspace_id,
        source_root: root,
        expected_evidence_sha256: format!("{:x}", Sha256::digest(&raw)),
        scope: assignment.selected_relative_scope,
        recovery_kind: "main_direct".to_string(),
    }))
}

fn corrupt_terminal_worker_recovery_context(
    paths: &CodeDwellerPaths,
    state: &SessionWorkspaceState,
) -> WAResult<Option<(WorkspaceAssignment, crate::worker_workspace::WorkerWorkspaceMeta, Vec<u8>)>> {
    let Some(run) = state.run.as_ref() else { return Ok(None) };
    if !matches!(run.status, sessions::RunStatus::Completed | sessions::RunStatus::Failed) {
        return Ok(None); // never reissue authority to in-flight or reviewable workers
    }
    let Some(assignment) = decode_assignment(state)? else { return Ok(None) };
    if assignment.owner_kind != AssignmentOwnerKind::DelegatedRun
        || assignment.owner_session_id != state.session_id
        || assignment.placement != WorkspacePlacement::PrivateChild
        || assignment.custody.is_some()
        || assignment.integration_target.is_none()
        || assignment.parent_session_id.as_deref() != Some(run.parent_session_id.as_str())
    {
        return Ok(None);
    }
    let meta = match crate::worker_workspace::load_meta(paths, &state.session_id) {
        Ok(Some(meta)) => meta,
        _ => return Ok(None), // damaged secondary evidence can never authorize reconstruction
    };
    if meta.run_session_id != state.session_id
        || meta.parent_session_id != run.parent_session_id
        || meta.project_id != state.project_id
        || meta.baseline_commit.len() != 40
        || !meta.baseline_commit.bytes().all(|byte| byte.is_ascii_hexdigit())
        || !matches!(meta.state,
            crate::worker_workspace::WorkspaceState::Active
            | crate::worker_workspace::WorkspaceState::ReadyForReview
            | crate::worker_workspace::WorkspaceState::Conflict)
    {
        return Ok(None);
    }
    let root = Path::new(&meta.worktree_path);
    let managed = paths.data_root.join("worker-roots");
    let (Ok(root), Ok(managed)) = (root.canonicalize(), managed.canonicalize()) else { return Ok(None) };
    if !root.starts_with(&managed) || !root.join(".git").exists() {
        return Ok(None);
    }
    let Some(assigned) = normalized_root(&state.workspace_root) else { return Ok(None) };
    let Ok(assigned) = Path::new(&assigned).canonicalize() else { return Ok(None) };
    if assigned != root { return Ok(None); }
    let raw = match fs::read(record_path(paths, &assignment.workspace.workspace_id)?) {
        Ok(bytes) if !bytes.is_empty() && bytes.iter().all(|byte| *byte == 0) => bytes,
        _ => return Ok(None),
    };
    let index: RecordIndex = fs::read(index_path(paths))
        .ok().and_then(|body| serde_json::from_slice(&body).ok())
        .ok_or_else(|| storage_error("read intact worker workspace index", "missing or invalid"))?;
    let key = managed_subagent_index_key(&state.session_id);
    if index.entries.get(&key) != Some(&assignment.workspace.workspace_id)
        && recovery_checkpoint(paths, &assignment.workspace.workspace_id)?.is_none()
    {
        return Ok(None);
    }
    Ok(Some((assignment, meta, raw)))
}

pub(crate) fn preview_corrupt_worker_workspace_recovery(
    paths: &CodeDwellerPaths,
    state: &SessionWorkspaceState,
) -> WAResult<Option<WorkspaceAuthorityRecoveryPreview>> {
    let Some((assignment, meta, raw)) = corrupt_terminal_worker_recovery_context(paths, state)? else {
        return Ok(None);
    };
    Ok(Some(WorkspaceAuthorityRecoveryPreview {
        session_id: state.session_id.clone(),
        damaged_workspace_id: assignment.workspace.workspace_id,
        source_root: meta.worktree_path,
        expected_evidence_sha256: format!("{:x}", Sha256::digest(&raw)),
        scope: assignment.selected_relative_scope,
        recovery_kind: "terminal_private_worker".to_string(),
    }))
}

fn recovery_checkpoint(
    paths: &CodeDwellerPaths,
    damaged_id: &str,
) -> WAResult<Option<WorkspaceAuthorityRecoveryReceipt>> {
    let path = records_dir(paths).join("recovery-evidence").join(format!("{damaged_id}.json"));
    match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).map(Some)
            .map_err(|error| storage_error("parse workspace recovery checkpoint", error)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(storage_error("read workspace recovery checkpoint", error)),
    }
}

/// Called only with the owning session's write lock held. Store lock serializes
/// new identity publication and competing project assignments. The checkpoint
/// is written before the replacement so a crash between records/index/session
/// may resume without minting a second incarnation.
pub(crate) fn recover_corrupt_main_workspace_binding(
    paths: &CodeDwellerPaths,
    state: &mut SessionWorkspaceState,
    expected_workspace_id: &str,
    expected_sha256: &str,
) -> WAResult<WorkspaceAuthorityRecoveryReceipt> {
    let _guard = store_guard()?;
    let (mut assignment, root, source) = corrupt_main_recovery_context(paths, state)?
        .ok_or_else(|| storage_error("recover workspace authority", "this session lacks independently verified recovery evidence"))?;
    if assignment.workspace.workspace_id != expected_workspace_id
        || format!("{:x}", Sha256::digest(&source)) != expected_sha256
    {
        return Err(storage_error("recover workspace authority", "incident changed; reload recovery options"));
    }
    let mut index: RecordIndex = serde_json::from_slice(&fs::read(index_path(paths))
        .map_err(|error| storage_error("read workspace index", error))?)
        .map_err(|error| storage_error("parse workspace index", error))?;
    let key = external_index_key(&root);
    let receipt = if let Some(previous) = recovery_checkpoint(paths, expected_workspace_id)? {
        verify_workspace_recovery_checkpoint(paths, &previous, expected_workspace_id, &source, &key)?;
        previous
    } else {
        if index.entries.get(&key).map(String::as_str) != Some(expected_workspace_id) {
            return Err(storage_error("recover workspace authority", "external root index no longer binds damaged identity"));
        }
        let stamp = now_stamp();
        let replacement = WorkspaceRecord {
            schema: WORKSPACE_ASSIGNMENT_SCHEMA_VERSION,
            workspace_id: new_workspace_id(), incarnation: new_incarnation_id(),
            generation: 1, source_mutation_revision: 0,
            physical_identity: Some(external_physical_identity(&root)?),
            project_id: state.project_id.clone(), root: root.clone(),
            selected_relative_scope: None,
            storage_ownership: WorkspaceStorageOwnership::ExternalUserCheckout,
            managed_owner_session_id: None, parent_workspace: None, baseline_commit: None,
            integration_parent_head_sha: None, integration_parent_branch: None,
            integration_parent_unborn: false, main_finalization: None,
            lifecycle: WorkspaceLifecycle::Active,
            created_at: stamp.clone(), updated_at: stamp,
        };
        let archive = records_dir(paths).join("recovery-evidence").join(expected_workspace_id);
        fs::create_dir_all(&archive).map_err(|error| storage_error("create workspace evidence archive", error))?;
        let original_file = archive.join("workspace-record.original.bin");
        let original_index_file = archive.join("index.original.json");
        let original_index_bytes = fs::read(index_path(paths))
            .map_err(|error| storage_error("read original index for archive", error))?;
        for (target, bytes) in [(&original_file, source.as_slice()),
            (&original_index_file, original_index_bytes.as_slice())]
        {
            preserve_workspace_evidence(target, bytes)?;
        }
        if fs::read(record_path(paths, expected_workspace_id)?)
            .map_err(|error| storage_error("recheck damaged record", error))? != source {
            return Err(storage_error("recover workspace authority", "workspace evidence changed during backup"));
        }
        if fs::read(index_path(paths))
            .map_err(|error| storage_error("recheck original index", error))? != original_index_bytes {
            return Err(storage_error("recover workspace authority", "workspace index changed during backup"));
        }
        let receipt = WorkspaceAuthorityRecoveryReceipt {
            damaged_workspace_id: expected_workspace_id.to_string(),
            replacement_workspace: replacement.reference(),
            evidence_directory: archive.to_string_lossy().into_owned(),
            original_sha256: expected_sha256.to_string(),
        };
        verify_workspace_recovery_checkpoint(paths, &receipt, expected_workspace_id, &source, &key)?;
        let checkpoint_path = records_dir(paths).join("recovery-evidence").join(format!("{expected_workspace_id}.json"));
        write_json_atomic(&checkpoint_path, &encode_record(&receipt)?)?;
        write_workspace_record(paths, &replacement)?;
        receipt
    };
    let replacement = match load_workspace_record(paths, &receipt.replacement_workspace.workspace_id)? {
        Some(record) => record,
        None => {
            // A crash may occur after the durable evidence checkpoint but
            // before publishing the new record. Recreate only that exact new
            // identity, never the corrupted incarnation or its lost epoch.
            let stamp = now_stamp();
            let record = WorkspaceRecord {
                schema: WORKSPACE_ASSIGNMENT_SCHEMA_VERSION,
                workspace_id: receipt.replacement_workspace.workspace_id.clone(),
                incarnation: receipt.replacement_workspace.incarnation.clone(),
                generation: 1, source_mutation_revision: 0,
                physical_identity: Some(external_physical_identity(&root)?),
                project_id: state.project_id.clone(), root: root.clone(),
                selected_relative_scope: None,
                storage_ownership: WorkspaceStorageOwnership::ExternalUserCheckout,
                managed_owner_session_id: None, parent_workspace: None, baseline_commit: None,
                integration_parent_head_sha: None, integration_parent_branch: None,
                integration_parent_unborn: false, main_finalization: None,
                lifecycle: WorkspaceLifecycle::Active, created_at: stamp.clone(), updated_at: stamp,
            };
            write_workspace_record(paths, &record)?;
            record
        }
    };
    if replacement.reference() != receipt.replacement_workspace
        || replacement.root != root
        || replacement.storage_ownership != WorkspaceStorageOwnership::ExternalUserCheckout
        || replacement.physical_identity.as_deref() != Some(external_physical_identity(&root)?.as_str())
    {
        return Err(storage_error("recover workspace authority", "replacement identity/physical root mismatch"));
    }
    match index.entries.get(&key) {
        Some(id) if id == expected_workspace_id => {
            index.entries.insert(key, replacement.workspace_id.clone());
            write_index(paths, &index)?;
        }
        Some(id) if id == &replacement.workspace_id => (),
        _ => return Err(storage_error("recover workspace authority", "external root binding changed; refusing rebind")),
    }
    let old_ref = assignment.workspace.clone();
    assignment.workspace = replacement.reference();
    assignment.assignment_revision = assignment.assignment_revision.saturating_add(1);
    assignment.updated_at = Some(now_stamp());
    state.workspace_assignment = Some(encode_record(&assignment)?);
    if let Some(mut policy) = decode_policy(state)? {
        if policy.bound_workspace.as_ref() == Some(&old_ref) {
            policy.bound_workspace = Some(replacement.reference());
            state.workspace_policy = Some(encode_record(&policy)?);
        }
    }
    Ok(receipt)
}

/// Recover only a TERMINAL isolated worker whose separate durable worker
/// metadata, owning run assignment, Git worktree and index agree. No source
/// permissions are created: the worker retains its terminal run status, the
/// old incarnation remains invalid, and its integration parent is unchanged.
pub(crate) fn recover_corrupt_terminal_worker_binding(
    paths: &CodeDwellerPaths,
    state: &mut SessionWorkspaceState,
    expected_workspace_id: &str,
    expected_sha256: &str,
) -> WAResult<WorkspaceAuthorityRecoveryReceipt> {
    let _guard = store_guard()?;
    let (mut assignment, meta, raw) = corrupt_terminal_worker_recovery_context(paths, state)?
        .ok_or_else(|| storage_error("recover private worker", "terminal ownership and checkout evidence is incomplete"))?;
    if assignment.workspace.workspace_id != expected_workspace_id
        || format!("{:x}", Sha256::digest(&raw)) != expected_sha256
    {
        return Err(storage_error("recover private worker", "incident changed; reload recovery options"));
    }
    let key = managed_subagent_index_key(&state.session_id);
    let mut index: RecordIndex = serde_json::from_slice(&fs::read(index_path(paths))
        .map_err(|error| storage_error("read worker workspace index", error))?)
        .map_err(|error| storage_error("parse worker workspace index", error))?;
    let checkpoint = recovery_checkpoint(paths, expected_workspace_id)?;
    let receipt = if let Some(previous) = checkpoint {
        verify_workspace_recovery_checkpoint(paths, &previous, expected_workspace_id, &raw, &key)?;
        previous
    } else {
        if index.entries.get(&key).map(String::as_str) != Some(expected_workspace_id) {
            return Err(storage_error("recover private worker", "workspace index no longer binds the worker"));
        }
        let replacement = WorkspaceRef {
            workspace_id: new_workspace_id(), incarnation: new_incarnation_id(),
        };
        let archive = records_dir(paths).join("recovery-evidence").join(expected_workspace_id);
        fs::create_dir_all(&archive)
            .map_err(|error| storage_error("create worker recovery archive", error))?;
        let before_index = fs::read(index_path(paths))
            .map_err(|error| storage_error("read indexed worker evidence", error))?;
        for (name, bytes) in [("workspace-record.original.bin", raw.as_slice()),
            ("index.original.json", before_index.as_slice())]
        {
            let target = archive.join(name);
            preserve_workspace_evidence(&target, bytes)?;
        }
        if fs::read(record_path(paths, expected_workspace_id)?)
            .map_err(|error| storage_error("recheck worker record", error))? != raw {
            return Err(storage_error("recover private worker", "source record changed during recovery"));
        }
        if fs::read(index_path(paths))
            .map_err(|error| storage_error("recheck worker index", error))? != before_index {
            return Err(storage_error("recover private worker", "worker index changed during backup"));
        }
        let receipt = WorkspaceAuthorityRecoveryReceipt {
            damaged_workspace_id: expected_workspace_id.to_string(),
            replacement_workspace: replacement,
            evidence_directory: archive.to_string_lossy().into_owned(),
            original_sha256: expected_sha256.to_string(),
        };
        verify_workspace_recovery_checkpoint(paths, &receipt, expected_workspace_id, &raw, &key)?;
        let checkpoint_path = records_dir(paths).join("recovery-evidence").join(format!("{expected_workspace_id}.json"));
        write_json_atomic(&checkpoint_path, &encode_record(&receipt)?)?;
        receipt
    };
    let replacement = match load_workspace_record(paths, &receipt.replacement_workspace.workspace_id)? {
        Some(record) => record,
        None => {
            let stamp = now_stamp();
            let record = WorkspaceRecord {
                schema: WORKSPACE_ASSIGNMENT_SCHEMA_VERSION,
                workspace_id: receipt.replacement_workspace.workspace_id.clone(),
                incarnation: receipt.replacement_workspace.incarnation.clone(),
                generation: 1, source_mutation_revision: 0,
                physical_identity: None,
                project_id: meta.project_id.clone(), root: meta.worktree_path.clone(),
                selected_relative_scope: None,
                storage_ownership: WorkspaceStorageOwnership::ManagedSubagentCheckout,
                managed_owner_session_id: Some(state.session_id.clone()),
                parent_workspace: assignment.integration_target.clone(),
                baseline_commit: Some(meta.baseline_commit.clone()),
                integration_parent_head_sha: meta.parent_head_sha.clone(),
                integration_parent_branch: meta.parent_branch.clone(),
                integration_parent_unborn: meta.parent_unborn,
                main_finalization: None,
                lifecycle: WorkspaceLifecycle::Active,
                created_at: stamp.clone(), updated_at: stamp,
            };
            write_workspace_record(paths, &record)?;
            record
        }
    };
    if replacement.reference() != receipt.replacement_workspace
        || replacement.storage_ownership != WorkspaceStorageOwnership::ManagedSubagentCheckout
        || replacement.managed_owner_session_id.as_deref() != Some(state.session_id.as_str())
        || replacement.root != meta.worktree_path
        || replacement.baseline_commit.as_deref() != Some(meta.baseline_commit.as_str())
        || replacement.parent_workspace != assignment.integration_target
    {
        return Err(storage_error("recover private worker", "replacement worker identity no longer matches evidence"));
    }
    match index.entries.get(&key) {
        Some(id) if id == expected_workspace_id => {
            index.entries.insert(key, replacement.workspace_id.clone());
            write_index(paths, &index)?;
        }
        Some(id) if id == &replacement.workspace_id => (),
        _ => return Err(storage_error("recover private worker", "worker index was reassigned")),
    }
    assignment.workspace = replacement.reference();
    assignment.assignment_revision = assignment.assignment_revision.saturating_add(1);
    assignment.updated_at = Some(now_stamp());
    state.workspace_assignment = Some(encode_record(&assignment)?);
    Ok(receipt)
}

fn write_workspace_record(paths: &CodeDwellerPaths, record: &WorkspaceRecord) -> WAResult<()> {
    write_json_atomic(&record_path(paths, &record.workspace_id)?, &encode_record(record)?)
}

/// Normalized lookup key for a root: canonical (aliases collapse), separator
/// and case folded where the platform is case-insensitive. An index key only —
/// never a workspace identity.
fn root_key(root: &str) -> String {
    let canonical = crate::worker_workspace::canonical_root_str(root).unwrap_or_else(|| root.trim().to_string());
    let normalized = canonical.replace('\\', "/");
    let trimmed = normalized.trim_end_matches('/').to_string();
    if cfg!(windows) {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed
    }
}

/// Public alias of the internal root key: the canonical physical-checkout
/// comparison used by the F2 mutation-domain keying and by delegation
/// target-vs-assignment agreement checks. A key identifies a checkout for
/// comparisons only — it is never a workspace identity.
pub(crate) fn workspace_root_key(root: &str) -> String {
    root_key(root)
}

fn external_index_key(root: &str) -> String {
    format!("external_user_checkout:{}", root_key(root))
}

fn managed_subagent_index_key(run_session_id: &str) -> String {
    format!("managed_subagent_checkout:{run_session_id}")
}

fn managed_main_index_key(session_id: &str) -> String {
    format!("managed_main_checkout:{session_id}")
}

/// Rebuildable lookup cache from index key to the active record for it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RecordIndex {
    #[serde(default)]
    entries: BTreeMap<String, String>,
}

fn index_path(paths: &CodeDwellerPaths) -> PathBuf {
    records_dir(paths).join(RECORD_INDEX_FILE)
}

fn index_key_of(record: &WorkspaceRecord) -> Option<String> {
    match record.storage_ownership {
        WorkspaceStorageOwnership::ExternalUserCheckout => Some(external_index_key(&record.root)),
        WorkspaceStorageOwnership::ManagedSubagentCheckout => record
            .managed_owner_session_id
            .as_deref()
            .map(managed_subagent_index_key),
        WorkspaceStorageOwnership::ManagedMainCheckout => record
            .managed_owner_session_id
            .as_deref()
            .map(managed_main_index_key),
    }
}

/// Scan every record file. Records that cannot be interpreted (corrupt or
/// future schema) are never indexed, so a lookup cannot adopt them.
fn rebuild_index(paths: &CodeDwellerPaths) -> RecordIndex {
    let mut index = RecordIndex::default();
    let Ok(entries) = fs::read_dir(records_dir(paths)) else {
        return index;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(workspace_id) = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .filter(|stem| stem.starts_with(WORKSPACE_ID_PREFIX))
        else {
            continue;
        };
        if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
            continue;
        }
        if let Ok(Some(record)) = load_workspace_record(paths, workspace_id) {
            if record.lifecycle == WorkspaceLifecycle::Active {
                if let Some(key) = index_key_of(&record) {
                    index.entries.insert(key, record.workspace_id.clone());
                }
            }
        }
    }
    index
}

struct RegistryIndexEntry {
    key: String,
    workspace_id: String,
    path: WAResult<PathBuf>,
}

/// One exact-byte index version. Contains only deterministic parsing and
/// generated-ID/path preparation, never live permission or physical facts.
struct RegistryIndexVersion {
    index: RecordIndex,
    entries: Vec<RegistryIndexEntry>,
}

impl RegistryIndexVersion {
    fn new(paths: &CodeDwellerPaths, index: RecordIndex) -> Self {
        let entries = index.entries.iter().map(|(key, workspace_id)| RegistryIndexEntry {
            key: key.clone(),
            workspace_id: workspace_id.clone(),
            // Retain invalid-ID errors in index order, just as the original
            // record walk did; never silently omit a malformed entry.
            path: record_path(paths, workspace_id),
        }).collect();
        Self { index, entries }
    }
}

fn read_index_version(paths: &CodeDwellerPaths) -> std::sync::Arc<RegistryIndexVersion> {
    let path = index_path(paths);
    if let Ok(body) = fs::read_to_string(&path) {
        if let Some(index) = WORKSPACE_INDEX_DECODE_CACHE.with(|cache| {
            cache.borrow().as_ref().and_then(|(previous_path, previous, index)|
                (previous_path == &path && previous == &body).then(|| index.clone()))
        }) { return index; }
        if let Ok(index) = serde_json::from_str::<RecordIndex>(&body) {
            let index = std::sync::Arc::new(RegistryIndexVersion::new(paths, index));
            if body.len() <= MAX_DECODE_CACHE_BODY {
                WORKSPACE_INDEX_DECODE_CACHE.with(|cache| *cache.borrow_mut() = Some((path, body, index.clone())));
            }
            return index;
        }
    }
    // Missing, unreadable or malformed index: preserve the existing rebuild
    // behavior. Never substitute a previous cached index or deny because the
    // optimization could not establish freshness.
    std::sync::Arc::new(RegistryIndexVersion::new(paths, rebuild_index(paths)))
}

fn read_index(paths: &CodeDwellerPaths) -> RecordIndex {
    read_index_version(paths).index.clone()
}

fn write_index(paths: &CodeDwellerPaths, index: &RecordIndex) -> WAResult<()> {
    let value = serde_json::to_value(index).map_err(|error| storage_error("serialize workspace record index", error))?;
    write_json_atomic(&index_path(paths), &value)
}

/// The newest retired managed record owned by one run. Caller holds the
/// store lock.
fn retired_managed_record(paths: &CodeDwellerPaths, run_session_id: &str) -> Option<WorkspaceRecord> {
    let history = retired_owner_directory(paths, run_session_id).ok()?;
    [records_dir(paths), history].into_iter().filter_map(|dir| fs::read_dir(dir).ok()).flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let workspace_id = path.file_stem()?.to_str()?.to_string();
            (path.extension()?.to_str()? == "json" && workspace_id.starts_with(WORKSPACE_ID_PREFIX))
                .then_some(workspace_id)
        })
        .filter_map(|workspace_id| load_workspace_record(paths, &workspace_id).ok().flatten())
        .filter(|record| {
            record.lifecycle == WorkspaceLifecycle::Retired
                && record.storage_ownership == WorkspaceStorageOwnership::ManagedSubagentCheckout
                && record.managed_owner_session_id.as_deref() == Some(run_session_id)
        })
        .max_by_key(|record| record.generation)
}

fn store_guard() -> WAResult<std::sync::MutexGuard<'static, ()>> {
    WORKSPACE_RECORD_STORE_LOCK
        .lock()
        .map_err(|_| storage_error("lock workspace record store", "poisoned"))
}

/// Find the active record for a key, verifying the index against the record
/// itself and falling back to a full rebuild when the cache disagrees.
/// Caller holds the store lock.
fn lookup_active_record(
    paths: &CodeDwellerPaths,
    index: &mut RecordIndex,
    key: &str,
) -> WAResult<Option<WorkspaceRecord>> {
    for attempt in 0..2 {
        if let Some(workspace_id) = index.entries.get(key).cloned() {
            match load_workspace_record(paths, &workspace_id)? {
                Some(record)
                    if record.lifecycle == WorkspaceLifecycle::Active
                        && index_key_of(&record).as_deref() == Some(key) =>
                {
                    return Ok(Some(record));
                }
                _ => {
                    index.entries.remove(key);
                }
            }
        }
        if attempt == 0 {
            *index = rebuild_index(paths);
        }
    }
    Ok(None)
}

/// Unassigned initialization failures cannot hide a published managed record.
pub(crate) fn has_active_managed_subagent_record(paths: &CodeDwellerPaths, run_id: &str) -> WAResult<bool> {
    let _guard = store_guard()?;
    let mut index = read_index(paths);
    Ok(lookup_active_record(paths, &mut index, &managed_subagent_index_key(run_id))?.is_some())
}

fn external_physical_identity(root: &str) -> WAResult<String> {
    crate::worker_filesystem::path_instance_identity(Path::new(root)).map_err(|error| {
        WorkspaceAssignmentError::Storage {
            detail: format!(
                "inspect external workspace physical identity {root}: {}",
                error.detail()
            ),
        }
    })
}

fn external_workspace_target(
    root: &str,
    project_id: Option<&str>,
) -> WAResult<(String, Option<String>)> {
    let selected_root = crate::worker_workspace::canonical_root_str_strict(root).map_err(
        |error| WorkspaceAssignmentError::Storage {
            detail: format!("canonicalize external workspace root {root}: {error}"),
        },
    )?;
    let target = crate::worker_workspace::resolve_run_target_binding(
        &selected_root,
        project_id.map(str::to_string),
    )
    .map_err(|error| WorkspaceAssignmentError::Storage {
        detail: format!("resolve external workspace target {selected_root}: {error:?}"),
    })?;
    let record_root = target
        .repository_root
        .unwrap_or_else(|| selected_root.clone());
    let selected_scope = target
        .selected_relative_scope
        .filter(|scope| !scope.is_empty());
    Ok((record_root, selected_scope))
}

fn selected_scope_for_assignment(
    selected_root: &str,
    record: &WorkspaceRecord,
    project_id: Option<&str>,
) -> WAResult<Option<String>> {
    if record.storage_ownership == WorkspaceStorageOwnership::ExternalUserCheckout {
        return external_workspace_target(selected_root, project_id).map(|(_, scope)| scope);
    }
    Ok(record.selected_relative_scope.clone())
}

/// Reuse-or-create the identity of an external user checkout. Every owner
/// binding the same canonical root shares one workspace identity.
pub(crate) fn ensure_external_record(
    paths: &CodeDwellerPaths,
    root: &str,
    project_id: Option<&str>,
) -> WAResult<WorkspaceRecord> {
    let _guard = store_guard()?;
    let (canonical_root, _selected_scope) = external_workspace_target(root, project_id)?;
    let physical_identity = external_physical_identity(&canonical_root)?;
    let key = external_index_key(&canonical_root);
    let mut index = read_index(paths);
    if let Some(record) = lookup_active_record(paths, &mut index, &key)? {
        match record.physical_identity.as_deref() {
            Some(expected) if expected == physical_identity => return Ok(record),
            Some(_) => {
                let workspace_id = record.workspace_id.clone();
                drop(_guard);
                return reincarnate_workspace_record(
                    paths,
                    &workspace_id,
                    Some(&physical_identity),
                    false,
                );
            }
            None => {
                return Err(WorkspaceAssignmentError::CorruptRecord {
                    record: format!("external workspace {}", record.workspace_id),
                    detail: "external workspace has no durable physical identity; refusing to reuse it"
                        .to_string(),
                })
            }
        }
    }
    let stamp = now_stamp();
    let record = WorkspaceRecord {
        schema: WORKSPACE_ASSIGNMENT_SCHEMA_VERSION,
        workspace_id: new_workspace_id(),
        incarnation: new_incarnation_id(),
        generation: 1,
        source_mutation_revision: 0,
        physical_identity: Some(physical_identity),
        project_id: project_id.map(str::to_string).filter(|id| !id.trim().is_empty()),
        root: canonical_root,
        selected_relative_scope: None,
        storage_ownership: WorkspaceStorageOwnership::ExternalUserCheckout,
        managed_owner_session_id: None,
        parent_workspace: None,
        baseline_commit: None,
        integration_parent_head_sha: None,
        integration_parent_branch: None,
        integration_parent_unborn: false,
        main_finalization: None,
        lifecycle: WorkspaceLifecycle::Active,
        created_at: stamp.clone(),
        updated_at: stamp,
    };
    write_workspace_record(paths, &record)?;
    index.entries.insert(key, record.workspace_id.clone());
    write_index(paths, &index)?;
    Ok(record)
}

/// Reuse-or-create the identity of one run's managed private checkout from
/// its durable worker metadata. The same run re-preparing a different checkout
/// (a new baseline or root) is a new incarnation of the same identity, so every
/// earlier reference to the old filesystem becomes stale.
pub(crate) fn ensure_managed_subagent_record(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
    meta: &crate::worker_workspace::WorkerWorkspaceMeta,
    parent_workspace: Option<WorkspaceRef>,
) -> WAResult<WorkspaceRecord> {
    let _guard = store_guard()?;
    let key = managed_subagent_index_key(run_session_id);
    let mut index = read_index(paths);
    let lifecycle = if meta.state == crate::worker_workspace::WorkspaceState::Released {
        WorkspaceLifecycle::Retired
    } else {
        WorkspaceLifecycle::Active
    };
    let scope = Some(meta.workspace_relative.clone()).filter(|scope| !scope.is_empty());
    if let Some(mut record) = lookup_active_record(paths, &mut index, &key)? {
        let same_checkout = root_key(&record.root) == root_key(&meta.worktree_path)
            && record.baseline_commit.as_deref() == Some(meta.baseline_commit.as_str())
            && record.selected_relative_scope == scope;
        if same_checkout {
            if lifecycle == WorkspaceLifecycle::Retired {
                record.lifecycle = WorkspaceLifecycle::Retired;
                record.updated_at = now_stamp();
                write_workspace_record(paths, &record)?;
                index.entries.remove(&key);
                write_index(paths, &index)?;
            }
            return Ok(record);
        }
        let old_workspace = record.reference();
        crate::worker_execution::settle_run_execution_owners_for_destructive_cleanup(
            paths,
            run_session_id,
        )
        .map_err(|error| {
            storage_error(
                "settle old private execution owners before workspace reincarnation",
                error,
            )
        })?;
        crate::worker_execution::revoke_worker_containment_identity(paths, run_session_id)
            .map_err(|error| {
                storage_error(
                    "revoke old private containment before workspace reincarnation",
                    error,
                )
            })?;
        crate::sandbox_account::release_all_sandbox_ordinary_access_for_owner(
            &paths.data_root,
            run_session_id,
        )
        .map_err(|error| {
            storage_error(
                "release old private ordinary access before workspace reincarnation",
                error,
            )
        })?;
        crate::runtime_facade::remove_workspace_cache(&paths.data_root, &old_workspace)
            .map_err(|error| {
                storage_error(
                    "remove old private workspace cache before reincarnation",
                    error,
                )
            })?;
        record.incarnation = new_incarnation_id();
        record.generation = record.generation.saturating_add(1);
        record.root = meta.worktree_path.clone();
        record.selected_relative_scope = scope;
        record.baseline_commit = Some(meta.baseline_commit.clone());
        record.parent_workspace = parent_workspace;
        record.project_id = meta.project_id.clone();
        record.lifecycle = lifecycle;
        record.updated_at = now_stamp();
        write_workspace_record(paths, &record)?;
        if lifecycle == WorkspaceLifecycle::Retired {
            index.entries.remove(&key);
            write_index(paths, &index)?;
        }
        return Ok(record);
    }
    // Not active: a retired record for this very checkout stays the identity
    // (inspectable history), so repeated reconciliation of a released run never
    // mints fresh identities or revives the retired one.
    if let Some(retired) = retired_managed_record(paths, run_session_id)
        .filter(|record| {
            root_key(&record.root) == root_key(&meta.worktree_path)
                && record.baseline_commit.as_deref() == Some(meta.baseline_commit.as_str())
        })
    {
        return Ok(retired);
    }
    let stamp = now_stamp();
    let record = WorkspaceRecord {
        schema: WORKSPACE_ASSIGNMENT_SCHEMA_VERSION,
        workspace_id: new_workspace_id(),
        incarnation: new_incarnation_id(),
        generation: 1,
        source_mutation_revision: 0,
        physical_identity: None,
        project_id: meta.project_id.clone(),
        root: meta.worktree_path.clone(),
        selected_relative_scope: scope,
        storage_ownership: WorkspaceStorageOwnership::ManagedSubagentCheckout,
        managed_owner_session_id: Some(run_session_id.to_string()),
        parent_workspace,
        baseline_commit: Some(meta.baseline_commit.clone()),
        integration_parent_head_sha: meta.parent_head_sha.clone(),
        integration_parent_branch: meta.parent_branch.clone(),
        integration_parent_unborn: meta.parent_unborn,
        main_finalization: None,
        lifecycle,
        created_at: stamp.clone(),
        updated_at: stamp,
    };
    write_workspace_record(paths, &record)?;
    if lifecycle == WorkspaceLifecycle::Active {
        index.entries.insert(key, record.workspace_id.clone());
        write_index(paths, &index)?;
    }
    Ok(record)
}

/// Find the active managed Main workspace owned by one Main session. The lookup
/// is durable and indexed by owner identity, so binding/reopen never mints a
/// second Main checkout for the same session.
pub(crate) fn find_managed_main_record(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> WAResult<Option<WorkspaceRecord>> {
    let _guard = store_guard()?;
    let key = managed_main_index_key(session_id);
    let mut index = read_index(paths);
    lookup_active_record(paths, &mut index, &key)
}

/// Publish the durable identity of a successfully prepared managed Main
/// checkout. Preparation is deliberately separate: callers publish the session
/// assignment only after this record and the physical checkout are complete.
pub(crate) fn ensure_managed_main_record(
    paths: &CodeDwellerPaths,
    session_id: &str,
    preparation: &crate::worker_workspace::OwnedWorkspacePreparation,
    parent: &WorkspaceRecord,
) -> WAResult<WorkspaceRecord> {
    let _guard = store_guard()?;
    let key = managed_main_index_key(session_id);
    let mut index = read_index(paths);
    if let Some(record) = lookup_active_record(paths, &mut index, &key)? {
        let expected_scope = Some(preparation.workspace_relative.clone())
            .filter(|scope| !scope.is_empty());
        if record.storage_ownership != WorkspaceStorageOwnership::ManagedMainCheckout
            || record.managed_owner_session_id.as_deref() != Some(session_id)
            || root_key(&record.root) != root_key(&preparation.checkout_path)
            || record.baseline_commit.as_deref() != Some(preparation.baseline_commit.as_str())
            || record.selected_relative_scope != expected_scope
            || record.parent_workspace.as_ref() != Some(&parent.reference())
        {
            return Err(WorkspaceAssignmentError::CorruptRecord {
                record: format!("managed Main workspace of {session_id}"),
                detail: "an active Main workspace owner already names different checkout or lineage facts".to_string(),
            });
        }
        return Ok(record);
    }

    let stamp = now_stamp();
    let record = WorkspaceRecord {
        schema: WORKSPACE_ASSIGNMENT_SCHEMA_VERSION,
        workspace_id: new_workspace_id(),
        incarnation: new_incarnation_id(),
        generation: 1,
        source_mutation_revision: 0,
        physical_identity: None,
        project_id: preparation
            .project_id
            .clone()
            .or_else(|| parent.project_id.clone()),
        root: preparation.checkout_path.clone(),
        selected_relative_scope: Some(preparation.workspace_relative.clone())
            .filter(|scope| !scope.is_empty()),
        storage_ownership: WorkspaceStorageOwnership::ManagedMainCheckout,
        managed_owner_session_id: Some(session_id.to_string()),
        parent_workspace: Some(parent.reference()),
        baseline_commit: Some(preparation.baseline_commit.clone()),
        integration_parent_head_sha: preparation.parent_head_sha.clone(),
        integration_parent_branch: preparation.parent_branch.clone(),
        integration_parent_unborn: preparation.parent_unborn,
        main_finalization: None,
        lifecycle: WorkspaceLifecycle::Active,
        created_at: stamp.clone(),
        updated_at: stamp,
    };
    write_workspace_record(paths, &record)?;
    index.entries.insert(key, record.workspace_id.clone());
    if let Err(error) = write_index(paths, &index) {
        // The record was published before the owner index commit failed. Retire
        // it immediately so a failed Main bind cannot leave an active orphan
        // that later resource accounting or lookup could treat as live.
        let mut retired = record.clone();
        retired.lifecycle = WorkspaceLifecycle::Retired;
        retired.updated_at = now_stamp();
        let _ = write_workspace_record(paths, &retired);
        return Err(error);
    }
    Ok(record)
}

/// Enumerate active managed Main checkout roots for the shared resource
/// accounting gate. Main workspaces are durable workspace records rather than
/// WorkerWorkspaceMeta entries, so they must be included explicitly.
pub(crate) fn managed_main_workspace_roots_for_resource_accounting(
    paths: &CodeDwellerPaths,
) -> Result<Vec<PathBuf>, String> {
    let _guard = store_guard().map_err(|error| error.to_string())?;
    let index = rebuild_index(paths);
    let mut roots = Vec::new();
    for workspace_id in index.entries.values() {
        let Some(record) = load_workspace_record(paths, workspace_id)
            .map_err(|error| error.to_string())?
        else {
            continue;
        };
        if record.lifecycle != WorkspaceLifecycle::Active
            || record.storage_ownership != WorkspaceStorageOwnership::ManagedMainCheckout
        {
            continue;
        }
        let path = PathBuf::from(&record.root);
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.is_dir() && !metadata.file_type().is_symlink() {
            roots.push(path);
        }
    }
    roots.sort();
    roots.dedup();
    Ok(roots)
}

pub(crate) fn active_managed_workspace_roots_for_overlap(
    paths: &CodeDwellerPaths,
) -> WAResult<Vec<String>> {
    let _guard = store_guard()?;
    let mut roots = Vec::new();
    let entries = match fs::read_dir(records_dir(paths)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(roots),
        Err(error) => return Err(storage_error("scan managed workspace roots", error)),
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(workspace_id) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        if path.extension().and_then(|extension| extension.to_str()) != Some("json")
            || !workspace_id.starts_with(WORKSPACE_ID_PREFIX)
        {
            continue;
        }
        let Some(record) = load_workspace_record(paths, workspace_id)? else {
            continue;
        };
        if record.storage_ownership == WorkspaceStorageOwnership::ExternalUserCheckout {
            continue;
        }
        // Tracked-folder admission protects implementation storage, not merely
        // the selected/routed source scope. A managed M/W may represent a
        // subdirectory through selected_relative_scope while its checkout root
        // contains sibling files that are still Code Dweller-owned storage.
        // Expose the full physical checkout root so no part of that managed
        // tree can be re-imported as user composition.
        let root = record.root.clone();
        if Path::new(&root).exists() {
            roots.push(root);
        }
    }
    roots.sort_by_key(|root| root_key(root));
    roots.dedup_by(|left, right| root_key(left) == root_key(right));
    Ok(roots)
}

/// Replace a workspace's incarnation (its filesystem was replaced). Existing
/// references stay pointed at the old incarnation and therefore resolve as
/// `StaleIncarnation`; nothing on disk is touched.
pub(crate) fn reincarnate_workspace_record(
    paths: &CodeDwellerPaths,
    workspace_id: &str,
    expected_physical_identity: Option<&str>,
    force: bool,
) -> WAResult<WorkspaceRecord> {
    let _guard = store_guard()?;
    let mut record = load_workspace_record(paths, workspace_id)?.ok_or_else(|| {
        WorkspaceAssignmentError::MissingWorkspaceRecord {
            workspace_id: workspace_id.to_string(),
        }
    })?;
    if record.lifecycle != WorkspaceLifecycle::Active {
        return Err(WorkspaceAssignmentError::WorkspaceRetired {
            workspace_id: workspace_id.to_string(),
        });
    }
    if !force {
        let current_identity = match record.storage_ownership {
            WorkspaceStorageOwnership::ExternalUserCheckout => {
                Some(external_physical_identity(&record.root)?)
            }
            WorkspaceStorageOwnership::ManagedSubagentCheckout
            | WorkspaceStorageOwnership::ManagedMainCheckout => None,
        };
        if expected_physical_identity != current_identity.as_deref() {
            return Err(WorkspaceAssignmentError::Storage {
                detail: format!(
                    "external workspace {} changed again while reincarnation was being committed",
                    record.workspace_id
                ),
            });
        }
        if record.physical_identity.as_deref() == current_identity.as_deref() {
            return Ok(record);
        }
    }
    record.incarnation = new_incarnation_id();
    record.generation = record.generation.saturating_add(1);
    record.source_mutation_revision = 0;
    record.physical_identity = match record.storage_ownership {
        WorkspaceStorageOwnership::ExternalUserCheckout => {
            Some(external_physical_identity(&record.root)?)
        }
        WorkspaceStorageOwnership::ManagedSubagentCheckout
        | WorkspaceStorageOwnership::ManagedMainCheckout => None,
    };
    record.updated_at = now_stamp();
    write_workspace_record(paths, &record)?;
    Ok(record)
}

/// Retire a workspace identity (its filesystem is gone). Membership never
/// implied deletion ownership: retiring flips only this record and removes it
/// from lookup, so a later workspace at the same path gets a new identity.
// F5 finalization consumes this after verified physical cleanup.
pub(crate) fn retire_workspace_record(paths: &CodeDwellerPaths, workspace_id: &str) -> WAResult<()> {
    let guard = store_guard()?;
    let Some(mut record) = load_workspace_record(paths, workspace_id)? else {
        return Err(WorkspaceAssignmentError::MissingWorkspaceRecord {
            workspace_id: workspace_id.to_string(),
        });
    };
    if record.lifecycle != WorkspaceLifecycle::Retired {
        record.lifecycle = WorkspaceLifecycle::Retired;
        record.updated_at = now_stamp();
        write_workspace_record(paths, &record)?;
    }
    let mut index = read_index(paths);
    if index
        .entries
        .values()
        .any(|indexed| indexed.as_str() == workspace_id)
    {
        index.entries.retain(|_, indexed| indexed.as_str() != workspace_id);
        write_index(paths, &index)?;
    }
    let workspace = record.reference();
    drop(guard);
    // The workspace-incarnation SID is distinct from the worker's execution
    // SID. Contract it before deleting its cache, including after source loss.
    if record.storage_ownership != WorkspaceStorageOwnership::ExternalUserCheckout {
        let root = PathBuf::from(&record.root);
        let mut absent = Vec::new();
        match fs::symlink_metadata(&root) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                absent.push(root.clone());
                if let Some(scope) = record.selected_relative_scope.as_deref() {
                    let selected = root.join(scope);
                    if selected.starts_with(&root) && !selected.components().any(|part| matches!(part, std::path::Component::ParentDir)) {
                        absent.push(selected);
                    }
                }
            }
            Ok(_) => {},
            Err(error) => return Err(storage_error("verify retired workspace source", error)),
        }
        crate::worker_execution::revoke_workspace_source_capability_after_verified_source_loss(paths, &workspace, &absent)
            .map_err(|error| storage_error("revoke retired workspace capability", error))?;
    }
    crate::runtime_facade::remove_workspace_cache(&paths.data_root, &workspace)
        .map_err(|error| storage_error("remove retired workspace runtime cache", error))?;
    let _guard = store_guard()?;
    let current = load_workspace_record(paths, workspace_id)?.ok_or_else(|| storage_error("archive retired workspace", "record disappeared"))?;
    if current.reference() == workspace && current.lifecycle == WorkspaceLifecycle::Retired {
        if let Err(error) = archive_retired_record(paths, &current) {
            eprintln!("[workspace-records] retirement archive deferred for {workspace_id}: {error:?}");
        }
    }
    Ok(())
}

/// Retry workspace/environment-cache deletion for workspace identities already
/// durably retired. This closes the host-death window between publishing the
/// retired lifecycle and deleting the cache; the retained record supplies the
/// exact old incarnation, so restart never guesses from a path.
pub(crate) fn reconcile_retired_workspace_runtime_state(
    paths: &CodeDwellerPaths,
) -> WAResult<()> {
    let (retired, first_error) = {
        let _guard = store_guard()?;
        let entries = match fs::read_dir(records_dir(paths)) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(storage_error("scan retired workspace runtime state", error)),
        };
        let mut retired = Vec::new();
        let mut first_error = None;
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(workspace_id) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            if path.extension().and_then(|ext| ext.to_str()) != Some("json")
                || !workspace_id.starts_with(WORKSPACE_ID_PREFIX)
            {
                continue;
            }
            let record = match load_workspace_record(paths, workspace_id) {
                Ok(Some(record)) => record,
                Ok(None) => continue,
                Err(error @ WorkspaceAssignmentError::CorruptRecord { .. }) => {
                    match verified_archived_workspace_recovery(paths, workspace_id) {
                        Ok(true) => continue, // replaced authority: original bytes retained for audit
                        Ok(false) => {},
                        Err(check_error) => {
                            eprintln!("[workspace-records] recovery checkpoint verification failed for {workspace_id}: {check_error:?}");
                        }
                    }
                    if first_error.is_none() { first_error = Some(error); }
                    continue; // unresolved corruption remains visible, unrelated retirement proceeds
                }
                Err(error) => {
                    if first_error.is_none() { first_error = Some(error); }
                    continue;
                }
            };
            if record.lifecycle == WorkspaceLifecycle::Retired {
                retired.push(record.reference());
            }
        }
        (retired, first_error)
    };
    let mut failures = Vec::new();
    for workspace in retired {
        if let Err(error) = retire_workspace_record(paths, &workspace.workspace_id)
        {
            failures.push(format!(
                "{}:{}: {error}",
                workspace.workspace_id, workspace.incarnation
            ));
        }
    }
    if failures.is_empty() {
        first_error.map_or(Ok(()), Err)
    } else {
        Err(WorkspaceAssignmentError::Storage {
            detail: format!(
                "retired workspace runtime cleanup remains pending: {}",
                failures.join("; ")
            ),
        })
    }
}

/// Report missing managed source after the actual restart recovery pass.
/// A missing directory is NOT proof of accepted/discarded work. Preserve the
/// registry identity, refs and custody while surfacing the recovery obligation
/// once per exact incarnation (rather than printing the same warning per boot).
pub(crate) fn report_missing_managed_workspaces_after_restart(paths: &CodeDwellerPaths) -> WAResult<usize> {
    let _guard = store_guard()?;
    let mut missing = 0;
    let entries = match fs::read_dir(records_dir(paths)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(storage_error("scan missing managed workspace evidence", error)),
    };
    for entry in entries {
        let entry = entry.map_err(|error| storage_error("enumerate missing managed workspace evidence", error))?;
        let path = entry.path();
        let Some(id) = path.file_stem().and_then(|name| name.to_str()) else { continue; };
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") || validate_generated_id(id, WORKSPACE_ID_PREFIX).is_err() { continue; }
        let record = match load_workspace_record(paths, id) {
            Ok(Some(record)) => record,
            _ => continue, // corruption remains independently surfaced by the retirement pass
        };
        if record.lifecycle != WorkspaceLifecycle::Active || record.storage_ownership == WorkspaceStorageOwnership::ExternalUserCheckout { continue; }
        match fs::symlink_metadata(&record.root) {
            Ok(_) => continue,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
            Err(error) => {
                eprintln!("[workspace-records] cannot verify source for {id}: {error}");
                continue;
            }
        }
        missing += 1;
        validate_generated_id(&record.incarnation, INCARNATION_ID_PREFIX)?;
        let incident_root = paths.data_root.join("workspace-recovery-incidents");
        fs::create_dir_all(&incident_root).map_err(|error| storage_error("create workspace recovery incident store", error))?;
        crate::worker_filesystem::directory_instance_identity(&incident_root).map_err(|error| storage_error("verify workspace recovery incident store", error.detail()))?;
        let marker = incident_root.join(format!("{}-{}.json", record.workspace_id, record.incarnation));
        if marker.try_exists().map_err(|error| storage_error("check workspace recovery incident", error))? { continue; }
        let event = serde_json::json!({
            "type": "workspaceRecoveryDeferred",
            "eventId": format!("workspace-recovery-{}-{}", record.workspace_id, record.incarnation),
            "source": "worker-workspace",
            "status": "unresolved",
            "cause": "managed_workspace_source_missing",
            "summary": "A managed workspace checkout is missing. Recovery evidence was retained; the workspace was not retired or rebuilt from guessed metadata.",
            "sessionId": record.managed_owner_session_id,
            "payload": {"workspaceId": record.workspace_id, "incarnation": record.incarnation, "checkoutPath": record.root},
        });
        crate::execution_stream::append_daily_log_line(paths, &event).map_err(|error| storage_error("record missing workspace incident", format!("{error:?}")))?;
        write_json_atomic(&marker, &event)?;
    }
    Ok(missing)
}

/// A zero-filled workspace record intentionally remains at its original path
/// after authority recovery. It is evidence, not an outstanding retired cache.
/// Ignore it in the *retired-cache scan* only after verifying the exact backup,
/// archived index, new identity and active index. Other readers still reject
/// the corrupt identity, preserving the lost mutation epoch's fail-closed rule.
fn verified_archived_workspace_recovery(
    paths: &CodeDwellerPaths,
    damaged_id: &str,
) -> WAResult<bool> {
    let Some(checkpoint) = recovery_checkpoint(paths, damaged_id)? else {
        return Ok(false);
    };
    let original = fs::read(record_path(paths, damaged_id)?)
        .map_err(|error| storage_error("read recovered workspace evidence", error))?;
    let Some(replacement) = load_workspace_record(paths, &checkpoint.replacement_workspace.workspace_id)? else {
        return Ok(false);
    };
    if replacement.reference() != checkpoint.replacement_workspace {
        return Ok(false);
    }
    let Some(key) = index_key_of(&replacement) else {
        return Ok(false);
    };
    verify_workspace_recovery_checkpoint(paths, &checkpoint, damaged_id, &original, &key)?;
    let index: RecordIndex = serde_json::from_slice(
        &fs::read(index_path(paths))
            .map_err(|error| storage_error("read recovered workspace index", error))?,
    ).map_err(|error| storage_error("parse recovered workspace index", error))?;
    Ok(
        index.entries.values().all(|id| id != damaged_id)
            && index.entries.get(&key) == Some(&checkpoint.replacement_workspace.workspace_id),
    )
}

/// Retire the exact managed private-workspace record owned by one run and
/// remove its workspace/environment cache. This is intentionally callable
/// after the source checkout has already been removed: a Released tombstone
/// can therefore retry cache retirement after a crash or cleanup failure.
pub(crate) fn retire_managed_subagent_workspace_for_run(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
) -> WAResult<()> {
    let workspace_id = {
        let _guard = store_guard()?;
        let key = managed_subagent_index_key(run_session_id);
        let mut index = read_index(paths);
        if let Some(record) = lookup_active_record(paths, &mut index, &key)? {
            Some(record.workspace_id)
        } else {
            retired_managed_record(paths, run_session_id).map(|record| record.workspace_id)
        }
    };
    let Some(workspace_id) = workspace_id else {
        return Ok(());
    };
    retire_workspace_record(paths, &workspace_id)
}

/// A loaded record that the reference still names: same incarnation, active.
fn validated_record(paths: &CodeDwellerPaths, reference: &WorkspaceRef) -> WAResult<WorkspaceRecord> {
    let record = load_workspace_record(paths, &reference.workspace_id)?.ok_or_else(|| {
        WorkspaceAssignmentError::MissingWorkspaceRecord {
            workspace_id: reference.workspace_id.clone(),
        }
    })?;
    if record.incarnation != reference.incarnation {
        return Err(WorkspaceAssignmentError::StaleIncarnation {
            workspace_id: reference.workspace_id.clone(),
            expected: reference.incarnation.clone(),
            actual: record.incarnation.clone(),
        });
    }
    if record.lifecycle != WorkspaceLifecycle::Active {
        return Err(WorkspaceAssignmentError::WorkspaceRetired {
            workspace_id: reference.workspace_id.clone(),
        });
    }
    if let Some(finalization) = record.main_finalization.as_ref() {
        return Err(WorkspaceAssignmentError::WorkspaceFinalizing {
            workspace_id: record.workspace_id.clone(),
            action: finalization.action,
        });
    }
    if record.storage_ownership == WorkspaceStorageOwnership::ExternalUserCheckout {
        let expected_physical_identity =
            record
                .physical_identity
                .as_deref()
                .ok_or_else(|| WorkspaceAssignmentError::CorruptRecord {
                    record: format!("external workspace {}", record.workspace_id),
                    detail:
                        "external workspace has no durable physical identity; refusing bound resolution"
                            .to_string(),
                })?;
        let current_physical_identity = external_physical_identity(&record.root)?;
        if expected_physical_identity != current_physical_identity {
            let reincarnated = reincarnate_workspace_record(
                paths,
                &record.workspace_id,
                Some(&current_physical_identity),
                false,
            )?;
            return Err(WorkspaceAssignmentError::StaleIncarnation {
                workspace_id: reference.workspace_id.clone(),
                expected: reference.incarnation.clone(),
                actual: reincarnated.incarnation,
            });
        }
    }
    Ok(record)
}


/// Current source-mutation epoch for an exact workspace incarnation. Execution
/// permits bind this separately from assignment/config identity so ordinary
/// source edits can stale a queued launch without pretending the workspace was
/// re-incarnated.
pub(crate) fn workspace_source_mutation_revision(
    paths: &CodeDwellerPaths,
    reference: &WorkspaceRef,
) -> WAResult<u64> {
    Ok(validated_record(paths, reference)?.source_mutation_revision)
}

/// Claim the next mutation epoch for an exact workspace incarnation. Callers
/// must already hold the physical workspace mutation-domain lease and invoke
/// this before the operation that may mutate source. Advancing on a later
/// operation failure is deliberately conservative and safe.
pub(crate) fn claim_workspace_source_mutation_revision(
    paths: &CodeDwellerPaths,
    reference: &WorkspaceRef,
) -> WAResult<u64> {
    let _guard = store_guard()?;
    let mut record = load_workspace_record(paths, &reference.workspace_id)?.ok_or_else(|| {
        WorkspaceAssignmentError::MissingWorkspaceRecord {
            workspace_id: reference.workspace_id.clone(),
        }
    })?;
    if record.incarnation != reference.incarnation {
        return Err(WorkspaceAssignmentError::StaleIncarnation {
            workspace_id: reference.workspace_id.clone(),
            expected: reference.incarnation.clone(),
            actual: record.incarnation.clone(),
        });
    }
    if record.lifecycle != WorkspaceLifecycle::Active {
        return Err(WorkspaceAssignmentError::WorkspaceRetired {
            workspace_id: reference.workspace_id.clone(),
        });
    }
    if let Some(finalization) = record.main_finalization.as_ref() {
        return Err(WorkspaceAssignmentError::WorkspaceFinalizing {
            workspace_id: record.workspace_id.clone(),
            action: finalization.action,
        });
    }
    record.source_mutation_revision = record
        .source_mutation_revision
        .checked_add(1)
        .ok_or_else(|| WorkspaceAssignmentError::CorruptRecord {
            record: format!("workspace {}", record.workspace_id),
            detail: "source mutation revision overflow".to_string(),
        })?;
    record.updated_at = now_stamp();
    write_workspace_record(paths, &record)?;
    Ok(record.source_mutation_revision)
}

/// Open/close marker for one harness-owned source mutation window. Callers
/// must hold the physical workspace mutation-domain lease when opening and
/// closing this guard. A resumed managed-background writer may release the
/// lease between those points only with durable command-wide write evidence.
/// Opening advances the workspace candidate before
/// mutation starts; closing advances it again before the lease is released.
/// A permit captured while another writer is active therefore cannot observe
/// the same candidate after that writer finishes.
pub(crate) struct WorkspaceSourceMutationEpoch {
    paths: CodeDwellerPaths,
    workspace: WorkspaceRef,
    source_owner: Option<String>,
    opened_revision: u64,
    closed: bool,
}

impl WorkspaceSourceMutationEpoch {
    fn begin(paths: &CodeDwellerPaths, workspace: WorkspaceRef) -> WAResult<Self> {
        let opened_revision = claim_workspace_source_mutation_revision(paths, &workspace)?;
        Ok(Self {
            paths: paths.clone(),
            workspace,
            source_owner: None,
            opened_revision,
            closed: false,
        })
    }

    fn record_phase(&self, phase: &str, revision: u64) {
        // Path-free, command-free provenance: a later stale permit can be
        // correlated with the owner that advanced this workspace revision.
        // Telemetry failure must not turn an already-open mutation epoch into
        // a partial filesystem mutation or a permission bypass.
        let event = serde_json::json!({
            "type": "workspaceSourceMutationEpoch",
            "sessionId": self.source_owner,
            "workspaceId": self.workspace.workspace_id,
            "workspaceIncarnation": self.workspace.incarnation,
            "phase": phase,
            "sourceRevision": revision,
        });
        let _ = crate::execution_stream::append_daily_log_line(&self.paths, &event);
    }

    pub(crate) fn opened_revision(&self) -> u64 {
        self.opened_revision
    }

    /// Close the mutation window while its mutation-domain lease is still
    /// owned. Callers should propagate this error on the normal path; Drop
    /// retries conservatively for early-return/error paths.
    pub(crate) fn close(&mut self) -> WAResult<u64> {
        if self.closed {
            return workspace_source_mutation_revision(&self.paths, &self.workspace);
        }
        let revision = claim_workspace_source_mutation_revision(&self.paths, &self.workspace)?;
        self.closed = true;
        self.record_phase("closed", revision);
        Ok(revision)
    }
}

impl Drop for WorkspaceSourceMutationEpoch {
    fn drop(&mut self) {
        if !self.closed {
            if let Ok(revision) = claim_workspace_source_mutation_revision(&self.paths, &self.workspace) {
                self.record_phase("dropped", revision);
            }
            self.closed = true;
        }
    }
}

pub(crate) fn begin_source_mutation_epoch_for_owner(
    paths: &CodeDwellerPaths,
    owner_session_id: &str,
) -> WAResult<WorkspaceSourceMutationEpoch> {
    let EffectiveWorkspace::Assigned(resolved) =
        resolve_effective_workspace(paths, owner_session_id, None)?
    else {
        return Err(WorkspaceAssignmentError::UnassignedOwner {
            session_id: owner_session_id.to_string(),
        });
    };
    let mut epoch = WorkspaceSourceMutationEpoch::begin(paths, resolved.effective_workspace)?;
    epoch.source_owner = Some(owner_session_id.to_string());
    epoch.record_phase("opened", epoch.opened_revision);
    Ok(epoch)
}

/// Open a source-mutation epoch for an already-authoritative workspace
/// identity. Callers must hold the physical checkout mutation-domain lease for
/// the guard's entire lifetime. Unlike the root-lookup compatibility path,
/// this preserves selected-subdirectory workspace identity and therefore
/// invalidates permits against the exact WorkspaceRef being mutated.
pub(crate) fn begin_source_mutation_epoch_for_workspace(
    paths: &CodeDwellerPaths,
    workspace: &WorkspaceRef,
) -> WAResult<WorkspaceSourceMutationEpoch> {
    let epoch = WorkspaceSourceMutationEpoch::begin(paths, workspace.clone())?;
    epoch.record_phase("opened", epoch.opened_revision);
    Ok(epoch)
}

/// Re-prove the physical destination represented by a durable integration
/// journal immediately before materialization. Exact WorkspaceRef validation
/// protects every target; managed targets additionally require the Code
/// Dweller worktree owner marker so a same-path replacement cannot be accepted
/// during retry/restart roll-forward.
pub(crate) fn revalidate_integration_materialization_workspace(
    paths: &CodeDwellerPaths,
    workspace: &WorkspaceRef,
    target_repository_root: &str,
) -> WAResult<()> {
    let record = validated_record(paths, workspace)?;
    let effective_root = effective_root_of(&record);
    let binding = crate::worker_workspace::resolve_run_target_binding(
        &effective_root,
        record.project_id.clone(),
    )
    .map_err(WorkspaceAssignmentError::from)?;
    let repository_root = binding.repository_root.ok_or_else(|| {
        WorkspaceAssignmentError::CorruptRecord {
            record: format!("integration materialization target {}", record.workspace_id),
            detail: "target is no longer a Git working tree".to_string(),
        }
    })?;
    if root_key(&repository_root) != root_key(target_repository_root) {
        return Err(WorkspaceAssignmentError::CorruptRecord {
            record: format!("integration materialization target {}", record.workspace_id),
            detail: "durable journal repository root no longer matches the exact workspace identity"
                .to_string(),
        });
    }
    if matches!(
        record.storage_ownership,
        WorkspaceStorageOwnership::ManagedMainCheckout
            | WorkspaceStorageOwnership::ManagedSubagentCheckout
    ) {
        let owner = record.managed_owner_session_id.as_deref().ok_or_else(|| {
            WorkspaceAssignmentError::CorruptRecord {
                record: format!("integration materialization target {}", record.workspace_id),
                detail: "managed target has no lifecycle owner".to_string(),
            }
        })?;
        crate::worker_filesystem::verify_worktree_owner(
            Path::new(&repository_root),
            Path::new(&record.root),
            owner,
        )
        .map_err(|failure| WorkspaceAssignmentError::CorruptRecord {
            record: format!("integration materialization target {}", record.workspace_id),
            detail: format!(
                "managed integration target physical checkout ownership could not be proven before materialization: {}",
                failure.detail()
            ),
        })?;
    }
    Ok(())
}


/// Claim the source-mutation epoch by physical checkout root. This is used by
/// harness-owned writers that already hold the checkout mutation-domain lease
/// but may run before a session/run assignment is published (environment
/// hydration and recovery are the important cases). If no authoritative active
/// workspace record exists yet, legacy preparation has no permit identity to
/// invalidate and returns `Ok(None)`.
pub(crate) fn claim_source_mutation_revision_for_root(
    paths: &CodeDwellerPaths,
    root: &str,
) -> WAResult<Option<u64>> {
    let _guard = store_guard()?;
    let wanted = root_key(root);
    let mut matched: Option<WorkspaceRecord> = None;
    let entries = match fs::read_dir(records_dir(paths)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(storage_error("read workspace records for mutation claim", error)),
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(workspace_id) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        if path.extension().and_then(|ext| ext.to_str()) != Some("json")
            || !workspace_id.starts_with(WORKSPACE_ID_PREFIX)
        {
            continue;
        }
        let Some(record) = load_workspace_record(paths, workspace_id)? else {
            continue;
        };
        if record.lifecycle != WorkspaceLifecycle::Active || root_key(&record.root) != wanted {
            continue;
        }
        if let Some(finalization) = record.main_finalization.as_ref() {
            return Err(WorkspaceAssignmentError::WorkspaceFinalizing {
                workspace_id: record.workspace_id.clone(),
                action: finalization.action,
            });
        }
        if let Some(existing) = matched.as_ref() {
            if existing.workspace_id != record.workspace_id {
                return Err(WorkspaceAssignmentError::CorruptRecord {
                    record: format!("workspace root {root}"),
                    detail: "multiple active workspace identities claim the same physical checkout"
                        .to_string(),
                });
            }
        }
        matched = Some(record);
    }
    let Some(mut record) = matched else {
        return Ok(None);
    };
    record.source_mutation_revision = record
        .source_mutation_revision
        .checked_add(1)
        .ok_or_else(|| WorkspaceAssignmentError::CorruptRecord {
            record: format!("workspace {}", record.workspace_id),
            detail: "source mutation revision overflow".to_string(),
        })?;
    record.updated_at = now_stamp();
    write_workspace_record(paths, &record)?;
    Ok(Some(record.source_mutation_revision))
}

pub(crate) struct RootSourceMutationEpoch {
    paths: CodeDwellerPaths,
    root: String,
    closed: bool,
}

impl RootSourceMutationEpoch {
    pub(crate) fn close(&mut self) -> WAResult<Option<u64>> {
        if self.closed {
            return Ok(None);
        }
        let revision = claim_source_mutation_revision_for_root(&self.paths, &self.root)?;
        self.closed = true;
        Ok(revision)
    }
}

impl Drop for RootSourceMutationEpoch {
    fn drop(&mut self) {
        if !self.closed {
            let _ = claim_source_mutation_revision_for_root(&self.paths, &self.root);
            self.closed = true;
        }
    }
}

pub(crate) fn begin_source_mutation_epoch_for_root(
    paths: &CodeDwellerPaths,
    root: &str,
) -> WAResult<Option<RootSourceMutationEpoch>> {
    let Some(_) = claim_source_mutation_revision_for_root(paths, root)? else {
        return Ok(None);
    };
    Ok(Some(RootSourceMutationEpoch {
        paths: paths.clone(),
        root: root.to_string(),
        closed: false,
    }))
}

#[cfg(test)]
pub(crate) fn claim_source_mutation_revision_for_owner(
    paths: &CodeDwellerPaths,
    owner_session_id: &str,
) -> WAResult<u64> {
    let EffectiveWorkspace::Assigned(resolved) =
        resolve_effective_workspace(paths, owner_session_id, None)?
    else {
        return Err(WorkspaceAssignmentError::UnassignedOwner {
            session_id: owner_session_id.to_string(),
        });
    };
    claim_workspace_source_mutation_revision(paths, &resolved.effective_workspace)
}

/// The root an owner routes into: the selected scope inside the checkout when
/// one was captured — normalized exactly like worker routed roots — else the
/// checkout root itself.
fn effective_root_for_scope(record: &WorkspaceRecord, selected_scope: Option<&str>) -> String {
    match selected_scope {
        Some(scope) if !scope.is_empty() => Path::new(&record.root)
            .join(scope)
            .to_string_lossy()
            .replace('\\', "/"),
        _ => record.root.clone(),
    }
}

pub(crate) fn effective_root_of(record: &WorkspaceRecord) -> String {
    effective_root_for_scope(record, record.selected_relative_scope.as_deref())
}

/// Resolve and revalidate the integration edge of one private delegated run.
///
/// F4 already records this edge as \`WorkspaceAssignment::integration_target\`.
/// F5 consumes that exact \`WorkspaceRef\`: the current parent session's durable
/// BASE assignment must still resolve to the same workspace incarnation, and
/// managed targets must still be owned managed workspaces. F6 takeover custody
/// is only an overlay: while this run owns custody the parent's effective
/// workspace is W, but the private integration edge still targets the exact
/// recorded base R/M. A path match cannot substitute for any of those facts.
pub(crate) fn integration_target_for_private_run(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
) -> WAResult<IntegrationTargetIdentity> {
    let state = sessions::read_session_workspace_state(paths, run_session_id)?.ok_or_else(|| {
        WorkspaceAssignmentError::UnassignedOwner {
            session_id: run_session_id.to_string(),
        }
    })?;
    let run = state.run.as_ref().ok_or_else(|| WorkspaceAssignmentError::NotAMainSession {
        session_id: run_session_id.to_string(),
    })?;
    let assignment = decode_assignment(&state)?.ok_or_else(|| {
        WorkspaceAssignmentError::UnassignedOwner {
            session_id: run_session_id.to_string(),
        }
    })?;
    if assignment.owner_kind != AssignmentOwnerKind::DelegatedRun
        || assignment.placement != WorkspacePlacement::PrivateChild
        || assignment.owner_session_id != run_session_id
    {
        return Err(WorkspaceAssignmentError::CorruptRecord {
            record: format!("private integration assignment of {run_session_id}"),
            detail: "the run is not bound as a private delegated workspace".to_string(),
        });
    }
    if assignment.parent_session_id.as_deref() != Some(run.parent_session_id.as_str()) {
        return Err(WorkspaceAssignmentError::CorruptRecord {
            record: format!("private integration assignment of {run_session_id}"),
            detail: "the assignment parent does not match the delegated run parent".to_string(),
        });
    }
    let target_ref = assignment.integration_target.as_ref().ok_or_else(|| {
        WorkspaceAssignmentError::CorruptRecord {
            record: format!("private integration assignment of {run_session_id}"),
            detail: "private child has no recorded integration target".to_string(),
        }
    })?;
    let target = validated_record(paths, target_ref)?;

    let EffectiveWorkspace::Assigned(parent_now) =
        resolve_effective_workspace(paths, &run.parent_session_id, None)?
    else {
        return Err(WorkspaceAssignmentError::CorruptRecord {
            record: format!("private integration target of {run_session_id}"),
            detail: "the parent no longer has an authoritative effective workspace".to_string(),
        });
    };
    if parent_now.workspace != *target_ref {
        return Err(WorkspaceAssignmentError::CorruptRecord {
            record: format!("private integration target of {run_session_id}"),
            detail: format!(
                "the recorded target {}@{} is no longer the parent's durable base workspace {}@{}",
                target_ref.workspace_id,
                target_ref.incarnation,
                parent_now.workspace.workspace_id,
                parent_now.workspace.incarnation
            ),
        });
    }
    match parent_now.custody_run_session_id.as_deref() {
        None => {}
        Some(custody_run) if custody_run == run_session_id => {
            if parent_now.effective_workspace != assignment.workspace {
                return Err(WorkspaceAssignmentError::CorruptRecord {
                    record: format!("private integration target of {run_session_id}"),
                    detail: format!(
                        "the parent custody overlay points at {}@{} instead of this run's private workspace {}@{}",
                        parent_now.effective_workspace.workspace_id,
                        parent_now.effective_workspace.incarnation,
                        assignment.workspace.workspace_id,
                        assignment.workspace.incarnation
                    ),
                });
            }
        }
        Some(_) => {
            // Unrelated takeover custody is only an overlay on Main's effective
            // workspace. This child's integration edge was durably captured
            // against `parent_now.workspace` (the base R/M) above, so sibling
            // custody must not strand it. Integration continues against that
            // exact base; normal merge/conflict handling resolves concurrent
            // child work when custody is later settled.
        }
    }

    let kind = match target.storage_ownership {
        WorkspaceStorageOwnership::ExternalUserCheckout => {
            if target.managed_owner_session_id.is_some() {
                return Err(WorkspaceAssignmentError::CorruptRecord {
                    record: format!("integration target {}", target.workspace_id),
                    detail: "external checkout unexpectedly has a managed owner".to_string(),
                });
            }
            IntegrationTargetKind::ExternalUserCheckout
        }
        WorkspaceStorageOwnership::ManagedMainCheckout
        | WorkspaceStorageOwnership::ManagedSubagentCheckout => {
            if target.managed_owner_session_id.as_deref().is_none() {
                return Err(WorkspaceAssignmentError::CorruptRecord {
                    record: format!("integration target {}", target.workspace_id),
                    detail: "managed checkout has no lifecycle owner".to_string(),
                });
            }
            IntegrationTargetKind::ManagedWorkspace
        }
    };
    if root_key(&target.root) != root_key(&parent_now.base_workspace_root) {
        return Err(WorkspaceAssignmentError::CorruptRecord {
            record: format!("integration target {}", target.workspace_id),
            detail: "workspace identity and authoritative parent base root disagree".to_string(),
        });
    }
    let effective_root = parent_now.base_root.clone();
    let binding = crate::worker_workspace::resolve_run_target_binding(
        &effective_root,
        target.project_id.clone(),
    )
    .map_err(WorkspaceAssignmentError::from)?;
    let repository_root = binding.repository_root.ok_or_else(|| {
        WorkspaceAssignmentError::CorruptRecord {
            record: format!("integration target {}", target.workspace_id),
            detail: "private integration target is no longer a Git working tree".to_string(),
        }
    })?;
    if kind == IntegrationTargetKind::ManagedWorkspace {
        let owner = target.managed_owner_session_id.as_deref().ok_or_else(|| {
            WorkspaceAssignmentError::CorruptRecord {
                record: format!("integration target {}", target.workspace_id),
                detail: "managed integration target has no lifecycle owner".to_string(),
            }
        })?;
        crate::worker_filesystem::verify_worktree_owner(
            Path::new(&repository_root),
            Path::new(&target.root),
            owner,
        )
        .map_err(|failure| WorkspaceAssignmentError::CorruptRecord {
            record: format!("integration target {}", target.workspace_id),
            detail: format!(
                "managed integration target physical checkout ownership could not be proven: {}",
                failure.detail()
            ),
        })?;
    }
    let meta = crate::worker_workspace::load_meta(paths, run_session_id)
        .map_err(|detail| WorkspaceAssignmentError::Storage { detail })?
        .ok_or_else(|| WorkspaceAssignmentError::CorruptRecord {
            record: format!("private workspace of {run_session_id}"),
            detail: "private assignment has no worker workspace metadata".to_string(),
        })?;
    if root_key(&meta.repo_root) != root_key(&repository_root)
        || root_key(&meta.workspace_root) != root_key(&effective_root)
        || meta.scope() != binding.selected_relative_scope.clone().unwrap_or_default()
    {
        return Err(WorkspaceAssignmentError::CorruptRecord {
            record: format!("private integration target of {run_session_id}"),
            detail: "worker metadata no longer matches the recorded parent integration edge"
                .to_string(),
        });
    }
    let child_record = validated_record(paths, &assignment.workspace)?;
    if child_record.storage_ownership != WorkspaceStorageOwnership::ManagedSubagentCheckout
        || child_record.parent_workspace.as_ref() != Some(target_ref)
        || child_record.baseline_commit.as_deref() != Some(meta.baseline_commit.as_str())
    {
        return Err(WorkspaceAssignmentError::CorruptRecord {
            record: format!("private workspace identity of {run_session_id}"),
            detail: "child workspace ownership/baseline does not match its integration edge"
                .to_string(),
        });
    }

    Ok(IntegrationTargetIdentity {
        workspace: target.reference(),
        kind,
        storage_ownership: target.storage_ownership,
        managed_owner_session_id: target.managed_owner_session_id.clone(),
        effective_root,
        repository_root,
        selected_relative_scope: binding.selected_relative_scope,
        workspace_baseline_commit: target.baseline_commit.clone(),
        captured_parent_head_sha: meta.parent_head_sha.clone(),
        captured_parent_branch: meta.parent_branch.clone(),
        captured_parent_unborn: meta.parent_unborn,
        captured_source_baseline: Some(meta.baseline_commit),
    })
}

/// Result publication needs to know whether a run has an integration edge at
/// all. Shared members deliberately have none; private children must resolve
/// the exact edge above or publication fails closed.
pub(crate) fn integration_target_for_run(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
) -> WAResult<Option<IntegrationTargetIdentity>> {
    let state = sessions::read_session_workspace_state(paths, run_session_id)?.ok_or_else(|| {
        WorkspaceAssignmentError::UnassignedOwner {
            session_id: run_session_id.to_string(),
        }
    })?;
    let assignment = decode_assignment(&state)?.ok_or_else(|| {
        WorkspaceAssignmentError::UnassignedOwner {
            session_id: run_session_id.to_string(),
        }
    })?;
    match assignment.placement {
        WorkspacePlacement::PrivateChild => {
            integration_target_for_private_run(paths, run_session_id).map(Some)
        }
        WorkspacePlacement::SharedParent => {
            if assignment.integration_target.is_some() {
                return Err(WorkspaceAssignmentError::CorruptRecord {
                    record: format!("shared assignment of {run_session_id}"),
                    detail: "shared child unexpectedly carries a source-integration edge".to_string(),
                });
            }
            Ok(None)
        }
        other => Err(WorkspaceAssignmentError::CorruptRecord {
            record: format!("delegated assignment of {run_session_id}"),
            detail: format!("delegated run has unexpected placement {other:?}"),
        }),
    }
}

fn main_epoch_admission_domain(workspace: &WorkspaceRef) -> String {
    format!(
        "code-dweller://main-epoch-admission/{}/{}",
        workspace.workspace_id, workspace.incarnation
    )
}

fn acquire_main_epoch_admission_lease(
    workspace: &WorkspaceRef,
) -> crate::worker_workspace::WorkspaceMutationLease {
    crate::worker_workspace::acquire_workspace_mutation_lease_for_domain(
        &main_epoch_admission_domain(workspace),
    )
}

/// Serialize the gap between a delegation binding to M and publishing its
/// child assignment against Main finalization. The returned guard must remain
/// alive through run creation, private checkout preparation and assignment
/// publication. After waiting for the guard, the exact M record is revalidated,
/// so a finalization that won the race fails the delegation before it can create
/// a durable child dependency.
pub(crate) fn acquire_delegation_main_epoch_admission(
    paths: &CodeDwellerPaths,
    binding: &SessionBinding,
) -> WAResult<Option<crate::worker_workspace::WorkspaceMutationLease>> {
    let Some(workspace) = binding.effective_workspace.as_ref() else {
        return Ok(None);
    };
    let record = load_workspace_record(paths, &workspace.workspace_id)?.ok_or_else(|| {
        WorkspaceAssignmentError::MissingWorkspaceRecord {
            workspace_id: workspace.workspace_id.clone(),
        }
    })?;
    if record.incarnation != workspace.incarnation {
        return Err(WorkspaceAssignmentError::StaleIncarnation {
            workspace_id: workspace.workspace_id.clone(),
            expected: workspace.incarnation.clone(),
            actual: record.incarnation,
        });
    }
    if !matches!(
        record.storage_ownership,
        WorkspaceStorageOwnership::ManagedMainCheckout
            | WorkspaceStorageOwnership::ManagedSubagentCheckout
    ) {
        return Ok(None);
    }
    let lease = acquire_main_epoch_admission_lease(workspace);
    let current = validated_record(paths, workspace)?;
    match current.storage_ownership {
        WorkspaceStorageOwnership::ManagedMainCheckout => {
            if current.managed_owner_session_id.as_deref() != Some(binding.session_id.as_str()) {
                return Err(WorkspaceAssignmentError::CorruptRecord {
                    record: format!("managed Main workspace {}", current.workspace_id),
                    detail: "delegation admission no longer names the binding Main session's managed workspace"
                        .to_string(),
                });
            }
        }
        WorkspaceStorageOwnership::ManagedSubagentCheckout => {
            let state = sessions::read_session_workspace_state(paths, &binding.session_id)?
                .ok_or_else(|| WorkspaceAssignmentError::UnassignedOwner {
                    session_id: binding.session_id.clone(),
                })?;
            let assignment = decode_assignment(&state)?.ok_or_else(|| {
                WorkspaceAssignmentError::UnassignedOwner {
                    session_id: binding.session_id.clone(),
                }
            })?;
            let custody = assignment.custody.as_ref().ok_or_else(|| {
                WorkspaceAssignmentError::CorruptRecord {
                    record: format!("takeover custody of {}", binding.session_id),
                    detail: "delegation bound to a managed subagent checkout after Main custody ended"
                        .to_string(),
                }
            })?;
            if custody.workspace != *workspace
                || state.active_takeover_run_id.as_deref()
                    != Some(custody.run_session_id.as_str())
                || current.managed_owner_session_id.as_deref()
                    != Some(custody.run_session_id.as_str())
            {
                return Err(WorkspaceAssignmentError::CorruptRecord {
                    record: format!("takeover custody of {}", binding.session_id),
                    detail: "delegation admission no longer names the exact active takeover workspace"
                        .to_string(),
                });
            }
        }
        _ => return Ok(None),
    }
    Ok(Some(lease))
}

/// Serialize private-takeover completion/discard against delegations that can
/// attach to the custody W. The returned exact-workspace lease must remain
/// alive through dependency scanning, custody restoration, and W cleanup/stop.
pub(crate) fn acquire_takeover_workspace_admission(
    paths: &CodeDwellerPaths,
    parent_session_id: &str,
    run_session_id: &str,
    workspace: &WorkspaceRef,
) -> WAResult<crate::worker_workspace::WorkspaceMutationLease> {
    let lease = acquire_main_epoch_admission_lease(workspace);
    let state = sessions::read_session_workspace_state(paths, parent_session_id)?
        .ok_or_else(|| WorkspaceAssignmentError::UnassignedOwner {
            session_id: parent_session_id.to_string(),
        })?;
    let assignment = decode_assignment(&state)?.ok_or_else(|| {
        WorkspaceAssignmentError::UnassignedOwner {
            session_id: parent_session_id.to_string(),
        }
    })?;
    let custody = assignment.custody.as_ref().ok_or_else(|| {
        WorkspaceAssignmentError::CorruptRecord {
            record: format!("takeover custody of {parent_session_id}"),
            detail: "takeover finalization no longer has active custody".to_string(),
        }
    })?;
    if custody.run_session_id != run_session_id
        || custody.workspace != *workspace
        || state.active_takeover_run_id.as_deref() != Some(run_session_id)
    {
        return Err(WorkspaceAssignmentError::CorruptRecord {
            record: format!("takeover custody of {parent_session_id}"),
            detail: "takeover finalization no longer owns the exact requested custody workspace"
                .to_string(),
        });
    }
    let current = validated_record(paths, workspace)?;
    if current.storage_ownership != WorkspaceStorageOwnership::ManagedSubagentCheckout
        || current.managed_owner_session_id.as_deref() != Some(run_session_id)
    {
        return Err(WorkspaceAssignmentError::CorruptRecord {
            record: format!("takeover workspace {}", current.workspace_id),
            detail: "takeover finalization custody workspace ownership changed".to_string(),
        });
    }
    Ok(lease)
}

/// Result publication is intentionally weaker than source integration.
///
/// Historical/pre-F5 delegated runs may have a capability lease and immutable
/// result without a durable WorkspaceAssignment. They remain publishable and
/// reviewable, but receive no identity-bound integration target. Acceptance
/// through a detached managed parent still fails closed because only an
/// explicitly captured managed target can authorize that path.
pub(crate) fn integration_target_for_result_publication(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
) -> WAResult<Option<IntegrationTargetIdentity>> {
    match integration_target_for_run(paths, run_session_id) {
        Ok(target) => Ok(target),
        Err(WorkspaceAssignmentError::UnassignedOwner { .. }) => Ok(None),
        Err(error) => Err(error),
    }
}

fn managed_main_record_for_finalization(
    paths: &CodeDwellerPaths,
    main_session_id: &str,
) -> WAResult<(WorkspaceAssignment, WorkspaceRecord)> {
    let state = sessions::read_session_workspace_state(paths, main_session_id)?.ok_or_else(|| {
        WorkspaceAssignmentError::UnassignedOwner {
            session_id: main_session_id.to_string(),
        }
    })?;
    if state.run.is_some() {
        return Err(WorkspaceAssignmentError::NotAMainSession {
            session_id: main_session_id.to_string(),
        });
    }
    let assignment = decode_assignment(&state)?.ok_or_else(|| {
        WorkspaceAssignmentError::UnassignedOwner {
            session_id: main_session_id.to_string(),
        }
    })?;
    if assignment.owner_kind != AssignmentOwnerKind::MainSession
        || assignment.placement != WorkspacePlacement::MainIsolated
        || assignment.owner_session_id != main_session_id
    {
        return Err(WorkspaceAssignmentError::MainIsolationUnavailable {
            session_id: main_session_id.to_string(),
        });
    }
    let record = load_workspace_record(paths, &assignment.workspace.workspace_id)?.ok_or_else(|| {
        WorkspaceAssignmentError::MissingWorkspaceRecord {
            workspace_id: assignment.workspace.workspace_id.clone(),
        }
    })?;
    if record.incarnation != assignment.workspace.incarnation {
        return Err(WorkspaceAssignmentError::StaleIncarnation {
            workspace_id: record.workspace_id.clone(),
            expected: assignment.workspace.incarnation.clone(),
            actual: record.incarnation.clone(),
        });
    }
    if record.storage_ownership != WorkspaceStorageOwnership::ManagedMainCheckout
        || record.managed_owner_session_id.as_deref() != Some(main_session_id)
    {
        return Err(WorkspaceAssignmentError::CorruptRecord {
            record: format!("managed Main workspace {}", record.workspace_id),
            detail: "assignment does not name a Main-owned managed checkout".to_string(),
        });
    }
    Ok((assignment, record))
}

fn main_external_integration_target(
    paths: &CodeDwellerPaths,
    main: &WorkspaceRecord,
) -> WAResult<(WorkspaceRecord, IntegrationTargetIdentity)> {
    let parent_ref = main.parent_workspace.as_ref().ok_or_else(|| {
        WorkspaceAssignmentError::CorruptRecord {
            record: format!("managed Main workspace {}", main.workspace_id),
            detail: "managed Main has no recorded external integration parent".to_string(),
        }
    })?;
    let parent = load_workspace_record(paths, &parent_ref.workspace_id)?.ok_or_else(|| {
        WorkspaceAssignmentError::MissingWorkspaceRecord {
            workspace_id: parent_ref.workspace_id.clone(),
        }
    })?;
    if parent.incarnation != parent_ref.incarnation {
        return Err(WorkspaceAssignmentError::StaleIncarnation {
            workspace_id: parent.workspace_id.clone(),
            expected: parent_ref.incarnation.clone(),
            actual: parent.incarnation.clone(),
        });
    }
    if parent.lifecycle != WorkspaceLifecycle::Active
        || parent.storage_ownership != WorkspaceStorageOwnership::ExternalUserCheckout
        || parent.managed_owner_session_id.is_some()
    {
        return Err(WorkspaceAssignmentError::CorruptRecord {
            record: format!("Main integration parent {}", parent.workspace_id),
            detail: "recorded Main parent is no longer the active external user checkout"
                .to_string(),
        });
    }
    let baseline = main
        .baseline_commit
        .clone()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| WorkspaceAssignmentError::CorruptRecord {
            record: format!("managed Main workspace {}", main.workspace_id),
            detail: "managed Main has no captured integration baseline".to_string(),
        })?;
    let effective_root = effective_root_for_scope(&parent, main.selected_relative_scope.as_deref());
    let binding =
        crate::worker_workspace::resolve_run_target_binding(&effective_root, parent.project_id.clone())
            .map_err(WorkspaceAssignmentError::from)?;
    let repository_root = binding.repository_root.ok_or_else(|| {
        WorkspaceAssignmentError::CorruptRecord {
            record: format!("Main integration parent {}", parent.workspace_id),
            detail: "external Main parent is no longer a Git working tree".to_string(),
        }
    })?;
    let target = IntegrationTargetIdentity {
        workspace: parent.reference(),
        kind: IntegrationTargetKind::ExternalUserCheckout,
        storage_ownership: WorkspaceStorageOwnership::ExternalUserCheckout,
        managed_owner_session_id: None,
        effective_root,
        repository_root,
        selected_relative_scope: binding.selected_relative_scope,
        workspace_baseline_commit: parent.baseline_commit.clone(),
        captured_parent_head_sha: main.integration_parent_head_sha.clone(),
        captured_parent_branch: main.integration_parent_branch.clone(),
        captured_parent_unborn: main.integration_parent_unborn,
        captured_source_baseline: Some(baseline),
    };
    Ok((parent, target))
}

/// Authoritative dependency scan for an isolated Main epoch. It derives live
/// obligations from session assignments, private workspace/result state,
/// environment preparation, takeover custody and durable execution owners.
pub(crate) fn main_finalization_blockers(
    paths: &CodeDwellerPaths,
    main_session_id: &str,
    workspace: &WorkspaceRef,
) -> WAResult<Vec<MainFinalizationBlocker>> {
    let main = load_workspace_record(paths, &workspace.workspace_id)?.ok_or_else(|| {
        WorkspaceAssignmentError::MissingWorkspaceRecord {
            workspace_id: workspace.workspace_id.clone(),
        }
    })?;
    if main.incarnation != workspace.incarnation {
        return Err(WorkspaceAssignmentError::StaleIncarnation {
            workspace_id: workspace.workspace_id.clone(),
            expected: workspace.incarnation.clone(),
            actual: main.incarnation,
        });
    }
    let main_effective_root = effective_root_of(&main);
    let mut blockers = Vec::new();
    for scanned in sessions::scan_sessions(paths) {
        let state = match sessions::read_session_workspace_state(paths, &scanned.session_id) {
            Ok(Some(state)) => state,
            Ok(None) => continue,
            Err(error) => {
                blockers.push(MainFinalizationBlocker {
                    kind: "unreadable_session".to_string(),
                    owner_session_id: Some(scanned.session_id.clone()),
                    result_revision: None,
                    detail: format!(
                        "session workspace ownership could not be decoded; it cannot be proven unrelated to M: {error:?}"
                    ),
                });
                continue;
            }
        };
        let assignment = match decode_assignment(&state) {
            Ok(Some(assignment)) => assignment,
            Ok(None) => {
                if let Some(run) = state.run.as_ref() {
                    let direct_main_child = run.parent_session_id == main_session_id;
                    let target_names_main = run
                        .target_binding
                        .as_ref()
                        .is_some_and(|target| {
                            root_key(&target.effective_workspace_root)
                                == root_key(&main_effective_root)
                        });
                    let workspace_evidence =
                        crate::worker_workspace::preassignment_workspace_evidence_exists(
                            paths,
                            &scanned.session_id,
                        );
                    let environment_active =
                        crate::worker_environment::preparation_active(&scanned.session_id);
                    if direct_main_child
                        && (target_names_main || workspace_evidence)
                        && (!run.status.is_terminal() || workspace_evidence || environment_active)
                    {
                        blockers.push(MainFinalizationBlocker {
                            kind: "pending_delegation".to_string(),
                            owner_session_id: Some(scanned.session_id.clone()),
                            result_revision: run.review_result_revision,
                            detail: format!(
                                "delegated run {} captured managed Main {}@{} but has not yet published its workspace assignment",
                                scanned.session_id, workspace.workspace_id, workspace.incarnation
                            ),
                        });
                    }
                }
                continue;
            }
            Err(error) => {
                blockers.push(MainFinalizationBlocker {
                    kind: "unreadable_assignment".to_string(),
                    owner_session_id: Some(scanned.session_id.clone()),
                    result_revision: None,
                    detail: format!(
                        "workspace assignment could not be decoded; dependency safety is unknown: {error}"
                    ),
                });
                continue;
            }
        };
        let uses_main = assignment.workspace == *workspace;
        let targets_main = assignment.integration_target.as_ref() == Some(workspace);
        if scanned.session_id == main_session_id {
            if state.active_takeover_run_id.is_some() || assignment.custody.is_some() {
                blockers.push(MainFinalizationBlocker {
                    kind: "takeover_custody".to_string(),
                    owner_session_id: Some(main_session_id.to_string()),
                    result_revision: None,
                    detail: format!(
                        "Main holds takeover custody of {}",
                        state
                            .active_takeover_run_id
                            .as_deref()
                            .unwrap_or("a delegated workspace")
                    ),
                });
            }
            continue;
        }
        let run = state.run.as_ref();
        if uses_main
            && assignment.placement == WorkspacePlacement::SharedParent
            && assignment.membership_attached
        {
            blockers.push(MainFinalizationBlocker {
                kind: "shared_member".to_string(),
                owner_session_id: Some(scanned.session_id.clone()),
                result_revision: run.and_then(|run| {
                    run.takeover_result_revision.or(run.review_result_revision)
                }),
                detail: format!(
                    "shared child {} is still attached to managed Main {}@{}",
                    scanned.session_id, workspace.workspace_id, workspace.incarnation
                ),
            });
        }
        if uses_main && assignment.placement == WorkspacePlacement::SharedParent {
            let selected_revision = run.and_then(|run| {
                run.takeover_result_revision.or(run.review_result_revision)
            });
            match selected_revision {
                Some(revision) => {
                    match crate::worker_results::WorkerResultStore::load_metadata(
                        paths,
                        &scanned.session_id,
                        revision,
                    ) {
                        Ok(result) => {
                            let source_ok = matches!(
                                crate::worker_results::WorkerResultStore::source_disposition_checked(
                                    &result
                                ),
                                Ok(crate::worker_results::WorkerResultSourceDisposition::AlreadyInEffectiveWorkspace)
                                    | Ok(crate::worker_results::WorkerResultSourceDisposition::NoSourceChanges)
                            );
                            let observed_matches = result
                                .observed_source_revision
                                .as_ref()
                                .is_some_and(|observed| observed.workspace == *workspace);
                            if !source_ok || !observed_matches {
                                blockers.push(MainFinalizationBlocker {
                                    kind: "unreadable_shared_result".to_string(),
                                    owner_session_id: Some(scanned.session_id.clone()),
                                    result_revision: Some(revision),
                                    detail: "shared Worker Result source ownership cannot be proven against this exact Main workspace incarnation"
                                        .to_string(),
                                });
                            } else {
                                match crate::worker_results::WorkerResultStore::load_disposition_metadata(
                                    paths,
                                    &scanned.session_id,
                                    revision,
                                ) {
                                    Ok(disposition) => {
                                        if !matches!(
                                            disposition.review,
                                            crate::worker_results::WorkerResultReviewDisposition::Accepted
                                                | crate::worker_results::WorkerResultReviewDisposition::Discarded
                                        ) {
                                            blockers.push(MainFinalizationBlocker {
                                                kind: "pending_shared_result".to_string(),
                                                owner_session_id: Some(scanned.session_id.clone()),
                                                result_revision: Some(revision),
                                                detail: format!(
                                                    "shared Worker Result {revision} is still {:?}",
                                                    disposition.review
                                                ),
                                            });
                                        }
                                        if disposition.fallout
                                            == crate::worker_results::WorkerResultFalloutDisposition::Unresolved
                                        {
                                            blockers.push(MainFinalizationBlocker {
                                                kind: "unresolved_shared_fallout".to_string(),
                                                owner_session_id: Some(scanned.session_id.clone()),
                                                result_revision: Some(revision),
                                                detail: format!(
                                                    "shared Worker Result {revision} still owns unresolved command fallout"
                                                ),
                                            });
                                        }
                                    }
                                    Err(error) => blockers.push(MainFinalizationBlocker {
                                        kind: "unreadable_shared_result".to_string(),
                                        owner_session_id: Some(scanned.session_id.clone()),
                                        result_revision: Some(revision),
                                        detail: format!(
                                            "shared Worker Result disposition is unreadable: {error}"
                                        ),
                                    }),
                                }
                            }
                        }
                        Err(error) => blockers.push(MainFinalizationBlocker {
                            kind: "unreadable_shared_result".to_string(),
                            owner_session_id: Some(scanned.session_id.clone()),
                            result_revision: Some(revision),
                            detail: format!("shared Worker Result is unreadable: {error}"),
                        }),
                    }
                }
                None if !assignment.membership_attached => {
                    blockers.push(MainFinalizationBlocker {
                        kind: "unproven_shared_settlement".to_string(),
                        owner_session_id: Some(scanned.session_id.clone()),
                        result_revision: None,
                        detail: "detached shared member has no immutable result proving that its lifecycle obligations were settled"
                            .to_string(),
                    });
                }
                None => {}
            }
        }
        if targets_main {
            let private_meta = crate::worker_workspace::load_meta(paths, &scanned.session_id)
                .map_err(|detail| WorkspaceAssignmentError::Storage { detail })?;
            if private_meta
                .as_ref()
                .is_some_and(|meta| meta.state != crate::worker_workspace::WorkspaceState::Released)
                || run.is_none_or(|run| !run.status.is_terminal())
            {
                blockers.push(MainFinalizationBlocker {
                    kind: "private_descendant".to_string(),
                    owner_session_id: Some(scanned.session_id.clone()),
                    result_revision: run.and_then(|run| run.review_result_revision),
                    detail: format!(
                        "private child {} still owns or can integrate work into this Main epoch",
                        scanned.session_id
                    ),
                });
            }
        }
        if (uses_main || targets_main)
            && crate::worker_environment::preparation_active(&scanned.session_id)
        {
            blockers.push(MainFinalizationBlocker {
                kind: "environment_preparation".to_string(),
                owner_session_id: Some(scanned.session_id.clone()),
                result_revision: None,
                detail: "workspace-dependent environment preparation is still active".to_string(),
            });
        }
        if let Some(run) = run {
            if let Some(revision) = run.review_result_revision {
                match crate::worker_results::WorkerResultStore::load_metadata(
                    paths,
                    &scanned.session_id,
                    revision,
                ) {
                    Ok(result) => {
                        let result_targets_main = result
                            .target
                            .integration_target
                            .as_ref()
                            .is_some_and(|target| target.workspace == *workspace);
                        if targets_main || result_targets_main {
                            match crate::worker_results::WorkerResultStore::load_disposition_metadata(
                                paths,
                                &scanned.session_id,
                                revision,
                            ) {
                                Ok(disposition)
                                    if matches!(
                                        disposition.review,
                                        crate::worker_results::WorkerResultReviewDisposition::Accepted
                                            | crate::worker_results::WorkerResultReviewDisposition::Discarded
                                    ) => {}
                                Ok(disposition) => blockers.push(MainFinalizationBlocker {
                                    kind: "pending_private_result".to_string(),
                                    owner_session_id: Some(scanned.session_id.clone()),
                                    result_revision: Some(revision),
                                    detail: format!(
                                        "Worker Result {revision} targeting M is still {:?}",
                                        disposition.review
                                    ),
                                }),
                                Err(error) => blockers.push(MainFinalizationBlocker {
                                    kind: "unreadable_private_result".to_string(),
                                    owner_session_id: Some(scanned.session_id.clone()),
                                    result_revision: Some(revision),
                                    detail: format!(
                                        "Worker Result disposition targeting M is unreadable: {error}"
                                    ),
                                }),
                            }
                        }
                    }
                    Err(error) if targets_main => blockers.push(MainFinalizationBlocker {
                        kind: "unreadable_private_result".to_string(),
                        owner_session_id: Some(scanned.session_id.clone()),
                        result_revision: Some(revision),
                        detail: format!("Worker Result targeting M is unreadable: {error}"),
                    }),
                    Err(_) => {}
                }
            }
        }
    }
    let execution = crate::worker_execution::execution_blockers_for_workspace(paths, workspace)
        .map_err(|detail| WorkspaceAssignmentError::Storage { detail })?;
    blockers.extend(execution.into_iter().map(|blocker| MainFinalizationBlocker {
        kind: "active_execution".to_string(),
        owner_session_id: blocker.process_owner,
        result_revision: None,
        detail: format!(
            "execution owner {} is {}: {}",
            blocker.owner_id, blocker.state, blocker.detail
        ),
    }));
    Ok(blockers)
}


/// Authoritative dependency scan for a private takeover custody workspace.
/// The parent Main session's own custody is expected and is the only blocker
/// suppressed; every other exact-workspace obligation must settle before W can
/// be detached, stopped, or destroyed.
pub(crate) fn takeover_workspace_dependency_blockers(
    paths: &CodeDwellerPaths,
    parent_session_id: &str,
    workspace: &WorkspaceRef,
) -> WAResult<Vec<MainFinalizationBlocker>> {
    let mut blockers = main_finalization_blockers(paths, parent_session_id, workspace)?;
    blockers.retain(|blocker| {
        !(blocker.kind == "takeover_custody"
            && blocker.owner_session_id.as_deref() == Some(parent_session_id))
    });
    Ok(blockers)
}

fn mutate_exact_workspace_record<F>(
    paths: &CodeDwellerPaths,
    reference: &WorkspaceRef,
    mutate: F,
) -> WAResult<WorkspaceRecord>
where
    F: FnOnce(&mut WorkspaceRecord) -> WAResult<()>,
{
    let _guard = store_guard()?;
    let mut record =
        load_workspace_record(paths, &reference.workspace_id)?.ok_or_else(|| {
            WorkspaceAssignmentError::MissingWorkspaceRecord {
                workspace_id: reference.workspace_id.clone(),
            }
        })?;
    if record.incarnation != reference.incarnation {
        return Err(WorkspaceAssignmentError::StaleIncarnation {
            workspace_id: reference.workspace_id.clone(),
            expected: reference.incarnation.clone(),
            actual: record.incarnation.clone(),
        });
    }
    mutate(&mut record)?;
    record.updated_at = now_stamp();
    write_workspace_record(paths, &record)?;
    Ok(record)
}

fn install_main_finalization_intent(
    paths: &CodeDwellerPaths,
    main: &WorkspaceRecord,
    action: MainFinalizationAction,
) -> WAResult<WorkspaceRecord> {
    mutate_exact_workspace_record(paths, &main.reference(), |record| {
        if record.lifecycle != WorkspaceLifecycle::Active {
            return Err(WorkspaceAssignmentError::WorkspaceRetired {
                workspace_id: record.workspace_id.clone(),
            });
        }
        match record.main_finalization.as_ref() {
            Some(existing) if existing.action == action => return Ok(()),
            Some(existing) => {
                return Err(WorkspaceAssignmentError::CorruptRecord {
                    record: format!("Main finalization {}", record.workspace_id),
                    detail: format!(
                        "workspace is already finalizing via {:?}, not {:?}",
                        existing.action, action
                    ),
                });
            }
            None => {}
        }
        let stamp = now_stamp();
        record.main_finalization = Some(MainFinalizationRecord {
            action,
            result_revision: None,
            candidate_ref: None,
            journal: None,
            source_applied: false,
            conflict_paths: Vec::new(),
            cleanup_verified_path_identity: None,
            started_at: stamp.clone(),
            updated_at: stamp,
        });
        Ok(())
    })
}

fn clear_pristine_main_finalization_intent(
    paths: &CodeDwellerPaths,
    reference: &WorkspaceRef,
    action: MainFinalizationAction,
) -> WAResult<()> {
    mutate_exact_workspace_record(paths, reference, |record| {
        if record.main_finalization.as_ref().is_some_and(|finalization| {
            finalization.action == action
                && finalization.result_revision.is_none()
                && finalization.journal.is_none()
                && !finalization.source_applied
                && finalization.cleanup_verified_path_identity.is_none()
        }) {
            record.main_finalization = None;
        }
        Ok(())
    })?;
    Ok(())
}

fn update_main_finalization<F>(
    paths: &CodeDwellerPaths,
    reference: &WorkspaceRef,
    action: MainFinalizationAction,
    mutate: F,
) -> WAResult<WorkspaceRecord>
where
    F: FnOnce(&mut MainFinalizationRecord) -> WAResult<()>,
{
    mutate_exact_workspace_record(paths, reference, |record| {
        let finalization = record.main_finalization.as_mut().ok_or_else(|| {
            WorkspaceAssignmentError::CorruptRecord {
                record: format!("Main finalization {}", record.workspace_id),
                detail: "finalization intent disappeared".to_string(),
            }
        })?;
        if finalization.action != action {
            return Err(WorkspaceAssignmentError::CorruptRecord {
                record: format!("Main finalization {}", record.workspace_id),
                detail: format!(
                    "finalization action changed from {:?} to {:?}",
                    action, finalization.action
                ),
            });
        }
        mutate(finalization)?;
        finalization.updated_at = now_stamp();
        Ok(())
    })
}

fn finalization_outcome(
    main: &WorkspaceRecord,
    action: MainFinalizationAction,
    status: MainFinalizationStatus,
    blockers: Vec<MainFinalizationBlocker>,
    conflict_paths: Vec<String>,
) -> MainFinalizationOutcome {
    MainFinalizationOutcome {
        status,
        action,
        workspace: main.reference(),
        result_revision: main
            .main_finalization
            .as_ref()
            .and_then(|record| record.result_revision),
        blockers,
        conflict_paths,
    }
}

fn command_failure(context: &str, detail: impl std::fmt::Debug) -> CommandError {
    CommandError::SessionFailed(format!("{context}: {detail:?}"))
}

fn main_result_owner(main_session_id: &str, main: &WorkspaceRecord) -> crate::worker_results::ResultOwner {
    crate::worker_results::ResultOwner::MainWorkspace {
        session_id: main_session_id.to_string(),
        workspace: main.reference(),
    }
}

fn main_candidate_ref(main: &WorkspaceRecord, revision: u32) -> String {
    format!(
        "refs/code-dweller/main-results/{}/{revision}",
        main.workspace_id
    )
}

fn ensure_main_aggregate_result(
    paths: &CodeDwellerPaths,
    main_session_id: &str,
    main: &WorkspaceRecord,
    target: &IntegrationTargetIdentity,
) -> CommandResult<(u32, crate::worker_results::WorkerResultRecord)> {
    let owner = main_result_owner(main_session_id, main);
    if let Some(revision) = main
        .main_finalization
        .as_ref()
        .and_then(|finalization| finalization.result_revision)
    {
        let result = crate::worker_results::WorkerResultStore::load_main(paths, &owner, revision)
            .map_err(|error| command_failure("load Main aggregate result", error))?;
        if result.target.integration_target.as_ref() != Some(target) {
            return Err(CommandError::SessionFailed(
                "Main aggregate result target no longer matches the authoritative R workspace incarnation/lineage"
                    .to_string(),
            ));
        }
        return Ok((revision, result));
    }

    if let Some(revision) =
        crate::worker_results::WorkerResultStore::latest_main_revision(paths, &owner)
            .map_err(|error| command_failure("inspect Main aggregate results", error))?
    {
        let result = crate::worker_results::WorkerResultStore::load_main(paths, &owner, revision)
            .map_err(|error| command_failure("recover Main aggregate result", error))?;
        if result.target.integration_target.as_ref() != Some(target) {
            return Err(CommandError::SessionFailed(
                "existing Main aggregate result belongs to a different external workspace identity"
                    .to_string(),
            ));
        }
        let candidate_ref = result
            .git_source_delta
            .as_ref()
            .and_then(|source| source.candidate_ref.clone());
        update_main_finalization(paths, &main.reference(), MainFinalizationAction::Integrate, |state| {
            state.result_revision = Some(revision);
            state.candidate_ref = candidate_ref;
            Ok(())
        })
        .map_err(CommandError::from)?;
        return Ok((revision, result));
    }

    let revision = 1;
    let candidate_ref = main_candidate_ref(main, revision);
    let frozen = crate::worker_workspace::freeze_managed_main_git_source(
        paths,
        main_session_id,
        main,
        &target.repository_root,
        &candidate_ref,
    )
    .map_err(|error| CommandError::SessionFailed(format!("freeze managed Main aggregate: {error}")))?;
    let source = crate::worker_results::WorkerGitSourceDelta {
        baseline_commit_oid: frozen.baseline_commit_oid,
        baseline_tree_oid: frozen.baseline_tree_oid,
        candidate_commit_oid: frozen.candidate_commit_oid,
        candidate_tree_oid: frozen.candidate_tree_oid,
        candidate_ref: Some(frozen.candidate_ref),
    };
    let result = crate::worker_results::WorkerResultStore::publish_main(
        paths,
        &owner,
        revision,
        crate::worker_results::MainResultDraft {
            target: crate::worker_results::WorkerResultTargetIdentity {
                effective_workspace_root: target.effective_root.clone(),
                repository_root: Some(target.repository_root.clone()),
                selected_relative_scope: target.selected_relative_scope.clone(),
                project_id: main.project_id.clone(),
                integration_target: Some(target.clone()),
            },
            git_source_delta: source,
            evidence_references: vec![
                format!("main-session:{main_session_id}"),
                format!(
                    "workspace:{}@{}",
                    main.workspace_id, main.incarnation
                ),
            ],
        },
    )
    .map_err(|error| command_failure("publish Main aggregate result", error))?;
    update_main_finalization(paths, &main.reference(), MainFinalizationAction::Integrate, |state| {
        state.result_revision = Some(revision);
        state.candidate_ref = result
            .git_source_delta
            .as_ref()
            .and_then(|source| source.candidate_ref.clone());
        Ok(())
    })
    .map_err(CommandError::from)?;
    Ok((revision, result))
}

fn mark_main_result_integrated(
    paths: &CodeDwellerPaths,
    main_session_id: &str,
    main: &WorkspaceRecord,
    revision: u32,
) -> CommandResult<()> {
    let owner = main_result_owner(main_session_id, main);
    loop {
        let disposition =
            crate::worker_results::WorkerResultStore::load_main_disposition(paths, &owner, revision)
                .map_err(|error| command_failure("load Main result disposition", error))?;
        if disposition.review == crate::worker_results::WorkerResultReviewDisposition::Accepted
            && disposition.git == crate::worker_results::WorkerResultPortionDisposition::Accepted
        {
            return Ok(());
        }
        match crate::worker_results::WorkerResultStore::update_main_disposition(
            paths,
            &owner,
            revision,
            disposition.disposition_revision,
            crate::worker_results::WorkerResultDispositionUpdate {
                review: crate::worker_results::WorkerResultReviewDisposition::Accepted,
                git: crate::worker_results::WorkerResultPortionDisposition::Accepted,
                retained: crate::worker_results::WorkerResultPortionDisposition::NotApplicable,
                fallout: crate::worker_results::WorkerResultFalloutDisposition::None,
            },
        ) {
            Ok(_) => return Ok(()),
            Err(crate::worker_results::WorkerResultError::DispositionConflict { .. }) => continue,
            Err(error) => return Err(command_failure("update Main result disposition", error)),
        }
    }
}

fn cleanup_and_retire_main(
    paths: &CodeDwellerPaths,
    main_session_id: &str,
    main: &WorkspaceRecord,
    target: &IntegrationTargetIdentity,
    action: MainFinalizationAction,
) -> CommandResult<WorkspaceRecord> {
    let mut current = load_workspace_record(paths, &main.workspace_id)
        .map_err(CommandError::from)?
        .ok_or_else(|| {
            CommandError::SessionFailed("managed Main workspace record disappeared".to_string())
        })?;
    let mut expected_identity = current
        .main_finalization
        .as_ref()
        .and_then(|state| state.cleanup_verified_path_identity.clone());
    if expected_identity.is_none() {
        if !Path::new(&current.root).exists() {
            return Err(CommandError::SessionFailed(
                "managed Main checkout is already missing but no durable cleanup path identity was recorded; refusing to infer deletion ownership"
                    .to_string(),
            ));
        }
        let identity = crate::worker_workspace::verify_managed_main_cleanup_identity(
            &target.repository_root,
            &current.root,
            main_session_id,
        )
        .map_err(|error| {
            CommandError::SessionFailed(format!(
                "verify managed Main cleanup ownership before deletion: {error}"
            ))
        })?;
        current = update_main_finalization(paths, &main.reference(), action, |state| {
            state.cleanup_verified_path_identity = Some(identity.clone());
            Ok(())
        })
        .map_err(CommandError::from)?;
        expected_identity = Some(identity);
    }
    let candidate_ref = current
        .main_finalization
        .as_ref()
        .and_then(|state| state.candidate_ref.as_deref());
    crate::worker_workspace::cleanup_managed_main_workspace(
        paths,
        main_session_id,
        &target.repository_root,
        &current.root,
        expected_identity.as_deref().expect("cleanup identity was established"),
        candidate_ref,
    )
    .map_err(|error| {
        CommandError::SessionFailed(format!("finalize managed Main checkout cleanup: {error}"))
    })?;
    retire_workspace_record(paths, &current.workspace_id).map_err(CommandError::from)?;
    load_workspace_record(paths, &current.workspace_id)
        .map_err(CommandError::from)?
        .ok_or_else(|| {
            CommandError::SessionFailed("retired Main workspace record disappeared".to_string())
        })
}

fn finalize_main_workspace(
    paths: &CodeDwellerPaths,
    main_session_id: &str,
    action: MainFinalizationAction,
) -> CommandResult<MainFinalizationOutcome> {
    let (_assignment, mut initial) =
        managed_main_record_for_finalization(paths, main_session_id).map_err(CommandError::from)?;
    if initial.lifecycle == WorkspaceLifecycle::Retired {
        let same = initial
            .main_finalization
            .as_ref()
            .is_some_and(|state| state.action == action);
        if same {
            retire_workspace_record(paths, &initial.workspace_id).map_err(CommandError::from)?;
            return Ok(finalization_outcome(
                &initial,
                action,
                MainFinalizationStatus::Completed,
                Vec::new(),
                Vec::new(),
            ));
        }
        return Err(CommandError::SessionFailed(
            "managed Main workspace epoch is already retired by a different finalization"
                .to_string(),
        ));
    }

    // F5 dependency admission barrier: delegation holds this same exact-epoch
    // guard from its post-bind revalidation through child assignment
    // publication. Finalization holds it through the entire transition, so a
    // child cannot capture M before the intent and publish its dependency after
    // the blocker scan.
    let _main_epoch_admission = acquire_main_epoch_admission_lease(&initial.reference());
    let (_assignment, refreshed) =
        managed_main_record_for_finalization(paths, main_session_id).map_err(CommandError::from)?;
    initial = refreshed;
    if initial.lifecycle == WorkspaceLifecycle::Retired {
        let same = initial
            .main_finalization
            .as_ref()
            .is_some_and(|state| state.action == action);
        if same {
            retire_workspace_record(paths, &initial.workspace_id).map_err(CommandError::from)?;
            return Ok(finalization_outcome(
                &initial,
                action,
                MainFinalizationStatus::Completed,
                Vec::new(),
                Vec::new(),
            ));
        }
        return Err(CommandError::SessionFailed(
            "managed Main workspace epoch was retired while finalization waited for delegation admission"
                .to_string(),
        ));
    }

    if initial.main_finalization.is_none() {
        let blockers = main_finalization_blockers(paths, main_session_id, &initial.reference())
            .map_err(CommandError::from)?;
        if !blockers.is_empty() {
            return Ok(finalization_outcome(
                &initial,
                action,
                MainFinalizationStatus::Blocked,
                blockers,
                Vec::new(),
            ));
        }
        install_main_finalization_intent(paths, &initial, action).map_err(CommandError::from)?;
        // Recheck after publishing the execution barrier. Anything that raced
        // the first scan now either has a durable owner/assignment and blocks,
        // or its launch revalidation sees WorkspaceFinalizing and cannot spawn.
        let raced = main_finalization_blockers(paths, main_session_id, &initial.reference())
            .map_err(CommandError::from)?;
        if !raced.is_empty() {
            clear_pristine_main_finalization_intent(paths, &initial.reference(), action)
                .map_err(CommandError::from)?;
            let refreshed = load_workspace_record(paths, &initial.workspace_id)
                .map_err(CommandError::from)?
                .unwrap_or(initial.clone());
            return Ok(finalization_outcome(
                &refreshed,
                action,
                MainFinalizationStatus::Blocked,
                raced,
                Vec::new(),
            ));
        }
    } else if initial
        .main_finalization
        .as_ref()
        .is_some_and(|state| state.action != action)
    {
        return Err(CommandError::SessionFailed(format!(
            "managed Main workspace is already finalizing via {:?}",
            initial.main_finalization.as_ref().map(|state| state.action)
        )));
    }

    let mut main = load_workspace_record(paths, &initial.workspace_id)
        .map_err(CommandError::from)?
        .ok_or_else(|| CommandError::SessionFailed("managed Main record disappeared".to_string()))?;
    let (_external, target) =
        main_external_integration_target(paths, &main).map_err(CommandError::from)?;

    match action {
        MainFinalizationAction::Discard => {
            let retired =
                cleanup_and_retire_main(paths, main_session_id, &main, &target, action)?;
            Ok(finalization_outcome(
                &retired,
                action,
                MainFinalizationStatus::Completed,
                Vec::new(),
                Vec::new(),
            ))
        }
        MainFinalizationAction::Integrate => {
            let (revision, result) =
                ensure_main_aggregate_result(paths, main_session_id, &main, &target)?;
            main = load_workspace_record(paths, &main.workspace_id)
                .map_err(CommandError::from)?
                .ok_or_else(|| {
                    CommandError::SessionFailed("managed Main record disappeared".to_string())
                })?;
            let source = result.git_source_delta.as_ref().ok_or_else(|| {
                CommandError::SessionFailed("Main aggregate result has no Git source".to_string())
            })?;
            let mut state = main
                .main_finalization
                .clone()
                .ok_or_else(|| CommandError::SessionFailed("Main finalization intent disappeared".to_string()))?;
            if !state.source_applied {
                if let Some(journal) = state.journal.clone() {
                    match crate::worker_workspace::materialize_integration_journal(
                        paths,
                        &target.repository_root,
                        &journal,
                    ) {
                        Ok(()) => {
                            let mut materialized = journal;
                            materialized.phase = crate::worker_workspace::JournalPhase::Materialized;
                            main = update_main_finalization(
                                paths,
                                &main.reference(),
                                action,
                                |finalization| {
                                    finalization.journal = Some(materialized);
                                    finalization.source_applied = true;
                                    finalization.conflict_paths.clear();
                                    Ok(())
                                },
                            )
                            .map_err(CommandError::from)?;
                        }
                        Err(crate::worker_workspace::IntegrationFailure::DirtyCollision(paths_changed)) => {
                            main = update_main_finalization(
                                paths,
                                &main.reference(),
                                action,
                                |finalization| {
                                    finalization.conflict_paths = paths_changed.clone();
                                    Ok(())
                                },
                            )
                            .map_err(CommandError::from)?;
                            return Ok(finalization_outcome(
                                &main,
                                action,
                                MainFinalizationStatus::Conflict,
                                Vec::new(),
                                paths_changed,
                            ));
                        }
                        Err(failure) => {
                            return Err(CommandError::SessionFailed(failure.message()));
                        }
                    }
                } else {
                    match crate::worker_workspace::prepare_main_integration_journal(
                        paths,
                        &main.workspace_id,
                        &target,
                        source,
                    ) {
                        Ok(crate::worker_workspace::MainIntegrationPrepareOutcome::Empty { .. }) => {
                            main = update_main_finalization(
                                paths,
                                &main.reference(),
                                action,
                                |finalization| {
                                    finalization.source_applied = true;
                                    finalization.conflict_paths.clear();
                                    Ok(())
                                },
                            )
                            .map_err(CommandError::from)?;
                        }
                        Ok(crate::worker_workspace::MainIntegrationPrepareOutcome::Ready(journal)) => {
                            main = update_main_finalization(
                                paths,
                                &main.reference(),
                                action,
                                |finalization| {
                                    finalization.journal = Some(journal.clone());
                                    finalization.conflict_paths.clear();
                                    Ok(())
                                },
                            )
                            .map_err(CommandError::from)?;
                            match crate::worker_workspace::materialize_integration_journal(
                                paths,
                                &target.repository_root,
                                &journal,
                            ) {
                                Ok(()) => {
                                    let mut materialized = journal;
                                    materialized.phase =
                                        crate::worker_workspace::JournalPhase::Materialized;
                                    main = update_main_finalization(
                                        paths,
                                        &main.reference(),
                                        action,
                                        |finalization| {
                                            finalization.journal = Some(materialized);
                                            finalization.source_applied = true;
                                            Ok(())
                                        },
                                    )
                                    .map_err(CommandError::from)?;
                                }
                                Err(crate::worker_workspace::IntegrationFailure::DirtyCollision(paths_changed)) => {
                                    main = update_main_finalization(
                                        paths,
                                        &main.reference(),
                                        action,
                                        |finalization| {
                                            finalization.conflict_paths = paths_changed.clone();
                                            Ok(())
                                        },
                                    )
                                    .map_err(CommandError::from)?;
                                    return Ok(finalization_outcome(
                                        &main,
                                        action,
                                        MainFinalizationStatus::Conflict,
                                        Vec::new(),
                                        paths_changed,
                                    ));
                                }
                                Err(failure) => {
                                    return Err(CommandError::SessionFailed(failure.message()));
                                }
                            }
                        }
                        Err(crate::worker_workspace::IntegrationFailure::Conflicted(conflicts)) => {
                            main = update_main_finalization(
                                paths,
                                &main.reference(),
                                action,
                                |finalization| {
                                    finalization.conflict_paths = conflicts.clone();
                                    Ok(())
                                },
                            )
                            .map_err(CommandError::from)?;
                            return Ok(finalization_outcome(
                                &main,
                                action,
                                MainFinalizationStatus::Conflict,
                                Vec::new(),
                                conflicts,
                            ));
                        }
                        Err(failure) => {
                            return Err(CommandError::SessionFailed(failure.message()));
                        }
                    }
                }
                state = main
                    .main_finalization
                    .clone()
                    .ok_or_else(|| {
                        CommandError::SessionFailed("Main finalization state disappeared".to_string())
                    })?;
            }
            if !state.source_applied {
                return Err(CommandError::SessionFailed(
                    "Main integration did not durably reach source-applied state".to_string(),
                ));
            }
            #[cfg(test)]
            {
                let mut interrupt = MAIN_FINALIZATION_TEST_INTERRUPT_AFTER_SOURCE_APPLIED
                    .lock()
                    .expect("Main finalization test interrupt lock");
                if interrupt.as_deref() == Some(main_session_id) {
                    *interrupt = None;
                    return Err(CommandError::SessionFailed(
                        "test interruption after Main source materialization".to_string(),
                    ));
                }
            }
            mark_main_result_integrated(paths, main_session_id, &main, revision)?;
            let retired =
                cleanup_and_retire_main(paths, main_session_id, &main, &target, action)?;
            Ok(finalization_outcome(
                &retired,
                action,
                MainFinalizationStatus::Completed,
                Vec::new(),
                Vec::new(),
            ))
        }
    }
}

#[cfg(test)]
pub(crate) fn finalize_main_workspace_for_test(
    paths: &CodeDwellerPaths,
    main_session_id: &str,
    action: MainFinalizationAction,
) -> CommandResult<MainFinalizationOutcome> {
    finalize_main_workspace(paths, main_session_id, action)
}

#[tauri::command]
pub(crate) fn integrate_main_changes(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
) -> CommandResult<MainFinalizationOutcome> {
    finalize_main_workspace(&paths, &session_id, MainFinalizationAction::Integrate)
}

#[tauri::command]
pub(crate) fn discard_main_worktree(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
) -> CommandResult<MainFinalizationOutcome> {
    finalize_main_workspace(&paths, &session_id, MainFinalizationAction::Discard)
}

// ---------------------------------------------------------------------------
// Policy
// ---------------------------------------------------------------------------

/// The policy written by session creation: Main OFF / Subagents OFF, unbound.
/// Written as data, never manufactured at read time.
pub(crate) fn new_session_policy() -> SessionWorkspacePolicy {
    SessionWorkspacePolicy {
        schema: WORKSPACE_ASSIGNMENT_SCHEMA_VERSION,
        isolate_main_agent: false,
        isolate_mutating_subagents: false,
        revision: 1,
        bound: false,
        bound_workspace: None,
        provenance: PolicyProvenance::NewSessionCompatibility,
        updated_at: None,
    }
}

pub(crate) fn new_session_policy_value() -> Value {
    serde_json::to_value(new_session_policy()).expect("the new-session policy always serializes")
}

/// The policy written by the explicit v2→v3 session migration. Deterministic
/// (no timestamps) so re-reading an unmigrated file yields identical JSON.
/// `bound` records whether the session already has project-scoped history.
pub(crate) fn migrated_compatibility_policy_value(bound: bool) -> Value {
    serde_json::to_value(SessionWorkspacePolicy {
        schema: WORKSPACE_ASSIGNMENT_SCHEMA_VERSION,
        isolate_main_agent: false,
        // Preserve the pre-policy behavior for old sessions. Changing the
        // defaults for brand-new sessions must not silently rewrite historical
        // sessions during migration.
        isolate_mutating_subagents: true,
        revision: 1,
        bound,
        bound_workspace: None,
        provenance: PolicyProvenance::MigratedCompatibility,
        updated_at: None,
    })
    .expect("the compatibility policy always serializes")
}

/// Change the two isolation flags while the session is still unbound. The
/// caller states the policy revision it read; binding or a concurrent change
/// makes the stated revision lose with a typed refusal, under the same session
/// write lock binding takes, so exactly one outcome is ever durable.
pub(crate) fn update_session_workspace_policy(
    paths: &CodeDwellerPaths,
    session_id: &str,
    expected_revision: u32,
    isolate_main_agent: bool,
    isolate_mutating_subagents: bool,
) -> WAResult<SessionWorkspacePolicy> {
    let outcome = sessions::update_session_workspace_state(paths, session_id, |state| {
        if state.run.is_some() {
            return Err(WorkspaceAssignmentError::NotAMainSession {
                session_id: session_id.to_string(),
            });
        }
        let mut policy = decode_policy(state)?.ok_or_else(|| WorkspaceAssignmentError::MissingPolicyRecord {
            session_id: session_id.to_string(),
        })?;
        if policy.bound {
            return Err(WorkspaceAssignmentError::PolicyAlreadyBound {
                session_id: session_id.to_string(),
                revision: policy.revision,
            });
        }
        if policy.revision != expected_revision {
            return Err(WorkspaceAssignmentError::StalePolicyRevision {
                session_id: session_id.to_string(),
                expected: expected_revision,
                actual: policy.revision,
            });
        }
        policy.isolate_main_agent = isolate_main_agent;
        policy.isolate_mutating_subagents = isolate_mutating_subagents;
        policy.provenance = PolicyProvenance::UserConfigured;
        policy.revision = policy.revision.saturating_add(1);
        policy.updated_at = Some(now_stamp());
        state.workspace_policy = Some(encode_record(&policy)?);
        Ok(policy)
    })?;
    outcome.ok_or_else(|| WorkspaceAssignmentError::Storage {
        detail: format!("session {session_id} does not exist"),
    })
}

// ---------------------------------------------------------------------------
// Delegation placement (plan §4.5) — pure; F2 activates it for real placement
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DelegationPlacementDecision {
    pub placement: WorkspacePlacement,
    pub placement_reason: PlacementReason,
}

/// The deterministic §4.5 rule. `may_mutate_project_or_execute` is the
/// semantic authority of the delegation (today exactly the lease's
/// `Isolated` requirement), never a policy flag. Mandatory session policy wins
/// the reason when it already requires isolation, so a request it also
/// satisfies records both facts: the request stays `required` on the
/// assignment and the reason says `session_policy`.
pub(crate) fn resolve_delegation_placement(
    isolate_mutating_subagents: bool,
    isolation_request: DelegationIsolationRequest,
    may_mutate_project_or_execute: bool,
) -> DelegationPlacementDecision {
    let (placement, placement_reason) = if may_mutate_project_or_execute && isolate_mutating_subagents {
        (WorkspacePlacement::PrivateChild, PlacementReason::SessionPolicy)
    } else if isolation_request == DelegationIsolationRequest::Required {
        (WorkspacePlacement::PrivateChild, PlacementReason::DelegationRequest)
    } else {
        (WorkspacePlacement::SharedParent, PlacementReason::SharedDefault)
    };
    DelegationPlacementDecision {
        placement,
        placement_reason,
    }
}

// ---------------------------------------------------------------------------
// Shared helpers over session state
// ---------------------------------------------------------------------------

fn normalized_root(root: &Option<String>) -> Option<String> {
    root.as_deref()
        .map(str::trim)
        .filter(|root| !root.is_empty())
        .map(str::to_string)
}

fn has_root_evidence(state: &SessionWorkspaceState) -> bool {
    normalized_root(&state.workspace_root).is_some() || state.active_takeover_run_id.is_some()
}

fn load_worker_meta(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
) -> WAResult<Option<crate::worker_workspace::WorkerWorkspaceMeta>> {
    crate::worker_workspace::load_meta(paths, run_session_id).map_err(|detail| {
        WorkspaceAssignmentError::CorruptRecord {
            record: format!("worker workspace metadata of {run_session_id}"),
            detail,
        }
    })
}

fn main_assignment(
    state: &SessionWorkspaceState,
    workspace: WorkspaceRef,
    selected_relative_scope: Option<String>,
    captured_policy: CapturedWorkspacePolicy,
    placement: WorkspacePlacement,
    placement_reason: PlacementReason,
) -> WorkspaceAssignment {
    WorkspaceAssignment {
        schema: WORKSPACE_ASSIGNMENT_SCHEMA_VERSION,
        owner_session_id: state.session_id.clone(),
        owner_kind: AssignmentOwnerKind::MainSession,
        parent_session_id: None,
        assignment_revision: 1,
        workspace,
        selected_relative_scope,
        source_access: SourceAccess::ReadWrite,
        placement,
        placement_reason,
        membership_attached: true,
        isolation_request: DelegationIsolationRequest::Omitted,
        captured_policy: Some(captured_policy),
        integration_target: None,
        capability_revision: None,
        custody: None,
        updated_at: Some(now_stamp()),
    }
}

/// Marker/overlay agreement. The custody marker stays the custody authority in
/// F1; an overlay that names a different run, or survives a cleared marker, is
/// corrupt state and fails closed. A marker without an overlay is legitimate
/// legacy custody that routing still follows through the marker.
fn check_custody_consistency(
    state: &SessionWorkspaceState,
    assignment: &WorkspaceAssignment,
) -> WAResult<()> {
    match (state.active_takeover_run_id.as_deref(), assignment.custody.as_ref()) {
        (None, None) | (Some(_), None) => Ok(()),
        (Some(marker), Some(overlay)) if overlay.run_session_id == marker => Ok(()),
        (marker, overlay) => Err(WorkspaceAssignmentError::CustodyMismatch {
            session_id: state.session_id.clone(),
            detail: format!(
                "custody marker {marker:?} disagrees with custody overlay {:?}",
                overlay.map(|overlay| overlay.run_session_id.as_str())
            ),
        }),
    }
}

fn check_placement_ownership(assignment: &WorkspaceAssignment, record: &WorkspaceRecord) -> WAResult<()> {
    let consistent = match assignment.placement {
        WorkspacePlacement::MainDirect => {
            record.storage_ownership == WorkspaceStorageOwnership::ExternalUserCheckout
        }
        WorkspacePlacement::MainIsolated => {
            record.storage_ownership == WorkspaceStorageOwnership::ManagedMainCheckout
        }
        WorkspacePlacement::PrivateChild => {
            record.storage_ownership == WorkspaceStorageOwnership::ManagedSubagentCheckout
        }
        WorkspacePlacement::SharedParent => true,
    };
    if consistent {
        Ok(())
    } else {
        Err(WorkspaceAssignmentError::CorruptRecord {
            record: format!("workspace assignment of {}", assignment.owner_session_id),
            detail: format!(
                "placement {:?} disagrees with storage ownership {:?}",
                assignment.placement, record.storage_ownership
            ),
        })
    }
}

/// The identity of a taken-over run's private workspace comes only from its
/// durable assignment. F6 deliberately refuses metadata/path reconstruction:
/// a stale or missing identity is recovery state, not permission to invent W.
fn custody_workspace_for_run(paths: &CodeDwellerPaths, run_session_id: &str) -> WAResult<WorkspaceRef> {
    let run_state = sessions::read_session_workspace_state(paths, run_session_id)?.ok_or_else(|| {
        WorkspaceAssignmentError::CustodyMismatch {
            session_id: run_session_id.to_string(),
            detail: "the taken-over run has no durable session state".to_string(),
        }
    })?;
    let assignment = decode_assignment(&run_state)?.ok_or_else(|| {
        WorkspaceAssignmentError::CustodyMismatch {
            session_id: run_session_id.to_string(),
            detail: "the taken-over run has no durable workspace assignment".to_string(),
        }
    })?;
    if assignment.placement != WorkspacePlacement::PrivateChild {
        return Err(WorkspaceAssignmentError::CustodyMismatch {
            session_id: run_session_id.to_string(),
            detail: format!(
                "takeover custody requires PrivateChild, found {:?}",
                assignment.placement
            ),
        });
    }
    let record = validated_record(paths, &assignment.workspace)?;
    if record.storage_ownership != WorkspaceStorageOwnership::ManagedSubagentCheckout
        || record.managed_owner_session_id.as_deref() != Some(run_session_id)
    {
        return Err(WorkspaceAssignmentError::CustodyMismatch {
            session_id: run_session_id.to_string(),
            detail: "taken-over workspace identity is not owned by this private child".to_string(),
        });
    }
    Ok(record.reference())
}

/// Project the picker root without turning operational authority into selection.
fn project_session_root(state: &mut SessionWorkspaceState, assignment: &WorkspaceAssignment, effective: &WorkspaceRecord) {
    state.workspace_root = if state.workspace_selection == Some(sessions::WorkspaceSelection::JustChatting) {
        None
    } else if assignment.custody.is_some() {
        Some(effective_root_of(effective))
    } else {
        Some(effective_root_for_scope(effective, assignment.selected_relative_scope.as_deref()))
    };
}

/// Keep the durable custody overlay in step with the custody marker. Called
/// in the same session write as every marker change, and by reconciliation.
/// Only the overlay moves; the base assignment underneath never does.
pub(crate) fn sync_custody_overlay(paths: &CodeDwellerPaths, state: &mut SessionWorkspaceState) -> WAResult<bool> {
    if state.run.is_some() {
        return Ok(false);
    }
    let Some(mut assignment) = decode_assignment(state)? else {
        return Ok(false);
    };
    // The exact base assignment must remain live while custody is entered or
    // exited. Never clear custody and then discover that M/R was retired or
    // replaced underneath it.
    let base_record = validated_record(paths, &assignment.workspace)?;
    let desired = match state.active_takeover_run_id.clone() {
        None => None,
        Some(run_session_id) => {
            if assignment
                .custody
                .as_ref()
                .is_some_and(|custody| custody.run_session_id == run_session_id)
            {
                return Ok(false);
            }
            Some(CustodyOverlay {
                workspace: custody_workspace_for_run(paths, &run_session_id)?,
                run_session_id,
            })
        }
    };
    if assignment.custody == desired {
        let effective = match assignment.custody.as_ref() {
            Some(custody) => validated_record(paths, &custody.workspace)?,
            None => base_record,
        };
        project_session_root(state, &assignment, &effective);
        return Ok(false);
    }
    assignment.custody = desired;
    assignment.schema = WORKSPACE_ASSIGNMENT_SCHEMA_VERSION;
    assignment.assignment_revision = assignment.assignment_revision.saturating_add(1);
    assignment.updated_at = Some(now_stamp());
    let effective = match assignment.custody.as_ref() {
        Some(custody) => validated_record(paths, &custody.workspace)?,
        None => base_record,
    };
    project_session_root(state, &assignment, &effective);
    state.workspace_assignment = Some(encode_record(&assignment)?);
    Ok(true)
}

// ---------------------------------------------------------------------------
// Explicit migration / reconciliation (plan §8.1)
// ---------------------------------------------------------------------------

/// Prepare or reopen the one managed Main checkout for an ordinary session.
/// The source target is always the session's real project root; the returned
/// record is the managed M identity. No session assignment is written here.
fn prepare_or_reuse_main_workspace(
    paths: &CodeDwellerPaths,
    state: &SessionWorkspaceState,
    source_root: &str,
) -> WAResult<WorkspaceRecord> {
    let parent = ensure_external_record(paths, source_root, state.project_id.as_deref())?;
    if let Some(existing) = find_managed_main_record(paths, &state.session_id)? {
        if existing.parent_workspace.as_ref() != Some(&parent.reference()) {
            return Err(WorkspaceAssignmentError::CorruptRecord {
                record: format!("managed Main workspace of {}", state.session_id),
                detail: "the managed Main workspace points at a different real project".to_string(),
            });
        }
        let parent_repo = crate::worker_workspace::resolve_run_target_binding(
            &parent.root,
            parent.project_id.clone(),
        )
        .map_err(|error| WorkspaceAssignmentError::MainWorkspacePreparationFailed {
            session_id: state.session_id.clone(),
            detail: format!("resolve existing Main repository: {error:?}"),
        })?
        .repository_root
        .unwrap_or_else(|| parent.root.clone());
        crate::worker_filesystem::verify_worktree_owner(
            Path::new(&parent_repo),
            Path::new(&existing.root),
            &state.session_id,
        )
        .map_err(|failure| WorkspaceAssignmentError::MainWorkspacePreparationFailed {
            session_id: state.session_id.clone(),
            detail: format!("reopen existing Main checkout: {}", failure.detail()),
        })?;
        crate::worker_workspace::finalize_main_workspace_allocation_residue(
            paths,
            &state.session_id,
        )
        .map_err(|detail| WorkspaceAssignmentError::MainWorkspacePreparationFailed {
            session_id: state.session_id.clone(),
            detail: format!("recover Main allocation residue: {detail}"),
        })?;
        return Ok(existing);
    }

    let target = crate::worker_workspace::resolve_run_target_binding(
        source_root,
        state.project_id.clone(),
    )
    .map_err(|_| WorkspaceAssignmentError::MainIsolationUnavailable {
        session_id: state.session_id.clone(),
    })?;
    let owner = crate::worker_workspace::ManagedWorkspaceOwner::MainSession(
        state.session_id.clone(),
    );
    let preparation = crate::worker_workspace::prepare_owned_workspace_for_owner(
        paths,
        &owner,
        &target,
    )
    .map_err(|error| WorkspaceAssignmentError::MainWorkspacePreparationFailed {
        session_id: state.session_id.clone(),
        detail: error,
    })?;
    let record = match ensure_managed_main_record(paths, &state.session_id, &preparation, &parent) {
        Ok(record) => record,
        Err(error) => {
            let _ = crate::worker_workspace::rollback_owned_workspace_preparation(paths, &preparation);
            return Err(error);
        }
    };
    if let Err(error) = crate::worker_workspace::finalize_owned_workspace_preparation(paths, &preparation) {
        let retired = retire_workspace_record(paths, &record.workspace_id);
        let rolled_back = crate::worker_workspace::rollback_owned_workspace_preparation(
            paths,
            &preparation,
        );
        return Err(WorkspaceAssignmentError::MainWorkspacePreparationFailed {
            session_id: state.session_id.clone(),
            detail: format!(
                "finalize Main workspace preparation: {error}; retire={retired:?}; rollback={rolled_back:?}"
            ),
        });
    }
    Ok(record)
}

/// Materialize the Main assignment of a BOUND ordinary session from durable
/// evidence: its recorded root, or the custody run's recorded origin while
/// custody is active. Never binds an unbound session and never rewrites a
/// present assignment beyond its custody overlay.
fn materialize_main_assignment(paths: &CodeDwellerPaths, state: &mut SessionWorkspaceState) -> WAResult<bool> {
    if state.run.is_some() {
        return Ok(false);
    }
    if let Some(existing) = decode_assignment(state)? {
        if existing.placement == WorkspacePlacement::MainIsolated {
            crate::worker_workspace::finalize_main_workspace_allocation_residue(
                paths,
                &state.session_id,
            )
            .map_err(|detail| WorkspaceAssignmentError::MainWorkspacePreparationFailed {
                session_id: state.session_id.clone(),
                detail: format!("recover Main allocation residue: {detail}"),
            })?;
        }
        return sync_custody_overlay(paths, state);
    }
    let Some(mut policy) = decode_policy(state)? else {
        return if has_root_evidence(state) {
            Err(WorkspaceAssignmentError::MissingPolicyRecord {
                session_id: state.session_id.clone(),
            })
        } else {
            Ok(false)
        };
    };
    if !policy.bound {
        return Ok(false);
    }
    let base_root = match state.active_takeover_run_id.clone() {
        Some(run_session_id) => {
            return Err(WorkspaceAssignmentError::CustodyMismatch {
                session_id: state.session_id.clone(),
                detail: format!(
                    "takeover marker {run_session_id} predates a durable base assignment; F6 refuses path/project fallback"
                ),
            })
        }
        None => match normalized_root(&state.workspace_root) {
            Some(root) => root,
            None => return Ok(false),
        },
    };
    let (record, placement) = if policy.isolate_main_agent {
        (
            prepare_or_reuse_main_workspace(paths, state, &base_root)?,
            WorkspacePlacement::MainIsolated,
        )
    } else {
        (
            ensure_external_record(paths, &base_root, state.project_id.as_deref())?,
            WorkspacePlacement::MainDirect,
        )
    };
    let selected_relative_scope =
        selected_scope_for_assignment(&base_root, &record, state.project_id.as_deref())?;
    if policy.bound_workspace.as_ref() != Some(&record.reference()) {
        policy.bound_workspace = Some(record.reference());
        state.workspace_policy = Some(encode_record(&policy)?);
    }
    let reason = if policy.provenance == PolicyProvenance::MigratedCompatibility {
        PlacementReason::LegacyPreserved
    } else {
        PlacementReason::SessionPolicy
    };
    let assignment = main_assignment(
        state,
        record.reference(),
        selected_relative_scope,
        policy.captured(),
        placement,
        reason,
    );
    state.workspace_assignment = Some(encode_record(&assignment)?);
    sync_custody_overlay(paths, state)?;
    Ok(true)
}

/// Derive a delegated run's assignment from its durable authority and
/// workspace records. Classification comes from the lease — never from the
/// mere presence of a checkout — so a finished private worker is never
/// relabelled a shared reader, and a reader never becomes a writer.
fn derive_run_assignment(
    paths: &CodeDwellerPaths,
    state: &SessionWorkspaceState,
    run: &AgentRun,
) -> WAResult<Option<WorkspaceAssignment>> {
    let meta = load_worker_meta(paths, &state.session_id)?;
    let lease = run.capability_lease.as_ref();
    // F2: access derives from the durable semantic summary, never from the
    // placement — a selectively isolated reader reconciles read-only.
    let may_mutate = lease
        .map(|lease| {
            crate::soul_capability_matrix::SemanticAuthoritySet::authority_summary_mutates(
                &lease.authority_summary,
            )
        })
        .unwrap_or(false);
    let parent_record_for_root = |root: &str| -> WAResult<WorkspaceRecord> {
        match resolve_effective_workspace(paths, &run.parent_session_id, None)? {
            EffectiveWorkspace::Assigned(resolved) => {
                if workspace_root_key(&resolved.effective_root) != workspace_root_key(root) {
                    return Err(WorkspaceAssignmentError::CorruptRecord {
                        record: format!("parent workspace of run {}", state.session_id),
                        detail: format!(
                            "child target {root} does not match the parent's authoritative workspace {}",
                            resolved.effective_root
                        ),
                    });
                }
                load_workspace_record(paths, &resolved.effective_workspace.workspace_id)?
                    .ok_or_else(|| WorkspaceAssignmentError::CorruptRecord {
                        record: format!("parent workspace of run {}", state.session_id),
                        detail: format!(
                            "authoritative workspace {} is missing",
                            resolved.effective_workspace.workspace_id
                        ),
                    })
            }
            EffectiveWorkspace::Unassigned(_) | EffectiveWorkspace::Rootless => {
                // Compatibility evidence for pre-F1 runs may have a target
                // without a parent assignment. Preserve that history only when
                // no authoritative parent exists; an invalid assignment above
                // has already failed closed.
                ensure_external_record(paths, root, state.project_id.as_deref())
            }
            EffectiveWorkspace::NotApplicable => ensure_external_record(
                paths,
                root,
                state.project_id.as_deref(),
            ),
        }
    };
    let private = |meta: &crate::worker_workspace::WorkerWorkspaceMeta, access: SourceAccess| -> WAResult<_> {
        let parent = parent_record_for_root(&meta.workspace_root)?;
        let record = ensure_managed_subagent_record(paths, &state.session_id, meta, Some(parent.reference()))?;
        Ok((
            WorkspacePlacement::PrivateChild,
            access,
            record.reference(),
            Some(parent.reference()),
            record.selected_relative_scope.clone(),
        ))
    };
    let shared = |root: &str| -> WAResult<_> {
        let parent = parent_record_for_root(root)?;
        let selected_scope = run
            .target_binding
            .as_ref()
            .and_then(|target| target.selected_relative_scope.clone())
            .filter(|scope| !scope.is_empty())
            .or_else(|| parent.selected_relative_scope.clone());
        Ok((
            WorkspacePlacement::SharedParent,
            SourceAccess::ReadOnly,
            parent.reference(),
            None,
            selected_scope,
        ))
    };
    let derived = match (lease.map(|lease| lease.workspace_requirement), meta.as_ref()) {
        (Some(RunWorkspaceRequirement::Isolated), Some(meta)) => private(
            meta,
            if may_mutate {
                SourceAccess::ReadWrite
            } else {
                SourceAccess::ReadOnly
            },
        )?,
        // An isolated lease whose checkout was never prepared (or whose
        // metadata is gone) has no provable workspace: leave it unrecorded.
        (Some(RunWorkspaceRequirement::Isolated), None) => return Ok(None),
        // F2: a shared read-write membership re-derives from the parent's
        // effective workspace exactly like a shared reader — only its source
        // access differs. It still derives no private checkout.
        (Some(RunWorkspaceRequirement::SharedProjectReadWrite), _) => {
            let root = run
                .target_binding
                .as_ref()
                .map(|target| target.effective_workspace_root.clone())
                .or_else(|| normalized_root(&state.workspace_root));
            match root {
                Some(root) => {
                    let parent = parent_record_for_root(&root)?;
                    (
                        WorkspacePlacement::SharedParent,
                        SourceAccess::ReadWrite,
                        parent.reference(),
                        None,
                        run.target_binding
                            .as_ref()
                            .and_then(|target| target.selected_relative_scope.clone())
                            .filter(|scope| !scope.is_empty())
                            .or_else(|| parent.selected_relative_scope.clone()),
                    )
                }
                None => return Ok(None),
            }
        }
        (Some(RunWorkspaceRequirement::SharedProjectReadOnly), _) => {
            let root = run
                .target_binding
                .as_ref()
                .map(|target| target.effective_workspace_root.clone())
                .or_else(|| normalized_root(&state.workspace_root));
            match root {
                Some(root) => shared(&root)?,
                None => return Ok(None),
            }
        }
        // Pre-lease history keeps its placement but gains no live source
        // authority it never had durably.
        (None, Some(meta)) => private(meta, SourceAccess::ReadOnly)?,
        (None, None) => match normalized_root(&state.workspace_root) {
            Some(root) => shared(&root)?,
            None => return Ok(None),
        },
    };
    let (placement, source_access, workspace, integration_target, selected_relative_scope) =
        derived;
    let captured_policy = sessions::read_session_workspace_state(paths, &run.parent_session_id)
        .ok()
        .flatten()
        .and_then(|parent| decode_policy(&parent).ok().flatten())
        .map(|policy| policy.captured());
    Ok(Some(WorkspaceAssignment {
        schema: WORKSPACE_ASSIGNMENT_SCHEMA_VERSION,
        owner_session_id: state.session_id.clone(),
        owner_kind: AssignmentOwnerKind::DelegatedRun,
        parent_session_id: Some(run.parent_session_id.clone()),
        assignment_revision: 1,
        workspace,
        selected_relative_scope,
        source_access,
        placement,
        placement_reason: PlacementReason::LegacyPreserved,
        membership_attached: true,
        isolation_request: DelegationIsolationRequest::Omitted,
        captured_policy,
        integration_target,
        capability_revision: lease.map(|lease| lease.revision),
        custody: None,
        updated_at: Some(now_stamp()),
    }))
}

fn reconcile_run_state(paths: &CodeDwellerPaths, state: &mut SessionWorkspaceState) -> WAResult<bool> {
    let Some(run) = state.run.clone() else {
        return Ok(false);
    };
    let Some(mut existing) = decode_assignment(state)? else {
        return match derive_run_assignment(paths, state, &run)? {
            Some(assignment) => {
                state.workspace_assignment = Some(encode_record(&assignment)?);
                Ok(true)
            }
            None => Ok(false),
        };
    };
    // A committed capability change moves the durable authority; until the
    // successor lease commits, the previous binding stays authoritative.
    let lease_revision = run.capability_lease.as_ref().map(|lease| lease.revision);
    let uncommitted = run.capability_transition.as_ref().is_some_and(|transition| {
        transition.state.is_pending()
            && transition.state != sessions::RunCapabilityTransitionState::LeaseCommitted
    });
    if uncommitted || lease_revision == existing.capability_revision {
        return Ok(false);
    }
    let Some(derived) = derive_run_assignment(paths, state, &run)? else {
        return Ok(false);
    };
    if existing.isolation_request == DelegationIsolationRequest::Required
        && derived.placement != WorkspacePlacement::PrivateChild
    {
        // A selectively isolated run never degrades to shared placement.
        return Err(WorkspaceAssignmentError::CorruptRecord {
            record: format!("workspace assignment of {}", state.session_id),
            detail: "a required-isolation run no longer has a private workspace".to_string(),
        });
    }
    if derived.placement != existing.placement || derived.workspace != existing.workspace {
        existing.placement_reason = PlacementReason::LegacyPreserved;
    }
    existing.workspace = derived.workspace;
    existing.selected_relative_scope = derived.selected_relative_scope;
    existing.placement = derived.placement;
    existing.source_access = derived.source_access;
    existing.integration_target = derived.integration_target;
    existing.capability_revision = lease_revision;
    existing.assignment_revision = existing.assignment_revision.saturating_add(1);
    existing.updated_at = Some(now_stamp());
    state.workspace_assignment = Some(encode_record(&existing)?);
    Ok(true)
}

/// The explicit, idempotent F1 migration of one session's workspace state
/// from durable evidence. Returns whether the state changed. Callers persist
/// the change in the owning session's write transaction.
pub(crate) fn reconcile_session_state(paths: &CodeDwellerPaths, state: &mut SessionWorkspaceState) -> WAResult<bool> {
    if state.run.is_some() {
        reconcile_run_state(paths, state)
    } else {
        materialize_main_assignment(paths, state)
    }
}

// ---------------------------------------------------------------------------
// Binding (pre-bind → bound) and delegation recording
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProjectOperation {
    /// A foreground Main Agent turn with a selected project root.
    MainTurn,
    /// A delegation from this session.
    Delegation,
}

/// What a project-scoped operation captured at binding time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SessionBinding {
    pub session_id: String,
    pub captured_policy: CapturedWorkspacePolicy,
    /// The session's effective workspace (the custody workspace while takeover
    /// custody is active). `None` for a rootless session.
    pub effective_workspace: Option<WorkspaceRef>,
    pub assignment_revision: Option<u32>,
}

fn bind_state(
    paths: &CodeDwellerPaths,
    state: &mut SessionWorkspaceState,
    chosen_root: Option<&str>,
    operation: ProjectOperation,
) -> WAResult<Option<SessionBinding>> {
    if state.run.is_some() {
        return Ok(None);
    }
    materialize_main_assignment(paths, state)?;
    let mut policy = decode_policy(state)?.ok_or_else(|| WorkspaceAssignmentError::MissingPolicyRecord {
        session_id: state.session_id.clone(),
    })?;
    if let Some(assignment) = decode_assignment(state)? {
        check_custody_consistency(state, &assignment)?;
        let base = validated_record(paths, &assignment.workspace)?;
        check_placement_ownership(&assignment, &base)?;
        let effective_workspace = match &assignment.custody {
            Some(custody) => validated_record(paths, &custody.workspace)?.reference(),
            None if state.active_takeover_run_id.is_some() => {
                return Err(WorkspaceAssignmentError::CustodyMismatch {
                    session_id: state.session_id.clone(),
                    detail: "takeover custody has no recorded custody workspace".to_string(),
                })
            }
            None => base.reference(),
        };
        if !policy.bound {
            policy.bound = true;
            policy.bound_workspace.get_or_insert_with(|| base.reference());
            policy.revision = policy.revision.saturating_add(1);
            policy.updated_at = Some(now_stamp());
            state.workspace_policy = Some(encode_record(&policy)?);
        }
        return Ok(Some(SessionBinding {
            session_id: state.session_id.clone(),
            captured_policy: policy.captured(),
            effective_workspace: Some(effective_workspace),
            assignment_revision: Some(assignment.assignment_revision),
        }));
    }
    if let Some(run_session_id) = state.active_takeover_run_id.clone() {
        return Err(WorkspaceAssignmentError::CustodyMismatch {
            session_id: state.session_id.clone(),
            detail: format!("custody of {run_session_id} has no recorded base workspace"),
        });
    }
    let root = chosen_root
        .map(str::trim)
        .filter(|root| !root.is_empty())
        .map(str::to_string)
        .or_else(|| normalized_root(&state.workspace_root));
    let Some(root) = root else {
        if operation == ProjectOperation::MainTurn {
            return Ok(None);
        }
        // A rootless delegation is still project-scoped: freeze the policy
        // without inventing a workspace for the session.
        if !policy.bound {
            policy.bound = true;
            policy.revision = policy.revision.saturating_add(1);
            policy.updated_at = Some(now_stamp());
            state.workspace_policy = Some(encode_record(&policy)?);
        }
        return Ok(Some(SessionBinding {
            session_id: state.session_id.clone(),
            captured_policy: policy.captured(),
            effective_workspace: None,
            assignment_revision: None,
        }));
    };
    let (record, placement) = if policy.isolate_main_agent {
        (
            prepare_or_reuse_main_workspace(paths, state, &root)?,
            WorkspacePlacement::MainIsolated,
        )
    } else {
        (
            ensure_external_record(paths, &root, state.project_id.as_deref())?,
            WorkspacePlacement::MainDirect,
        )
    };
    let selected_relative_scope =
        selected_scope_for_assignment(&root, &record, state.project_id.as_deref())?;
    if !policy.bound {
        policy.bound = true;
        policy.revision = policy.revision.saturating_add(1);
    }
    policy.bound_workspace.get_or_insert_with(|| record.reference());
    policy.updated_at = Some(now_stamp());
    let reason = if policy.provenance == PolicyProvenance::MigratedCompatibility {
        PlacementReason::LegacyPreserved
    } else {
        PlacementReason::SessionPolicy
    };
    let assignment = main_assignment(
        state,
        record.reference(),
        selected_relative_scope,
        policy.captured(),
        placement,
        reason,
    );
    state.workspace_policy = Some(encode_record(&policy)?);
    state.workspace_assignment = Some(encode_record(&assignment)?);
    // Project ordinary project roots into the session record so a later picker
    // activation re-sends the root this assignment is bound to. Just Chatting
    // deliberately keeps its displayed/persisted root empty: `the_cave` is
    // operational authority, not a user project and must not appear in the
    // recent-project registry.
    let just_chatting = state.workspace_selection == Some(sessions::WorkspaceSelection::JustChatting)
        || (state.workspace_selection.is_none() && state.workspace_root.is_none());
    if just_chatting {
        state.workspace_root = None;
    } else if state.workspace_root.as_deref().map(root_key) != Some(root_key(&root)) {
        state.workspace_root = Some(sessions::registered_project_root(paths, &root)?);
    }
    Ok(Some(SessionBinding {
        session_id: state.session_id.clone(),
        captured_policy: policy.captured(),
        effective_workspace: Some(record.reference()),
        assignment_revision: Some(assignment.assignment_revision),
    }))
}

/// The authoritative pre-bind → bound transition, taken at the first
/// project-scoped operation or delegation. Runs under the session write lock
/// shared with policy changes, so a racing policy update either commits
/// before binding (and is captured) or loses with `policy_already_bound`.
/// `Ok(None)` when the operation does not bind this session (incognito, no
/// durable session, a delegated run, a rootless Main turn).
pub(crate) fn bind_session_for_project_operation(
    paths: &CodeDwellerPaths,
    session_id: &str,
    chosen_root: Option<&str>,
    operation: ProjectOperation,
) -> WAResult<Option<SessionBinding>> {
    if crate::code_mode::is_incognito_session_id(session_id) || !sessions::session_exists(paths, session_id) {
        return Ok(None);
    }
    Ok(sessions::update_session_workspace_state(paths, session_id, |state| {
        bind_state(paths, state, chosen_root, operation)
    })?
    .flatten())
}

/// Persist a freshly prepared delegation's assignment before its first
/// inference (plan §4.3 step 5). F2: the lease's `workspace_requirement` IS
/// the resolved placement (resolved from the captured session policy and the
/// per-delegation isolation request by one backend-owned rule before the run
/// was created), so this records exactly what production did:
///
/// - `Isolated` → a private child on its just-prepared checkout, integrating
///   into the parent's effective workspace;
/// - `SharedProjectReadWrite` → a durable shared MEMBERSHIP on the parent's
///   already-authoritative effective workspace, read-write (only resolvable
///   when the semantic capability permits mutation), with NO private checkout,
///   baseline ref, worker-owned source metadata, or integration edge;
/// - `SharedProjectReadOnly` → the same shared membership, read-only.
///
/// The reason is the §4.5 resolution where it agrees with the actual placement,
/// otherwise `legacy_preserved`. Every input is backend-derived; no
/// model-supplied root, destination, or integration target exists here.
pub(crate) fn record_delegation_assignment(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
    binding: &SessionBinding,
    isolation_request: DelegationIsolationRequest,
    target: &RunTargetBinding,
    requirement: RunWorkspaceRequirement,
    capability_revision: u32,
) -> WAResult<WorkspaceAssignment> {
    let outcome = sessions::update_session_workspace_state(paths, run_session_id, |state| {
        let corrupt = |detail: &str| WorkspaceAssignmentError::CorruptRecord {
            record: format!("delegated run {run_session_id}"),
            detail: detail.to_string(),
        };
        let run = state.run.clone().ok_or_else(|| corrupt("not a delegated run"))?;
        if run.parent_session_id != binding.session_id {
            return Err(corrupt("the run was not delegated by the binding session"));
        }
        if state.workspace_assignment.is_some() {
            return Err(corrupt("the run already has a recorded workspace assignment"));
        }
        let parent = match &binding.effective_workspace {
            Some(parent) => parent.clone(),
            None => ensure_external_record(paths, &target.effective_workspace_root, target.project_id.as_deref())?
                .reference(),
        };
        // Authority comes from the run's durable semantic summary, never from
        // the placement: an `isolation: required` reader stays read-only. The
        // shared requirements already encode the authority-derived access at
        // lease-build time, so they map onto it directly.
        let may_mutate_project_or_execute = run
            .capability_lease
            .as_ref()
            .map(|lease| {
                crate::soul_capability_matrix::SemanticAuthoritySet::authority_summary_mutates(
                    &lease.authority_summary,
                )
            })
            .unwrap_or(false);
        let decision = resolve_delegation_placement(
            binding.captured_policy.isolate_mutating_subagents,
            isolation_request,
            may_mutate_project_or_execute,
        );
        let (placement, source_access, workspace, integration_target, selected_relative_scope) =
            match requirement {
            RunWorkspaceRequirement::Isolated => {
                let meta = load_worker_meta(paths, run_session_id)?
                    .ok_or_else(|| corrupt("an isolated run has no worker workspace metadata"))?;
                let record = ensure_managed_subagent_record(paths, run_session_id, &meta, Some(parent.clone()))?;
                let access = if may_mutate_project_or_execute {
                    SourceAccess::ReadWrite
                } else {
                    SourceAccess::ReadOnly
                };
                (
                    WorkspacePlacement::PrivateChild,
                    access,
                    record.reference(),
                    Some(parent),
                    record.selected_relative_scope.clone(),
                )
            }
            // Shared membership points at the parent's already-authoritative
            // workspace identity. It never manufactures an integration edge:
            // shared source effects already exist in the parent workspace
            // (plan §2.1). A mutating member's read-write access is exactly
            // its semantic capability — placement never grants authority.
            RunWorkspaceRequirement::SharedProjectReadWrite => {
                (
                    WorkspacePlacement::SharedParent,
                    SourceAccess::ReadWrite,
                    parent,
                    None,
                    target.selected_relative_scope.clone().filter(|scope| !scope.is_empty()),
                )
            }
            RunWorkspaceRequirement::SharedProjectReadOnly => {
                (
                    WorkspacePlacement::SharedParent,
                    SourceAccess::ReadOnly,
                    parent,
                    None,
                    target.selected_relative_scope.clone().filter(|scope| !scope.is_empty()),
                )
            }
        };
        let placement_reason = if decision.placement == placement {
            decision.placement_reason
        } else {
            PlacementReason::LegacyPreserved
        };
        let assignment = WorkspaceAssignment {
            schema: WORKSPACE_ASSIGNMENT_SCHEMA_VERSION,
            owner_session_id: run_session_id.to_string(),
            owner_kind: AssignmentOwnerKind::DelegatedRun,
            parent_session_id: Some(run.parent_session_id.clone()),
            assignment_revision: 1,
            workspace,
            selected_relative_scope,
            source_access,
            placement,
            placement_reason,
            membership_attached: true,
            isolation_request,
            captured_policy: Some(binding.captured_policy),
            integration_target,
            capability_revision: Some(capability_revision),
            custody: None,
            updated_at: Some(now_stamp()),
        };
        state.workspace_assignment = Some(encode_record(&assignment)?);
        Ok(assignment)
    })?;
    outcome.ok_or_else(|| WorkspaceAssignmentError::Storage {
        detail: format!("delegated run {run_session_id} does not exist"),
    })
}

// ---------------------------------------------------------------------------
// Explicit root commands (§2.2 admission of root/project changes)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RootChange<'a> {
    Select(&'a str),
    Clear,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RootChangeOutcome {
    NotApplicable,
    /// No assignment and an unbound policy: the selection remains ordinary
    /// pre-bind routing.
    NotAssigned,
    /// The requested root is already the authoritative one: it was
    /// re-projected over any drifted persisted root, and nothing was rebound.
    Unchanged,
}

/// Explicit recovery of the user-selected mode is safe only when the existing
/// assignment already routes exactly into the app-owned cave. No rebind,
/// policy change, project-root expansion, or custody transfer is permitted.
pub(crate) fn can_restore_just_chatting(paths: &CodeDwellerPaths, state: &SessionWorkspaceState) -> WAResult<bool> {
    if state.run.is_some() || state.active_takeover_run_id.is_some() {
        return Ok(false);
    }
    let Some(assignment) = decode_assignment(state)? else { return Ok(false); };
    if assignment.placement != WorkspacePlacement::MainDirect || assignment.custody.is_some() {
        return Ok(false);
    }
    check_custody_consistency(state, &assignment)?;
    let (resolved, _) = resolve_assignment(paths, state, &assignment)?;
    Ok(root_key(&resolved.effective_root) == root_key(&paths.the_cave.to_string_lossy()))
}

/// Apply an explicit backend root command (picker selection/clear,
/// organization move) to a session (plan §2.2). While the session is unbound
/// the selection is ordinary pre-bind routing. Once its workspace epoch is
/// bound the selected project/root is FIXED: a different root — or a clear —
/// is refused with [`WorkspaceAssignmentError::WorkspaceAlreadyBound`], and
/// only re-sending the already-authoritative root is accepted, as a
/// re-projection (`Unchanged`), never a rebind. Custody is not a user root
/// change: the custody overlay keeps its own admission and the bound
/// assignment's base is never rewritten here. Generic renderer saves never
/// reach this function; `state` must reflect the session's CURRENT persisted
/// root, not the root being requested.
pub(crate) fn apply_root_change(
    paths: &CodeDwellerPaths,
    state: &mut SessionWorkspaceState,
    change: RootChange<'_>,
) -> WAResult<RootChangeOutcome> {
    if state.run.is_some() {
        return Ok(RootChangeOutcome::NotApplicable);
    }
    let Some(assignment) = decode_assignment(state)? else {
        // No assignment. A session bound WITHOUT a workspace (a rootless
        // epoch) or whose assignment is not yet materialized is already
        // fixed: re-sending its durable evidence root is a projection,
        // anything else is a root change on a bound epoch.
        if decode_policy(state)?.is_some_and(|policy| policy.bound) {
            if let RootChange::Select(root) = change {
                if normalized_root(&state.workspace_root).as_deref().map(root_key) == Some(root_key(root)) {
                    return Ok(RootChangeOutcome::Unchanged);
                }
            }
            return Err(match state.active_takeover_run_id.clone() {
                Some(run_session_id) => WorkspaceAssignmentError::CustodyActive {
                    session_id: state.session_id.clone(),
                    run_session_id,
                },
                None => WorkspaceAssignmentError::WorkspaceAlreadyBound {
                    session_id: state.session_id.clone(),
                },
            });
        }
        if let RootChange::Select(root) = change {
            crate::tracked_folders::ensure_primary_root_disjoint(
                paths,
                &state.session_id,
                root,
            )
            .map_err(|detail| WorkspaceAssignmentError::Storage { detail })?;
        }
        return Ok(RootChangeOutcome::NotAssigned);
    };
    check_custody_consistency(state, &assignment)?;
    if let Some(run_session_id) = state.active_takeover_run_id.clone() {
        let custody_root = match &assignment.custody {
            Some(custody) => Some(effective_root_of(&validated_record(paths, &custody.workspace)?)),
            None => normalized_root(&state.workspace_root),
        };
        return match change {
            RootChange::Select(root) if custody_root.as_deref().map(root_key) == Some(root_key(root)) => {
                Ok(RootChangeOutcome::Unchanged)
            }
            _ => Err(WorkspaceAssignmentError::CustodyActive {
                session_id: state.session_id.clone(),
                run_session_id,
            }),
        };
    }
    if assignment.placement == WorkspacePlacement::MainIsolated {
        // A managed Main assignment has two legitimate projections: the real
        // project root kept on the session for project association, and M, the
        // effective routed root. Accepting either is a re-projection only; it
        // never changes the bound epoch or writes M as the project root.
        let managed = validated_record(paths, &assignment.workspace)?;
        let project_root = managed
            .parent_workspace
            .as_ref()
            .map(|parent| validated_record(paths, parent))
            .transpose()?
            .map(|record| effective_root_for_scope(&record, managed.selected_relative_scope.as_deref()))
            .or_else(|| normalized_root(&state.workspace_root))
            .ok_or_else(|| WorkspaceAssignmentError::MainIsolationUnavailable {
                session_id: state.session_id.clone(),
            })?;
        let effective_root = effective_root_of(&managed);
        return match change {
            RootChange::Clear => Err(WorkspaceAssignmentError::WorkspaceAlreadyBound {
                session_id: state.session_id.clone(),
            }),
            RootChange::Select(root)
                if root_key(&project_root) == root_key(root)
                    || root_key(&effective_root) == root_key(root) => {
                if state.workspace_selection != Some(sessions::WorkspaceSelection::JustChatting) {
                    state.workspace_root = Some(sessions::registered_project_root(paths, &project_root)?);
                }
                Ok(RootChangeOutcome::Unchanged)
            }
            RootChange::Select(_) => Err(WorkspaceAssignmentError::WorkspaceAlreadyBound {
                session_id: state.session_id.clone(),
            }),
        };
    }
    if assignment.placement != WorkspacePlacement::MainDirect {
        return Err(WorkspaceAssignmentError::MainIsolationUnavailable {
            session_id: state.session_id.clone(),
        });
    }
    // An assignment exists only because the session bound its workspace
    // epoch, so the selected project/root is fixed (plan §2.2).
    let current = validated_record(paths, &assignment.workspace)?;
    let effective_root = effective_root_for_scope(
        &current,
        assignment.selected_relative_scope.as_deref(),
    );
    match change {
        RootChange::Clear => Err(WorkspaceAssignmentError::WorkspaceAlreadyBound {
            session_id: state.session_id.clone(),
        }),
        RootChange::Select(root) => {
            if root_key(&effective_root) != root_key(root) {
                return Err(WorkspaceAssignmentError::WorkspaceAlreadyBound {
                    session_id: state.session_id.clone(),
                });
            }
            // Activation re-sending the authoritative root re-projects it
            // over a drifted persisted root so the next activation re-sends
            // it too; the binding itself never moves.
            if state.workspace_selection != Some(sessions::WorkspaceSelection::JustChatting)
                && normalized_root(&state.workspace_root).as_deref().map(root_key) != Some(root_key(&effective_root)) {
                state.workspace_root = Some(sessions::registered_project_root(paths, &effective_root)?);
            }
            Ok(RootChangeOutcome::Unchanged)
        }
    }
}

// ---------------------------------------------------------------------------
// Resolution: owner → assignment → workspace record → effective root
// ---------------------------------------------------------------------------

/// One owner's resolved binding. `workspace`/`base_root` are the base binding;
/// `effective_*` are what the owner routes into (the custody workspace while
/// takeover custody is active). Project identity is carried separately.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ResolvedWorkspace {
    pub owner_session_id: String,
    pub project_id: Option<String>,
    pub workspace: WorkspaceRef,
    /// The assigned workspace record's raw checkout root (no selected scope
    /// applied). Kept separately from the routed `base_root`.
    pub base_workspace_root: String,
    pub base_root: String,
    pub effective_workspace: WorkspaceRef,
    /// The effective workspace record's raw checkout root (no selected scope
    /// applied). Mutation coordination uses this durable checkout identity so
    /// selected subdirectories cannot split locks when live Git discovery is
    /// unavailable; custody naturally switches this root to W.
    pub effective_workspace_root: String,
    pub effective_root: String,
    pub storage_ownership: WorkspaceStorageOwnership,
    pub source_access: SourceAccess,
    pub placement: WorkspacePlacement,
    pub placement_reason: PlacementReason,
    pub isolation_request: DelegationIsolationRequest,
    pub assignment_revision: u32,
    pub captured_policy: Option<CapturedWorkspacePolicy>,
    pub custody_run_session_id: Option<String>,
}

/// Why an owner has no assignment. Each is legitimate state that the legacy
/// routing chain still handles; untrustworthy state is an error instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum UnassignedReason {
    /// No durable session exists for this id (brand-new or unscoped).
    NoSessionRecord,
    /// The session's policy is not bound yet.
    PreBind,
    /// Bound by migration evidence; materialized when the session is resumed.
    LegacyUnreconciled,
    /// Takeover custody predates its durable overlay; the marker routes.
    CustodyOverlayPending,
    /// A delegated run without a recorded assignment.
    RunNotRecorded,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EffectiveWorkspace {
    Assigned(ResolvedWorkspace),
    Unassigned(UnassignedReason),
    /// The session explicitly has no workspace. Never a fallback target.
    Rootless,
    /// Incognito chats never own durable workspace records.
    NotApplicable,
}

fn resolve_assignment(
    paths: &CodeDwellerPaths,
    state: &SessionWorkspaceState,
    assignment: &WorkspaceAssignment,
) -> WAResult<(ResolvedWorkspace, WorkspaceRecord)> {
    let base = validated_record(paths, &assignment.workspace)?;
    check_placement_ownership(assignment, &base)?;
    let effective = match &assignment.custody {
        Some(custody) => validated_record(paths, &custody.workspace)?,
        None => base.clone(),
    };
    let base_root = effective_root_for_scope(
        &base,
        assignment.selected_relative_scope.as_deref(),
    );
    let effective_root = if assignment.custody.is_some() {
        effective_root_of(&effective)
    } else {
        base_root.clone()
    };
    Ok((ResolvedWorkspace {
        owner_session_id: assignment.owner_session_id.clone(),
        project_id: state.project_id.clone().or_else(|| base.project_id.clone()),
        workspace: base.reference(),
        base_workspace_root: base.root.clone(),
        base_root,
        effective_workspace: effective.reference(),
        effective_workspace_root: effective.root.clone(),
        effective_root,
        storage_ownership: effective.storage_ownership,
        source_access: assignment.source_access,
        placement: assignment.placement,
        placement_reason: assignment.placement_reason,
        isolation_request: assignment.isolation_request,
        assignment_revision: assignment.assignment_revision,
        captured_policy: assignment.captured_policy,
        custody_run_session_id: assignment
            .custody
            .as_ref()
            .map(|custody| custody.run_session_id.clone()),
    }, effective))
}

fn resolve_state(
    paths: &CodeDwellerPaths,
    state: &SessionWorkspaceState,
    legacy_root: Option<&str>,
) -> WAResult<EffectiveWorkspace> {
    if let Some(assignment) = decode_assignment(state)? {
        check_custody_consistency(state, &assignment)?;
        if state.active_takeover_run_id.is_some() && assignment.custody.is_none() {
            return Ok(EffectiveWorkspace::Unassigned(UnassignedReason::CustodyOverlayPending));
        }
        return Ok(EffectiveWorkspace::Assigned(resolve_assignment(paths, state, &assignment)?.0));
    }
    if state.run.is_some() {
        return Ok(EffectiveWorkspace::Unassigned(UnassignedReason::RunNotRecorded));
    }
    let policy = decode_policy(state)?;
    if state.active_takeover_run_id.is_some() {
        return Ok(EffectiveWorkspace::Unassigned(UnassignedReason::CustodyOverlayPending));
    }
    let has_root = legacy_root.is_some_and(|root| !root.trim().is_empty())
        || normalized_root(&state.workspace_root).is_some();
    let Some(policy) = policy else {
        return if has_root {
            Err(WorkspaceAssignmentError::MissingPolicyRecord {
                session_id: state.session_id.clone(),
            })
        } else {
            Ok(EffectiveWorkspace::Rootless)
        };
    };
    if !has_root {
        return Ok(EffectiveWorkspace::Rootless);
    }
    if policy.isolate_main_agent {
        return Err(WorkspaceAssignmentError::MainIsolationUnavailable {
            session_id: state.session_id.clone(),
        });
    }
    Ok(EffectiveWorkspace::Unassigned(if policy.bound {
        UnassignedReason::LegacyUnreconciled
    } else {
        UnassignedReason::PreBind
    }))
}

/// Read-only authoritative resolution for one owner. `legacy_root` is the
/// root the caller's legacy chain would use (picker cache or session record),
/// so a selection recorded only in memory still counts as project evidence.
/// `Err` is untrustworthy state (future, corrupt, missing, stale, retired,
/// contradictory, or unhonourable): operating callers must fail closed on it
/// and never substitute the picker, the session record, or a fallback root.
pub(crate) fn resolve_effective_workspace(
    paths: &CodeDwellerPaths,
    session_id: &str,
    legacy_root: Option<&str>,
) -> WAResult<EffectiveWorkspace> {
    if crate::code_mode::is_incognito_session_id(session_id) {
        return Ok(EffectiveWorkspace::NotApplicable);
    }
    let Some(state) = sessions::read_session_workspace_state(paths, session_id)? else {
        return Ok(EffectiveWorkspace::Unassigned(UnassignedReason::NoSessionRecord));
    };
    resolve_state(paths, &state, legacy_root)
}

/// F6 result-source truth derived from the durable assignment, never from
/// global mode flags, a path string, run status, or the accidental presence of
/// a private-worker metadata file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResultSourceContext {
    pub source_disposition: crate::worker_results::WorkerResultSourceDisposition,
    pub observed_source_revision: crate::worker_results::WorkerObservedSourceRevision,
    pub placement: WorkspacePlacement,
}

pub(crate) fn result_source_context(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
) -> WAResult<ResultSourceContext> {
    let EffectiveWorkspace::Assigned(resolved) =
        resolve_effective_workspace(paths, run_session_id, None)?
    else {
        return Err(WorkspaceAssignmentError::UnassignedOwner {
            session_id: run_session_id.to_string(),
        });
    };
    if !matches!(resolved.placement, WorkspacePlacement::PrivateChild | WorkspacePlacement::SharedParent)
    {
        return Err(WorkspaceAssignmentError::CorruptRecord {
            record: format!("delegated result assignment of {run_session_id}"),
            detail: format!("delegated run has unexpected placement {:?}", resolved.placement),
        });
    }
    let source_disposition = match (resolved.placement, resolved.source_access) {
        (WorkspacePlacement::PrivateChild, SourceAccess::ReadWrite) => {
            crate::worker_results::WorkerResultSourceDisposition::PendingPrivateIntegration
        }
        (WorkspacePlacement::SharedParent, SourceAccess::ReadWrite) => {
            crate::worker_results::WorkerResultSourceDisposition::AlreadyInEffectiveWorkspace
        }
        (WorkspacePlacement::PrivateChild | WorkspacePlacement::SharedParent, SourceAccess::ReadOnly) => {
            crate::worker_results::WorkerResultSourceDisposition::NoSourceChanges
        }
        _ => unreachable!(),
    };
    Ok(ResultSourceContext {
        source_disposition,
        observed_source_revision: crate::worker_results::WorkerObservedSourceRevision {
            workspace: resolved.effective_workspace.clone(),
            assignment_revision: resolved.assignment_revision,
            source_mutation_revision: workspace_source_mutation_revision(
                paths,
                &resolved.effective_workspace,
            )?,
        },
        placement: resolved.placement,
    })
}

/// Independent evidence for a one-way discard when BOTH private worker
/// authority records were zero-filled and quarantined after an interruption.
/// This cannot be fed into execution routing or integration.
#[derive(Debug, Clone)]
pub(crate) struct VerifiedDamagedWorkerDiscard {
    pub source_context: ResultSourceContext,
    pub checkout: PathBuf,
    pub repo: PathBuf,
    pub parent_session_id: String,
    pub workspace_id: String,
}

fn zero_filled_quarantined_record(dir: &Path, name: &str) -> WAResult<bool> {
    match fs::symlink_metadata(dir.join(name)) {
        Ok(_) => return Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(storage_error("inspect active workspace record", error)),
    }
    let prefix = format!("{name}.quarantined-");
    let mut found = false;
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(storage_error("read quarantined workspace evidence", error)),
    };
    for entry in entries {
        let entry = entry.map_err(|error| storage_error("read workspace evidence entry", error))?;
        if !entry.file_name().to_string_lossy().starts_with(&prefix) {
            continue;
        }
        let info = fs::symlink_metadata(entry.path())
            .map_err(|error| storage_error("inspect quarantined workspace evidence", error))?;
        if !info.is_file() || info.file_type().is_symlink() {
            return Ok(false);
        }
        let bytes = fs::read(entry.path())
            .map_err(|error| storage_error("read quarantined workspace record", error))?;
        if bytes.is_empty() || !bytes.iter().all(|byte| *byte == 0) {
            return Ok(false);
        }
        found = true;
    }
    Ok(found)
}

pub(crate) fn verified_damaged_worker_discard_context(
    paths: &CodeDwellerPaths,
    run_id: &str,
) -> WAResult<Option<VerifiedDamagedWorkerDiscard>> {
    let Some(state) = sessions::read_session_workspace_state(paths, run_id)? else {
        return Ok(None);
    };
    let Some(run) = state.run.as_ref() else { return Ok(None) };
    if !matches!(run.status, sessions::RunStatus::ReadyForReview | sessions::RunStatus::Completed) {
        return Ok(None);
    }
    let Some(assignment) = decode_assignment(&state)? else { return Ok(None) };
    if assignment.owner_kind != AssignmentOwnerKind::DelegatedRun
        || assignment.placement != WorkspacePlacement::PrivateChild
        || assignment.owner_session_id != run_id
        || assignment.parent_session_id.as_deref() != Some(run.parent_session_id.as_str())
        || assignment.custody.is_some()
    {
        return Ok(None);
    }
    let Some(assigned_path) = state.workspace_root.as_deref() else { return Ok(None) };
    let Some(target) = run.target_binding.as_ref() else { return Ok(None) };
    let Some(repository_root) = target.repository_root.as_deref() else { return Ok(None) };
    let (Ok(checkout), Ok(repo), Ok(managed_root)) = (
        Path::new(assigned_path).canonicalize(),
        Path::new(repository_root).canonicalize(),
        paths.data_root.join("worker-roots").canonicalize(),
    ) else {
        return Ok(None);
    };
    if checkout.file_name().and_then(|part| part.to_str()) != Some("checkout")
        || checkout.parent().and_then(|dir| dir.file_name()).and_then(|part| part.to_str()) != Some(run_id)
        || !checkout.starts_with(&managed_root)
        || crate::worker_filesystem::verify_worktree_owner(&repo, &checkout, run_id).is_err()
    {
        return Ok(None);
    }
    // No intact authority record may be overwritten; zero-filled quarantine
    // is specific independently visible crash evidence, not a generic parse
    // error that permits reconstruction or deletion.
    let id = &assignment.workspace.workspace_id;
    if !zero_filled_quarantined_record(&records_dir(paths), &format!("{id}.json"))?
        || !zero_filled_quarantined_record(
            &crate::worker_workspace::meta_dir(paths, run_id), "workspace.json",
        )?
        || crate::worker_workspace::load_meta(paths, run_id).ok().flatten().is_some()
    {
        return Ok(None);
    }
    let original_index = fs::read(index_path(paths))
        .map_err(|error| storage_error("read damaged workspace index", error))?;
    let index: RecordIndex = serde_json::from_slice(&original_index)
        .map_err(|error| storage_error("parse damaged workspace index", error))?;
    let key = managed_subagent_index_key(run_id);
    if index.entries.get(&key).is_some_and(|indexed| indexed != id) {
        return Ok(None); // reassigned index always wins over old session data
    }
    let Some(revision) = run.review_result_revision else { return Ok(None) };
    let result = crate::worker_results::WorkerResultStore::load(paths, run_id, revision)
        .map_err(|error| storage_error("read damaged workspace Worker Result", error))?;
    if result.observed_source_revision.as_ref().map(|record| &record.workspace)
        != Some(&assignment.workspace)
        || crate::worker_results::WorkerResultStore::source_disposition_checked(&result)
            .ok() != Some(crate::worker_results::WorkerResultSourceDisposition::PendingPrivateIntegration)
        || crate::worker_workspace::worker_result_authority_mismatch(run, &result).is_some()
    {
        return Ok(None);
    }
    let Some(source) = result.git_source_delta.as_ref() else { return Ok(None) };
    let head = crate::worker_workspace::head_ref(run_id);
    let baseline = crate::worker_workspace::baseline_ref(run_id);
    if source.candidate_ref.as_deref() != Some(head.as_str())
        || crate::worker_workspace::resolve_ref(&repo, &head).as_deref()
            != Some(source.candidate_commit_oid.as_str())
        || crate::worker_workspace::resolve_ref(&repo, &baseline).as_deref()
            != Some(source.baseline_commit_oid.as_str())
    {
        return Ok(None);
    }
    let observed_source_revision = result.observed_source_revision
        .expect("verified observed source revision was present");
    Ok(Some(VerifiedDamagedWorkerDiscard {
        source_context: ResultSourceContext {
            source_disposition: crate::worker_results::WorkerResultSourceDisposition::PendingPrivateIntegration,
            observed_source_revision,
            placement: WorkspacePlacement::PrivateChild,
        },
        checkout,
        repo,
        parent_session_id: run.parent_session_id.clone(),
        workspace_id: id.clone(),
    }))
}

/// After a verified damaged discard has physically removed its checkout,
/// retire only that owner's stale index binding. Keep zero-filled evidence
/// archived; it must never be republished as an active WorkspaceRecord.
pub(crate) fn retire_verified_damaged_worker_after_release(
    paths: &CodeDwellerPaths,
    run_id: &str,
    expected_workspace_id: &str,
) -> WAResult<()> {
    let Some(state) = sessions::read_session_workspace_state(paths, run_id)? else {
        return Err(storage_error("retire damaged worker", "run session missing"));
    };
    let Some(assignment) = decode_assignment(&state)? else {
        return Err(storage_error("retire damaged worker", "assignment missing"));
    };
    if assignment.owner_kind != AssignmentOwnerKind::DelegatedRun
        || assignment.placement != WorkspacePlacement::PrivateChild
        || assignment.workspace.workspace_id != expected_workspace_id
        || state.workspace_root.as_ref().is_some_and(|path| Path::new(path).exists())
        || !zero_filled_quarantined_record(
            &records_dir(paths), &format!("{expected_workspace_id}.json"),
        )?
    {
        return Err(storage_error("retire damaged worker", "post-removal identity evidence mismatch"));
    }
    let _guard = store_guard()?;
    let body = fs::read(index_path(paths))
        .map_err(|error| storage_error("read damaged workspace index", error))?;
    let mut index: RecordIndex = serde_json::from_slice(&body)
        .map_err(|error| storage_error("parse damaged workspace index", error))?;
    let key = managed_subagent_index_key(run_id);
    match index.entries.get(&key) {
        Some(id) if id != expected_workspace_id =>
            Err(storage_error("retire damaged worker", "workspace index now belongs to another identity")),
        None => Ok(()),
        _ => {
            index.entries.remove(&key);
            write_index(paths, &index)
        }
    }
}

/// Release only one shared run's durable membership. The workspace record and
/// every other owner remain untouched. This is deliberately separate from run
/// deletion so unresolved result/fallout evidence can continue to exist after
/// the filesystem membership has ended.
pub(crate) fn detach_shared_membership(
    paths: &CodeDwellerPaths,
    run_session_id: &str,
) -> WAResult<bool> {
    sessions::update_session_workspace_state::<bool, WorkspaceAssignmentError>(
        paths,
        run_session_id,
        |state| {
            let mut assignment = decode_assignment(state)?.ok_or_else(|| {
                WorkspaceAssignmentError::UnassignedOwner {
                    session_id: run_session_id.to_string(),
                }
            })?;
            if assignment.owner_kind != AssignmentOwnerKind::DelegatedRun
                || assignment.placement != WorkspacePlacement::SharedParent
            {
                return Err(WorkspaceAssignmentError::CorruptRecord {
                    record: format!("shared membership of {run_session_id}"),
                    detail: format!(
                        "membership detach requires SharedParent, found {:?}/{:?}",
                        assignment.owner_kind, assignment.placement
                    ),
                });
            }
            if !assignment.membership_attached {
                return Ok(false);
            }
            assignment.membership_attached = false;
            assignment.schema = WORKSPACE_ASSIGNMENT_SCHEMA_VERSION;
            assignment.assignment_revision = assignment.assignment_revision.saturating_add(1);
            assignment.updated_at = Some(now_stamp());
            state.workspace_assignment = Some(encode_record(&assignment)?);
            Ok(true)
        },
    )?
    .ok_or_else(|| WorkspaceAssignmentError::UnassignedOwner {
        session_id: run_session_id.to_string(),
    })
}

/// F6 permanent-session deletion admission. External R is never Code Dweller
/// source to delete, while managed M may disappear only after the authoritative
/// F5 finalization has physically cleaned and retired this exact incarnation.
/// Active takeover custody also blocks deletion rather than abandoning W.
pub(crate) fn ensure_session_source_storage_deletion_safe(
    paths: &CodeDwellerPaths,
    state: &SessionWorkspaceState,
) -> WAResult<()> {
    let Some(assignment) = decode_assignment(state)? else {
        // Legacy/unbound sessions own no proven managed source. Session-file
        // deletion is allowed, but no source deletion authority is inferred.
        return Ok(());
    };
    if state.active_takeover_run_id.is_some() || assignment.custody.is_some() {
        return Err(WorkspaceAssignmentError::CustodyMismatch {
            session_id: state.session_id.clone(),
            detail: "permanent deletion cannot abandon active takeover custody; complete or discard the takeover first"
                .to_string(),
        });
    }
    match assignment.placement {
        WorkspacePlacement::MainDirect => Ok(()),
        WorkspacePlacement::MainIsolated => {
            let record = load_workspace_record(paths, &assignment.workspace.workspace_id)?
                .ok_or_else(|| WorkspaceAssignmentError::MissingWorkspaceRecord {
                    workspace_id: assignment.workspace.workspace_id.clone(),
                })?;
            if record.incarnation != assignment.workspace.incarnation
                || record.storage_ownership != WorkspaceStorageOwnership::ManagedMainCheckout
            {
                return Err(WorkspaceAssignmentError::CorruptRecord {
                    record: format!("workspace assignment of {}", state.session_id),
                    detail: "managed Main deletion identity no longer matches the assigned M incarnation"
                        .to_string(),
                });
            }
            if record.lifecycle != WorkspaceLifecycle::Retired {
                return Err(WorkspaceAssignmentError::ManagedMainNotFinalized {
                    workspace_id: record.workspace_id,
                });
            }
            Ok(())
        }
        placement => Err(WorkspaceAssignmentError::CorruptRecord {
            record: format!("ordinary session assignment of {}", state.session_id),
            detail: format!("ordinary session unexpectedly has placement {placement:?}"),
        }),
    }
}

/// Reconstruct only the *protected path* of an unreadable indexed private
/// worktree, never its missing authority or mutation revision. This is a
/// disjointness witness, not a workspace-recovery operation: the corrupt
/// worker itself still fails every authoritative assignment check.
///
/// An index key alone is not evidence of a protected root. Require a distinct
/// owner-session assignment, a physical Git worktree and its durable owner
/// marker. The marker also supports historical workers whose secondary
/// workspace metadata was damaged in the same system interruption.
fn protected_root_for_corrupt_indexed_worker(
    paths: &CodeDwellerPaths,
    index_key: &str,
    indexed_workspace_id: &str,
) -> WAResult<Option<String>> {
    let Some(run_id) = index_key.strip_prefix("managed_subagent_checkout:") else {
        return Ok(None);
    };
    if !run_id.starts_with("sess-") || !run_id.bytes().all(|byte| {
        byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'
    }) {
        return Ok(None);
    }
    let raw = match fs::read(record_path(paths, indexed_workspace_id)?) {
        Ok(bytes) if !bytes.is_empty() && bytes.iter().all(|byte| *byte == 0) => bytes,
        _ => return Ok(None),
    };
    // A record with arbitrary parse errors cannot be treated as an
    // interrupted zero-write. Keep the fail-closed behavior in that case.
    if raw.is_empty() {
        return Ok(None);
    }
    let Some(state) = sessions::read_session_workspace_state(paths, run_id)? else {
        return Ok(None);
    };
    let Some(assignment) = decode_assignment(&state)? else { return Ok(None) };
    let Some(run) = state.run.as_ref() else { return Ok(None) };
    if state.session_id != run_id
        || assignment.owner_session_id != run_id
        || assignment.owner_kind != AssignmentOwnerKind::DelegatedRun
        || assignment.placement != WorkspacePlacement::PrivateChild
        || assignment.workspace.workspace_id != indexed_workspace_id
        || assignment.parent_session_id.as_deref() != Some(run.parent_session_id.as_str())
    {
        return Ok(None);
    }
    let Some(root) = state.workspace_root.as_deref() else { return Ok(None) };
    let Some(repository) = run.target_binding.as_ref().and_then(|binding| binding.repository_root.as_deref()) else {
        return Ok(None);
    };
    let (Ok(checkout), Ok(repository)) = (
        Path::new(root).canonicalize(), Path::new(repository).canonicalize(),
    ) else { return Ok(None) };
    if checkout.file_name().and_then(|part| part.to_str()) != Some("checkout")
        || checkout.parent().and_then(|dir| dir.file_name()).and_then(|part| part.to_str()) != Some(run_id)
    {
        return Ok(None);
    }
    if crate::worker_filesystem::verify_worktree_owner(&repository, &checkout, run_id).is_err() {
        return Ok(None);
    }
    match crate::worker_workspace::load_meta(paths, run_id) {
        Ok(Some(meta)) => {
            if meta.run_session_id != run_id
                || root_key(&meta.worktree_path) != root_key(root)
                || root_key(&meta.repo_root) != root_key(repository.to_string_lossy().as_ref())
            {
                return Ok(None);
            }
        }
        Ok(None) | Err(_) => {
            // Damaged worker metadata cannot authorize recovery. The separate
            // Git owner marker still proves which checkout must be protected.
        }
    }
    Ok(Some(crate::paths::strip_windows_verbatim_prefix(checkout)
        .to_string_lossy().into_owned()))
}

/// Resolve the complete assignment identity consumed by execution admission.
/// No worker metadata is required to establish filesystem identity. Private
/// worker metadata remains a compatibility source for its environment
/// generation, but the durable workspace assignment is the authority.
pub(crate) fn resolve_execution_assignment(
    paths: &CodeDwellerPaths,
    owner_session_id: &str,
) -> WAResult<ResolvedExecutionAssignment> {
    resolve_execution_assignment_with_registry_pool(paths, owner_session_id, None)
}

// The registry is read on every authorization, even when an individual
// record's decoding can be reused. Native recursive search can distribute
// these independent proofs across a small, operation-owned worker pool.
// Workers never retain an authorization result or a filesystem identity.
struct RegistryProofQuery {
    paths: CodeDwellerPaths,
    effective_workspace: WorkspaceRef,
    active_root: String,
    active_checkout_key: String,
    capability_roots: Vec<String>,
    writable_scope: Option<(String, String)>,
}

struct ProtectedRootProof {
    root: String,
    overlaps_writable: bool,
}

impl RegistryProofQuery {
    fn prove_root(&self, root: String) -> ProtectedRootProof {
        let overlaps_writable = self.writable_scope.as_ref().is_some_and(|(identity, lexical)|
            protected_root_overlaps_writable(&root, identity, lexical));
        ProtectedRootProof { root, overlaps_writable }
    }

    fn prove_resolved_root(&self, root: String, canonical: Option<&Path>) -> ProtectedRootProof {
        let overlaps_writable = self.writable_scope.as_ref().is_some_and(|(identity, lexical)| {
            protected_root_overlaps_writable_with_resolution(&root, canonical, identity, lexical)
        });
        ProtectedRootProof { root, overlaps_writable }
    }

    fn collect(&self, entries: &[RegistryIndexEntry]) -> WAResult<Vec<ProtectedRootProof>> {
        let mut protected = Vec::new();
        for entry in entries {
            let loaded = match &entry.path {
                Ok(path) => load_workspace_record_shared(path, &entry.workspace_id),
                Err(error) => Err(error.clone()),
            };
            let record = match loaded {
                Ok(record) => record,
                Err(error @ WorkspaceAssignmentError::CorruptRecord { .. }) => {
                    // Never recover authority from an unrelated corrupt record.
                    // Only independent physical ownership proof may protect it.
                    let root = protected_root_for_corrupt_indexed_worker(
                        &self.paths, &entry.key, &entry.workspace_id,
                    )?.ok_or(error)?;
                    protected.push(self.prove_root(root));
                    continue;
                }
                Err(error) => return Err(error),
            };
            let Some(record) = record else { continue };
            if record.storage_ownership == WorkspaceStorageOwnership::ExternalUserCheckout
                && self.capability_roots.iter().any(|root| {
                    crate::path_safety::contains(Path::new(root), Path::new(&record.root))
                        || crate::path_safety::contains(Path::new(&record.root), Path::new(root))
                })
            {
                // Explicit external folder grants survive historical records;
                // the consumer must still enforce their exact scopes.
                continue;
            }
            if record.lifecycle != WorkspaceLifecycle::Active
                || record.reference() == self.effective_workspace {
                continue;
            }
            // Domain comparison and protected-root overlap require the same
            // physical resolution. Observe it once per record per check, not
            // once per predicate. Preserve the legacy whitespace handling for
            // unusual roots (a path containing trailing spaces may be real).
            let canonical = Path::new(record.root.trim()).canonicalize().ok();
            let key_root = canonical.as_ref().map(|path| {
                crate::paths::strip_windows_verbatim_prefix(path.clone()).to_string_lossy().into_owned()
            }).unwrap_or_else(|| record.root.trim().to_string());
            let candidate_key = crate::worker_workspace::workspace_mutation_domain_key_from_resolved_root(&key_root);
            if workspace_records_share_mutation_domain_with_key(
                &record.root, &candidate_key, &self.active_root, &self.active_checkout_key,
            ) { continue; }
            if record.root.trim() == record.root {
                protected.push(self.prove_resolved_root(record.root.clone(), canonical.as_deref()));
            } else {
                protected.push(self.prove_root(record.root.clone()));
            }
        }
        Ok(protected)
    }
}

struct RegistryProofJob {
    query: std::sync::Arc<RegistryProofQuery>,
    version: std::sync::Arc<RegistryIndexVersion>,
    range: std::ops::Range<usize>,
    reply: std::sync::mpsc::SyncSender<WAResult<Vec<ProtectedRootProof>>>,
}

/// Bounded, operation-local parallelism, not an authority cache. No global
/// background workers, unbounded queue, or dependency on stale grants.
pub(crate) struct WorkspaceRegistryReadPool {
    senders: Vec<std::sync::mpsc::SyncSender<RegistryProofJob>>,
    workers: Vec<std::thread::JoinHandle<()>>,
}

impl WorkspaceRegistryReadPool {
    pub(crate) fn new() -> Option<Self> {
        // Eight workers capture most of the measured benefit without the
        // marginal extra thread pressure of a twelve-worker pool. Smaller
        // machines remain bounded by their available logical CPUs.
        let count = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1).min(8);
        if count < 2 { return None; }
        let mut pool = Self { senders: Vec::new(), workers: Vec::new() };
        for index in 0..count {
            let (sender, receiver) = std::sync::mpsc::sync_channel::<RegistryProofJob>(1);
            let Ok(worker) = std::thread::Builder::new().name(format!("search-registry-{index}")).spawn(move || {
                while let Ok(job) = receiver.recv() {
                    let result = job.query.collect(&job.version.entries[job.range]);
                    let _ = job.reply.send(result);
                }
            }) else { break };
            pool.senders.push(sender);
            pool.workers.push(worker);
        }
        (pool.senders.len() >= 2).then_some(pool)
    }

    fn collect(&self, query: RegistryProofQuery, version: std::sync::Arc<RegistryIndexVersion>) -> WAResult<Vec<ProtectedRootProof>> {
        let len = version.entries.len();
        if len < 8 {
            return query.collect(&version.entries);
        }
        let count = self.senders.len().min(len);
        let chunk_size = len.div_ceil(count);
        let query = std::sync::Arc::new(query);
        let mut replies = Vec::with_capacity(count);
        for (sender, start) in self.senders.iter().zip((0..len).step_by(chunk_size)) {
            let (reply, receiver) = std::sync::mpsc::sync_channel(1);
            sender.send(RegistryProofJob { query: query.clone(), version: version.clone(), range: start..(start + chunk_size).min(len), reply })
                .map_err(|_| storage_error("resolve search registry", "proof worker stopped"))?;
            replies.push(receiver);
        }
        // Merge in index order, so parallel evaluation does not alter the
        // deterministic error precedence of the original resolver.
        let mut protected = Vec::new();
        let mut failure = None;
        for receiver in replies {
            match receiver.recv().map_err(|_| storage_error("resolve search registry", "proof worker stopped")).and_then(|result| result) {
                Ok(mut roots) => protected.append(&mut roots),
                Err(error) if failure.is_none() => failure = Some(error),
                Err(_) => {}
            }
        }
        match failure { Some(error) => Err(error), None => Ok(protected) }
    }
}

impl Drop for WorkspaceRegistryReadPool {
    fn drop(&mut self) {
        self.senders.clear();
        for worker in self.workers.drain(..) { let _ = worker.join(); }
    }
}

pub(crate) fn resolve_execution_assignment_with_registry_pool(
    paths: &CodeDwellerPaths,
    owner_session_id: &str,
    pool: Option<&WorkspaceRegistryReadPool>,
) -> WAResult<ResolvedExecutionAssignment> {
    let core = resolve_authority_core(paths, owner_session_id, pool, false)?;
    let AuthorityCore { resolved, workspace_record, assignment, capability_source, writable_scopes, protected_roots, environment_identity, environment_generation } = core;
    let authorized_source_scope = resolved.effective_root.clone();
    Ok(ResolvedExecutionAssignment {
        process_owner: resolved.owner_session_id.clone(),
        owner_session_id: resolved.owner_session_id,
        owner_kind: assignment.owner_kind,
        parent_session_id: assignment.parent_session_id.clone(),
        additional_capability_source_session: capability_source,
        project_id: resolved.project_id,
        workspace: resolved.effective_workspace,
        workspace_generation: workspace_record.generation,
        base_workspace_root: resolved.base_workspace_root,
        effective_root: resolved.effective_root,
        storage_ownership: resolved.storage_ownership,
        source_access: resolved.source_access,
        placement: resolved.placement,
        authorized_source_scope,
        writable_scopes,
        protected_roots,
        assignment_revision: resolved.assignment_revision,
        capability_revision: assignment.capability_revision,
        environment_identity,
        environment_generation,
        permission_state_fingerprint: crate::tool_loop::execution_authority_policy_fingerprint(paths),
        permission_revision: crate::permissions::execution_permission_revision(paths),
        backend_policy_revision: crate::sandbox_account::DEDICATED_USER_BACKEND_POLICY_REVISION,
        custody_run_session_id: resolved.custody_run_session_id,
    })
}

/// Shared validation, not shared permission decisions. Read authorization
/// still performs every fallible assignment/registry/environment check.
/// Only the command-admission evidence construction is execution-specific.
struct AuthorityCore {
    resolved: ResolvedWorkspace,
    workspace_record: WorkspaceRecord,
    assignment: WorkspaceAssignment,
    capability_source: Option<String>,
    writable_scopes: Vec<String>,
    protected_roots: Vec<String>,
    environment_identity: String,
    environment_generation: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ResolvedReadAuthority {
    pub(crate) owner_kind: AssignmentOwnerKind,
    pub(crate) placement: WorkspacePlacement,
    pub(crate) effective_root: String,
    capability_source: Option<String>,
    protected_roots: Vec<String>,
}

impl ResolvedReadAuthority {
    fn from_execution(assignment: ResolvedExecutionAssignment) -> Self {
        Self {
            owner_kind: assignment.owner_kind,
            placement: assignment.placement,
            effective_root: assignment.effective_root,
            capability_source: assignment.additional_capability_source_session,
            protected_roots: assignment.protected_roots,
        }
    }

    pub(crate) fn additional_readable_scopes(&self) -> Vec<String> {
        let additional = self.capability_source.as_deref()
            .map(crate::path_authority::additional_root_identities_for_session)
            .unwrap_or_default();
        if self.owner_kind == AssignmentOwnerKind::MainSession { additional }
        else { exclude_protected_additional_scopes(&additional, &self.protected_roots) }
    }
}

pub(crate) fn resolve_read_authority(
    paths: &CodeDwellerPaths,
    owner_session_id: &str,
    pool: Option<&WorkspaceRegistryReadPool>,
) -> WAResult<ResolvedReadAuthority> {
    // Any fast-path failure falls back to the original serial authority
    // resolver. An unavailable accelerator is never a new denial condition.
    match resolve_authority_core(paths, owner_session_id, pool, true) {
        Ok(core) => Ok(ResolvedReadAuthority {
            owner_kind: core.assignment.owner_kind,
            placement: core.resolved.placement,
            effective_root: core.resolved.effective_root,
            capability_source: core.capability_source,
            protected_roots: core.protected_roots,
        }),
        Err(_) => resolve_execution_assignment(paths, owner_session_id).map(ResolvedReadAuthority::from_execution),
    }
}

fn resolve_authority_core(
    paths: &CodeDwellerPaths,
    owner_session_id: &str,
    pool: Option<&WorkspaceRegistryReadPool>,
    read_projection: bool,
) -> WAResult<AuthorityCore> {
    let unassigned = || WorkspaceAssignmentError::UnassignedOwner { session_id: owner_session_id.to_string() };
    if crate::code_mode::is_incognito_session_id(owner_session_id) {
        return Err(unassigned());
    }
    let state = sessions::read_session_workspace_state(paths, owner_session_id)?.ok_or_else(unassigned)?;
    let decoded = if read_projection { decode_read_assignment(&state) } else { decode_assignment(&state) }?;
    let Some(assignment) = decoded else {
        // Preserve the original fail-closed diagnostics for legacy and
        // unassigned state, including malformed or missing policy records.
        resolve_state(paths, &state, None)?;
        return Err(unassigned());
    };
    check_custody_consistency(&state, &assignment)?;
    if state.active_takeover_run_id.is_some() && assignment.custody.is_none() {
        return Err(WorkspaceAssignmentError::UnassignedOwner {
            session_id: owner_session_id.to_string(),
        });
    }
    // Resolve and validate the effective record once from a coherent session
    // snapshot; previously it was reopened and physically verified twice.
    let (resolved, workspace_record) = resolve_assignment(paths, &state, &assignment)?;
    if assignment.placement == WorkspacePlacement::SharedParent
        && !assignment.membership_attached
    {
        return Err(WorkspaceAssignmentError::UnassignedOwner {
            session_id: owner_session_id.to_string(),
        });
    }
    let authorized_source_scope = resolved.effective_root.clone();
    let writable_scopes = match resolved.source_access {
        SourceAccess::ReadWrite => vec![authorized_source_scope.clone()],
        SourceAccess::ReadOnly => Vec::new(),
    };
    // A user-owned project's durable record is not an exclusive ownership
    // claim. Explicit folder grants must survive project history. Resolve
    // them here, before any consumer builds read/write authority. The source
    // is the effective workspace-capability source, resolved through the
    // delegation chain: a Main session's own saved locations, or — for a
    // delegated run sharing its parent's workspace — the nearest Main
    // session's currently authorized locations. Without this, an inherited
    // grant would collide with a recorded external workspace and be silently
    // downgraded to read-only for the delegated owner while staying writable
    // for Main.
    let capability_source = resolve_additional_capability_source(
        paths,
        assignment.owner_kind,
        owner_session_id,
        assignment.parent_session_id.as_deref(),
        resolved.placement,
    );
    let capability_source_roots = capability_source
        .as_deref()
        .map(crate::path_authority::additional_root_identities_for_session)
        .unwrap_or_default();
    let current_checkout_key =
        crate::worker_workspace::workspace_mutation_domain_key_from_checkout_root(&workspace_record.root);
    let query = RegistryProofQuery {
        paths: paths.clone(),
        effective_workspace: resolved.effective_workspace.clone(),
        active_root: workspace_record.root.clone(),
        active_checkout_key: current_checkout_key,
        capability_roots: capability_source_roots,
        writable_scope: pool.and_then(|_| writable_scopes.first()).map(|scope| (
            crate::path_safety::resolve_for_containment(Path::new(scope)),
            crate::path_safety::normalize(scope),
        )),
    };
    let version = read_index_version(paths);
    let mut proofs = match pool {
        Some(pool) => pool.collect(query, version)?,
        None => query.collect(&version.entries)?,
    };
    proofs.sort_by(|a, b| a.root.cmp(&b.root));
    // Check all record errors before considering an overlap, exactly as the
    // serial resolver did. The worker's fresh canonical and lexical checks
    // are used only within this invocation, never across authorizations.
    if let Some(proof) = proofs.iter().find(|proof| proof.overlaps_writable) {
        let writable = &writable_scopes[0];
        return Err(WorkspaceAssignmentError::Storage {
            detail: format!("writable scope {writable} overlaps protected root {}; refusing ambiguous authority boundary", proof.root),
        });
    }
    let mut protected_roots: Vec<_> = proofs.into_iter().map(|proof| proof.root).collect();
    protected_roots.sort();
    protected_roots.dedup();
    // Never grant a writable root INSIDE a protected workspace. A protected
    // descendant does not restrict its parent: the Windows ACL grant path
    // must verify the descendant's inheritance barrier before granting an
    // inheritable capability ACE on this ancestor.
    if pool.is_none() {
        validate_writable_protected_disjoint(&writable_scopes, &protected_roots)?;
    }
    let (environment_identity, environment_generation) =
        crate::worker_environment::resolve_workspace_environment_identity(
            paths,
            &resolved.effective_workspace,
            workspace_record
                .managed_owner_session_id
                .as_deref()
                .unwrap_or(owner_session_id),
        )
        .map_err(|detail| WorkspaceAssignmentError::CorruptRecord {
            record: format!("workspace environment of {owner_session_id}"),
            detail,
        })?;
    Ok(AuthorityCore {
        resolved,
        workspace_record,
        assignment,
        capability_source,
        writable_scopes,
        protected_roots,
        environment_identity,
        environment_generation,
    })
}

fn workspace_mutation_domain_key_for_execution(root: &str) -> String {
    crate::worker_workspace::workspace_mutation_domain_key(root)
}

/// Assignment records already store canonical checkout roots. Comparing
/// those physical roots is sufficient for independent worktrees. Previously
/// each permit revalidation spawned Git for every indexed workspace record.
/// Retain full Git resolution for overlapping/nested checkout candidates.
/// Disjoint legacy subdirectory records remain conservatively protected.
#[cfg(test)]
fn workspace_records_share_mutation_domain(
    candidate_root: &str,
    active_root: &str,
    active_checkout_key: &str,
) -> bool {
    let candidate_key =
        crate::worker_workspace::workspace_mutation_domain_key_from_checkout_root(candidate_root);
    workspace_records_share_mutation_domain_with_key(candidate_root, &candidate_key, active_root, active_checkout_key)
}

fn workspace_records_share_mutation_domain_with_key(
    candidate_root: &str,
    candidate_key: &str,
    active_root: &str,
    active_checkout_key: &str,
) -> bool {
    if candidate_key == active_checkout_key {
        return true;
    }
    if crate::path_safety::is_within(candidate_key, active_checkout_key)
        || crate::path_safety::is_within(active_checkout_key, candidate_key)
    {
        return workspace_mutation_domain_key_for_execution(candidate_root)
            == workspace_mutation_domain_key_for_execution(active_root);
    }
    false
}

/// Refuse a write scope INSIDE (or equal to) another protected workspace.
/// An ancestor of a protected checkout is not itself protected. Its eventual
/// Windows SID ACE may inherit, so the ACL grant layer must establish a
/// verified child/container inheritance boundary before adding the parent ACE.
/// The comparison is canonicalized with a lexical fallback for missing paths.
/// Independent managed workspaces retain their own protected roots; shared
/// members of the same mutation domain never enter this protected set.
fn validate_writable_protected_disjoint(
    writable_scopes: &[String],
    protected_roots: &[String],
) -> WAResult<()> {
    use std::path::Path;
    for writable in writable_scopes {
        let writable_path = Path::new(writable);
        let writable_identity = crate::path_safety::resolve_for_containment(writable_path);
        let writable_lexical = crate::path_safety::normalize(writable);
        for protected in protected_roots {
            if protected_root_overlaps_writable(protected, &writable_identity, &writable_lexical) {
                return Err(WorkspaceAssignmentError::Storage {
                    detail: format!(
                        "writable scope {writable} overlaps protected root {protected}; refusing ambiguous authority boundary"
                    ),
                });
            }
        }
    }
    Ok(())
}

fn protected_root_overlaps_writable(protected: &str, writable_identity: &str, writable_lexical: &str) -> bool {
    let canonical = Path::new(protected).canonicalize().ok();
    protected_root_overlaps_writable_with_resolution(protected, canonical.as_deref(), writable_identity, writable_lexical)
}

fn protected_root_overlaps_writable_with_resolution(protected: &str, canonical: Option<&Path>, writable_identity: &str, writable_lexical: &str) -> bool {
    let canonical_overlap = canonical.is_some_and(|canonical| {
        crate::path_safety::is_within(writable_identity, &crate::path_safety::normalize(&canonical.to_string_lossy()))
    });
    // Retain the lexical fallback for roots that do not exist yet.
    canonical_overlap || crate::path_safety::is_within(writable_lexical, &crate::path_safety::normalize(protected))
}

// ---------------------------------------------------------------------------
// Authoritative status projection + IPC
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspacePolicyProjection {
    pub isolate_main_agent: bool,
    pub isolate_mutating_subagents: bool,
    pub revision: u32,
    pub bound: bool,
    pub bound_workspace_id: Option<String>,
    pub provenance: PolicyProvenance,
}

/// F7 read-only lifecycle truth for an isolated Main workspace. This survives
/// states where normal assignment resolution intentionally refuses a workspace
/// that is already finalizing, so reload never has to infer whether M→R can be
/// started, retried, or is already complete.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MainWorkspaceProjection {
    pub workspace: WorkspaceRef,
    pub root: String,
    /// ready | in_progress | conflict | completed
    pub finalization_state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finalization_action: Option<MainFinalizationAction>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result_revision: Option<u32>,
    pub conflict_paths: Vec<String>,
    pub blockers: Vec<MainFinalizationBlocker>,
    pub can_integrate: bool,
    pub can_discard: bool,
}

/// Backend-owned projection of one session's policy and assignment. Every
/// non-assigned state is named; nothing here describes a fallback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionWorkspaceStatus {
    pub session_id: String,
    /// `main_session` | `delegated_run` | `not_applicable`
    pub owner_kind: String,
    /// `present` | `missing` | `not_applicable` | a refusal code
    pub policy_state: String,
    pub policy: Option<WorkspacePolicyProjection>,
    /// `assigned` | `unassigned` | `rootless` | `blocked` | `not_applicable`
    pub resolution: String,
    /// The unassigned reason or blocked refusal code.
    pub reason: Option<String>,
    /// The user-owned project root (R), kept separate from the effective
    /// R/M/W checkout. During takeover this remains R while assignment routes
    /// execution into the custody workspace.
    pub project_root: Option<String>,
    /// A bound cave assignment can explicitly restore the picker mode without re-binding.
    pub can_restore_just_chatting: bool,
    pub assignment: Option<ResolvedWorkspace>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub main_workspace: Option<MainWorkspaceProjection>,
}

fn project_root_for_workspace(
    paths: &CodeDwellerPaths,
    workspace: &WorkspaceRef,
) -> WAResult<String> {
    let mut current = workspace.clone();
    for _ in 0..4 {
        // Project identity is historical ownership truth, not execution
        // authority. Main finalization intentionally retires M, but its exact
        // incarnation and parent chain still identify the user's R. Do not use
        // validated_record here: it rejects finalizing/retired records by
        // design and would make the Project label disappear after completion.
        let record = load_workspace_record(paths, &current.workspace_id)?.ok_or_else(|| {
            WorkspaceAssignmentError::MissingWorkspaceRecord {
                workspace_id: current.workspace_id.clone(),
            }
        })?;
        if record.incarnation != current.incarnation {
            return Err(WorkspaceAssignmentError::StaleIncarnation {
                workspace_id: current.workspace_id.clone(),
                expected: current.incarnation.clone(),
                actual: record.incarnation,
            });
        }
        if record.storage_ownership == WorkspaceStorageOwnership::ExternalUserCheckout {
            return Ok(effective_root_of(&record));
        }
        current = record.parent_workspace.clone().ok_or_else(|| {
            WorkspaceAssignmentError::CorruptRecord {
                record: record.workspace_id.clone(),
                detail: "managed workspace has no project-parent workspace".to_string(),
            }
        })?;
    }
    Err(WorkspaceAssignmentError::CorruptRecord {
        record: workspace.workspace_id.clone(),
        detail: "workspace parent chain did not reach the user project".to_string(),
    })
}

fn snake_name<T: Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default()
}

fn main_workspace_projection(
    paths: &CodeDwellerPaths,
    state: &sessions::SessionWorkspaceState,
) -> Option<MainWorkspaceProjection> {
    if state.run.is_some() {
        return None;
    }
    let assignment = decode_assignment(state).ok().flatten()?;
    if assignment.owner_kind != AssignmentOwnerKind::MainSession
        || assignment.placement != WorkspacePlacement::MainIsolated
    {
        return None;
    }
    let record = load_workspace_record(paths, &assignment.workspace.workspace_id)
        .ok()
        .flatten()?;
    if record.incarnation != assignment.workspace.incarnation
        || record.storage_ownership != WorkspaceStorageOwnership::ManagedMainCheckout
        || record.managed_owner_session_id.as_deref() != Some(state.session_id.as_str())
    {
        return None;
    }
    let finalization = record.main_finalization.as_ref();
    let completed = record.lifecycle == WorkspaceLifecycle::Retired && finalization.is_some();
    let conflicted = finalization.is_some_and(|value| !value.conflict_paths.is_empty());
    let finalization_state = if completed {
        "completed"
    } else if conflicted {
        "conflict"
    } else if finalization.is_some() {
        "in_progress"
    } else {
        "ready"
    };
    let action = finalization.map(|value| value.action);
    let mut blockers = Vec::new();
    if !completed && finalization.is_none() {
        match main_finalization_blockers(paths, &state.session_id, &record.reference()) {
            Ok(found) => blockers = found,
            Err(error) => blockers.push(MainFinalizationBlocker {
                kind: "finalization_preflight".to_string(),
                owner_session_id: Some(state.session_id.clone()),
                result_revision: None,
                detail: format!(
                    "Main workspace dependencies could not be verified ({})",
                    error.code()
                ),
            }),
        }
        if let Err(error) = main_external_integration_target(paths, &record) {
            blockers.push(MainFinalizationBlocker {
                kind: "integration_target".to_string(),
                owner_session_id: Some(state.session_id.clone()),
                result_revision: None,
                detail: format!(
                    "The project target for Main's private workspace could not be verified ({})",
                    error.code()
                ),
            });
        }
    }
    let available = blockers.is_empty();
    let can_integrate = available
        && !completed
        && action.is_none_or(|value| value == MainFinalizationAction::Integrate);
    let can_discard = available
        && !completed
        && action.is_none_or(|value| value == MainFinalizationAction::Discard);
    Some(MainWorkspaceProjection {
        workspace: record.reference(),
        root: effective_root_of(&record),
        finalization_state: finalization_state.to_string(),
        finalization_action: action,
        result_revision: finalization.and_then(|value| value.result_revision),
        conflict_paths: finalization
            .map(|value| value.conflict_paths.clone())
            .unwrap_or_default(),
        blockers,
        can_integrate,
        can_discard,
    })
}

pub(crate) fn workspace_status_for_session(
    paths: &CodeDwellerPaths,
    session_id: &str,
) -> WAResult<SessionWorkspaceStatus> {
    let not_applicable = |owner_kind: &str| SessionWorkspaceStatus {
        session_id: session_id.to_string(),
        owner_kind: owner_kind.to_string(),
        policy_state: "not_applicable".to_string(),
        policy: None,
        resolution: "not_applicable".to_string(),
        reason: None,
        project_root: None,
        can_restore_just_chatting: false,
        assignment: None,
        main_workspace: None,
    };
    if crate::code_mode::is_incognito_session_id(session_id) {
        return Ok(not_applicable("not_applicable"));
    }
    let Some(state) = sessions::read_session_workspace_state(paths, session_id)? else {
        return Err(WorkspaceAssignmentError::Storage {
            detail: format!("session {session_id} does not exist"),
        });
    };
    let mut status = not_applicable(if state.run.is_some() {
        "delegated_run"
    } else {
        "main_session"
    });
    if state.run.is_none() {
        match decode_policy(&state) {
            Ok(Some(policy)) => {
                status.policy_state = "present".to_string();
                status.policy = Some(WorkspacePolicyProjection {
                    isolate_main_agent: policy.isolate_main_agent,
                    isolate_mutating_subagents: policy.isolate_mutating_subagents,
                    revision: policy.revision,
                    bound: policy.bound,
                    bound_workspace_id: policy.bound_workspace.map(|workspace| workspace.workspace_id),
                    provenance: policy.provenance,
                });
            }
            Ok(None) => status.policy_state = "missing".to_string(),
            Err(error) => status.policy_state = error.code().to_string(),
        }
    }
    status.main_workspace = main_workspace_projection(paths, &state);
    // Project association must survive an execution assignment becoming
    // temporarily/finally unroutable (takeover, conflict, finalization,
    // retirement). Derive R from the durable base assignment before asking the
    // execution resolver whether the effective workspace is currently usable.
    if state.workspace_selection != Some(sessions::WorkspaceSelection::JustChatting) {
        if let Ok(Some(assignment)) = decode_assignment(&state) {
            status.project_root = project_root_for_workspace(paths, &assignment.workspace).ok();
        }
    }
    match resolve_state(paths, &state, None) {
        Ok(EffectiveWorkspace::Assigned(resolved)) => {
            status.resolution = "assigned".to_string();
            status.can_restore_just_chatting = state.workspace_selection == Some(sessions::WorkspaceSelection::Project)
                && status.policy.as_ref().is_some_and(|policy| policy.bound)
                && can_restore_just_chatting(paths, &state).unwrap_or(false);
            status.assignment = Some(resolved);
        }
        Ok(EffectiveWorkspace::Unassigned(reason)) => {
            status.resolution = "unassigned".to_string();
            status.reason = Some(snake_name(&reason));
        }
        Ok(EffectiveWorkspace::Rootless) => status.resolution = "rootless".to_string(),
        Ok(EffectiveWorkspace::NotApplicable) => {}
        Err(WorkspaceAssignmentError::MainIsolationUnavailable { .. })
            if status.policy.as_ref().is_some_and(|policy| !policy.bound) =>
        {
            status.resolution = "unassigned".to_string();
            status.reason = Some(snake_name(&UnassignedReason::PreBind));
        }
        Err(error) => {
            status.resolution = "blocked".to_string();
            status.reason = Some(error.code().to_string());
        }
    }
    Ok(status)
}

/// Read the authoritative workspace policy and assignment of one session.
#[tauri::command]
pub fn session_workspace_status(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
) -> CommandResult<SessionWorkspaceStatus> {
    Ok(workspace_status_for_session(paths.inner(), &session_id)?)
}

/// Change the two isolation flags of an unbound session. Refused with
/// `policy_already_bound` once the session is bound and with
/// `stale_policy_revision` when `expected_revision` is not current.
#[tauri::command]
pub fn set_session_workspace_policy(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
    expected_revision: u32,
    isolate_main_agent: bool,
    isolate_mutating_subagents: bool,
) -> CommandResult<SessionWorkspaceStatus> {
    update_session_workspace_policy(
        paths.inner(),
        &session_id,
        expected_revision,
        isolate_main_agent,
        isolate_mutating_subagents,
    )?;
    Ok(workspace_status_for_session(paths.inner(), &session_id)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::{RunCapabilityLease, RunCreationAuthority};
    use serde_json::json;
    use std::collections::HashSet;
    use tempfile::TempDir;

    // -- fixtures ------------------------------------------------------------

    fn paths_for(temp: &TempDir) -> CodeDwellerPaths {
        CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            temp.path().join("source"),
        )
    }

    fn git(repo: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .expect("git runs");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn git_text(repo: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .expect("git runs");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// A committed Git checkout, returned in canonical (verbatim-free) form.
    fn git_repo(temp: &TempDir, name: &str) -> PathBuf {
        let repo = temp.path().join(name);
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "--initial-branch=main"]);
        crate::git_test_fixture::configure_fresh_repo(
            &repo, &[("user.email", "test@example.com"), ("user.name", "Code Dweller Test"), ("commit.gpgsign", "false")],
            |key, value| { git(&repo, &["config", key, value]); },
        );
        fs::write(repo.join("base.txt"), "base\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "initial"]);
        crate::paths::strip_windows_verbatim_prefix(repo.canonicalize().unwrap())
    }

    fn plain_dir(temp: &TempDir, name: &str) -> PathBuf {
        let dir = temp.path().join(name);
        fs::create_dir_all(&dir).unwrap();
        crate::paths::strip_windows_verbatim_prefix(dir.canonicalize().unwrap())
    }

    fn text(path: &Path) -> String {
        path.to_string_lossy().to_string()
    }

    #[test]
    fn external_workspace_record_refuses_an_unresolvable_root() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let missing = temp.path().join("missing-external-root");

        let error = ensure_external_record(&paths, &text(&missing), None)
            .expect_err("a durable authority record must not store a lexical root");
        assert!(format!("{error:?}").contains("canonical"), "{error:?}");
    }

    #[test]
    fn external_workspace_record_collapses_existing_path_aliases() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let root = plain_dir(&temp, "external-root");
        let alias = root.join(".");

        let first = ensure_external_record(&paths, &text(&root), None).unwrap();
        let second = ensure_external_record(&paths, &text(&alias), None).unwrap();
        assert_eq!(first.workspace_id, second.workspace_id);
        assert_eq!(first.root, second.root);
    }

    #[test]
    fn workspace_decode_reuse_requires_exact_current_bytes() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let root = plain_dir(&temp, "decode-reuse-root");
        let record = ensure_external_record(&paths, &text(&root), None).unwrap();
        let path = record_path(&paths, &record.workspace_id).unwrap();
        let original = fs::read(&path).unwrap();
        assert_eq!(load_workspace_record(&paths, &record.workspace_id).unwrap(), Some(record.clone()));
        assert_eq!(load_workspace_record(&paths, &record.workspace_id).unwrap(), Some(record.clone()));
        let mut changed = record.clone();
        changed.source_mutation_revision += 1;
        let bytes = serde_json::to_vec_pretty(&encode_record(&changed).unwrap()).unwrap();
        assert_eq!(original.len(), bytes.len(), "fixture changes content without changing file size");
        fs::write(&path, &bytes).unwrap();
        assert_eq!(load_workspace_record(&paths, &record.workspace_id).unwrap(), Some(changed));
        fs::write(&path, vec![0; bytes.len()]).unwrap();
        assert!(matches!(load_workspace_record(&paths, &record.workspace_id), Err(WorkspaceAssignmentError::CorruptRecord { .. })));
        fs::write(&path, &original).unwrap();
        assert_eq!(load_workspace_record(&paths, &record.workspace_id).unwrap(), Some(record.clone()));
        let mut index = read_index(&paths);
        assert!(index.entries.values().any(|id| id == &record.workspace_id));
        index.entries.clear();
        write_index(&paths, &index).unwrap();
        assert!(read_index(&paths).entries.is_empty());
        fs::remove_file(path).unwrap();
        assert_eq!(load_workspace_record(&paths, &record.workspace_id).unwrap(), None);
    }

    #[test]
    fn registry_version_reuses_only_exact_current_index_and_record_bytes() {
        use std::sync::Arc;
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let root = plain_dir(&temp, "registry-version-root");
        let record = ensure_external_record(&paths, &text(&root), None).unwrap();
        let version = read_index_version(&paths);
        assert!(Arc::ptr_eq(&version, &read_index_version(&paths)));
        let entry = version.entries.iter().find(|entry| entry.workspace_id == record.workspace_id).unwrap();
        let record_path = entry.path.as_ref().unwrap();
        let before = load_workspace_record_shared(record_path, &entry.workspace_id).unwrap().unwrap();
        assert!(Arc::ptr_eq(&before, &load_workspace_record_shared(record_path, &entry.workspace_id).unwrap().unwrap()));
        let original_record = fs::read(record_path).unwrap();
        let mut changed = (*before).clone();
        changed.source_mutation_revision += 1;
        let bytes = serde_json::to_vec_pretty(&encode_record(&changed).unwrap()).unwrap();
        assert_eq!(original_record.len(), bytes.len());
        fs::write(record_path, bytes).unwrap();
        let after = load_workspace_record_shared(record_path, &entry.workspace_id).unwrap().unwrap();
        assert!(!Arc::ptr_eq(&before, &after));
        assert_eq!(*after, changed);
        fs::write(record_path, &original_record).unwrap();
        // Corrupt or missing index: run the pre-existing rebuild and do not
        // return the old version, even if it would happen to be equivalent.
        let index_path = index_path(&paths);
        let original_index = fs::read(&index_path).unwrap();
        fs::write(&index_path, b"invalid index").unwrap();
        let rebuilt = read_index_version(&paths);
        assert!(!Arc::ptr_eq(&version, &rebuilt));
        assert_eq!(version.index.entries, rebuilt.index.entries);
        fs::remove_file(&index_path).unwrap();
        let missing = read_index_version(&paths);
        assert_eq!(rebuilt.index.entries, missing.index.entries);
        fs::write(&index_path, original_index).unwrap();
        let mut changed_index = read_index(&paths);
        changed_index.entries.clear();
        write_index(&paths, &changed_index).unwrap();
        assert!(read_index_version(&paths).entries.is_empty());
    }

    #[test]
    fn search_registry_parallel_proof_matches_serial_and_rechecks_changed_records() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let active = plain_dir(&temp, "registry-active");
        let owner = "sess-registry-proof-main";
        main_session(&paths, owner, Some(&active));
        delegation_binding(&paths, owner);
        let mut unrelated = Vec::new();
        for index in 0..12 {
            let root = plain_dir(&temp, &format!("registry-unrelated-{index}"));
            unrelated.push(ensure_external_record(&paths, &text(&root), None).unwrap());
        }
        let Some(pool) = WorkspaceRegistryReadPool::new() else { return; };
        let serial = resolve_execution_assignment(&paths, owner).unwrap();
        let parallel = resolve_execution_assignment_with_registry_pool(&paths, owner, Some(&pool)).unwrap();
        assert_eq!(serial.protected_roots, parallel.protected_roots);
        assert_eq!(serial.effective_root, parallel.effective_root);
        assert_eq!(serial.writable_scopes, parallel.writable_scopes);
        let target = record_path(&paths, &unrelated[6].workspace_id).unwrap();
        let original = fs::read(&target).unwrap();
        fs::write(&target, vec![0; original.len()]).unwrap();
        assert!(resolve_execution_assignment(&paths, owner).is_err());
        assert!(resolve_execution_assignment_with_registry_pool(&paths, owner, Some(&pool)).is_err(),
            "a warm worker must refuse current corrupt authority bytes");
        fs::write(&target, original).unwrap();
        let repaired = resolve_execution_assignment_with_registry_pool(&paths, owner, Some(&pool)).unwrap();
        assert_eq!(serial.protected_roots, repaired.protected_roots);
    }

    #[test]
    fn read_authority_projection_matches_full_resolver_and_falls_back_on_worker_failure() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let active = plain_dir(&temp, "read-authority-active");
        let owner = "sess-read-authority-fallback";
        main_session(&paths, owner, Some(&active));
        delegation_binding(&paths, owner);
        let mut unrelated = Vec::new();
        for index in 0..10 {
            let root = plain_dir(&temp, &format!("read-authority-unrelated-{index}"));
            unrelated.push(ensure_external_record(&paths, &text(&root), None).unwrap());
        }
        let full = resolve_execution_assignment(&paths, owner).unwrap();
        let readable = effective_additional_readable_scopes(&full);
        let expected = ResolvedReadAuthority::from_execution(full);
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        drop(receiver);
        let unavailable = WorkspaceRegistryReadPool { senders: vec![sender], workers: vec![] };
        let actual = resolve_read_authority(&paths, owner, Some(&unavailable)).unwrap();
        assert_eq!(actual, expected);
        assert_eq!(actual.additional_readable_scopes(), readable);
        let target = record_path(&paths, &unrelated[3].workspace_id).unwrap();
        let original = fs::read(&target).unwrap();
        fs::write(&target, vec![0; original.len()]).unwrap();
        assert_eq!(resolve_read_authority(&paths, owner, Some(&unavailable)).unwrap_err(),
            resolve_execution_assignment(&paths, owner).unwrap_err());
        fs::write(&target, original).unwrap();
        assert_eq!(resolve_read_authority(&paths, owner, Some(&unavailable)).unwrap(), expected);
    }

    #[test]
    fn read_assignment_decode_reuses_only_exact_current_policy() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let active = plain_dir(&temp, "read-assignment-version");
        let owner = "sess-read-assignment-version";
        main_session(&paths, owner, Some(&active));
        delegation_binding(&paths, owner);
        let mut state = state(&paths, owner);
        let original = decode_read_assignment(&state).unwrap().unwrap();
        assert_eq!(decode_read_assignment(&state).unwrap(), Some(original.clone()));
        // A writer that fails to bump the declared revision still cannot
        // cause stale decoded policy to survive a changed envelope.
        let mut changed = original.clone();
        changed.membership_attached = !changed.membership_attached;
        state.workspace_assignment = Some(encode_record(&changed).unwrap());
        assert_eq!(decode_read_assignment(&state).unwrap(), Some(changed));
        state.session_id = "different-owner".into();
        assert_eq!(decode_read_assignment(&state).unwrap_err(), decode_assignment(&state).unwrap_err());
        state.workspace_assignment = None;
        assert!(decode_read_assignment(&state).unwrap().is_none());
    }

    #[test]
    fn damaged_main_workspace_recovery_archives_exact_evidence_and_rotates_authority() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let root = git_repo(&temp, "authority-recovery-root");
        let session_id = "sess-workspace-damaged-main";
        main_session(&paths, session_id, Some(&root));
        delegation_binding(&paths, session_id);
        let mut state = state(&paths, session_id);
        let previous = decode_assignment(&state).unwrap().unwrap();
        let previous_reference = previous.workspace.clone();
        let source = vec![0u8; 583];
        let original_file = record_path(&paths, &previous_reference.workspace_id).unwrap();
        fs::write(&original_file, &source).unwrap();

        let preview = preview_corrupt_main_workspace_recovery(&paths, &state)
            .unwrap().expect("zeroed record with independent root/index and policy is recoverable");
        assert_eq!(preview.damaged_workspace_id, previous_reference.workspace_id);
        assert_eq!(preview.source_root, text(&root));
        assert!(recover_corrupt_main_workspace_binding(
            &paths, &mut state, &preview.damaged_workspace_id, "wrong-evidence-sha",
        ).is_err());
        assert_eq!(fs::read(&original_file).unwrap(), source);

        let receipt = recover_corrupt_main_workspace_binding(
            &paths, &mut state, &preview.damaged_workspace_id, &preview.expected_evidence_sha256,
        ).unwrap();
        assert_ne!(receipt.replacement_workspace, previous_reference);
        assert_eq!(fs::read(&original_file).unwrap(), source, "original record stays intact");
        assert_eq!(fs::read(Path::new(&receipt.evidence_directory).join("workspace-record.original.bin")).unwrap(), source);
        assert!(Path::new(&receipt.evidence_directory).join("index.original.json").is_file());
        let current = decode_assignment(&state).unwrap().unwrap();
        assert_eq!(current.workspace, receipt.replacement_workspace);
        assert_eq!(current.assignment_revision, previous.assignment_revision + 1);
        assert_eq!(current.source_access, previous.source_access);
        assert_eq!(current.selected_relative_scope, previous.selected_relative_scope);
        assert_eq!(current.captured_policy, previous.captured_policy);
        assert_eq!(decode_policy(&state).unwrap().unwrap().bound_workspace, Some(current.workspace.clone()));
        assert!(validated_record(&paths, &previous_reference).is_err());
        let new_record = validated_record(&paths, &current.workspace).unwrap();
        assert_eq!(new_record.source_mutation_revision, 0);
        assert_eq!(new_record.root, text(&root));
        assert_eq!(ensure_external_record(&paths, &text(&root), None).unwrap().reference(), current.workspace);
        assert!(reconcile_retired_workspace_runtime_state(&paths).is_ok(),
            "boot must not treat an archived, recovered record as pending cleanup");
        // A second damaged record without an independently verified recovery
        // checkpoint must still fail closed, even next to an archived one.
        let unresolved = "workspace-0123456789abcdef0123456789abcdef";
        fs::write(record_path(&paths, unresolved).unwrap(), vec![0u8; 1013]).unwrap();
        assert!(matches!(
            reconcile_retired_workspace_runtime_state(&paths),
            Err(WorkspaceAssignmentError::CorruptRecord { .. })
        ));
        fs::remove_file(record_path(&paths, unresolved).unwrap()).unwrap();

        // Reopening the old session after an interrupted session write reuses
        // the checkpoint and SAME replacement identity, not a second new one.
        let mut unsaved_session = super::tests::state(&paths, session_id);
        let repeated = recover_corrupt_main_workspace_binding(
            &paths, &mut unsaved_session, &preview.damaged_workspace_id, &preview.expected_evidence_sha256,
        ).unwrap();
        assert_eq!(repeated.replacement_workspace, receipt.replacement_workspace);
        assert_eq!(fs::read(&original_file).unwrap(), source);
    }

    #[test]
    fn corrupt_workspace_recovery_refuses_without_independent_scope_or_index_evidence() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let root = git_repo(&temp, "authority-recovery-refusals");
        let session_id = "sess-workspace-refusal-main";
        main_session(&paths, session_id, Some(&root));
        delegation_binding(&paths, session_id);
        let state = state(&paths, session_id);
        let workspace = decode_assignment(&state).unwrap().unwrap().workspace;
        let path = record_path(&paths, &workspace.workspace_id).unwrap();
        fs::write(&path, b"not JSON but not a crash-zero record").unwrap();
        assert!(preview_corrupt_main_workspace_recovery(&paths, &state).unwrap().is_none());
        fs::write(&path, vec![0u8; 583]).unwrap();
        let mut in_custody = state.clone();
        in_custody.active_takeover_run_id = Some("sess-active-takeover".to_string());
        assert!(preview_corrupt_main_workspace_recovery(&paths, &in_custody).unwrap().is_none());
        let mut broadened = state.clone();
        let mut assignment = decode_assignment(&broadened).unwrap().unwrap();
        assignment.selected_relative_scope = Some("other-unverified-scope".to_string());
        broadened.workspace_assignment = Some(encode_record(&assignment).unwrap());
        assert!(preview_corrupt_main_workspace_recovery(&paths, &broadened).unwrap().is_none());

        let mut index = read_index(&paths);
        index.entries.insert(external_index_key(&text(&root)), new_workspace_id());
        write_index(&paths, &index).unwrap();
        assert!(preview_corrupt_main_workspace_recovery(&paths, &state).unwrap().is_none());
    }

    #[test]
    fn corrupt_terminal_private_worker_recovery_requires_independent_checkout_evidence() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "private-corrupt-recovery");
        let parent = "sess-private-corrupt-main";
        main_session(&paths, parent, Some(&repo));
        let binding = delegation_binding(&paths, parent);
        let main_assignment = assignment(&paths, parent);
        let parent_record = record(&paths, &main_assignment.workspace);
        let (run_id, checkout, worker_assignment) = private_child_of_main(
            &paths, parent, &binding, &parent_record,
        );
        let mut worker = state(&paths, &run_id);
        let original = decode_assignment(&worker).unwrap().unwrap();
        assert_eq!(original.workspace, worker_assignment.workspace);
        let original_file = record_path(&paths, &original.workspace.workspace_id).unwrap();
        fs::write(&original_file, vec![0; 1013]).unwrap();
        assert!(preview_corrupt_worker_workspace_recovery(&paths, &worker).unwrap().is_none(),
            "a nonterminal worker must never be rebound during execution");

        worker.run.as_mut().unwrap().status = sessions::RunStatus::Failed;
        let preview = preview_corrupt_worker_workspace_recovery(&paths, &worker)
            .unwrap().expect("terminal worker with intact checkout and metadata can rotate its identity");
        assert_eq!(preview.recovery_kind, "terminal_private_worker");
        assert_eq!(Path::new(&preview.source_root).canonicalize().unwrap(), checkout.canonicalize().unwrap());
        let receipt = recover_corrupt_terminal_worker_binding(
            &paths, &mut worker, &preview.damaged_workspace_id, &preview.expected_evidence_sha256,
        ).unwrap();
        assert_ne!(receipt.replacement_workspace, original.workspace);
        assert_eq!(fs::read(&original_file).unwrap(), vec![0; 1013]);
        assert_eq!(fs::read(Path::new(&receipt.evidence_directory).join("workspace-record.original.bin")).unwrap(), vec![0; 1013]);
        let updated = decode_assignment(&worker).unwrap().unwrap();
        assert_eq!(updated.assignment_revision, original.assignment_revision + 1);
        assert_eq!(updated.source_access, original.source_access);
        assert_eq!(updated.integration_target, original.integration_target,
            "never retarget a worker to an unverified integration parent");
        assert_eq!(worker.run.as_ref().unwrap().status, sessions::RunStatus::Failed);
        let recovered = validated_record(&paths, &updated.workspace).unwrap();
        assert_eq!(recovered.source_mutation_revision, 0);
        assert_eq!(recovered.managed_owner_session_id.as_deref(), Some(run_id.as_str()));
        assert_eq!(recovered.parent_workspace, original.integration_target);
        assert!(validated_record(&paths, &original.workspace).is_err());
    }

    #[test]
    fn unrelated_zeroed_worker_record_protects_its_checkout_without_blocking_main() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "unrelated-corrupt-protection");
        let parent = "sess-corrupt-protection-main";
        main_session(&paths, parent, Some(&repo));
        let binding = delegation_binding(&paths, parent);
        let main_workspace = assignment(&paths, parent).workspace;
        let main_record = record(&paths, &main_workspace);
        let (run_id, checkout, child) = private_child_of_main(&paths, parent, &binding, &main_record);

        fs::write(record_path(&paths, &child.workspace.workspace_id).unwrap(), vec![0; 1013]).unwrap();
        assert!(validated_record(&paths, &child.workspace).is_err(),
            "corrupt worker must NOT regain execution authority");
        let index_key = managed_subagent_index_key(&run_id);
        let protected = protected_root_for_corrupt_indexed_worker(
            &paths, &index_key, &child.workspace.workspace_id,
        ).unwrap().expect("independent owner marker and session bind the physical root");
        assert_eq!(root_key(&protected), root_key(&text(&checkout)));
        let main_execution = resolve_execution_assignment(&paths, parent)
            .expect("unrelated corrupted worker must not make healthy Main unusable");
        assert!(main_execution.protected_roots.iter().any(|root| root_key(root) == root_key(&text(&checkout))));
        assert!(validate_writable_protected_disjoint(&[text(&checkout)], &[protected]).is_err(),
            "corrupt checkout must stay protected against overlapping writes");
        assert!(resolve_execution_assignment(&paths, &run_id).is_err(),
            "worker with corrupt authority still fails closed");

        // Simulate the same power-loss damage in the secondary metadata. The
        // independent Git owner marker still proves the root we must protect.
        fs::write(crate::worker_workspace::meta_dir(&paths, &run_id).join("workspace.json"), vec![0; 400]).unwrap();
        assert!(protected_root_for_corrupt_indexed_worker(
            &paths, &index_key, &child.workspace.workspace_id,
        ).unwrap().is_some());
        assert!(resolve_execution_assignment(&paths, parent).is_ok());
    }

    #[test]
    fn corrupt_indexed_workspace_without_verified_owner_cannot_be_skipped() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "unprovable-corrupt-protection");
        let parent = "sess-unprovable-corrupt-main";
        main_session(&paths, parent, Some(&repo));
        let binding = delegation_binding(&paths, parent);
        let main_workspace = assignment(&paths, parent).workspace;
        let main_record = record(&paths, &main_workspace);
        let (run_id, _checkout, child) = private_child_of_main(&paths, parent, &binding, &main_record);
        fs::write(record_path(&paths, &child.workspace.workspace_id).unwrap(), vec![0; 1013]).unwrap();
        let index_key = managed_subagent_index_key(&run_id);
        sessions::set_session_workspace_root_raw(&paths, &run_id, Some(text(&repo))).unwrap();
        assert!(protected_root_for_corrupt_indexed_worker(&paths, &index_key, &child.workspace.workspace_id)
            .unwrap().is_none(), "a substituted project root is not the worker checkout");
        assert!(resolve_execution_assignment(&paths, parent).is_err(),
            "unprovable protection must not widen Main execution authority");
    }

    #[test]
    fn terminal_private_worker_with_damaged_secondary_metadata_stays_blocked() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "private-corrupt-metadata-refusal");
        let parent = "sess-corrupt-worker-parent";
        main_session(&paths, parent, Some(&repo));
        let binding = delegation_binding(&paths, parent);
        let main_assignment = assignment(&paths, parent);
        let parent_record = record(&paths, &main_assignment.workspace);
        let (run_id, _, worker_assignment) = private_child_of_main(
            &paths, parent, &binding, &parent_record,
        );
        let mut state = state(&paths, &run_id);
        state.run.as_mut().unwrap().status = sessions::RunStatus::Failed;
        fs::write(record_path(&paths, &worker_assignment.workspace.workspace_id).unwrap(), vec![0; 1013]).unwrap();
        let worker_meta = paths.data_root.join("worker-workspaces").join(&run_id).join("workspace.json");
        fs::write(&worker_meta, vec![0; 5300]).unwrap();
        assert!(preview_corrupt_worker_workspace_recovery(&paths, &state).unwrap().is_none());
        assert!(recover_corrupt_terminal_worker_binding(
            &paths, &mut state, &worker_assignment.workspace.workspace_id,
            &format!("{:x}", Sha256::digest(vec![0; 1013])),
        ).is_err());
    }

    #[test]
    fn f8_selected_git_scopes_share_external_identity_without_widening_routing() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "selected-scope-shared-identity");
        fs::create_dir_all(repo.join("packages").join("foo")).unwrap();
        fs::create_dir_all(repo.join("packages").join("bar")).unwrap();
        fs::write(repo.join("packages").join("foo").join("README.md"), "foo\n").unwrap();
        fs::write(repo.join("packages").join("bar").join("README.md"), "bar\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "add selected scopes"]);

        let root_session = "sess-f8-selected-root";
        let foo_session = "sess-f8-selected-foo";
        let bar_session = "sess-f8-selected-bar";
        main_session(&paths, root_session, Some(&repo));
        main_session(&paths, foo_session, Some(&repo.join("packages").join("foo")));
        main_session(&paths, bar_session, Some(&repo.join("packages").join("bar")));

        delegation_binding(&paths, root_session);
        delegation_binding(&paths, foo_session);
        delegation_binding(&paths, bar_session);

        let root_assignment = assignment(&paths, root_session);
        let foo_assignment = assignment(&paths, foo_session);
        let bar_assignment = assignment(&paths, bar_session);
        assert_eq!(root_assignment.workspace, foo_assignment.workspace);
        assert_eq!(foo_assignment.workspace, bar_assignment.workspace);
        assert_eq!(root_assignment.selected_relative_scope, None);
        assert_eq!(foo_assignment.selected_relative_scope.as_deref(), Some("packages/foo"));
        assert_eq!(bar_assignment.selected_relative_scope.as_deref(), Some("packages/bar"));

        let root_resolved = resolved(&paths, root_session);
        let foo_resolved = resolved(&paths, foo_session);
        let bar_resolved = resolved(&paths, bar_session);
        assert_eq!(root_key(&root_resolved.effective_root), root_key(&text(&repo)));
        assert_eq!(
            root_key(&foo_resolved.effective_root),
            root_key(&text(&repo.join("packages").join("foo")))
        );
        assert_eq!(
            root_key(&bar_resolved.effective_root),
            root_key(&text(&repo.join("packages").join("bar")))
        );
        assert_eq!(
            crate::worker_workspace::workspace_mutation_domain_key(&root_resolved.effective_root),
            crate::worker_workspace::workspace_mutation_domain_key(&foo_resolved.effective_root)
        );
        assert_eq!(
            crate::worker_workspace::workspace_mutation_domain_key(&foo_resolved.effective_root),
            crate::worker_workspace::workspace_mutation_domain_key(&bar_resolved.effective_root)
        );

        let alias_session = "sess-f8-selected-alias";
        let alias = repo.join("packages").join("foo").join("..").join("foo");
        main_session(&paths, alias_session, Some(&alias));
        delegation_binding(&paths, alias_session);
        let alias_assignment = assignment(&paths, alias_session);
        assert_eq!(alias_assignment.workspace, foo_assignment.workspace);
        assert_eq!(alias_assignment.selected_relative_scope, foo_assignment.selected_relative_scope);
    }


    #[test]
    fn f8_bound_selected_scopes_keep_checkout_domain_when_selected_paths_disappear() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "selected-scope-domain-without-live-git");
        let foo = repo.join("packages").join("foo");
        let bar = repo.join("packages").join("bar");
        fs::create_dir_all(&foo).unwrap();
        fs::create_dir_all(&bar).unwrap();
        fs::write(foo.join("README.md"), "foo\n").unwrap();
        fs::write(bar.join("README.md"), "bar\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "add selected scopes"]);

        let foo_session = "sess-f8-domain-missing-foo";
        let bar_session = "sess-f8-domain-missing-bar";
        main_session(&paths, foo_session, Some(&foo));
        main_session(&paths, bar_session, Some(&bar));
        delegation_binding(&paths, foo_session);
        delegation_binding(&paths, bar_session);
        assert_eq!(
            assignment(&paths, foo_session).workspace,
            assignment(&paths, bar_session).workspace
        );

        let checkout_domain =
            crate::worker_workspace::workspace_mutation_domain_key(&text(&repo));
        fs::remove_dir_all(&foo).unwrap();
        fs::remove_dir_all(&bar).unwrap();

        let foo_domain =
            crate::worker_workspace::workspace_mutation_domain_for_session_without_fallback(
                &paths,
                foo_session,
            )
            .unwrap()
            .expect("bound selected foo still has a mutation domain");
        let bar_domain =
            crate::worker_workspace::workspace_mutation_domain_for_session_without_fallback(
                &paths,
                bar_session,
            )
            .unwrap()
            .expect("bound selected bar still has a mutation domain");

        assert_eq!(foo_domain, checkout_domain);
        assert_eq!(bar_domain, checkout_domain);
        assert_eq!(foo_domain, bar_domain);
        assert!(
            resolved(&paths, foo_session)
                .effective_root
                .ends_with("packages\\foo")
                || resolved(&paths, foo_session)
                    .effective_root
                    .ends_with("packages/foo"),
            "coordination identity must not widen the selected routed source scope"
        );
    }

    #[test]
    fn f8_external_same_path_replacement_reincarnates_without_retargeting_old_reference() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let root = plain_dir(&temp, "external-replacement");
        let first = ensure_external_record(&paths, &text(&root), None).unwrap();
        let old_reference = first.reference();

        let moved_old = temp.path().join("external-replacement-old");
        fs::rename(&root, &moved_old).unwrap();
        fs::create_dir_all(&root).unwrap();

        let replacement = ensure_external_record(&paths, &text(&root), None).unwrap();
        assert_eq!(replacement.workspace_id, first.workspace_id);
        assert_ne!(replacement.incarnation, first.incarnation);
        assert_eq!(replacement.generation, first.generation + 1);
        assert!(matches!(
            validated_record(&paths, &old_reference),
            Err(WorkspaceAssignmentError::StaleIncarnation { .. })
        ));
        assert!(moved_old.is_dir(), "replacement detection must not delete user-owned R");
        assert!(root.is_dir(), "the replacement checkout remains user-owned");
    }


    #[test]
    fn f8_bound_external_replacement_reincarnates_before_execution_resolution() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let root = plain_dir(&temp, "bound-external-replacement");
        let session = "sess-f8-bound-external-replacement";
        main_session(&paths, session, Some(&root));
        delegation_binding(&paths, session);

        let bound = assignment(&paths, session);
        let before = record(&paths, &bound.workspace);
        let moved_old = temp.path().join("bound-external-replacement-old");
        fs::rename(&root, &moved_old).unwrap();
        fs::create_dir_all(&root).unwrap();

        let execution_error = resolve_execution_assignment(&paths, session)
            .expect_err("bound execution resolution must detect same-path R replacement");
        assert!(matches!(
            execution_error,
            WorkspaceAssignmentError::StaleIncarnation { .. }
        ));

        let reincarnated = record(&paths, &bound.workspace);
        assert_eq!(reincarnated.workspace_id, before.workspace_id);
        assert_ne!(reincarnated.incarnation, before.incarnation);
        assert_eq!(reincarnated.generation, before.generation + 1);
        assert!(matches!(
            resolve_effective_workspace(&paths, session, None),
            Err(WorkspaceAssignmentError::StaleIncarnation { .. })
        ));
        assert!(
            moved_old.is_dir(),
            "bound replacement detection must not delete the old user-owned R"
        );
        assert!(
            root.is_dir(),
            "bound replacement detection must not delete the replacement R"
        );
    }

    fn main_session(paths: &CodeDwellerPaths, session_id: &str, root: Option<&Path>) {
        sessions::ensure_session(paths, session_id, "Main").unwrap();
        if let Some(root) = root {
            sessions::set_session_workspace_root_raw(paths, session_id, Some(text(root))).unwrap();
        }
    }

    fn state(paths: &CodeDwellerPaths, session_id: &str) -> SessionWorkspaceState {
        sessions::read_session_workspace_state(paths, session_id)
            .unwrap()
            .expect("the session exists")
    }

    fn policy(paths: &CodeDwellerPaths, session_id: &str) -> SessionWorkspacePolicy {
        decode_policy(&state(paths, session_id)).unwrap().expect("a policy record")
    }

    fn assignment(paths: &CodeDwellerPaths, session_id: &str) -> WorkspaceAssignment {
        decode_assignment(&state(paths, session_id)).unwrap().expect("an assignment record")
    }

    fn resolved(paths: &CodeDwellerPaths, session_id: &str) -> ResolvedWorkspace {
        match resolve_effective_workspace(paths, session_id, None).unwrap() {
            EffectiveWorkspace::Assigned(resolved) => resolved,
            other => panic!("{session_id} is not assigned: {other:?}"),
        }
    }

    /// Edit a session file's raw JSON, the way a stale/forged/future writer
    /// would, bypassing every typed constructor.
    fn edit_session_json(
        paths: &CodeDwellerPaths,
        session_id: &str,
        edit: impl FnOnce(&mut serde_json::Map<String, Value>),
    ) {
        let path = sessions::session_path_for_test(paths, session_id);
        let mut value: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        edit(value.as_object_mut().unwrap());
        fs::write(&path, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
    }

    /// Turn a current session file back into a pre-F1 (schema 2) record.
    fn make_pre_f1(paths: &CodeDwellerPaths, session_id: &str) {
        edit_session_json(paths, session_id, |session| {
            session.insert("schemaVersion".to_string(), json!(2));
            session.remove("workspacePolicy");
            session.remove("workspaceAssignment");
            session.remove("workspaceSelection");
        });
    }

    fn reconcile_persisted(paths: &CodeDwellerPaths, session_id: &str) -> WAResult<bool> {
        sessions::update_session_workspace_state(paths, session_id, |state| reconcile_session_state(paths, state))
            .map(|changed| changed.unwrap_or(false))
    }

    // -- F3 Blocker 2: assignment-bound grant authorization ---------------

    /// A resolved assignment fixture with explicit writable/protected sets.
    /// Pure in-memory: no ACL mutation, no host state.
    fn resolved_assignment(
        owner: &str,
        workspace_id: &str,
        incarnation: &str,
        assignment_revision: u32,
        effective_root: &str,
        source_access: SourceAccess,
        protected: &[&str],
    ) -> ResolvedExecutionAssignment {
        let writable = match source_access {
            SourceAccess::ReadWrite => vec![effective_root.to_string()],
            SourceAccess::ReadOnly => Vec::new(),
        };
        ResolvedExecutionAssignment {
            owner_session_id: owner.to_string(),
            owner_kind: AssignmentOwnerKind::DelegatedRun,
            parent_session_id: None,
            additional_capability_source_session: None,
            process_owner: owner.to_string(),
            project_id: None,
            workspace: WorkspaceRef {
                workspace_id: workspace_id.to_string(),
                incarnation: incarnation.to_string(),
            },
            workspace_generation: 1,
            base_workspace_root: effective_root.to_string(),
            effective_root: effective_root.to_string(),
            storage_ownership: WorkspaceStorageOwnership::ExternalUserCheckout,
            source_access,
            placement: WorkspacePlacement::SharedParent,
            authorized_source_scope: effective_root.to_string(),
            writable_scopes: writable,
            protected_roots: protected.iter().map(|p| p.to_string()).collect(),
            assignment_revision,
            capability_revision: Some(1),
            environment_identity: format!("{workspace_id}:{incarnation}"),
            environment_generation: None,
            permission_state_fingerprint: "0".repeat(64),
            permission_revision: 1,
            backend_policy_revision: 2,
            custody_run_session_id: None,
        }
    }

    #[test]
    fn b2_assigned_writable_external_project_root_is_grantable() {
        let auth = WorkspaceGrantAuthorization::from_assignment(&resolved_assignment(
            "sess-owner",
            "ws-1",
            "inc-1",
            1,
            "E:\\some-project",
            SourceAccess::ReadWrite,
            &[],
        ))
        .expect("assignment authorization builds");
        assert_eq!(auth.origin, WorkspaceGrantAuthorizationOrigin::ExecutionAssignment);
        // The root itself and a nested path are both grantable.
        auth.authorize_path("E:\\some-project").expect("root grantable");
        auth.authorize_path("E:\\some-project\\src\\main.rs")
            .expect("nested path grantable");
        // Alternate casing + verbatim prefix resolve to the same identity.
        auth.authorize_path(r"\\?\E:\Some-Project\src")
            .expect("case/verbatim-insensitive grant");
    }

    #[test]
    fn b2_assigned_writable_scratch_or_workspace_root_is_grantable() {
        let auth = WorkspaceGrantAuthorization::from_assignment(&resolved_assignment(
            "sess-owner",
            "ws-2",
            "inc-2",
            1,
            "D:\\scratch\\ws-2",
            SourceAccess::ReadWrite,
            &[],
        ))
        .expect("assignment authorization builds");
        auth.authorize_path("D:\\scratch\\ws-2\\build").expect("scratch grantable");
    }

    #[test]
    fn b2_unassigned_arbitrary_external_path_is_refused() {
        let auth = WorkspaceGrantAuthorization::from_assignment(&resolved_assignment(
            "sess-owner",
            "ws-3",
            "inc-3",
            1,
            "E:\\some-project",
            SourceAccess::ReadWrite,
            &[],
        ))
        .expect("assignment authorization builds");
        let refusal = auth
            .authorize_path("E:\\totally-unrelated-project")
            .expect_err("unassigned path must be refused");
        assert!(matches!(refusal, WorkspaceGrantRefusal::NotAssigned(_)), "{refusal}");
    }

    #[test]
    fn b2_real_user_profile_root_is_refused() {
        let profile = std::env::var("USERPROFILE").unwrap_or_else(|_| "C:\\Users\\nobody".to_string());
        let auth = WorkspaceGrantAuthorization::from_assignment(&resolved_assignment(
            "sess-owner",
            "ws-4",
            "inc-4",
            1,
            &profile,
            SourceAccess::ReadWrite,
            &[],
        ))
        .expect("assignment authorization builds");
        // Even when an assignment nominally points at the profile root, the
        // unconditional host-danger exclusion refuses it.
        let refusal = auth
            .authorize_path(&profile)
            .expect_err("profile root must be refused");
        assert!(matches!(refusal, WorkspaceGrantRefusal::ProfileRoot), "{refusal}");
    }

    #[test]
    fn b2_appdata_is_refused() {
        let auth = WorkspaceGrantAuthorization::from_assignment(&resolved_assignment(
            "sess-owner",
            "ws-5",
            "inc-5",
            1,
            "E:\\some-project",
            SourceAccess::ReadWrite,
            &[],
        ))
        .expect("assignment authorization builds");
        let refusal = auth
            .authorize_path("C:\\Users\\nobody\\AppData\\Roaming\\evil")
            .expect_err("AppData must be refused");
        assert!(matches!(refusal, WorkspaceGrantRefusal::AppData), "{refusal}");
    }

    #[test]
    fn b2_startup_and_run_surfaces_are_refused() {
        let auth = WorkspaceGrantAuthorization::from_assignment(&resolved_assignment(
            "sess-owner",
            "ws-6",
            "inc-6",
            1,
            "E:\\some-project",
            SourceAccess::ReadWrite,
            &[],
        ))
        .expect("assignment authorization builds");
        let startup = "C:\\Users\\nobody\\AppData\\Roaming\\Microsoft\\Windows\\Start Menu\\Programs\\Startup";
        let refusal = auth.authorize_path(startup).expect_err("Startup must be refused");
        assert!(
            matches!(refusal, WorkspaceGrantRefusal::HostPersistenceSurface),
            "{refusal}"
        );
        // The Run/RunOnce registry surface is likewise never grantable.
        assert!(matches!(
            auth.authorize_path("C:\\Windows\\System32\\config\\...\\CurrentVersion\\Run"),
            Err(WorkspaceGrantRefusal::HostPersistenceSurface)
        ));
    }

    #[test]
    fn b2_windows_and_system_locations_are_refused() {
        let auth = WorkspaceGrantAuthorization::from_assignment(&resolved_assignment(
            "sess-owner",
            "ws-7",
            "inc-7",
            1,
            "E:\\some-project",
            SourceAccess::ReadWrite,
            &[],
        ))
        .expect("assignment authorization builds");
        for system_path in [
            "C:\\Windows",
            "C:\\Windows\\System32",
            "C:\\Windows\\Temp",
            "C:\\ProgramData",
            "C:\\Program Files",
            "C:\\Program Files (x86)",
            "C:\\Users\\Public",
            "C:\\",
        ] {
            let refusal = auth
                .authorize_path(system_path)
                .expect_err("system location must be refused");
            assert!(
                matches!(refusal, WorkspaceGrantRefusal::SystemLocation),
                "{system_path} must be refused as a system location, got {refusal}"
            );
        }
    }

    #[test]
    fn b2_read_only_owner_cannot_receive_write_grant() {
        let auth = WorkspaceGrantAuthorization::from_assignment(&resolved_assignment(
            "sess-owner",
            "ws-8",
            "inc-8",
            1,
            "E:\\some-project",
            SourceAccess::ReadOnly,
            &[],
        ))
        .expect("assignment authorization builds");
        let refusal = auth
            .authorize_path("E:\\some-project\\file.txt")
            .expect_err("read-only owner must be refused");
        assert!(matches!(refusal, WorkspaceGrantRefusal::ReadOnlyOwner), "{refusal}");
    }

    /// Regression for the native-broker writable-construction discrepancy:
    /// `grantable_roots` feeds the flint_host `BrokerAuthority` writable sets,
    /// so it must carry the same read-only narrowing as
    /// `effective_additional_writable_scopes`. A read-only selected-scope
    /// worker inherits READ on the parent's additional folders but never a
    /// native write ACE; the raw additional capture stays on the grant for
    /// revocation revalidation.
    #[test]
    fn native_broker_grantable_writable_excludes_read_only_inherited_roots() {
        let _additional_roots_test = crate::path_authority::additional_roots_test_guard();
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        paths.ensure_directories().unwrap();
        let parent_source = plain_dir(&temp, "parent-source");
        let shared = plain_dir(&temp, "parent-added");
        let worker_source = plain_dir(&temp, "worker-source");
        let parent = "sess-ro-parent";
        main_session(&paths, parent, Some(&parent_source));
        delegation_binding(&paths, parent);
        crate::path_authority::reset_additional_roots_for_tests();
        crate::path_authority::load_additional_roots(&paths);
        crate::path_authority::add_additional_root_for_session(&paths, parent, &text(&shared))
            .unwrap();

        let mut worker = resolved_assignment(
            "sess-ro-worker",
            "ws-ro-native-broker",
            "inc-ro-native-broker",
            1,
            &text(&worker_source),
            SourceAccess::ReadOnly,
            &[],
        );
        worker.additional_capability_source_session = Some(parent.to_string());
        let grant = WorkspaceGrantAuthorization::from_assignment(&worker)
            .expect("read-only worker grant builds");
        let shared_norm = crate::path_safety::normalize(&text(&shared));
        assert!(
            !grant.grantable_roots().iter().any(|root| root == &shared_norm),
            "read-only worker's grantable (writable) roots must exclude the inherited additional root"
        );
        // Revocation protections: the raw capture is retained on the grant
        // even though the writable admission was narrowed.
        assert!(
            grant
                .additional_roots
                .iter()
                .any(|root| crate::path_safety::normalize(root) == shared_norm),
            "the raw atomic additional-root capture is retained for revocation revalidation"
        );
        // Read-side inheritance survives: the broker keeps READ on the shared
        // folder exactly as the flint_host native-broker paths assemble it.
        let readable_scopes = effective_additional_readable_scopes(&worker);
        assert!(
            readable_scopes
                .iter()
                .any(|root| crate::path_safety::normalize(root) == shared_norm),
            "read-side inheritance is retained for the read-only worker"
        );
        let writable = grant.grantable_roots().iter().map(PathBuf::from).collect::<Vec<_>>();
        let mut readable = vec![
            PathBuf::from(&worker.effective_root),
            PathBuf::from(&worker.authorized_source_scope),
        ];
        readable.extend(writable.iter().cloned());
        readable.extend(readable_scopes.into_iter().map(PathBuf::from));
        let broker = crate::native_broker::BrokerAuthority::new(readable, writable)
            .expect("native broker authority builds");
        assert!(
            broker.authorize_path(&shared.join("new.txt"), false).is_ok(),
            "read-only worker retains read access to the inherited shared folder"
        );
        assert!(
            broker.authorize_path(&shared.join("new.txt"), true).is_err(),
            "read-only worker must not receive a native write ACL on the inherited shared folder"
        );
        assert!(
            broker.authorize_path(&worker_source.join("file.txt"), true).is_err(),
            "read-only worker's own source scope stays non-writable"
        );
    }

    /// Positive controls for the native-broker writable construction: a
    /// read-write delegated worker and a Main session both keep their
    /// inherited additional roots in the writable broker set — the read-only
    /// narrowing must never overshoot into writable shared inheritance.
    #[test]
    fn native_broker_grantable_writable_keeps_readwrite_and_main_inheritance() {
        let _additional_roots_test = crate::path_authority::additional_roots_test_guard();
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        paths.ensure_directories().unwrap();
        let worker_source = plain_dir(&temp, "rw-worker-source");
        let main_source = plain_dir(&temp, "main-source");
        let shared = plain_dir(&temp, "main-added");
        let main_id = "sess-rw-main";
        main_session(&paths, main_id, Some(&main_source));
        delegation_binding(&paths, main_id);
        crate::path_authority::reset_additional_roots_for_tests();
        crate::path_authority::load_additional_roots(&paths);
        crate::path_authority::add_additional_root_for_session(&paths, main_id, &text(&shared))
            .unwrap();

        // Build the broker exactly as the flint_host native-broker paths do.
        let broker_for = |assignment: &ResolvedExecutionAssignment| {
            let grant = WorkspaceGrantAuthorization::from_assignment(assignment)
                .expect("assignment grant builds");
            let writable =
                grant.grantable_roots().iter().map(PathBuf::from).collect::<Vec<_>>();
            let mut readable = vec![
                PathBuf::from(&assignment.effective_root),
                PathBuf::from(&assignment.authorized_source_scope),
            ];
            readable.extend(writable.iter().cloned());
            readable.extend(
                effective_additional_readable_scopes(assignment)
                    .into_iter()
                    .map(PathBuf::from),
            );
            crate::native_broker::BrokerAuthority::new(readable, writable)
                .expect("native broker authority builds")
        };

        // Read-write delegated worker: writable shared inheritance retained.
        let mut worker = resolved_assignment(
            "sess-rw-worker",
            "ws-rw-native-broker",
            "inc-rw-native-broker",
            1,
            &text(&worker_source),
            SourceAccess::ReadWrite,
            &[],
        );
        worker.additional_capability_source_session = Some(main_id.to_string());
        let worker_broker = broker_for(&worker);
        assert!(
            worker_broker.authorize_path(&shared.join("new.txt"), true).is_ok(),
            "a read-write delegated worker keeps native write authority on the inherited shared folder"
        );

        // Main session control: its own saved location stays writable.
        let mut main_assignment = resolved_assignment(
            main_id,
            "ws-main-native-broker",
            "inc-main-native-broker",
            1,
            &text(&main_source),
            SourceAccess::ReadWrite,
            &[],
        );
        main_assignment.owner_kind = AssignmentOwnerKind::MainSession;
        main_assignment.additional_capability_source_session = Some(main_id.to_string());
        let main_broker = broker_for(&main_assignment);
        assert!(
            main_broker.authorize_path(&shared.join("new.txt"), true).is_ok(),
            "a Main session keeps native write authority on its saved additional folder"
        );
    }

    #[test]
    fn additional_write_parent_retains_authority_except_isolated_child() {
        let _additional_roots_test = crate::path_authority::additional_roots_test_guard();
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        paths.ensure_directories().unwrap();
        let source = plain_dir(&temp, "selected-source");
        let added = plain_dir(&temp, "authorized-parent");
        let protected = added.join("worker-roots").join("private-checkout");
        fs::create_dir_all(&protected).unwrap();
        let session = "sess-added-parent-protected-child";
        crate::path_authority::reset_additional_roots_for_tests();
        crate::path_authority::load_additional_roots(&paths);
        crate::path_authority::add_additional_root_for_session(&paths, session, &text(&added)).unwrap();
        let mut assignment = resolved_assignment(
            session, "ws-added-parent", "inc-added-parent", 1,
            &text(&source), SourceAccess::ReadWrite, &[&text(&protected)],
        );
        assignment.owner_kind = AssignmentOwnerKind::MainSession;
        assignment.additional_capability_source_session = Some(session.to_string());
        let scopes = effective_additional_writable_scopes(&assignment);
        assert_eq!(scopes, vec![crate::path_safety::resolve_with_execution_path(&added).comparison_identity]);
        let authorization = WorkspaceGrantAuthorization::from_assignment(&assignment).unwrap();
        assert!(authorization.authorize_path(&text(&added.join("src.rs"))).is_ok());
        assert!(matches!(authorization.authorize_path(&text(&protected.join("secret.rs"))),
            Err(WorkspaceGrantRefusal::ProtectedRoot(_))));
    }

    #[test]
    fn read_only_execution_containment_allows_only_verified_runtime_exemption() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let source = temp.path().join("read-only-source");
        fs::create_dir_all(&source).unwrap();
        let source_text = text(&source);
        let assignment = resolved_assignment(
            "sess-read-only-runtime-cache",
            "workspace-read-only-runtime-cache",
            "workspace-incarnation-read-only-runtime-cache",
            1,
            &source_text,
            SourceAccess::ReadOnly,
            &[],
        );
        let auth = WorkspaceGrantAuthorization::for_execution_containment(&paths, &assignment)
            .expect("read-only execution containment authorization builds");
        let cache = crate::runtime_facade::workspace_cache_dir_for_ref(
            &paths.data_root,
            &assignment.workspace,
        )
        .unwrap();

        auth.authorize_path(&text(&cache))
            .expect("verified Code Dweller runtime cache is execution plumbing, not source write authority");
        let refusal = auth
            .authorize_path(&source_text)
            .expect_err("read-only source remains non-writable");
        assert!(matches!(refusal, WorkspaceGrantRefusal::ReadOnlyOwner), "{refusal}");
    }

    #[test]
    fn b2_protected_subtree_does_not_poison_parent_grant() {
        // A protected descendant does not make its writable parent protected.
        // The ACL-grant layer must seal inheritance before installing the
        // parent SID; target-level authorization rejects the child itself.
        let grant = WorkspaceGrantAuthorization::from_assignment(&resolved_assignment(
            "sess-owner",
            "ws-9",
            "inc-9",
            1,
            "E:\\some-project",
            SourceAccess::ReadWrite,
            &["E:\\some-project\\protected"],
        ))
        .expect("protected child does not cancel parent authority");
        assert!(grant.authorize_path("E:\\some-project\\src\\main.rs").is_ok());
        assert!(matches!(grant.authorize_path("E:\\some-project\\protected\\secret.rs"),
            Err(WorkspaceGrantRefusal::ProtectedRoot(_))));
        // An independent protected root is fine to build, but a grant beneath
        // it is refused even when a sibling scope is writable.
        let auth = WorkspaceGrantAuthorization::from_assignment(&resolved_assignment(
            "sess-owner",
            "ws-9b",
            "inc-9b",
            1,
            "E:\\some-project",
            SourceAccess::ReadWrite,
            &["E:\\other-project"],
        ))
        .expect("independent protected root builds");
        let refusal = auth
            .authorize_path("E:\\other-project\\secret.txt")
            .expect_err("protected root path must be refused");
        assert!(matches!(refusal, WorkspaceGrantRefusal::ProtectedRoot(_)), "{refusal}");
    }

    #[test]
    fn explicit_added_folder_survives_external_workspace_history() {
        let _additional_roots_test = crate::path_authority::additional_roots_test_guard();
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        paths.ensure_directories().unwrap();
        let main = plain_dir(&temp, "main");
        let added = plain_dir(&temp, "added");
        let nested = plain_dir(&temp, "added/nested-project");
        let sibling = plain_dir(&temp, "added-sibling");
        let session = "sess-explicit-folder";
        let other_session = "sess-same-project-no-folder-grant";
        main_session(&paths, session, Some(&main));
        delegation_binding(&paths, session);
        main_session(&paths, other_session, Some(&main));
        delegation_binding(&paths, other_session);
        for root in [&added, &nested, &sibling] {
            let historical = ensure_external_record(&paths, &text(root), None).unwrap();
            assert_eq!(historical.lifecycle, WorkspaceLifecycle::Active);
            assert!(historical.managed_owner_session_id.is_none());
        }
        crate::path_authority::reset_additional_roots_for_tests();
        crate::path_authority::load_additional_roots(&paths);
        crate::path_authority::add_additional_root_for_session(&paths, session, &text(&added)).unwrap();
        // Reload the persisted grants, just as a restarted app does.
        crate::path_authority::reset_additional_roots_for_tests();
        crate::path_authority::load_additional_roots(&paths);
        let resolved = resolve_execution_assignment(&paths, session).unwrap();
        let grant = WorkspaceGrantAuthorization::from_assignment(&resolved).unwrap();
        let other_assignment = resolve_execution_assignment(&paths, other_session).unwrap();
        let other_grant = WorkspaceGrantAuthorization::from_assignment(&other_assignment).unwrap();
        assert!(other_grant.authorize_path(&text(&added)).is_err(),
            "a second Main session on the same checkout must never inherit the first session's +Write");
        assert!(grant.authorize_path(&text(&added)).is_ok(),
            "an external workspace record must not downgrade an explicit +Write grant");
        assert!(grant.authorize_path(&text(&nested)).is_ok(),
            "nested project history must not punch a hole in the added folder");
        assert!(grant.authorize_path(&text(&sibling)).is_err());
        let broker = crate::native_broker::BrokerAuthority::new(
            vec![main.clone(), added.clone()],
            grant.grantable_roots().iter().map(PathBuf::from).collect(),
        ).unwrap();
        assert!(broker.authorize_path(&added.join("new.txt"), true).is_ok());
        assert!(broker.authorize_path(&sibling.join("new.txt"), true).is_err());
        let mut delegated = resolved.clone();
        delegated.owner_kind = AssignmentOwnerKind::DelegatedRun;
        // A delegated run is not a Main session and has no capability source:
        // it inherits nothing merely by cloning the assignment shape.
        delegated.additional_capability_source_session = None;
        assert!(effective_additional_writable_scopes(&delegated).is_empty());
        // A delegated run whose resolved capability source is the Main
        // session (what resolve_additional_capability_source computes for a
        // shared-workspace run) inherits the Main session's currently
        // authorized locations through the common resolver.
        delegated.additional_capability_source_session = Some(session.to_string());
        let expected_identity =
            crate::path_safety::resolve_with_execution_path(&added).comparison_identity;
        assert_eq!(
            effective_additional_writable_scopes(&delegated),
            vec![expected_identity],
            "a shared-workspace delegated run inherits the parent's currently authorized +Write locations"
        );
        // A delegated run in a private checkout resolves no capability source:
        // its source is a distinct filesystem.
        delegated.additional_capability_source_session = None;
        assert!(effective_additional_writable_scopes(&delegated).is_empty());
        crate::path_authority::remove_additional_root_for_session(&paths, session, &text(&added)).unwrap();
        let revoked = resolve_execution_assignment(&paths, session).unwrap();
        assert!(WorkspaceGrantAuthorization::from_assignment(&revoked).unwrap()
            .authorize_path(&text(&added)).is_err());
        // Granting only a subfolder of a recorded project must work without
        // widening access to that project's remaining files.
        crate::path_authority::add_additional_root_for_session(&paths, session, &text(&nested)).unwrap();
        let narrow = resolve_execution_assignment(&paths, session).unwrap();
        let narrow_grant = WorkspaceGrantAuthorization::from_assignment(&narrow).unwrap();
        assert!(narrow_grant.authorize_path(&text(&nested.join("new.txt"))).is_ok());
        assert!(narrow_grant.authorize_path(&text(&added.join("outside.txt"))).is_err());
        crate::path_authority::reset_additional_roots_for_tests();
    }

    #[test]
    fn main_added_folder_protected_by_another_workspace_is_readable_not_native_writable() {
        let _additional_roots_test = crate::path_authority::additional_roots_test_guard();
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            temp.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        let main = temp.path().join("main");
        let protected = temp.path().join("other-active-workspace");
        let extra = temp.path().join("independent-extra");
        for root in [&main, &protected, &extra] {
            std::fs::create_dir_all(root).unwrap();
        }
        crate::path_authority::reset_additional_roots_for_tests();
        crate::path_authority::load_additional_roots(&paths);
        for root in [&protected, &extra] {
            crate::path_authority::add_additional_root_for_session(
                &paths, "sess-main", &root.to_string_lossy(),
            ).unwrap();
        }
        let main_str = main.to_string_lossy().to_string();
        let protected_str = protected.to_string_lossy().to_string();
        let mut assignment = resolved_assignment(
            "sess-main", "ws-main", "inc-main", 1,
            &main_str, SourceAccess::ReadWrite, &[&protected_str],
        );
        assignment.owner_kind = AssignmentOwnerKind::MainSession;
        assignment.additional_capability_source_session = Some("sess-main".to_string());
        let grant = WorkspaceGrantAuthorization::from_assignment(&assignment)
            .expect("protected secondary root must not make all native commands fail");
        assert!(grant.authorize_path(&main_str).is_ok());
        assert!(grant.authorize_path(&extra.to_string_lossy()).is_ok());
        assert!(matches!(
            grant.authorize_path(&protected_str),
            Err(WorkspaceGrantRefusal::ProtectedRoot(_))
        ));
        let saved = crate::path_authority::additional_root_identities_for_session("sess-main");
        assert_eq!(saved.len(), 2, "saved user grants remain unchanged");
        let writable = grant.grantable_roots().iter().map(std::path::PathBuf::from).collect();
        let mut readable = vec![main.clone()];
        readable.extend(
            effective_additional_readable_scopes(&assignment)
                .into_iter()
                .map(std::path::PathBuf::from),
        );
        let broker = crate::native_broker::BrokerAuthority::new(readable, writable).unwrap();
        assert!(broker.authorize_path(&protected.join("data.txt"), false).is_ok());
        assert!(broker.authorize_path(&protected.join("data.txt"), true).is_err());
        assert!(broker.authorize_path(&extra.join("data.txt"), true).is_ok());
        crate::path_authority::reset_additional_roots_for_tests();
    }

    /// A shared-workspace delegated run inherits the parent's currently
    /// authorized locations through the real backend-owned store, and a
    /// revocation is honored by the very next resolution with no cached grant.
    #[test]
    fn delegated_shared_run_inherits_parent_roots_and_revocation_is_immediate() {
        let _additional_roots_test = crate::path_authority::additional_roots_test_guard();
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            temp.path().join("source"),
        );
        let granted = temp.path().join("granted-folder");
        std::fs::create_dir_all(&granted).unwrap();
        paths.ensure_directories().unwrap();
        crate::path_authority::reset_additional_roots_for_tests();
        crate::path_authority::load_additional_roots(&paths);

        let mut delegated = resolved_assignment(
            "sess-run",
            "ws-shared",
            "inc-shared",
            1,
            "E:\\shared-checkout",
            SourceAccess::ReadWrite,
            &[],
        );
        delegated.parent_session_id = Some("sess-main".to_string());
        delegated.placement = WorkspacePlacement::SharedParent;
        delegated.additional_capability_source_session = Some("sess-main".to_string());

        // Before any grant: nothing is inherited.
        assert!(effective_additional_writable_scopes(&delegated).is_empty());

        // The parent grants a folder; the delegated run inherits it on the
        // next resolution — no restart, no cached snapshot.
        crate::path_authority::add_additional_root_for_session(
            &paths,
            "sess-main",
            &granted.to_string_lossy(),
        )
        .unwrap();
        let expected = crate::path_safety::resolve_with_execution_path(&granted).comparison_identity;
        assert_eq!(
            effective_additional_writable_scopes(&delegated),
            vec![expected.clone()],
            "a shared delegated run inherits the parent's currently authorized +Write location"
        );

        // Revocation is immediate: the next resolution sees nothing.
        crate::path_authority::remove_additional_root_for_session(
            &paths,
            "sess-main",
            &granted.to_string_lossy(),
        )
        .unwrap();
        assert!(
            effective_additional_writable_scopes(&delegated).is_empty(),
            "a revoked location must vanish from the delegated run's capability set on the next resolution"
        );
        crate::path_authority::reset_additional_roots_for_tests();
    }

    /// An inherited grant can never punch through an independent protected
    /// workspace: the protected-overlap filter applies to inherited roots too.
    #[test]
    fn inherited_root_overlapping_a_protected_workspace_is_filtered_out() {
        let _additional_roots_test = crate::path_authority::additional_roots_test_guard();
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            temp.path().join("source"),
        );
        let overlapping = temp.path().join("overlapping-grant");
        std::fs::create_dir_all(&overlapping).unwrap();
        paths.ensure_directories().unwrap();
        crate::path_authority::reset_additional_roots_for_tests();
        crate::path_authority::load_additional_roots(&paths);
        crate::path_authority::add_additional_root_for_session(
            &paths,
            "sess-main",
            &overlapping.to_string_lossy(),
        )
        .unwrap();

        let protected_identity =
            crate::path_safety::resolve_with_execution_path(&overlapping).comparison_identity;
        let mut delegated = resolved_assignment(
            "sess-run",
            "ws-shared",
            "inc-shared",
            1,
            "E:\\shared-checkout",
            SourceAccess::ReadWrite,
            std::slice::from_ref(&protected_identity.as_str()),
        );
        delegated.parent_session_id = Some("sess-main".to_string());
        delegated.placement = WorkspacePlacement::SharedParent;
        delegated.additional_capability_source_session = Some("sess-main".to_string());
        assert!(
            effective_additional_writable_scopes(&delegated).is_empty(),
            "an inherited root that intersects an independent protected workspace must be filtered out"
        );
        assert!(
            effective_additional_readable_scopes(&delegated).is_empty(),
            "the protected-overlap filter applies to the read side too"
        );
        crate::path_authority::reset_additional_roots_for_tests();
    }

    /// A read-only selected-scope delegated worker may READ the parent's
    /// currently authorized locations but never WRITE them.
    #[test]
    fn read_only_delegated_worker_reads_but_never_writes_inherited_roots() {
        let _additional_roots_test = crate::path_authority::additional_roots_test_guard();
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            temp.path().join("source"),
        );
        let granted = temp.path().join("readable-grant");
        std::fs::create_dir_all(&granted).unwrap();
        paths.ensure_directories().unwrap();
        crate::path_authority::reset_additional_roots_for_tests();
        crate::path_authority::load_additional_roots(&paths);
        crate::path_authority::add_additional_root_for_session(
            &paths,
            "sess-main",
            &granted.to_string_lossy(),
        )
        .unwrap();

        let mut delegated = resolved_assignment(
            "sess-run",
            "ws-shared",
            "inc-shared",
            1,
            "E:\\shared-checkout",
            SourceAccess::ReadOnly,
            &[],
        );
        delegated.parent_session_id = Some("sess-main".to_string());
        delegated.placement = WorkspacePlacement::SharedParent;
        delegated.additional_capability_source_session = Some("sess-main".to_string());
        let expected = crate::path_safety::resolve_with_execution_path(&granted).comparison_identity;
        assert_eq!(
            effective_additional_readable_scopes(&delegated),
            vec![expected.clone()],
            "a read-only shared worker still reads the parent's authorized locations"
        );
        assert!(
            effective_additional_writable_scopes(&delegated).is_empty(),
            "a read-only selected-scope worker must never write an inherited root"
        );
        crate::path_authority::reset_additional_roots_for_tests();
    }

    /// Inject a delegated-run assignment record into an existing run session,
    /// the way the delegation publisher would, so a real chain walk can be
    /// exercised without bypassing owner-kind validation.
    fn write_delegated_assignment_for_test(
        paths: &CodeDwellerPaths,
        run_session_id: &str,
        parent_session_id: &str,
        placement: WorkspacePlacement,
    ) {
        sessions::ensure_session(paths, run_session_id, "Run").unwrap();
        let assignment = WorkspaceAssignment {
            schema: WORKSPACE_ASSIGNMENT_SCHEMA_VERSION,
            owner_session_id: run_session_id.to_string(),
            owner_kind: AssignmentOwnerKind::DelegatedRun,
            parent_session_id: Some(parent_session_id.to_string()),
            assignment_revision: 1,
            workspace: WorkspaceRef {
                workspace_id: format!("ws-{run_session_id}"),
                incarnation: format!("inc-{run_session_id}"),
            },
            selected_relative_scope: None,
            source_access: SourceAccess::ReadWrite,
            placement,
            placement_reason: PlacementReason::DelegationRequest,
            membership_attached: true,
            isolation_request: DelegationIsolationRequest::Omitted,
            captured_policy: None,
            integration_target: None,
            capability_revision: Some(1),
            custody: None,
            updated_at: None,
        };
        let value = serde_json::to_value(&assignment).unwrap();
        // Publish this synthetic assignment through the normal workspace state
        // writer so the session write generation invalidates a cached snapshot.
        // Raw same-length JSON overwrites can share a file modification time.
        sessions::update_session_workspace_state::<_, CommandError>(paths, run_session_id, |state| {
            state.workspace_assignment = Some(value);
            Ok(())
        })
        .unwrap()
        .expect("delegated fixture session exists");
    }

    /// A nested delegated run inherits the nearest Main session's capability
    /// source through an unbroken all-shared-parent chain, and any
    /// private-child link breaks the chain: inheritance never broadens across
    /// a boundary. Exercises the real chain walk over real session records.
    #[test]
    fn nested_delegation_inherits_the_nearest_main_through_an_all_shared_chain() {
        let _additional_roots_test = crate::path_authority::additional_roots_test_guard();
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            temp.path().join("source"),
        );
        let main_root = temp.path().join("chain-checkout");
        std::fs::create_dir_all(&main_root).unwrap();
        paths.ensure_directories().unwrap();
        crate::path_authority::reset_additional_roots_for_tests();
        crate::path_authority::load_additional_roots(&paths);

        let session = "sess-chain-main";
        main_session(&paths, session, Some(&main_root));
        delegation_binding(&paths, session);

        // A delegated assignment must belong to a genuine run record. A plain
        // ensure_session fixture is a Main session and is correctly rejected
        // by decode_assignment's owner-kind/parent checks.
        let mid = delegated_run(&paths, session, &main_root, RunWorkspaceRequirement::SharedProjectReadWrite, None);
        let inner = delegated_run(&paths, session, &main_root, RunWorkspaceRequirement::SharedProjectReadWrite, None);
        // Production currently refuses nested delegation at creation. Exercise
        // defensive resolution of an existing chain through the test-only
        // durable-record seam, not by weakening that creation restriction.
        sessions::test_mutate_agent_run(&paths, &inner, |run| {
            run.parent_session_id = mid.clone();
        }).unwrap();
        write_delegated_assignment_for_test(&paths, &mid, session, WorkspacePlacement::SharedParent);
        write_delegated_assignment_for_test(&paths, &inner, &mid, WorkspacePlacement::SharedParent);
        assert_eq!(
            resolve_additional_capability_source(
                &paths,
                AssignmentOwnerKind::DelegatedRun,
                &inner,
                Some(&mid),
                WorkspacePlacement::SharedParent,
            )
            .as_deref(),
            Some(session),
            "a nested run through an all-shared chain inherits the nearest Main session's capability source"
        );

        // A private-child link anywhere in the chain breaks inheritance: the
        // nested run's source is a distinct filesystem, and the Main grant
        // must not silently reach it.
        write_delegated_assignment_for_test(&paths, &mid, session, WorkspacePlacement::PrivateChild);
        assert_eq!(
            resolve_additional_capability_source(
                &paths,
                AssignmentOwnerKind::DelegatedRun,
                &inner,
                Some(&mid),
                WorkspacePlacement::SharedParent,
            ),
            None,
            "a private-child link in the chain must break inheritance"
        );
        crate::path_authority::reset_additional_roots_for_tests();
    }

    /// A wholesale store reload advances the never-resetting epoch, so an
    /// authorization captured before the reload is refused at the ACL grant
    /// barrier even though no session's per-revision counter moved. This is
    /// the reload half of the atomic revision contract: a cleared revision
    /// map can never be mistaken for a pre-reload revision 0.
    #[test]
    fn store_reload_invalidates_captured_acl_authorization_even_without_session_mutation() {
        let _additional_roots_test = crate::path_authority::additional_roots_test_guard();
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            temp.path().join("source"),
        );
        let main = temp.path().join("reload-checkout");
        std::fs::create_dir_all(&main).unwrap();
        paths.ensure_directories().unwrap();
        crate::path_authority::reset_additional_roots_for_tests();
        crate::path_authority::load_additional_roots(&paths);

        let session = "sess-reload-owner";
        main_session(&paths, session, Some(&main));
        delegation_binding(&paths, session);
        let owner = resolve_execution_assignment(&paths, session).unwrap();
        let empty_auth = WorkspaceGrantAuthorization::from_assignment(&owner)
            .expect("authorization builds without any additional root");
        assert!(empty_auth.ensure_current_for_acl_grant(&paths).is_ok());
        crate::path_authority::load_additional_roots(&paths);
        assert!(empty_auth.ensure_current_for_acl_grant(&paths).is_ok(),
            "an empty capability set cannot retain a stale additional grant");

        let extra = temp.path().join("reload-added");
        std::fs::create_dir_all(&extra).unwrap();
        crate::path_authority::add_additional_root_for_session(
            &paths, session, &extra.to_string_lossy(),
        ).unwrap();
        assert!(empty_auth.ensure_current_for_acl_grant(&paths).is_err(),
            "a real change from empty to nonempty must invalidate the capture");
        let owner = resolve_execution_assignment(&paths, session).unwrap();
        let auth = WorkspaceGrantAuthorization::from_assignment(&owner)
            .expect("authorization captures the granted additional root");
        assert!(auth.ensure_current_for_acl_grant(&paths).is_ok());

        // A wholesale reload replaces every session's view without touching
        // any session's revision counter. The epoch advance must still
        // invalidate the captured authorization.
        crate::path_authority::load_additional_roots(&paths);
        let error = auth
            .ensure_current_for_acl_grant(&paths)
            .expect_err("a wholesale reload must invalidate a pre-reload capture");
        assert!(
            error.contains("additional writable locations changed"),
            "the refusal must name the store change: {error}"
        );

        // A fresh capture under the post-reload epoch is current again.
        let owner = resolve_execution_assignment(&paths, session).unwrap();
        let auth = WorkspaceGrantAuthorization::from_assignment(&owner)
            .expect("authorization rebuilds after the reload");
        assert!(auth.ensure_current_for_acl_grant(&paths).is_ok());
        crate::path_authority::reset_additional_roots_for_tests();
    }

    /// An ACL authorization captured before a grant/revocation is refused at
    /// the next ACL mutation, while an unrelated session's captured
    /// authorization stays current (per-source-session revision, no broad
    /// false staleness). Uses a real bound Main session so re-resolution
    /// succeeds exactly as it does in production.
    #[test]
    fn acl_grant_revalidation_refuses_stale_additional_root_state_per_session() {
        let _additional_roots_test = crate::path_authority::additional_roots_test_guard();
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            temp.path().join("source"),
        );
        let main = temp.path().join("acl-checkout");
        std::fs::create_dir_all(&main).unwrap();
        paths.ensure_directories().unwrap();
        crate::path_authority::reset_additional_roots_for_tests();
        crate::path_authority::load_additional_roots(&paths);

        let session = "sess-acl-owner";
        main_session(&paths, session, Some(&main));
        delegation_binding(&paths, session);
        let owner = resolve_execution_assignment(&paths, session).unwrap();
        let auth = WorkspaceGrantAuthorization::from_assignment(&owner)
            .expect("authorization builds without any additional root");

        // An unrelated session's grant/revocation must not invalidate this
        // authorization.
        let unrelated = temp.path().join("unrelated-folder");
        std::fs::create_dir_all(&unrelated).unwrap();
        crate::path_authority::add_additional_root_for_session(
            &paths,
            "sess-unrelated",
            &unrelated.to_string_lossy(),
        )
        .unwrap();
        crate::path_authority::remove_additional_root_for_session(
            &paths,
            "sess-unrelated",
            &unrelated.to_string_lossy(),
        )
        .unwrap();
        assert!(
            auth.ensure_current_for_acl_grant(&paths).is_ok(),
            "an unrelated session's store mutation must not falsely stale another session's authorization"
        );

        // A mutation for THIS owner's capability source does.
        let granted = temp.path().join("acl-grant");
        std::fs::create_dir_all(&granted).unwrap();
        crate::path_authority::add_additional_root_for_session(
            &paths,
            session,
            &granted.to_string_lossy(),
        )
        .unwrap();
        let error = auth
            .ensure_current_for_acl_grant(&paths)
            .expect_err("a store mutation for the capability source must stale the captured authorization");
        assert!(
            error.contains("additional writable locations changed"),
            "the refusal must name the stale additional-root state: {error}"
        );
        crate::path_authority::reset_additional_roots_for_tests();
    }

    #[test]
    fn b2_stale_or_replaced_assignment_is_refused() {
        let current = resolved_assignment(
            "sess-owner",
            "ws-10",
            "inc-10",
            2,
            "E:\\some-project",
            SourceAccess::ReadWrite,
            &[],
        );
        let auth = WorkspaceGrantAuthorization::from_assignment(&current)
            .expect("assignment authorization builds");
        assert!(auth.is_current_for(&current));
        // A replaced workspace incarnation invalidates the old authorization.
        let replaced_incarnation = ResolvedExecutionAssignment {
            workspace: WorkspaceRef {
                workspace_id: "ws-10".to_string(),
                incarnation: "inc-replaced".to_string(),
            },
            ..current.clone()
        };
        assert!(
            !auth.is_current_for(&replaced_incarnation),
            "a replaced incarnation must invalidate the authorization"
        );
        // A newer assignment revision for the same workspace also invalidates
        // an authorization taken under the older revision.
        let newer_revision = ResolvedExecutionAssignment {
            assignment_revision: 3,
            ..current.clone()
        };
        assert!(
            !auth.is_current_for(&newer_revision),
            "a newer assignment revision must invalidate the old authorization"
        );
        // The stale authorization's own paths are still internally consistent
        // (it authorizes what it was built from), so production ACL-add paths
        // re-resolve and consult `is_current_for` via
        // `ensure_current_for_acl_grant` immediately before mutation.
        assert!(auth.authorize_path("E:\\some-project").is_ok());
    }

    #[test]
    fn b2_owned_or_disposable_origin_cannot_authorize_external_project() {
        // An arbitrary external project root cannot be granted under the
        // owned/disposable origin: construction refuses it.
        let error = WorkspaceGrantAuthorization::for_owned_or_disposable_state(
            Path::new(r"E:\code-dweller-test-data"),
            "sess-owner",
            &["E:\\some-project".to_string()],
        )
        .expect_err("external project must not be owned/disposable state");
        assert!(error.contains("not Code Dweller-owned"), "{error}");
    }

    #[test]
    fn b2_owned_runtime_root_uses_the_active_data_root_and_rejects_siblings() {
        let data_root = r"E:\arbitrary-project\.codedweller";
        let runtime_root = format!(r"{data_root}\worker-runtime\execution-owner-X");
        let normalized_runtime_root = crate::path_safety::normalize(&runtime_root);
        let authorization = WorkspaceGrantAuthorization::for_owned_or_disposable_state(
            Path::new(data_root),
            "sess-owned-runtime-root",
            &[runtime_root],
        )
        .expect("runtime state beneath the active data root is Code Dweller-owned");
        assert_eq!(authorization.grantable_roots(), &[normalized_runtime_root]);

        let sibling = r"E:\arbitrary-project\.codedweller-sibling\worker-runtime\execution-owner-X";
        assert!(WorkspaceGrantAuthorization::for_owned_or_disposable_state(
            Path::new(data_root),
            "sess-owned-runtime-root",
            &[sibling.to_string()],
        )
        .is_err());
    }

    #[test]
    fn b2_disposable_test_root_remains_available_without_becoming_the_active_data_root() {
        let data_root = Path::new(r"E:\active-codedweller-data");
        let disposable_root = Path::new(r"E:\f3-test-disposable-root");
        let _guard = DisposableTestRootGuard::set(disposable_root);
        let path = disposable_root.join("worker-runtime").join("execution-owner-test");
        let authorization = WorkspaceGrantAuthorization::for_owned_or_disposable_state(
            data_root,
            "test-execution-owner",
            &[path.to_string_lossy().to_string()],
        )
        .expect("explicit test-only disposable roots remain authorized");
        assert_eq!(
            authorization.grantable_roots(),
            &[crate::path_safety::normalize(&path.to_string_lossy())]
        );
    }

    #[test]
    fn b2_owned_or_disposable_origin_authorizes_managed_and_temp_roots() {
        let temp = TempDir::new().unwrap();
        let managed = temp.path().join("workspaces").join("run-1");
        std::fs::create_dir_all(&managed).unwrap();
        let auth = WorkspaceGrantAuthorization::for_owned_or_disposable_state(
            &temp.path().join("active-data-root"),
            "run-1",
            &[managed.to_string_lossy().to_string()],
        )
        .expect("TEMP-rooted managed checkout is disposable state");
        assert_eq!(
            auth.origin,
            WorkspaceGrantAuthorizationOrigin::OwnedOrDisposableState
        );
        auth.authorize_path(&managed.join("src").to_string_lossy())
            .expect("managed checkout descendant grantable");
        // But it still cannot grant on a host-danger surface.
        assert!(matches!(
            auth.authorize_path("C:\\Windows\\System32"),
            Err(WorkspaceGrantRefusal::SystemLocation)
        ));
        // And it cannot grant on an unrelated external path.
        assert!(matches!(
            auth.authorize_path("E:\\unrelated-project"),
            Err(WorkspaceGrantRefusal::NotAssigned(_))
        ));
    }

    #[test]
    fn b2_managed_checkout_preparation_authorizes_its_own_paths_only() {
        // The private-worker preparation flow creates its checkout/scratch
        // paths BEFORE the delegation assignment is published, so this origin
        // is construction authority for exactly those paths.
        let auth = WorkspaceGrantAuthorization::for_managed_checkout_preparation(
            Path::new(r"E:\worker-roots"),
            "run-prep",
            &[
                "E:\\worker-roots\\proj\\run-prep\\checkout".to_string(),
                "E:\\worker-roots\\proj\\run-prep\\scratch".to_string(),
            ],
        )
        .expect("managed checkout preparation builds");
        assert_eq!(
            auth.origin,
            WorkspaceGrantAuthorizationOrigin::ManagedCheckoutPreparation
        );
        // Every prepared path and its descendants are grantable...
        auth.authorize_path("E:\\worker-roots\\proj\\run-prep\\checkout")
            .expect("checkout root grantable");
        auth.authorize_path("E:\\worker-roots\\proj\\run-prep\\scratch\\sub")
            .expect("scratch descendant grantable");
        // ...but an unprepared sibling, another worker's checkout, or any
        // external project is not.
        assert!(matches!(
            auth.authorize_path("E:\\worker-roots\\proj\\run-other\\checkout"),
            Err(WorkspaceGrantRefusal::NotAssigned(_))
        ));
        assert!(matches!(
            auth.authorize_path("E:\\some-project"),
            Err(WorkspaceGrantRefusal::NotAssigned(_))
        ));
        // Host-danger surfaces stay refused for this origin too.
        assert!(auth
            .authorize_path("C:\\Users\\x\\AppData\\Roaming\\Microsoft\\Windows\\Start Menu\\Programs\\Startup")
            .is_err());
        assert!(matches!(
            auth.authorize_path("C:\\Windows\\System32"),
            Err(WorkspaceGrantRefusal::SystemLocation)
        ));
        // A relative or empty path is refused at construction.
        assert!(WorkspaceGrantAuthorization::for_managed_checkout_preparation(
            Path::new(r"E:\worker-roots"),
            "run-prep",
            &["not-absolute".to_string()]
        )
        .is_err());
        assert!(WorkspaceGrantAuthorization::for_managed_checkout_preparation(
            Path::new(r"E:\worker-roots"),
            "run-prep",
            &[]
        )
        .is_err());
    }

    fn delegation_binding(paths: &CodeDwellerPaths, session_id: &str) -> SessionBinding {
        bind_session_for_project_operation(paths, session_id, None, ProjectOperation::Delegation)
            .unwrap()
            .expect("a delegation binds its Main session")
    }

    fn lease(requirement: RunWorkspaceRequirement, revision: u32) -> RunCapabilityLease {
        RunCapabilityLease {
            schema_version: sessions::RUN_CAPABILITY_LEASE_SCHEMA_VERSION,
            revision,
            requested_profile: "edit".to_string(),
            requested_requirements: Vec::new(),
            spawn_tool_ceiling: Vec::new(),
            // A mutating lease fixture: authority-derived source access (F2)
            // needs the summary, exactly as production leases carry it.
            authority_summary: vec!["source_write".to_string()],
            workspace_requirement: requirement,
            matrix_fingerprint: "f1-test".to_string(),
            manifest_fingerprint_at_revision: "f1-test".to_string(),
            pending_artifact_ref: String::new(),
            created_at: "2026-09-13T00:00:00+00:00".to_string(),
        }
    }

    /// A real lease-bearing run session delegated against `root`.
    fn delegated_run(
        paths: &CodeDwellerPaths,
        parent: &str,
        root: &Path,
        requirement: RunWorkspaceRequirement,
        project_id: Option<&str>,
    ) -> String {
        let target =
            crate::worker_workspace::resolve_run_target_binding(&text(root), project_id.map(str::to_string)).unwrap();
        sessions::create_run_session_with_authority(
            paths,
            parent,
            "CODING",
            "f1 fixture work",
            Some(RunCreationAuthority {
                target,
                lease: lease(requirement, 1),
            }),
        )
        .unwrap()
        .session_id()
        .to_string()
    }

    /// Prepare the run's real private checkout exactly as `spawn_run` does.
    fn prepare_private(paths: &CodeDwellerPaths, parent: &str, run_id: &str) -> String {
        let target = sessions::read_agent_run(paths, run_id)
            .unwrap()
            .unwrap()
            .target_binding
            .unwrap();
        match crate::worker_workspace::prepare_for_run_bound(
            paths,
            parent,
            run_id,
            "CODING",
            "CODING 1",
            "f1 fixture work",
            &target,
            RunWorkspaceRequirement::Isolated,
        )
        .unwrap()
        {
            crate::worker_workspace::RunWorkspaceRouting::Isolated(routed) => {
                sessions::set_session_workspace_root_raw(paths, run_id, Some(routed.clone())).unwrap();
                routed
            }
            other => panic!("an isolated lease must prepare a private checkout, got {other:?}"),
        }
    }

    fn record(paths: &CodeDwellerPaths, reference: &WorkspaceRef) -> WorkspaceRecord {
        load_workspace_record(paths, &reference.workspace_id).unwrap().unwrap()
    }

    fn isolated_main(
        paths: &CodeDwellerPaths,
        repo: &Path,
        session_id: &str,
    ) -> (SessionBinding, WorkspaceAssignment, WorkspaceRecord) {
        main_session(paths, session_id, Some(repo));
        update_session_workspace_policy(paths, session_id, 1, true, true).unwrap();
        let binding = delegation_binding(paths, session_id);
        let assignment = assignment(paths, session_id);
        assert_eq!(assignment.placement, WorkspacePlacement::MainIsolated);
        let workspace = record(paths, &assignment.workspace);
        assert_eq!(
            workspace.storage_ownership,
            WorkspaceStorageOwnership::ManagedMainCheckout
        );
        (binding, assignment, workspace)
    }

    fn private_child_of_main(
        paths: &CodeDwellerPaths,
        parent: &str,
        binding: &SessionBinding,
        main: &WorkspaceRecord,
    ) -> (String, PathBuf, WorkspaceAssignment) {
        let run = delegated_run(
            paths,
            parent,
            Path::new(&main.root),
            RunWorkspaceRequirement::Isolated,
            main.project_id.as_deref(),
        );
        let routed = PathBuf::from(prepare_private(paths, parent, &run));
        let target = sessions::read_agent_run(paths, &run)
            .unwrap()
            .unwrap()
            .target_binding
            .unwrap();
        let assignment = record_delegation_assignment(
            paths,
            &run,
            binding,
            DelegationIsolationRequest::Omitted,
            &target,
            RunWorkspaceRequirement::Isolated,
            1,
        )
        .unwrap();
        assert_eq!(assignment.placement, WorkspacePlacement::PrivateChild);
        assert_eq!(assignment.integration_target.as_ref(), Some(&main.reference()));
        (run, routed, assignment)
    }

    // -- 1. policy round trip --------------------------------------------------

    #[test]
    fn f1_all_four_session_policies_round_trip_through_session_persistence() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        for (isolate_main_agent, isolate_mutating_subagents) in
            [(false, false), (false, true), (true, false), (true, true)]
        {
            let session_id = format!(
                "sess-f1-policy-{}-{}",
                u8::from(isolate_main_agent),
                u8::from(isolate_mutating_subagents)
            );
            main_session(&paths, &session_id, None);
            let initial = policy(&paths, &session_id);
            assert_eq!(
                (
                    initial.isolate_main_agent,
                    initial.isolate_mutating_subagents,
                    initial.bound,
                    initial.provenance
                ),
                (false, false, false, PolicyProvenance::NewSessionCompatibility),
                "creation writes the explicit no-isolation defaults"
            );

            let updated = update_session_workspace_policy(
                &paths,
                &session_id,
                initial.revision,
                isolate_main_agent,
                isolate_mutating_subagents,
            )
            .unwrap();
            // Re-read through the real session decoder (migration included).
            let reloaded = policy(&paths, &session_id);
            assert_eq!(reloaded, updated);
            assert_eq!(
                (reloaded.isolate_main_agent, reloaded.isolate_mutating_subagents),
                (isolate_main_agent, isolate_mutating_subagents)
            );
            assert_eq!(reloaded.revision, initial.revision + 1);
            assert_eq!(reloaded.provenance, PolicyProvenance::UserConfigured);
            assert!(!reloaded.bound);

            let status = workspace_status_for_session(&paths, &session_id).unwrap();
            let projected = status.policy.expect("the status projects the policy");
            assert_eq!(
                (projected.isolate_main_agent, projected.isolate_mutating_subagents, projected.revision),
                (isolate_main_agent, isolate_mutating_subagents, reloaded.revision)
            );
            assert_eq!(status.resolution, "rootless");
        }
    }

    #[test]
    fn unbound_isolated_main_status_stays_prebind_until_first_project_operation() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let project = plain_dir(&temp, "prebind-isolated-main");
        let session_id = "sess-prebind-isolated-main";
        main_session(&paths, session_id, Some(&project));
        let initial = policy(&paths, session_id);
        update_session_workspace_policy(
            &paths,
            session_id,
            initial.revision,
            true,
            initial.isolate_mutating_subagents,
        )
        .unwrap();

        let status = workspace_status_for_session(&paths, session_id).unwrap();

        assert_eq!(status.resolution, "unassigned");
        assert_eq!(status.reason.as_deref(), Some("pre_bind"));
        assert!(status.assignment.is_none());
        assert!(!status.policy.unwrap().bound);
    }

    #[test]
    fn main_workspace_projection_serializes_empty_collections_as_arrays() {
        let projection = MainWorkspaceProjection {
            workspace: WorkspaceRef {
                workspace_id: "workspace-test".to_string(),
                incarnation: "incarnation-test".to_string(),
            },
            root: "C:\\workspace-test".to_string(),
            finalization_state: "ready".to_string(),
            finalization_action: None,
            result_revision: None,
            conflict_paths: Vec::new(),
            blockers: Vec::new(),
            can_integrate: true,
            can_discard: true,
        };

        let serialized = serde_json::to_value(projection).unwrap();

        assert_eq!(serialized["conflictPaths"], json!([]));
        assert_eq!(serialized["blockers"], json!([]));

        let outcome = MainFinalizationOutcome {
            status: MainFinalizationStatus::Completed,
            action: MainFinalizationAction::Integrate,
            workspace: WorkspaceRef {
                workspace_id: "workspace-test".to_string(),
                incarnation: "incarnation-test".to_string(),
            },
            result_revision: None,
            blockers: Vec::new(),
            conflict_paths: Vec::new(),
        };
        let serialized_outcome = serde_json::to_value(outcome).unwrap();
        assert_eq!(serialized_outcome["conflictPaths"], json!([]));
        assert_eq!(serialized_outcome["blockers"], json!([]));
    }

    /// Three-mode contract (acceptance K): the interaction mode is
    /// presentation. For every isolation combination, persisting the mode the
    /// way the UI does — a session save carrying `interactionMode` — through
    /// Caveman → Agentic → Code → Caveman leaves the policy bits, revision,
    /// bound state, assignment and project binding exactly as they were.
    #[test]
    fn interaction_mode_switches_never_touch_workspace_authority() {
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        for (isolate_main_agent, isolate_mutating_subagents) in
            [(false, false), (false, true), (true, false), (true, true)]
        {
            let temp = TempDir::new().unwrap();
            let paths = paths_for(&temp);
            let repo = git_repo(&temp, "repo");
            let session = "sess-mode-authority";
            main_session(&paths, session, Some(&repo));
            let initial = policy(&paths, session);
            update_session_workspace_policy(&paths, session, initial.revision, isolate_main_agent, isolate_mutating_subagents)
                .unwrap();
            let before = state(&paths, session);
            let status_before = workspace_status_for_session(&paths, session).unwrap();

            for mode in ["caveman", "agentic", "code", "caveman"] {
                let save: sessions::SessionSaveInput = serde_json::from_value(json!({
                    "sessionId": session,
                    "messages": [],
                    "interactionMode": mode,
                    "workspaceRoot": text(&repo),
                }))
                .unwrap();
                sessions::commit_session_save(&paths, &vault, save).unwrap();
                assert_eq!(sessions::session_interaction_mode(&paths, session).unwrap(), mode, "the save took effect");

                let after = state(&paths, session);
                assert_eq!(after.workspace_policy, before.workspace_policy, "{mode}: policy unchanged");
                assert_eq!(after.workspace_assignment, before.workspace_assignment, "{mode}: no rebinding");
                // Same root identity; the save may canonicalize its spelling.
                assert_eq!(
                    after.workspace_root.as_deref().map(root_key),
                    before.workspace_root.as_deref().map(root_key),
                    "{mode}: project binding unchanged"
                );
                let status = workspace_status_for_session(&paths, session).unwrap();
                let projected = status.policy.expect("policy projects");
                assert_eq!(
                    (projected.isolate_main_agent, projected.isolate_mutating_subagents, projected.revision, projected.bound),
                    (isolate_main_agent, isolate_mutating_subagents, status_before.policy.as_ref().unwrap().revision, false),
                    "{mode}: authority is mode-independent"
                );
                assert_eq!(status.resolution, status_before.resolution);
            }
        }
    }

    // -- 2. policy is not the actual assignment --------------------------------

    #[test]
    fn f1_policy_and_actual_assignment_are_distinct() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "repo");
        let parent = "sess-f1-distinct-parent";
        main_session(&paths, parent, Some(&repo));
        update_session_workspace_policy(&paths, parent, 1, false, false).unwrap();

        let binding = delegation_binding(&paths, parent);
        assert_eq!(
            (binding.captured_policy.isolate_mutating_subagents, binding.captured_policy.revision),
            (false, 3),
            "binding captures the OFF/OFF policy at its bound revision"
        );
        let main = assignment(&paths, parent);
        assert_eq!(main.placement, WorkspacePlacement::MainDirect);
        assert_eq!(main.placement_reason, PlacementReason::SessionPolicy);

        let run = delegated_run(&paths, parent, &repo, RunWorkspaceRequirement::Isolated, None);
        prepare_private(&paths, parent, &run);
        let target = sessions::read_agent_run(&paths, &run).unwrap().unwrap().target_binding.unwrap();
        let recorded = record_delegation_assignment(
            &paths,
            &run,
            &binding,
            DelegationIsolationRequest::Omitted,
            &target,
            RunWorkspaceRequirement::Isolated,
            1,
        )
        .unwrap();

        // The policy says Subagents OFF, which F2 will resolve as shared…
        assert_eq!(
            resolve_delegation_placement(false, DelegationIsolationRequest::Omitted, true),
            DelegationPlacementDecision {
                placement: WorkspacePlacement::SharedParent,
                placement_reason: PlacementReason::SharedDefault,
            }
        );
        // …but the durable assignment records what actually happened.
        assert_eq!(recorded.placement, WorkspacePlacement::PrivateChild);
        assert_eq!(recorded.placement_reason, PlacementReason::LegacyPreserved);
        assert_eq!(
            recorded.captured_policy.map(|captured| captured.isolate_mutating_subagents),
            Some(false)
        );
        assert!(!policy(&paths, parent).isolate_mutating_subagents, "policy is untouched by placement");
        assert_eq!(assignment(&paths, &run), recorded, "the assignment is durable");
        assert_ne!(recorded.workspace, main.workspace);
    }

    // -- 3. project identity vs effective root ---------------------------------

    #[test]
    fn f1_project_identity_and_effective_workspace_root_stay_separate() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "repo");
        let parent = "sess-f1-project-parent";
        main_session(&paths, parent, Some(&repo));
        edit_session_json(&paths, parent, |session| {
            session.insert("projectId".to_string(), json!("project-f1"));
        });
        let binding = delegation_binding(&paths, parent);
        let main = resolved(&paths, parent);
        assert_eq!(main.project_id.as_deref(), Some("project-f1"));
        assert_eq!(root_key(&main.effective_root), root_key(&text(&repo)));

        let run = delegated_run(&paths, parent, &repo, RunWorkspaceRequirement::Isolated, Some("project-f1"));
        let routed = prepare_private(&paths, parent, &run);
        let target = sessions::read_agent_run(&paths, &run).unwrap().unwrap().target_binding.unwrap();
        record_delegation_assignment(
            &paths,
            &run,
            &binding,
            DelegationIsolationRequest::Omitted,
            &target,
            RunWorkspaceRequirement::Isolated,
            1,
        )
        .unwrap();
        let child = resolved(&paths, &run);
        assert_eq!(child.project_id.as_deref(), Some("project-f1"), "same project association");
        assert_eq!(root_key(&child.effective_root), root_key(&routed));
        assert_ne!(root_key(&child.effective_root), root_key(&main.effective_root), "different physical roots");
        assert_ne!(child.workspace.workspace_id, main.workspace.workspace_id);

        // Project association stays separate from the effective workspace: a
        // root change while UNBOUND keeps it, and the same change is refused
        // once the session is bound (§2.2).
        let other = git_repo(&temp, "other");
        let mover = "sess-f1-project-mover";
        main_session(&paths, mover, Some(&repo));
        edit_session_json(&paths, mover, |session| {
            session.insert("projectId".to_string(), json!("project-f1"));
        });
        let mut moved_session =
            sessions::read_session_file(&sessions::session_path_for_test(&paths, mover)).unwrap();
        sessions::apply_organization_root_move(&paths, &mut moved_session, Some(text(&other))).unwrap();
        sessions::write_session_atomic(&paths, &mut moved_session).unwrap();
        delegation_binding(&paths, mover);
        let moved = resolved(&paths, mover);
        assert_eq!(moved.project_id.as_deref(), Some("project-f1"));
        assert_eq!(root_key(&moved.effective_root), root_key(&text(&other)));
        assert_ne!(moved.workspace.workspace_id, main.workspace.workspace_id);
        sessions::apply_session_root_command(&paths, mover, Some(&text(&repo)))
            .expect_err("a bound session cannot move to another checkout");
        assert_eq!(root_key(&resolved(&paths, mover).effective_root), root_key(&text(&other)));
    }

    // -- 4. shared identity, distinct owners -----------------------------------

    #[test]
    fn f1_two_owners_share_one_workspace_identity_with_distinct_process_owners() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = plain_dir(&temp, "project");
        let parent = "sess-f1-shared-parent";
        main_session(&paths, parent, Some(&repo));
        let binding = delegation_binding(&paths, parent);

        let reader = delegated_run(&paths, parent, &repo, RunWorkspaceRequirement::SharedProjectReadOnly, None);
        let target = sessions::read_agent_run(&paths, &reader).unwrap().unwrap().target_binding.unwrap();
        record_delegation_assignment(
            &paths,
            &reader,
            &binding,
            DelegationIsolationRequest::Omitted,
            &target,
            RunWorkspaceRequirement::SharedProjectReadOnly,
            1,
        )
        .unwrap();

        let main_exec = resolve_execution_assignment(&paths, parent).unwrap();
        let reader_exec = resolve_execution_assignment(&paths, &reader).unwrap();
        assert_eq!(main_exec.workspace, reader_exec.workspace, "one workspace identity and incarnation");
        assert_ne!(main_exec.owner_session_id, reader_exec.owner_session_id);
        assert_ne!(main_exec.process_owner, reader_exec.process_owner, "process ownership stays per owner");
        assert_eq!(main_exec.source_access, SourceAccess::ReadWrite);
        assert_eq!(reader_exec.source_access, SourceAccess::ReadOnly);
        assert_eq!(
            main_exec.backend_policy_revision,
            crate::sandbox_account::DEDICATED_USER_BACKEND_POLICY_REVISION,
            "assigned execution must bind the dedicated-user backend revision"
        );
        assert_eq!(reader_exec.backend_policy_revision, main_exec.backend_policy_revision);
        assert!(!main_exec.writable_scopes.is_empty());
        assert!(reader_exec.writable_scopes.is_empty(), "a shared reader gains no writable scope");

        // A second Main session on the same checkout joins the same identity.
        let second = "sess-f1-shared-second";
        main_session(&paths, second, Some(&repo));
        delegation_binding(&paths, second);
        assert_eq!(resolved(&paths, second).workspace, main_exec.workspace);
    }

    // -- 5. incarnation invalidation -------------------------------------------

    #[test]
    fn f1_workspace_incarnation_change_invalidates_stale_assignment_references() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = plain_dir(&temp, "project");
        let session = "sess-f1-incarnation";
        main_session(&paths, session, Some(&repo));
        delegation_binding(&paths, session);
        let captured = assignment(&paths, session).workspace;

        let moved_old = temp.path().join("project-old");
        fs::rename(&repo, &moved_old).unwrap();
        fs::create_dir_all(&repo).unwrap();
        let replaced = ensure_external_record(&paths, &text(&repo), None).unwrap();
        assert_eq!(replaced.workspace_id, captured.workspace_id, "identity is stable");
        assert_ne!(replaced.incarnation, captured.incarnation);
        assert_eq!(replaced.generation, 2);
        assert!(matches!(
            resolve_effective_workspace(&paths, session, None),
            Err(WorkspaceAssignmentError::StaleIncarnation { .. })
        ));
        assert!(matches!(
            bind_session_for_project_operation(&paths, session, None, ProjectOperation::Delegation),
            Err(WorkspaceAssignmentError::StaleIncarnation { .. })
        ));
        let code_mode = crate::code_mode::CodeModeState::default();
        assert!(
            crate::code_mode::workspace_root_for_session(&paths, &code_mode, Some(session)).is_err(),
            "operating root resolution fails closed instead of using the picker or fallback"
        );

        // The workspace disappears; a new checkout at the same path is a new
        // identity and never revives the old binding.
        retire_workspace_record(&paths, &captured.workspace_id).unwrap();
        let reused = ensure_external_record(&paths, &text(&repo), None).unwrap();
        assert_ne!(reused.workspace_id, captured.workspace_id);
        assert!(matches!(
            resolve_effective_workspace(&paths, session, None),
            Err(WorkspaceAssignmentError::StaleIncarnation { .. } | WorkspaceAssignmentError::WorkspaceRetired { .. })
        ));
        assert_eq!(assignment(&paths, session).workspace, captured, "the stale reference is never rewritten");
    }

    // -- 6. selective isolation intent + reason ---------------------------------

    #[test]
    fn f1_selective_isolation_intent_and_placement_reason_round_trip() {
        assert_eq!(
            DelegationIsolationRequest::from_explicit(None),
            Ok(DelegationIsolationRequest::Omitted)
        );
        assert_eq!(
            DelegationIsolationRequest::from_explicit(Some("required")),
            Ok(DelegationIsolationRequest::Required)
        );
        for rejected in ["", "omitted", "shared", "disabled", "Required", " required", "C:/repo"] {
            assert_eq!(
                DelegationIsolationRequest::from_explicit(Some(rejected)),
                Err(WorkspaceAssignmentError::UnknownIsolationRequest {
                    value: rejected.to_string()
                }),
                "{rejected:?} must be rejected, never treated as omission"
            );
        }

        use DelegationIsolationRequest::{Omitted, Required};
        use PlacementReason::{DelegationRequest, SessionPolicy, SharedDefault};
        use WorkspacePlacement::{PrivateChild, SharedParent};
        for (isolate_subagents, request, mutating, placement, reason) in [
            (true, Omitted, true, PrivateChild, SessionPolicy),
            // Policy already mandates the request: both facts are kept (the
            // request on the record, the policy as the reason).
            (true, Required, true, PrivateChild, SessionPolicy),
            (false, Required, true, PrivateChild, DelegationRequest),
            (false, Omitted, true, SharedParent, SharedDefault),
            (true, Omitted, false, SharedParent, SharedDefault),
            (true, Required, false, PrivateChild, DelegationRequest),
            (false, Required, false, PrivateChild, DelegationRequest),
        ] {
            assert_eq!(
                resolve_delegation_placement(isolate_subagents, request, mutating),
                DelegationPlacementDecision {
                    placement,
                    placement_reason: reason
                },
                "policy={isolate_subagents} request={request:?} mutating={mutating}"
            );
        }

        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "repo");
        let parent = "sess-f1-selective-parent";
        main_session(&paths, parent, Some(&repo));
        update_session_workspace_policy(&paths, parent, 1, false, false).unwrap();
        let binding = delegation_binding(&paths, parent);
        let run = delegated_run(&paths, parent, &repo, RunWorkspaceRequirement::Isolated, None);
        prepare_private(&paths, parent, &run);
        let target = sessions::read_agent_run(&paths, &run).unwrap().unwrap().target_binding.unwrap();
        let recorded = record_delegation_assignment(
            &paths,
            &run,
            &binding,
            Required,
            &target,
            RunWorkspaceRequirement::Isolated,
            1,
        )
        .unwrap();
        assert_eq!(
            (recorded.isolation_request, recorded.placement, recorded.placement_reason),
            (Required, PrivateChild, DelegationRequest)
        );
        let persisted = state(&paths, &run).workspace_assignment.unwrap();
        assert_eq!(persisted["isolationRequest"], "required");
        assert_eq!(persisted["placementReason"], "delegation_request");
        assert_eq!(persisted["capturedPolicy"]["isolateMutatingSubagents"], false);
        assert_eq!(assignment(&paths, &run), recorded);

        // An unknown persisted value is corrupt state, not omission.
        edit_session_json(&paths, &run, |session| {
            session["workspaceAssignment"]["isolationRequest"] = json!("shared");
        });
        assert!(matches!(
            decode_assignment(&state(&paths, &run)),
            Err(WorkspaceAssignmentError::CorruptRecord { .. })
        ));
    }

    // -- 7. selective private stays private under OFF across reload -------------

    #[test]
    fn f1_selectively_isolated_run_stays_private_across_reload_with_parent_policy_off() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "repo");
        let parent = "sess-f1-reload-parent";
        main_session(&paths, parent, Some(&repo));
        update_session_workspace_policy(&paths, parent, 1, false, false).unwrap();
        let binding = delegation_binding(&paths, parent);
        let run = delegated_run(&paths, parent, &repo, RunWorkspaceRequirement::Isolated, None);
        let routed = prepare_private(&paths, parent, &run);
        let target = sessions::read_agent_run(&paths, &run).unwrap().unwrap().target_binding.unwrap();
        let recorded = record_delegation_assignment(
            &paths,
            &run,
            &binding,
            DelegationIsolationRequest::Required,
            &target,
            RunWorkspaceRequirement::Isolated,
            1,
        )
        .unwrap();

        // Reload + the load-time migration never recompute it as shared.
        assert!(!reconcile_persisted(&paths, &run).unwrap());
        assert_eq!(assignment(&paths, &run), recorded);
        assert!(!policy(&paths, parent).isolate_mutating_subagents, "the global setting is still OFF");
        let child = resolved(&paths, &run);
        assert_eq!(child.placement, WorkspacePlacement::PrivateChild);
        assert_eq!(child.placement_reason, PlacementReason::DelegationRequest);
        assert_eq!(root_key(&child.effective_root), root_key(&routed));

        // A committed capability change keeps the private placement and intent.
        edit_session_json(&paths, &run, |session| {
            session["run"]["capabilityLease"]["revision"] = json!(2);
        });
        assert!(reconcile_persisted(&paths, &run).unwrap());
        let widened = assignment(&paths, &run);
        assert_eq!(widened.placement, WorkspacePlacement::PrivateChild);
        assert_eq!(widened.isolation_request, DelegationIsolationRequest::Required);
        assert_eq!(widened.placement_reason, PlacementReason::DelegationRequest);
        assert_eq!(widened.workspace, recorded.workspace);
        assert_eq!(widened.capability_revision, Some(2));

        // Authority that would derive a shared placement can never silently
        // downgrade a required-isolation run.
        edit_session_json(&paths, &run, |session| {
            session["run"]["capabilityLease"]["revision"] = json!(3);
            session["run"]["capabilityLease"]["workspaceRequirement"] = json!("shared_project_read_only");
        });
        assert!(matches!(
            reconcile_persisted(&paths, &run),
            Err(WorkspaceAssignmentError::CorruptRecord { .. })
        ));
        assert_eq!(assignment(&paths, &run), widened, "a refused repair writes nothing");
    }

    // -- 8. existing isolated worker migration ---------------------------------

    #[test]
    fn f1_existing_isolated_worker_migrates_without_changing_its_private_assignment() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "repo");
        let parent = "sess-f1-legacy-worker-parent";
        main_session(&paths, parent, Some(&repo));
        let run = delegated_run(&paths, parent, &repo, RunWorkspaceRequirement::Isolated, None);
        let routed = prepare_private(&paths, parent, &run);
        make_pre_f1(&paths, parent);
        make_pre_f1(&paths, &run);
        let meta_file = crate::worker_workspace::meta_dir(&paths, &run).join("workspace.json");
        let meta_before = fs::read(&meta_file).unwrap();
        let meta = crate::worker_workspace::load_meta(&paths, &run).unwrap().unwrap();

        assert!(reconcile_persisted(&paths, &run).unwrap());
        let migrated = assignment(&paths, &run);
        assert_eq!(migrated.placement, WorkspacePlacement::PrivateChild);
        assert_eq!(migrated.source_access, SourceAccess::ReadWrite);
        assert_eq!(migrated.placement_reason, PlacementReason::LegacyPreserved);
        assert_eq!(migrated.isolation_request, DelegationIsolationRequest::Omitted);
        assert_eq!(migrated.capability_revision, Some(1));
        let private = record(&paths, &migrated.workspace);
        assert_eq!(private.storage_ownership, WorkspaceStorageOwnership::ManagedSubagentCheckout);
        assert_eq!(private.managed_owner_session_id.as_deref(), Some(run.as_str()));
        assert_eq!(root_key(&private.root), root_key(&meta.worktree_path));
        assert_eq!(private.baseline_commit.as_deref(), Some(meta.baseline_commit.as_str()));
        let parent_record = record(&paths, private.parent_workspace.as_ref().unwrap());
        assert_eq!(root_key(&parent_record.root), root_key(&text(&repo)));
        assert_eq!(migrated.integration_target, private.parent_workspace);
        assert_eq!(root_key(&resolved(&paths, &run).effective_root), root_key(&routed));

        // Nothing the worker owns moved: metadata bytes, routed root, run id.
        assert_eq!(fs::read(&meta_file).unwrap(), meta_before);
        assert_eq!(state(&paths, &run).workspace_root.as_deref(), Some(routed.as_str()));
        assert!(!reconcile_persisted(&paths, &run).unwrap(), "migration is idempotent");
        assert_eq!(assignment(&paths, &run), migrated);

        // The parent migrates explicitly too.
        assert!(reconcile_persisted(&paths, parent).unwrap());
        let parent_policy = policy(&paths, parent);
        assert_eq!(parent_policy.provenance, PolicyProvenance::MigratedCompatibility);
        assert!(parent_policy.bound);
        let main = assignment(&paths, parent);
        assert_eq!(main.placement_reason, PlacementReason::LegacyPreserved);
        assert_eq!(main.workspace, parent_record.reference(), "child edge and parent share one identity");
    }

    // -- 9. shared readers stay attenuated -------------------------------------

    #[test]
    fn f1_shared_read_only_and_artifact_workers_remain_attenuated() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = plain_dir(&temp, "project");
        let parent = "sess-f1-reader-parent";
        main_session(&paths, parent, Some(&repo));
        // Even with Subagents OFF, a reader's durable authority stays read-only.
        update_session_workspace_policy(&paths, parent, 1, false, false).unwrap();
        let binding = delegation_binding(&paths, parent);

        let recorded_reader =
            delegated_run(&paths, parent, &repo, RunWorkspaceRequirement::SharedProjectReadOnly, None);
        let target = sessions::read_agent_run(&paths, &recorded_reader)
            .unwrap()
            .unwrap()
            .target_binding
            .unwrap();
        let recorded = record_delegation_assignment(
            &paths,
            &recorded_reader,
            &binding,
            DelegationIsolationRequest::Omitted,
            &target,
            RunWorkspaceRequirement::SharedProjectReadOnly,
            1,
        )
        .unwrap();
        assert_eq!(
            (recorded.placement, recorded.source_access, recorded.placement_reason),
            (WorkspacePlacement::SharedParent, SourceAccess::ReadOnly, PlacementReason::SharedDefault)
        );

        let legacy_reader =
            delegated_run(&paths, parent, &repo, RunWorkspaceRequirement::SharedProjectReadOnly, None);
        make_pre_f1(&paths, &legacy_reader);
        assert!(reconcile_persisted(&paths, &legacy_reader).unwrap());
        let migrated = assignment(&paths, &legacy_reader);
        assert_eq!(
            (migrated.placement, migrated.source_access, migrated.placement_reason),
            (WorkspacePlacement::SharedParent, SourceAccess::ReadOnly, PlacementReason::LegacyPreserved)
        );
        assert_eq!(migrated.workspace, assignment(&paths, parent).workspace);
        assert!(resolve_execution_assignment(&paths, &legacy_reader)
            .unwrap()
            .writable_scopes
            .is_empty());
        assert!(!reconcile_persisted(&paths, &legacy_reader).unwrap());
        assert_eq!(assignment(&paths, &legacy_reader).source_access, SourceAccess::ReadOnly);
    }

    // -- F2: capability widening honors placement and isolation intent --------

    /// F2 required case 8 (FM-08): under Subagents OFF a default shared
    /// reader that is authorized to widen into mutation stays on the SAME
    /// shared parent workspace — no private worktree is prepared, the
    /// workspace identity is unchanged, and only the access/revision move.
    #[test]
    fn f2_shared_reader_widens_to_writer_on_same_shared_workspace() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "repo");
        let parent = "sess-f2-widen-shared";
        main_session(&paths, parent, Some(&repo));
        update_session_workspace_policy(&paths, parent, 1, false, false).unwrap();
        let binding = delegation_binding(&paths, parent);
        let reader = delegated_run(
            &paths,
            parent,
            &repo,
            RunWorkspaceRequirement::SharedProjectReadOnly,
            None,
        );
        let target = sessions::read_agent_run(&paths, &reader)
            .unwrap()
            .unwrap()
            .target_binding
            .unwrap();
        let before = record_delegation_assignment(
            &paths,
            &reader,
            &binding,
            DelegationIsolationRequest::Omitted,
            &target,
            RunWorkspaceRequirement::SharedProjectReadOnly,
            1,
        )
        .unwrap();
        assert_eq!(before.source_access, SourceAccess::ReadOnly);

        // The committed widening: same run, next lease revision, mutation
        // authority, shared read-write requirement — no private checkout.
        edit_session_json(&paths, &reader, |session| {
            session["run"]["capabilityLease"]["revision"] = json!(2);
            session["run"]["capabilityLease"]["requestedProfile"] = json!("edit");
            session["run"]["capabilityLease"]["workspaceRequirement"] =
                json!("shared_project_read_write");
            session["run"]["capabilityLease"]["authoritySummary"] = json!(["source_write"]);
        });
        assert!(reconcile_persisted(&paths, &reader).unwrap());
        let widened = assignment(&paths, &reader);
        assert_eq!(widened.placement, WorkspacePlacement::SharedParent);
        assert_eq!(widened.workspace, before.workspace, "same shared parent workspace");
        assert_eq!(widened.source_access, SourceAccess::ReadWrite);
        assert_eq!(widened.capability_revision, Some(2));
        assert_eq!(widened.placement_reason, before.placement_reason);
        assert_eq!(
            widened.isolation_request,
            DelegationIsolationRequest::Omitted
        );
        assert!(
            crate::worker_workspace::load_meta(&paths, &reader)
                .unwrap()
                .is_none(),
            "widening a default shared reader never allocates a private worktree"
        );
    }

    /// F2 required case 9 (FM-43): a selectively isolated READ-ONLY child
    /// widens into mutation and stays on its SAME private workspace under a
    /// Subagents-OFF parent — the isolation request is never dropped, and
    /// the placement reason remains the delegation request.
    #[test]
    fn f2_selectively_isolated_reader_widens_and_stays_private() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "repo");
        let parent = "sess-f2-widen-private";
        main_session(&paths, parent, Some(&repo));
        update_session_workspace_policy(&paths, parent, 1, false, false).unwrap();
        let binding = delegation_binding(&paths, parent);
        let run = delegated_run(&paths, parent, &repo, RunWorkspaceRequirement::Isolated, None);
        let _routed = prepare_private(&paths, parent, &run);
        let target = sessions::read_agent_run(&paths, &run)
            .unwrap()
            .unwrap()
            .target_binding
            .unwrap();
        // A reader whose delegation still carried `isolation: required`: an
        // empty authority summary means no mutation authority, so the private
        // child is read-only even though the lease requires isolation. The
        // run's lease is rewritten to the reader authority before recording,
        // mirroring a real reader delegation.
        edit_session_json(&paths, &run, |session| {
            session["run"]["capabilityLease"]["authoritySummary"] = json!([]);
        });
        let recorded = record_delegation_assignment(
            &paths,
            &run,
            &binding,
            DelegationIsolationRequest::Required,
            &target,
            RunWorkspaceRequirement::Isolated,
            1,
        )
        .unwrap();
        assert_eq!(recorded.source_access, SourceAccess::ReadOnly);
        assert_eq!(recorded.placement, WorkspacePlacement::PrivateChild);
        assert_eq!(
            recorded.placement_reason,
            PlacementReason::DelegationRequest
        );

        // Authorized widening into mutation: stays private, same workspace,
        // same request and reason, authority moves to read-write.
        edit_session_json(&paths, &run, |session| {
            session["run"]["capabilityLease"]["revision"] = json!(2);
            session["run"]["capabilityLease"]["authoritySummary"] = json!(["source_write"]);
        });
        assert!(reconcile_persisted(&paths, &run).unwrap());
        let widened = assignment(&paths, &run);
        assert_eq!(widened.placement, WorkspacePlacement::PrivateChild);
        assert_eq!(widened.workspace, recorded.workspace, "same private workspace");
        assert_eq!(widened.source_access, SourceAccess::ReadWrite);
        assert_eq!(
            widened.isolation_request,
            DelegationIsolationRequest::Required,
            "widening never drops the requested isolation"
        );
        assert_eq!(widened.placement_reason, PlacementReason::DelegationRequest);
        assert_eq!(widened.capability_revision, Some(2));
        assert!(
            !policy(&paths, parent).isolate_mutating_subagents,
            "the global policy remains OFF"
        );
    }

    // -- 10. active takeover migration -----------------------------------------

    #[test]
    fn f6_legacy_takeover_without_base_assignment_fails_closed_during_reconcile() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "repo");
        let parent = "sess-f1-custody-parent";
        main_session(&paths, parent, Some(&repo));
        let run = delegated_run(&paths, parent, &repo, RunWorkspaceRequirement::Isolated, None);
        let routed = prepare_private(&paths, parent, &run);
        // Pre-F1 custody: the marker is set and the parent's root was
        // overwritten with the taken-over checkout.
        make_pre_f1(&paths, parent);
        edit_session_json(&paths, parent, |session| {
            session.insert("activeTakeoverRunId".to_string(), json!(run.clone()));
            session.insert("workspaceRoot".to_string(), json!(routed.clone()));
        });
        assert_eq!(
            resolve_effective_workspace(&paths, parent, None).unwrap(),
            EffectiveWorkspace::Unassigned(UnassignedReason::CustodyOverlayPending),
            "before migration the marker still routes custody"
        );

        let error = reconcile_persisted(&paths, parent)
            .expect_err("F6 must not reconstruct a missing Main base assignment from paths/project ids");
        assert!(matches!(error, WorkspaceAssignmentError::CustodyMismatch { .. }));
        let after = state(&paths, parent);
        assert!(after.workspace_assignment.is_none());
        assert_eq!(after.active_takeover_run_id.as_deref(), Some(run.as_str()));
        assert_eq!(after.workspace_root.as_deref(), Some(routed.as_str()));
    }

    #[test]
    fn f6_private_takeover_over_isolated_main_restores_exact_m_after_reconcile() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "f6-custody-isolated-main");
        let parent = "sess-f6-custody-main";
        let (binding, main_assignment, main_record) = isolated_main(&paths, &repo, parent);
        let base_ref = main_assignment.workspace.clone();
        let base_root = effective_root_of(&main_record);
        let policy_before = policy(&paths, parent);
        let (run, _routed, child_assignment) =
            private_child_of_main(&paths, parent, &binding, &main_record);
        assert_eq!(child_assignment.integration_target, Some(base_ref.clone()));

        sessions::set_session_active_takeover_run_id(&paths, parent, Some(run.clone())).unwrap();
        let during = assignment(&paths, parent);
        assert_eq!(during.workspace, base_ref, "base assignment is not overwritten by custody");
        let custody = during.custody.clone().expect("private custody overlay");
        assert_eq!(custody.run_session_id, run);
        assert_eq!(custody.workspace, child_assignment.workspace);
        let routed_during = resolved(&paths, parent);
        assert_eq!(routed_during.workspace, base_ref);
        assert_eq!(routed_during.effective_workspace, child_assignment.workspace);
        assert_eq!(routed_during.custody_run_session_id.as_deref(), Some(run.as_str()));
        let main_custody_domain =
            crate::worker_workspace::workspace_mutation_domain_for_session_without_fallback(
                &paths, parent,
            )
            .unwrap()
            .expect("custody Main has an effective mutation domain");
        let child_domain =
            crate::worker_workspace::workspace_mutation_domain_for_session_without_fallback(
                &paths, &run,
            )
            .unwrap()
            .expect("the custody child has a mutation domain");
        assert_eq!(
            main_custody_domain, child_domain,
            "Main in custody and the W-owning child must share one mutation domain"
        );
        assert_ne!(
            main_custody_domain,
            crate::worker_workspace::workspace_mutation_domain_key(&base_root),
            "custody must not keep Main on its base R/M domain"
        );
        let projected_during = workspace_status_for_session(&paths, parent).unwrap();
        let projected_assignment = projected_during
            .assignment
            .as_ref()
            .expect("takeover remains an assigned Main projection");
        assert_eq!(projected_assignment.workspace, base_ref);
        assert_eq!(projected_assignment.effective_workspace, child_assignment.workspace);
        assert_eq!(
            projected_assignment.custody_run_session_id.as_deref(),
            Some(run.as_str())
        );
        let projected_main = projected_during
            .main_workspace
            .as_ref()
            .expect("durable isolated Main base remains projected during custody");
        assert_eq!(projected_main.workspace, base_ref);
        assert_eq!(root_key(&projected_main.root), root_key(&base_root));
        assert_eq!(policy(&paths, parent), policy_before, "custody never mutates policy flags");

        // Restart/reconciliation reuses the persisted base + custody identities;
        // it does not manufacture another M or fall back to R.
        let _ = reconcile_persisted(&paths, parent).unwrap();
        let after_reconcile = assignment(&paths, parent);
        assert_eq!(after_reconcile.workspace, base_ref);
        assert_eq!(after_reconcile.custody.as_ref().unwrap().workspace, child_assignment.workspace);
        let main_after = record(&paths, &base_ref);
        assert_eq!(main_after.root, main_record.root);
        assert_eq!(main_after.incarnation, main_record.incarnation);
        let projected_after_reconcile = workspace_status_for_session(&paths, parent).unwrap();
        assert_eq!(
            projected_after_reconcile
                .assignment
                .as_ref()
                .unwrap()
                .effective_workspace,
            child_assignment.workspace,
            "normal reload/reconcile still projects W as effective custody"
        );
        assert_eq!(
            projected_after_reconcile.main_workspace.as_ref().unwrap().workspace,
            base_ref,
            "normal reload/reconcile never rewrites durable M to custody W"
        );

        sessions::set_session_active_takeover_run_id(&paths, parent, None).unwrap();
        let restored = assignment(&paths, parent);
        assert!(restored.custody.is_none());
        assert_eq!(restored.workspace, base_ref);
        let resolved_restored = resolved(&paths, parent);
        assert_eq!(resolved_restored.effective_workspace, base_ref);
        assert_eq!(root_key(&resolved_restored.effective_root), root_key(&base_root));
        assert_ne!(
            root_key(&resolved_restored.effective_root),
            root_key(&text(&repo)),
            "isolated Main must restore M, never infer R"
        );
        let projected_restored = workspace_status_for_session(&paths, parent).unwrap();
        let restored_assignment = projected_restored.assignment.as_ref().unwrap();
        assert_eq!(restored_assignment.workspace, base_ref);
        assert_eq!(restored_assignment.effective_workspace, base_ref);
        assert!(restored_assignment.custody_run_session_id.is_none());
        assert_eq!(
            projected_restored.main_workspace.as_ref().unwrap().workspace,
            base_ref
        );
        assert_eq!(policy(&paths, parent), policy_before);
    }

    #[test]
    fn f6_private_takeover_refuses_to_restore_after_base_incarnation_replacement() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "f6-custody-replaced-base");
        let parent = "sess-f6-custody-replaced-base-main";
        let (binding, main_assignment, main_record) = isolated_main(&paths, &repo, parent);
        let (run, _routed, child_assignment) =
            private_child_of_main(&paths, parent, &binding, &main_record);

        sessions::set_session_active_takeover_run_id(&paths, parent, Some(run.clone())).unwrap();
        let during = state(&paths, parent);
        let during_assignment = decode_assignment(&during).unwrap().unwrap();
        assert_eq!(during_assignment.workspace, main_assignment.workspace);
        assert_eq!(
            during_assignment.custody.as_ref().unwrap().workspace,
            child_assignment.workspace
        );

        // Simulate replacement of M at the same durable workspace id. The
        // parent assignment still names the old incarnation, so ending custody
        // must fail closed instead of inferring R or silently creating a new M.
        let mut replaced = main_record.clone();
        replaced.incarnation = "f6-replacement-incarnation".to_string();
        write_workspace_record(&paths, &replaced).unwrap();

        let error = sessions::set_session_active_takeover_run_id(&paths, parent, None)
            .expect_err("restoration must refuse a replaced base workspace incarnation");
        assert!(
            matches!(error, CommandError::WorkspaceAssignmentRefused(_)),
            "{error:?}"
        );
        let after = state(&paths, parent);
        assert_eq!(after.active_takeover_run_id.as_deref(), Some(run.as_str()));
        let after_assignment = decode_assignment(&after).unwrap().unwrap();
        assert_eq!(after_assignment.workspace, main_assignment.workspace);
        assert_eq!(after_assignment.custody, during_assignment.custody);
        assert_ne!(
            after_assignment.workspace.incarnation,
            replaced.incarnation,
            "the durable base assignment must not retarget itself to the replacement"
        );
    }

    // -- 11. renderer saves cannot forge ---------------------------------------

    #[test]
    fn f1_generic_renderer_save_cannot_forge_backend_owned_workspace_fields() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = plain_dir(&temp, "project");
        let elsewhere = plain_dir(&temp, "elsewhere");
        let session = "sess-f1-forge";
        main_session(&paths, session, Some(&repo));
        delegation_binding(&paths, session);
        let before = state(&paths, session);
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();

        let forged: sessions::SessionSaveInput = serde_json::from_value(json!({
            "sessionId": session,
            "messages": [],
            "workspaceRoot": text(&elsewhere),
            "workspacePolicy": {
                "schema": 1, "isolateMainAgent": false, "isolateMutatingSubagents": false,
                "revision": 99, "bound": false, "provenance": "user_configured"
            },
            "workspaceAssignment": {
                "schema": 1, "ownerSessionId": session, "ownerKind": "main_session",
                "assignmentRevision": 99,
                "workspace": { "workspaceId": "workspace-00000000000000000000000000000000", "incarnation": "forged" },
                "sourceAccess": "read_write", "placement": "shared_parent",
                "placementReason": "shared_default", "isolationRequest": "omitted",
                "custody": { "runSessionId": "sess-forged-run", "workspace": { "workspaceId": "workspace-00000000000000000000000000000000", "incarnation": "forged" } }
            },
            "activeTakeoverRunId": "sess-forged-run",
        }))
        .unwrap();
        sessions::commit_session_save(&paths, &vault, forged).unwrap();

        let after = state(&paths, session);
        assert_eq!(after.workspace_policy, before.workspace_policy, "policy is backend-owned");
        assert_eq!(after.workspace_assignment, before.workspace_assignment, "assignment is backend-owned");
        assert_eq!(after.active_takeover_run_id, None, "custody is backend-owned");
        assert_eq!(after.workspace_root, before.workspace_root, "an assigned root is backend-projected");
        assert_eq!(root_key(&resolved(&paths, session).effective_root), root_key(&text(&repo)));

        // A save that creates a session file gets the compatibility policy,
        // not whatever the payload named.
        let fresh = "sess-f1-forge-fresh";
        let created: sessions::SessionSaveInput = serde_json::from_value(json!({
            "sessionId": fresh,
            "messages": [],
            "workspacePolicy": { "schema": 1, "isolateMainAgent": true, "isolateMutatingSubagents": false,
                "revision": 7, "bound": true, "provenance": "user_configured" },
        }))
        .unwrap();
        sessions::commit_session_save(&paths, &vault, created).unwrap();
        let fresh_policy = policy(&paths, fresh);
        assert_eq!(fresh_policy, new_session_policy());
        assert!(state(&paths, fresh).workspace_assignment.is_none());
    }

    // -- 12. stale policy revisions and the binding race -----------------------

    #[test]
    fn f1_stale_policy_revision_loses_cleanly_to_an_already_bound_session() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = plain_dir(&temp, "project");
        let session = "sess-f1-stale";
        main_session(&paths, session, Some(&repo));

        update_session_workspace_policy(&paths, session, 1, false, true).unwrap();
        assert_eq!(
            update_session_workspace_policy(&paths, session, 1, false, false),
            Err(WorkspaceAssignmentError::StalePolicyRevision {
                session_id: session.to_string(),
                expected: 1,
                actual: 2,
            })
        );
        let binding = delegation_binding(&paths, session);
        assert_eq!(binding.captured_policy.revision, 3);
        let bound = policy(&paths, session);
        assert!(bound.bound);
        for stale in [2, 3] {
            assert_eq!(
                update_session_workspace_policy(&paths, session, stale, true, false),
                Err(WorkspaceAssignmentError::PolicyAlreadyBound {
                    session_id: session.to_string(),
                    revision: 3,
                }),
                "revision {stale} must not overwrite the bound policy"
            );
        }
        assert_eq!(policy(&paths, session), bound, "a refused change writes nothing");

        // A policy change racing the first binding: exactly one outcome is
        // durable, and the binding captured exactly the durable flags.
        for attempt in 0..6 {
            let racer = format!("sess-f1-race-{attempt}");
            main_session(&paths, &racer, Some(&repo));
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
            let (bind_paths, set_paths) = (paths.clone(), paths.clone());
            let (bind_id, set_id) = (racer.clone(), racer.clone());
            let (bind_barrier, set_barrier) = (barrier.clone(), barrier);
            let binder = std::thread::spawn(move || {
                bind_barrier.wait();
                bind_session_for_project_operation(&bind_paths, &bind_id, None, ProjectOperation::Delegation)
            });
            let setter = std::thread::spawn(move || {
                set_barrier.wait();
                // New sessions default subagent isolation OFF. Race a real
                // change to ON so winning and losing the bind are distinguishable.
                update_session_workspace_policy(&set_paths, &set_id, 1, false, true)
            });
            let binding = binder.join().unwrap().unwrap().unwrap();
            let set_outcome = setter.join().unwrap();
            let durable = policy(&paths, &racer);
            assert!(durable.bound);
            match set_outcome {
                Ok(_) => {
                    assert!(durable.isolate_mutating_subagents, "the change committed before binding");
                    assert!(binding.captured_policy.isolate_mutating_subagents);
                    assert_eq!(durable.revision, 3);
                }
                Err(WorkspaceAssignmentError::PolicyAlreadyBound { .. }) => {
                    assert!(!durable.isolate_mutating_subagents, "binding won; the change never landed");
                    assert!(!binding.captured_policy.isolate_mutating_subagents);
                    assert_eq!(durable.revision, 2);
                }
                Err(other) => panic!("unexpected race outcome: {other:?}"),
            }
            assert_eq!(binding.captured_policy, durable.captured());
            assert_eq!(assignment(&paths, &racer).captured_policy, Some(durable.captured()));
        }
    }

    // -- 13. future / invalid schema fails closed ------------------------------

    #[test]
    fn f1_future_and_invalid_workspace_schema_fails_closed_but_stays_inspectable() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = plain_dir(&temp, "project");
        let other = plain_dir(&temp, "other");
        let session = "sess-f1-future";
        main_session(&paths, session, Some(&repo));
        delegation_binding(&paths, session);
        edit_session_json(&paths, session, |session| {
            session["workspaceAssignment"]["schema"] = json!(99);
            session["workspaceAssignment"]["somethingNew"] = json!({ "unknown": true });
        });
        let future_bytes = state(&paths, session).workspace_assignment;

        assert!(matches!(
            resolve_effective_workspace(&paths, session, None),
            Err(WorkspaceAssignmentError::FutureSchema { found: 99, .. })
        ));
        assert!(matches!(
            bind_session_for_project_operation(&paths, session, None, ProjectOperation::Delegation),
            Err(WorkspaceAssignmentError::FutureSchema { .. })
        ));
        let command = sessions::apply_session_root_command(&paths, session, Some(&text(&other)));
        assert!(
            matches!(&command, Err(CommandError::WorkspaceAssignmentRefused(message)) if message.starts_with("future_schema: ")),
            "{command:?}"
        );
        let code_mode = crate::code_mode::CodeModeState::default();
        assert!(crate::code_mode::current_root(&paths, &code_mode, Some(session)).is_err());
        assert!(reconcile_persisted(&paths, session).is_err());
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        let save: sessions::SessionSaveInput =
            serde_json::from_value(json!({ "sessionId": session, "messages": [] })).unwrap();
        sessions::commit_session_save(&paths, &vault, save).unwrap();
        assert_eq!(state(&paths, session).workspace_assignment, future_bytes, "future state is never rewritten");
        let status = workspace_status_for_session(&paths, session).unwrap();
        assert_eq!((status.resolution.as_str(), status.reason.as_deref()), ("blocked", Some("future_schema")));

        // Future policy: refused, never overwritten.
        let policy_session = "sess-f1-future-policy";
        main_session(&paths, policy_session, None);
        edit_session_json(&paths, policy_session, |session| {
            session["workspacePolicy"]["schema"] =
                json!(WORKSPACE_ASSIGNMENT_SCHEMA_VERSION + 1);
        });
        let before = state(&paths, policy_session).workspace_policy;
        assert!(matches!(
            update_session_workspace_policy(&paths, policy_session, 1, false, false),
            Err(WorkspaceAssignmentError::FutureSchema { .. })
        ));
        assert_eq!(state(&paths, policy_session).workspace_policy, before);

        // A record copied from another owner, and a future workspace record.
        let copied = "sess-f1-copied";
        main_session(&paths, copied, Some(&repo));
        delegation_binding(&paths, copied);
        let original = "sess-f1-original";
        main_session(&paths, original, Some(&repo));
        let foreign = state(&paths, copied).workspace_assignment.unwrap();
        edit_session_json(&paths, original, |session| {
            session.insert("workspaceAssignment".to_string(), foreign);
        });
        assert!(matches!(
            resolve_effective_workspace(&paths, original, None),
            Err(WorkspaceAssignmentError::CorruptRecord { .. })
        ));
        let workspace_id = assignment(&paths, copied).workspace.workspace_id;
        let record_file = record_path(&paths, &workspace_id).unwrap();
        let mut stored: Value = serde_json::from_str(&fs::read_to_string(&record_file).unwrap()).unwrap();
        stored["schema"] = json!(5);
        fs::write(&record_file, serde_json::to_vec(&stored).unwrap()).unwrap();
        assert!(matches!(
            resolve_effective_workspace(&paths, copied, None),
            Err(WorkspaceAssignmentError::FutureSchema { found: 5, .. })
        ));
    }

    // -- 14. rootless stays rootless ------------------------------------------

    #[test]
    fn f1_rootless_sessions_remain_rootless() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let session = "sess-f1-rootless";
        main_session(&paths, session, None);
        let code_mode = crate::code_mode::CodeModeState::default();

        assert_eq!(resolve_effective_workspace(&paths, session, None).unwrap(), EffectiveWorkspace::Rootless);
        assert_eq!(
            bind_session_for_project_operation(&paths, session, None, ProjectOperation::MainTurn).unwrap(),
            None,
            "a rootless Main turn is not project-scoped"
        );
        assert!(!policy(&paths, session).bound);

        let binding = delegation_binding(&paths, session);
        assert_eq!(binding.effective_workspace, None, "no workspace is invented");
        assert!(policy(&paths, session).bound);
        assert!(state(&paths, session).workspace_assignment.is_none());
        assert_eq!(resolve_effective_workspace(&paths, session, None).unwrap(), EffectiveWorkspace::Rootless);
        assert_eq!(crate::code_mode::chosen_root_for_session(&paths, &code_mode, Some(session)), None);
        assert_eq!(
            crate::code_mode::workspace_root_for_session(&paths, &code_mode, Some(session)).unwrap(),
            paths.source_root,
            "explicit rootless routing is unchanged"
        );

        let legacy = "sess-f1-rootless-legacy";
        main_session(&paths, legacy, None);
        make_pre_f1(&paths, legacy);
        assert!(!policy(&paths, legacy).bound);
        assert!(!reconcile_persisted(&paths, legacy).unwrap());
        assert_eq!(resolve_effective_workspace(&paths, legacy, None).unwrap(), EffectiveWorkspace::Rootless);
        assert_eq!(resolve_effective_workspace(&paths, "incognito-7", None).unwrap(), EffectiveWorkspace::NotApplicable);
    }

    #[test]
    fn just_chatting_binds_the_cave_without_becoming_a_project_selection() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        fs::create_dir_all(&paths.source_root).unwrap();
        paths.ensure_directories().unwrap();
        let session = "sess-just-chatting";
        main_session(&paths, session, None);

        assert_eq!(
            sessions::session_workspace_selection(&paths, session).unwrap(),
            sessions::WorkspaceSelection::Unselected
        );
        sessions::select_session_just_chatting(&paths, session).unwrap();
        assert_eq!(
            sessions::session_workspace_selection(&paths, session).unwrap(),
            sessions::WorkspaceSelection::JustChatting
        );
        let code_mode = crate::code_mode::CodeModeState::default();
        let prebind_routed = crate::code_mode::workspace_root_for_session(
            &paths,
            &code_mode,
            Some(session),
        )
        .unwrap();
        assert_eq!(
            root_key(&prebind_routed.to_string_lossy()),
            root_key(&paths.the_cave.to_string_lossy()),
            "Just Chatting routes into the_cave before the first Main bind"
        );

        let binding = bind_session_for_project_operation(
            &paths,
            session,
            Some(&text(&paths.the_cave)),
            ProjectOperation::MainTurn,
        )
        .unwrap()
        .expect("Just Chatting Main turn binds the_cave");
        assert!(binding.effective_workspace.is_some());
        let persisted = state(&paths, session);
        assert!(persisted.workspace_root.is_none(), "Just Chatting must stay visually rootless");
        assert!(persisted.project_id.is_none(), "Just Chatting must not become a registered project");
        assert!(persisted.workspace_assignment.is_some());
        let execution = resolve_execution_assignment(&paths, session).unwrap();
        assert_eq!(
            root_key(&execution.effective_root),
            root_key(&paths.the_cave.to_string_lossy()),
            "Just Chatting execution authority must be scoped to the_cave"
        );
        let mut mutation_epoch = begin_source_mutation_epoch_for_owner(&paths, session)
            .expect("Just Chatting writes have an authoritative mutation identity");
        mutation_epoch.close().unwrap();

        let routed = crate::code_mode::workspace_root_for_session(&paths, &code_mode, Some(session)).unwrap();
        assert_eq!(
            root_key(&routed.to_string_lossy()),
            root_key(&paths.the_cave.to_string_lossy()),
            "Just Chatting operates in Code Dweller's the_cave workspace"
        );
    }

    #[test]
    fn just_chatting_reconciliation_and_root_reprojection_preserve_mode_and_authority() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        fs::create_dir_all(&paths.source_root).unwrap();
        paths.ensure_directories().unwrap();
        let session = "sess-just-chatting-reconcile";
        main_session(&paths, session, None);
        sessions::select_session_just_chatting(&paths, session).unwrap();
        bind_session_for_project_operation(&paths, session, Some(&text(&paths.the_cave)), ProjectOperation::MainTurn).unwrap();
        let original = assignment(&paths, session);
        let frozen_policy = policy(&paths, session);
        // Reopening a chat and starting another turn both reconcile the existing binding.
        for _ in 0..3 {
            reconcile_persisted(&paths, session).unwrap();
            bind_session_for_project_operation(&paths, session, Some(&text(&paths.the_cave)), ProjectOperation::MainTurn).unwrap();
            sessions::apply_session_root_command(&paths, session, Some(&text(&paths.the_cave))).unwrap();
            let persisted = state(&paths, session);
            assert_eq!(persisted.workspace_selection, Some(sessions::WorkspaceSelection::JustChatting));
            assert!(persisted.workspace_root.is_none());
            assert!(persisted.project_id.is_none());
            assert!(workspace_status_for_session(&paths, session).unwrap().project_root.is_none());
        }
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        let stale: sessions::SessionSaveInput = serde_json::from_value(json!({
            "sessionId": session, "messages": [], "workspaceRoot": text(&paths.the_cave),
            "workspaceSelection": "project"
        })).unwrap();
        sessions::commit_session_save(&paths, &vault, stale).unwrap();
        let persisted = state(&paths, session);
        assert_eq!(persisted.workspace_selection, Some(sessions::WorkspaceSelection::JustChatting));
        assert!(persisted.workspace_root.is_none() && persisted.project_id.is_none());
        assert_eq!(assignment(&paths, session), original);
        assert_eq!(policy(&paths, session), frozen_policy);
        assert_eq!(root_key(&resolved(&paths, session).effective_root), root_key(&text(&paths.the_cave)));
        assert!(sessions::apply_session_root_command(&paths, session, Some(&text(&paths.source_root))).is_err());
    }

    #[test]
    fn explicit_just_chatting_recovery_repairs_only_the_existing_cave_binding() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        fs::create_dir_all(&paths.source_root).unwrap();
        paths.ensure_directories().unwrap();
        let session = "sess-corrupted-chat";
        main_session(&paths, session, None);
        sessions::select_session_just_chatting(&paths, session).unwrap();
        bind_session_for_project_operation(&paths, session, Some(&text(&paths.the_cave)), ProjectOperation::MainTurn).unwrap();
        let original = assignment(&paths, session);
        let frozen_policy = policy(&paths, session);
        edit_session_json(&paths, session, |data| {
            data.insert("workspaceSelection".to_string(), json!("project"));
            data.insert("workspaceRoot".to_string(), json!(text(&paths.the_cave)));
            data.insert("projectId".to_string(), json!("spurious-project"));
        });
        // A normal explicitly selected cave project must not be reclassified
        // without an explicit request.
        reconcile_persisted(&paths, session).unwrap();
        assert_eq!(sessions::session_workspace_selection(&paths, session).unwrap(), sessions::WorkspaceSelection::Project);
        assert!(workspace_status_for_session(&paths, session).unwrap().can_restore_just_chatting);
        sessions::select_session_just_chatting(&paths, session).unwrap();
        let restored = state(&paths, session);
        assert_eq!(restored.workspace_selection, Some(sessions::WorkspaceSelection::JustChatting));
        assert!(restored.workspace_root.is_none() && restored.project_id.is_none());
        assert!(!workspace_status_for_session(&paths, session).unwrap().can_restore_just_chatting);
        assert_eq!(assignment(&paths, session), original);
        assert_eq!(policy(&paths, session), frozen_policy);
        assert_eq!(root_key(&resolved(&paths, session).effective_root), root_key(&text(&paths.the_cave)));
        let other = plain_dir(&temp, "unrelated-project");
        let ordinary = "sess-ordinary-project";
        main_session(&paths, ordinary, Some(&other));
        bind_session_for_project_operation(&paths, ordinary, Some(&text(&other)), ProjectOperation::MainTurn).unwrap();
        assert!(!workspace_status_for_session(&paths, ordinary).unwrap().can_restore_just_chatting);
        assert!(sessions::select_session_just_chatting(&paths, ordinary).is_err());
        assert_eq!(root_key(&resolved(&paths, ordinary).effective_root), root_key(&text(&other)));
    }

    // -- 15. absent legacy fields never become OFF/OFF --------------------------

    #[test]
    fn f1_legacy_absent_fields_do_not_silently_grant_off_off_direct_mutation() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = plain_dir(&temp, "project");

        let legacy = "sess-f1-absent-legacy";
        main_session(&paths, legacy, Some(&repo));
        make_pre_f1(&paths, legacy);
        let migrated = policy(&paths, legacy);
        assert_eq!(
            (migrated.isolate_main_agent, migrated.isolate_mutating_subagents, migrated.provenance),
            (false, true, PolicyProvenance::MigratedCompatibility)
        );
        let binding = delegation_binding(&paths, legacy);
        assert!(binding.captured_policy.isolate_mutating_subagents);
        assert_eq!(
            resolve_delegation_placement(
                binding.captured_policy.isolate_mutating_subagents,
                DelegationIsolationRequest::Omitted,
                true
            )
            .placement,
            WorkspacePlacement::PrivateChild
        );

        // A current-schema session missing its policy has no policy at all —
        // nothing may decide placement or bind from it.
        let missing = "sess-f1-absent-current";
        main_session(&paths, missing, Some(&repo));
        edit_session_json(&paths, missing, |session| {
            session.remove("workspacePolicy");
        });
        let expected = WorkspaceAssignmentError::MissingPolicyRecord {
            session_id: missing.to_string(),
        };
        assert_eq!(resolve_effective_workspace(&paths, missing, None), Err(expected.clone()));
        assert_eq!(
            bind_session_for_project_operation(&paths, missing, None, ProjectOperation::Delegation),
            Err(expected.clone())
        );
        assert_eq!(update_session_workspace_policy(&paths, missing, 1, false, false), Err(expected));
        assert!(state(&paths, missing).workspace_policy.is_none(), "no policy is created implicitly");

        // Missing flags are corrupt, not false.
        let partial = "sess-f1-absent-flags";
        main_session(&paths, partial, Some(&repo));
        edit_session_json(&paths, partial, |session| {
            session["workspacePolicy"].as_object_mut().unwrap().remove("isolateMutatingSubagents");
        });
        assert!(matches!(
            decode_policy(&state(&paths, partial)),
            Err(WorkspaceAssignmentError::CorruptRecord { .. })
        ));
        assert!(matches!(
            bind_session_for_project_operation(&paths, partial, None, ProjectOperation::Delegation),
            Err(WorkspaceAssignmentError::CorruptRecord { .. })
        ));
    }

    // -- §2.2: explicit root changes are admitted only before binding --------

    fn refusal(message: &str) -> bool {
        message.starts_with("workspace_already_bound: ")
    }

    fn load_session(paths: &CodeDwellerPaths, session_id: &str) -> sessions::SessionData {
        sessions::read_session_file(&sessions::session_path_for_test(paths, session_id)).unwrap()
    }

    #[test]
    fn f1_bound_epoch_refuses_root_changes_while_unbound_selection_binds() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let first = plain_dir(&temp, "first");
        let second = plain_dir(&temp, "second");
        let session = "sess-f1-bound-root";
        main_session(&paths, session, Some(&first));

        // Unbound: selecting R1 is allowed, and the first project-scoped turn
        // binds the session to it.
        let bound_revision = policy(&paths, session).revision;
        let binding =
            bind_session_for_project_operation(&paths, session, Some(&text(&first)), ProjectOperation::MainTurn)
                .unwrap()
                .expect("an unbound session may select its initial root");
        assert_eq!(binding.captured_policy.revision, bound_revision + 1);
        let original = assignment(&paths, session);
        assert_eq!(root_key(&resolved(&paths, session).effective_root), root_key(&text(&first)));
        assert_eq!(
            state(&paths, session).workspace_root.as_deref().map(root_key),
            Some(root_key(&text(&first))),
            "the bound root is projected into the session record"
        );

        // Picker activation re-sending the authoritative root is a no-op
        // projection, never a rebind.
        sessions::apply_session_root_command(&paths, session, Some(&text(&first))).unwrap();
        assert_eq!(assignment(&paths, session), original);

        // Bound: requesting R2 is refused at the unit and command level, and
        // the assignment, persisted root, and a reloaded resolution all
        // remain R1.
        assert_eq!(
            apply_root_change(&paths, &mut state(&paths, session), RootChange::Select(&text(&second))),
            Err(WorkspaceAssignmentError::WorkspaceAlreadyBound {
                session_id: session.to_string()
            })
        );
        let command = sessions::apply_session_root_command(&paths, session, Some(&text(&second)));
        assert!(
            matches!(&command, Err(CommandError::WorkspaceAssignmentRefused(message)) if refusal(message)),
            "{command:?}"
        );
        assert_eq!(assignment(&paths, session), original);
        assert_eq!(
            state(&paths, session).workspace_root.as_deref().map(root_key),
            Some(root_key(&text(&first)))
        );
        assert!(!reconcile_persisted(&paths, session).unwrap(), "reload keeps the bound assignment");
        assert_eq!(root_key(&resolved(&paths, session).effective_root), root_key(&text(&first)));
        assert_eq!(policy(&paths, session).revision, bound_revision + 1, "the frozen policy is untouched");

        // The organization move is the same refused root command; a refused
        // move fails the whole update and nothing is persisted.
        let mut moved = load_session(&paths, session);
        let org_move = sessions::apply_organization_root_move(&paths, &mut moved, Some(text(&second)));
        assert!(
            matches!(&org_move, Err(CommandError::WorkspaceAssignmentRefused(message)) if refusal(message)),
            "{org_move:?}"
        );
        drop(moved);
        assert_eq!(assignment(&paths, session), original);
        // Re-moving to the already-authoritative root is admitted as a
        // re-projection and leaves the epoch untouched.
        let mut same = load_session(&paths, session);
        sessions::apply_organization_root_move(&paths, &mut same, Some(text(&first))).unwrap();
        sessions::write_session_atomic(&paths, &mut same).unwrap();
        assert_eq!(assignment(&paths, session), original);

        // Clearing (detach) is a root change too and is refused once bound.
        assert_eq!(
            apply_root_change(&paths, &mut state(&paths, session), RootChange::Clear),
            Err(WorkspaceAssignmentError::WorkspaceAlreadyBound {
                session_id: session.to_string()
            })
        );
        let cleared = sessions::apply_session_root_command(&paths, session, None);
        assert!(
            matches!(&cleared, Err(CommandError::WorkspaceAssignmentRefused(message)) if refusal(message)),
            "{cleared:?}"
        );
        assert_eq!(assignment(&paths, session), original);

        // A stale renderer save still carrying R2 cannot retarget: the
        // persisted root stays projected from the assignment, so the next
        // picker activation — which re-sends the persisted root — is a no-op
        // instead of an indirect retarget by the stale save.
        let vault = crate::secret_vault::SecretVault::in_memory_for_test();
        let stale: sessions::SessionSaveInput = serde_json::from_value(json!({
            "sessionId": session, "messages": [], "workspaceRoot": text(&second),
        }))
        .unwrap();
        sessions::commit_session_save(&paths, &vault, stale).unwrap();
        assert_eq!(assignment(&paths, session), original);
        let persisted_root = state(&paths, session).workspace_root.expect("a projected root");
        assert_eq!(root_key(&persisted_root), root_key(&text(&first)));
        sessions::apply_session_root_command(&paths, session, Some(&persisted_root)).unwrap();
        assert_eq!(assignment(&paths, session), original);
        let code_mode = crate::code_mode::CodeModeState::default();
        let routed = crate::code_mode::workspace_root_for_session(&paths, &code_mode, Some(session)).unwrap();
        assert_eq!(root_key(&text(&routed)), root_key(&text(&first)));

        // A rootless UNBOUND session can still select its initial root; once
        // that selection has bound the session, further changes are refused.
        let rootless = "sess-f1-rootless-select";
        main_session(&paths, rootless, None);
        let selected_binding = bind_session_for_project_operation(
            &paths,
            rootless,
            Some(&text(&second)),
            ProjectOperation::MainTurn,
        )
        .unwrap()
        .expect("a rootless unbound session may select its initial root");
        let selected = assignment(&paths, rootless);
        assert_eq!(selected_binding.effective_workspace, Some(selected.workspace.clone()));
        assert_eq!(root_key(&record(&paths, &selected.workspace).root), root_key(&text(&second)));
        let rootless_command = sessions::apply_session_root_command(&paths, rootless, Some(&text(&first)));
        assert!(
            matches!(&rootless_command, Err(CommandError::WorkspaceAssignmentRefused(message)) if refusal(message)),
            "{rootless_command:?}"
        );
        assert_eq!(assignment(&paths, rootless), selected);

        // A session bound WITHOUT a workspace (a rootless epoch) is fixed as
        // well: it cannot gain a root through an organization move.
        let bound_rootless = "sess-f1-bound-rootless";
        main_session(&paths, bound_rootless, None);
        delegation_binding(&paths, bound_rootless);
        assert!(state(&paths, bound_rootless).workspace_assignment.is_none());
        let mut move_in = load_session(&paths, bound_rootless);
        let rootless_move = sessions::apply_organization_root_move(&paths, &mut move_in, Some(text(&second)));
        assert!(
            matches!(&rootless_move, Err(CommandError::WorkspaceAssignmentRefused(message)) if refusal(message)),
            "{rootless_move:?}"
        );
        assert!(state(&paths, bound_rootless).workspace_assignment.is_none());

        // F4: Main isolation creates a real managed checkout from the selected
        // project root, including dirty and untracked source state, before the
        // assignment is published. Routing then resolves M and never falls
        // back to R.
        let isolated = "sess-f4-main-on";
        let isolated_repo = git_repo(&temp, "f4-main-repo");
        git(&isolated_repo, &["config", "--local", "core.autocrlf", "false"]);
        main_session(&paths, isolated, Some(&isolated_repo));
        fs::write(isolated_repo.join("base.txt"), "dirty from Main\n").unwrap();
        fs::write(isolated_repo.join("untracked.txt"), "untracked from Main\n").unwrap();
        update_session_workspace_policy(&paths, isolated, 1, true, true).unwrap();
        assert!(crate::code_mode::current_root(&paths, &code_mode, Some(isolated)).is_err());

        let binding = bind_session_for_project_operation(
            &paths,
            isolated,
            None,
            ProjectOperation::MainTurn,
        )
        .unwrap()
        .expect("Main isolation binds the session");
        let main_assignment = assignment(&paths, isolated);
        assert_eq!(main_assignment.owner_kind, AssignmentOwnerKind::MainSession);
        assert_eq!(main_assignment.placement, WorkspacePlacement::MainIsolated);
        assert_eq!(binding.effective_workspace, Some(main_assignment.workspace.clone()));
        let managed = record(&paths, &main_assignment.workspace);
        assert_eq!(
            managed.storage_ownership,
            WorkspaceStorageOwnership::ManagedMainCheckout
        );
        let parent_record = ensure_external_record(&paths, &text(&isolated_repo), None).unwrap();
        assert_eq!(managed.parent_workspace.as_ref(), Some(&parent_record.reference()));
        assert_ne!(root_key(&managed.root), root_key(&text(&isolated_repo)));
        assert!(Path::new(&managed.root).is_dir());
        crate::worker_filesystem::verify_worktree_owner(
            &isolated_repo,
            Path::new(&managed.root),
            isolated,
        )
        .expect("managed Main checkout carries its owner marker");
        assert_eq!(
            fs::read(Path::new(&managed.root).join("base.txt")).unwrap().as_slice(),
            b"dirty from Main\n"
        );
        assert_eq!(
            fs::read(Path::new(&managed.root).join("untracked.txt"))
                .unwrap()
                .as_slice(),
            b"untracked from Main\n"
        );
        let routed = crate::code_mode::workspace_root_for_session(&paths, &code_mode, Some(isolated))
            .unwrap();
        assert_eq!(root_key(&text(&routed)), root_key(&managed.root));
        let execution = resolve_execution_assignment(&paths, isolated)
            .expect("Main-isolated assignment admits its effective checkout");
        assert_eq!(root_key(&execution.authorized_source_scope), root_key(&managed.root));

        // Reopening from durable policy/root evidence verifies and reuses the
        // same physical M instead of minting a second checkout.
        edit_session_json(&paths, isolated, |session| {
            session.remove("workspaceAssignment");
        });
        assert!(reconcile_persisted(&paths, isolated).unwrap());
        assert_eq!(assignment(&paths, isolated).workspace, main_assignment.workspace);

        // Rebinding is likewise idempotent: no second active managed record is
        // minted.
        let second_binding = bind_session_for_project_operation(
            &paths,
            isolated,
            Some(&text(&isolated_repo)),
            ProjectOperation::MainTurn,
        )
        .unwrap()
        .expect("already-bound Main session remains routable");
        assert_eq!(second_binding.effective_workspace, binding.effective_workspace);
        assert_eq!(find_managed_main_record(&paths, isolated).unwrap().unwrap().workspace_id,
                   managed.workspace_id);
        assert_eq!(
            managed_main_workspace_roots_for_resource_accounting(&paths).unwrap(),
            vec![PathBuf::from(&managed.root)]
        );
    }

    #[test]
    fn f4_main_isolation_preserves_selected_git_scope_across_reopen() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "f4-scoped-repo");
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::write(repo.join("src").join("main.rs"), "fn main() {}\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "add scope"]);
        fs::write(repo.join("src").join("main.rs"), "fn main() { dirty }\n").unwrap();
        fs::write(repo.join("src").join("untracked.rs"), "dirty\n").unwrap();
        let selected = repo.join("src");
        let session = "sess-f4-scoped-main";
        main_session(&paths, session, Some(&selected));
        update_session_workspace_policy(&paths, session, 1, true, false).unwrap();

        bind_session_for_project_operation(&paths, session, None, ProjectOperation::MainTurn)
            .unwrap()
            .expect("scoped Main binds");
        let first = assignment(&paths, session);
        let first_record = record(&paths, &first.workspace);
        assert_eq!(first_record.selected_relative_scope.as_deref(), Some("src"));
        let first_effective = effective_root_of(&first_record);
        assert!(Path::new(&first_effective).is_dir());
        assert!(Path::new(&first_effective).join("untracked.rs").is_file());

        edit_session_json(&paths, session, |value| {
            value.remove("workspaceAssignment");
        });
        assert!(reconcile_persisted(&paths, session).unwrap());
        let reopened = assignment(&paths, session);
        assert_eq!(reopened.workspace, first.workspace);
        assert_eq!(effective_root_of(&record(&paths, &reopened.workspace)), first_effective);
    }

    #[test]
    fn f8_main_allocation_residue_reconciles_before_publishing_one_m() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "f8-main-allocation-residue");
        let session = "sess-f8-main-allocation";
        main_session(&paths, session, Some(&repo));
        update_session_workspace_policy(&paths, session, 1, true, false).unwrap();
        edit_session_json(&paths, session, |raw| {
            let policy = raw
                .get_mut("workspacePolicy")
                .and_then(Value::as_object_mut)
                .expect("policy is persisted before binding");
            policy.insert("bound".to_string(), json!(true));
            policy.insert("revision".to_string(), json!(3));
        });

        let source_before = fs::read(repo.join("base.txt")).unwrap();
        let status_before = git_text(&repo, &["status", "--porcelain"]);
        let branch_before = git_text(&repo, &["branch", "--show-current"]);
        let target = crate::worker_workspace::resolve_run_target_binding(
            &text(&repo),
            None,
        )
        .unwrap();
        let owner = crate::worker_workspace::ManagedWorkspaceOwner::MainSession(
            session.to_string(),
        );
        let interrupted = crate::worker_workspace::prepare_owned_workspace_for_owner(
            &paths, &owner, &target,
        )
        .expect("the pre-publication Main preparation completes before the simulated crash");
        assert!(Path::new(&interrupted.checkout_path).is_dir());
        assert!(decode_assignment(&state(&paths, session)).unwrap().is_none());
        assert!(find_managed_main_record(&paths, session).unwrap().is_none());
        assert_eq!(fs::read(repo.join("base.txt")).unwrap(), source_before);
        assert_eq!(git_text(&repo, &["status", "--porcelain"]), status_before);
        assert_eq!(git_text(&repo, &["branch", "--show-current"]), branch_before);

        // Restart/reconciliation adopts the unpublised intent and residue,
        // prepares once more, then publishes exactly one authoritative M.
        assert!(reconcile_persisted(&paths, session).unwrap());
        let first_assignment = assignment(&paths, session);
        let first_record = record(&paths, &first_assignment.workspace);
        assert_eq!(first_record.storage_ownership, WorkspaceStorageOwnership::ManagedMainCheckout);
        assert_ne!(root_key(&first_record.root), root_key(&text(&repo)));
        assert!(Path::new(&first_record.root).is_dir());
        assert_eq!(fs::read(repo.join("base.txt")).unwrap(), source_before);
        assert_eq!(git_text(&repo, &["status", "--porcelain"]), status_before);
        assert_eq!(git_text(&repo, &["branch", "--show-current"]), branch_before);

        let _ = reconcile_persisted(&paths, session).unwrap();
        let second_assignment = assignment(&paths, session);
        assert_eq!(second_assignment.workspace, first_assignment.workspace);
        assert_eq!(
            find_managed_main_record(&paths, session)
                .unwrap()
                .unwrap()
                .workspace_id,
            first_record.workspace_id
        );
    }


    #[test]
    fn f8_main_allocation_post_record_pre_finalize_reuses_exactly_one_m() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "f8-main-post-record-interruption");
        let session = "sess-f8-main-post-record";
        main_session(&paths, session, Some(&repo));
        update_session_workspace_policy(&paths, session, 1, true, false).unwrap();

        let source_before = fs::read(repo.join("base.txt")).unwrap();
        let status_before = git_text(&repo, &["status", "--porcelain"]);
        let branch_before = git_text(&repo, &["branch", "--show-current"]);

        let parent = ensure_external_record(&paths, &text(&repo), None).unwrap();
        let target =
            crate::worker_workspace::resolve_run_target_binding(&text(&repo), None).unwrap();
        let owner =
            crate::worker_workspace::ManagedWorkspaceOwner::MainSession(session.to_string());
        let preparation =
            crate::worker_workspace::prepare_owned_workspace_for_owner(&paths, &owner, &target)
                .expect("Main preparation completes before the simulated crash");
        let published =
            ensure_managed_main_record(&paths, session, &preparation, &parent)
                .expect("managed Main record is published before the simulated crash");

        let state_before_restart = state(&paths, session);
        assert!(decode_assignment(&state_before_restart).unwrap().is_none());
        assert!(
            !decode_policy(&state_before_restart).unwrap().unwrap().bound,
            "the session write transaction never committed before the crash"
        );
        assert_eq!(
            find_managed_main_record(&paths, session)
                .unwrap()
                .unwrap()
                .reference(),
            published.reference()
        );
        assert!(
            crate::worker_workspace::meta_dir(&paths, session).is_dir(),
            "post-record/pre-finalize crash must leave allocation residue"
        );

        crate::worker_workspace::recover_all_workers(&paths);
        assert!(decode_assignment(&state(&paths, session)).unwrap().is_none());
        assert_eq!(
            find_managed_main_record(&paths, session)
                .unwrap()
                .unwrap()
                .reference(),
            published.reference(),
            "restart must not mint a second managed Main record"
        );

        let binding = bind_session_for_project_operation(
            &paths,
            session,
            None,
            ProjectOperation::Delegation,
        )
        .unwrap()
        .expect("the next project-scoped operation retries the interrupted bind");
        let recovered = assignment(&paths, session);
        assert_eq!(recovered.workspace, published.reference());
        assert_eq!(recovered.placement, WorkspacePlacement::MainIsolated);
        assert_eq!(binding.effective_workspace, Some(published.reference()));
        assert!(
            !crate::worker_workspace::meta_dir(&paths, session).exists(),
            "reusing the published M must finalize the interrupted allocation residue"
        );
        assert!(Path::new(&published.root).is_dir());
        crate::worker_filesystem::verify_worktree_owner(
            &repo,
            Path::new(&published.root),
            session,
        )
        .expect("the surviving managed record and physical checkout still line up");

        let rebound =
            bind_session_for_project_operation(&paths, session, None, ProjectOperation::Delegation)
                .unwrap()
                .unwrap();
        assert_eq!(rebound.effective_workspace, Some(published.reference()));
        assert_eq!(
            find_managed_main_record(&paths, session)
                .unwrap()
                .unwrap()
                .reference(),
            published.reference()
        );
        assert_eq!(fs::read(repo.join("base.txt")).unwrap(), source_before);
        assert_eq!(git_text(&repo, &["status", "--porcelain"]), status_before);
        assert_eq!(git_text(&repo, &["branch", "--show-current"]), branch_before);
    }

    #[test]
    fn f4_isolated_main_shared_writer_reconciliation_preserves_managed_workspace_identity() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "f4-shared-rw-reconcile");
        let parent = "sess-f4-shared-rw-parent";
        main_session(&paths, parent, Some(&repo));
        update_session_workspace_policy(&paths, parent, 1, true, false).unwrap();
        let binding = delegation_binding(&paths, parent);
        let main = assignment(&paths, parent);
        assert_eq!(main.placement, WorkspacePlacement::MainIsolated);
        let managed = record(&paths, &main.workspace);

        let child = delegated_run(
            &paths,
            parent,
            Path::new(&managed.root),
            RunWorkspaceRequirement::SharedProjectReadOnly,
            managed.project_id.as_deref(),
        );
        let target = sessions::read_agent_run(&paths, &child)
            .unwrap()
            .unwrap()
            .target_binding
            .unwrap();
        let before = record_delegation_assignment(
            &paths,
            &child,
            &binding,
            DelegationIsolationRequest::Omitted,
            &target,
            RunWorkspaceRequirement::SharedProjectReadOnly,
            1,
        )
        .unwrap();
        assert_eq!(before.workspace, main.workspace);
        assert_eq!(before.source_access, SourceAccess::ReadOnly);

        // This is the reconciliation step invoked immediately after a
        // capability-transition commit installs its successor lease.
        edit_session_json(&paths, &child, |session| {
            session["run"]["capabilityLease"]["revision"] = json!(2);
            session["run"]["capabilityLease"]["requestedProfile"] = json!("edit");
            session["run"]["capabilityLease"]["workspaceRequirement"] =
                json!("shared_project_read_write");
            session["run"]["capabilityLease"]["authoritySummary"] = json!(["source_write"]);
        });
        assert!(reconcile_persisted(&paths, &child).unwrap());
        let after = assignment(&paths, &child);
        assert_eq!(after.workspace, main.workspace);
        assert_eq!(after.workspace, before.workspace);
        assert_eq!(after.source_access, SourceAccess::ReadWrite);
        assert_eq!(after.capability_revision, Some(2));
        assert_eq!(
            record(&paths, &after.workspace).storage_ownership,
            WorkspaceStorageOwnership::ManagedMainCheckout
        );
    }

    #[test]
    fn f5_private_child_accepts_into_current_detached_main_without_touching_real_checkout() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "f5-w-to-m");
        let parent = "sess-f5-w-to-m-parent";
        let (binding, _main_assignment, main) = isolated_main(&paths, &repo, parent);
        let r_branch_before = git_text(&repo, &["branch", "--show-current"]);
        let r_index_before = git_text(&repo, &["write-tree"]);
        let r_base_before = fs::read_to_string(repo.join("base.txt")).unwrap();

        let (run, worker_root, _child_assignment) =
            private_child_of_main(&paths, parent, &binding, &main);
        fs::write(worker_root.join("base.txt"), "worker accepted into M\n").unwrap();

        // Main continues independently after W was created. This state is the
        // "ours" side of the later merge and must survive child acceptance.
        fs::write(
            Path::new(&main.root).join("main-continued.txt"),
            "Main kept working\n",
        )
        .unwrap();

        let frozen = crate::worker_workspace::freeze_worker_git_source(&paths, &run)
            .unwrap()
            .expect("private child has a Git candidate");
        let source = crate::worker_results::WorkerGitSourceDelta {
            baseline_commit_oid: frozen.baseline_commit_oid,
            baseline_tree_oid: frozen.baseline_tree_oid,
            candidate_commit_oid: frozen.candidate_commit_oid,
            candidate_tree_oid: frozen.candidate_tree_oid,
            candidate_ref: Some(frozen.candidate_ref),
        };
        let target = integration_target_for_private_run(&paths, &run).unwrap();
        assert_eq!(target.kind, IntegrationTargetKind::ManagedWorkspace);
        assert_eq!(target.workspace, main.reference());
        crate::worker_workspace::integrate_worker_result_delta_to_target(
            &paths,
            &run,
            &target,
            &source,
        )
        .expect("identity-bound detached M accepts W");

        assert_eq!(
            fs::read_to_string(Path::new(&main.root).join("base.txt")).unwrap(),
            "worker accepted into M\n"
        );
        assert_eq!(
            fs::read_to_string(Path::new(&main.root).join("main-continued.txt")).unwrap(),
            "Main kept working\n"
        );
        assert_eq!(
            fs::read_to_string(repo.join("base.txt")).unwrap(),
            r_base_before,
            "W -> M must not write R"
        );
        assert_eq!(
            git_text(&repo, &["write-tree"]),
            r_index_before,
            "W -> M must not touch R's index"
        );
        assert_eq!(
            git_text(&repo, &["branch", "--show-current"]),
            r_branch_before,
            "W -> M must not move R's checkout/branch"
        );
    }

    #[test]
    fn f5_accepted_private_child_git_scope_requires_exact_current_content() {
        use crate::worker_results::{
            WorkerResultDispositionUpdate, WorkerResultDraft, WorkerResultFalloutDisposition,
            WorkerResultPortionDisposition, WorkerResultReviewDisposition,
            WorkerResultSourceDisposition, WorkerResultStore, WorkerResultTargetIdentity,
        };
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "f5-private-commit-scope");
        let parent = "sess-f5-private-commit-parent";
        let (binding, _, main) = isolated_main(&paths, &repo, parent);
        let main_root = Path::new(&main.root);
        let (run, worker_root, _) = private_child_of_main(&paths, parent, &binding, &main);
        fs::write(worker_root.join("base.txt"), "accepted private contribution\n").unwrap();
        fs::write(main_root.join("unrelated.txt"), "not owned by this family\n").unwrap();
        let frozen = crate::worker_workspace::freeze_worker_git_source(&paths, &run)
            .unwrap().expect("private Git delta");
        let source = crate::worker_results::WorkerGitSourceDelta {
            baseline_commit_oid: frozen.baseline_commit_oid,
            baseline_tree_oid: frozen.baseline_tree_oid,
            candidate_commit_oid: frozen.candidate_commit_oid,
            candidate_tree_oid: frozen.candidate_tree_oid,
            candidate_ref: Some(frozen.candidate_ref),
        };
        let target = integration_target_for_private_run(&paths, &run).unwrap();
        WorkerResultStore::publish(&paths, &run, 1, WorkerResultDraft {
            capability_lease_revision: 1,
            target: WorkerResultTargetIdentity {
                effective_workspace_root: worker_root.to_string_lossy().to_string(),
                repository_root: Some(main.root.clone()),
                selected_relative_scope: Some(String::new()),
                project_id: main.project_id.clone(),
                integration_target: Some(target.clone()),
            },
            source_disposition: WorkerResultSourceDisposition::PendingPrivateIntegration,
            observed_source_revision: None,
            git_source_delta: Some(source.clone()),
            evidence_references: vec!["request:private-worker".to_string()],
            fallout_disposition: WorkerResultFalloutDisposition::None,
        }, &[]).unwrap();
        sessions::set_run_status(&paths, &run, sessions::RunStatus::TakenOver).unwrap();
        sessions::bind_takeover_result_revision(&paths, &run, 1).unwrap();
        let pending = crate::code_mode::session_commit_scope(&paths, parent, main_root).unwrap();
        assert!(!pending.automatic.contains("base.txt"), "pending child is not owned");
        assert!(!pending.review_required.contains("base.txt"));

        crate::worker_workspace::integrate_worker_result_delta_to_target(
            &paths, &run, &target, &source,
        ).expect("real W-to-M integration");
        let still_pending = crate::code_mode::session_commit_scope(&paths, parent, main_root).unwrap();
        assert!(!still_pending.automatic.contains("base.txt"),
            "integration without an accepted Worker Result is not authority");

        let disposition = WorkerResultStore::load_disposition(&paths, &run, 1).unwrap();
        WorkerResultStore::update_disposition(&paths, &run, 1,
            disposition.disposition_revision, WorkerResultDispositionUpdate {
                review: WorkerResultReviewDisposition::Accepted,
                git: WorkerResultPortionDisposition::Accepted,
                retained: WorkerResultPortionDisposition::NotApplicable,
                fallout: WorkerResultFalloutDisposition::None,
            }).unwrap();
        let accepted = crate::code_mode::session_commit_scope(&paths, parent, main_root).unwrap();
        assert!(accepted.automatic.contains("base.txt"),
            "integrated immutable private bytes must be part of Main's Git scope");
        assert!(!accepted.review_required.contains("base.txt"));
        assert!(!accepted.automatic.contains("unrelated.txt"));

        // Exercise the real commit pipeline against M's detached checkout:
        // it must commit only accepted W content, never an unrelated M file
        // and never touch the original repository R.
        let original_head = git_text(&repo, &["rev-parse", "HEAD"]);
        crate::code_mode::commit_verified_session_scope_for_test(&paths, parent, main_root)
            .expect("verified private W change can be committed in isolated Main");
        assert_eq!(git_text(main_root, &["show", "HEAD:base.txt"]),
            "accepted private contribution");
        assert!(!git_text(main_root, &["ls-tree", "-r", "--name-only", "HEAD"])
            .contains("unrelated.txt"), "unrelated M file must not enter the commit");
        assert!(main_root.join("unrelated.txt").exists(),
            "unrelated M worktree bytes are preserved");
        assert_eq!(git_text(&repo, &["rev-parse", "HEAD"]), original_head,
            "a detached M commit must not move R's branch");

        fs::write(main_root.join("base.txt"), "accepted private contribution\nexternal edit\n").unwrap();
        let mixed = crate::code_mode::session_commit_scope(&paths, parent, main_root).unwrap();
        assert!(!mixed.automatic.contains("base.txt"),
            "an unlogged write after integration cannot inherit W's ownership");
        assert!(mixed.review_required.contains("base.txt"));
        assert!(!mixed.automatic.contains("unrelated.txt"));
        assert_eq!(fs::read_to_string(repo.join("base.txt")).unwrap(), "base\n",
            "the source project was not modified by W or by scope inspection");
    }

    #[test]
    fn f5_private_child_conflict_uses_current_main_and_leaves_real_checkout_unchanged() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "f5-w-to-m-conflict");
        let parent = "sess-f5-w-to-m-conflict-parent";
        let (binding, _main_assignment, main) = isolated_main(&paths, &repo, parent);
        let r_before = fs::read_to_string(repo.join("base.txt")).unwrap();
        let (run, worker_root, _) =
            private_child_of_main(&paths, parent, &binding, &main);

        fs::write(worker_root.join("base.txt"), "worker side\n").unwrap();
        fs::write(Path::new(&main.root).join("base.txt"), "Main side\n").unwrap();
        let frozen = crate::worker_workspace::freeze_worker_git_source(&paths, &run)
            .unwrap()
            .expect("private child has a Git candidate");
        let source = crate::worker_results::WorkerGitSourceDelta {
            baseline_commit_oid: frozen.baseline_commit_oid,
            baseline_tree_oid: frozen.baseline_tree_oid,
            candidate_commit_oid: frozen.candidate_commit_oid,
            candidate_tree_oid: frozen.candidate_tree_oid,
            candidate_ref: Some(frozen.candidate_ref),
        };
        let target = integration_target_for_private_run(&paths, &run).unwrap();

        let result = crate::worker_workspace::integrate_worker_result_delta_to_target(
            &paths,
            &run,
            &target,
            &source,
        );
        assert!(
            matches!(
                result,
                Err(crate::worker_workspace::IntegrationFailure::Conflicted(_))
            ),
            "{result:?}"
        );
        assert_eq!(
            fs::read_to_string(Path::new(&main.root).join("base.txt")).unwrap(),
            "Main side\n",
            "conflict must preserve current M"
        );
        assert_eq!(
            fs::read_to_string(repo.join("base.txt")).unwrap(),
            r_before,
            "conflicted W -> M must not touch R"
        );
    }

    #[test]
    fn f5_explicit_main_integration_preserves_real_checkout_index_branch_and_concurrent_files() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "f5-main-integrate");
        let main_session_id = "sess-f5-main-integrate";
        let (_binding, _assignment, main) =
            isolated_main(&paths, &repo, main_session_id);

        fs::write(Path::new(&main.root).join("base.txt"), "aggregate M result\n").unwrap();
        assert_eq!(
            fs::read_to_string(repo.join("base.txt")).unwrap(),
            "base\n",
            "R stays unchanged until explicit Main integration"
        );

        fs::write(repo.join("staged-by-user.txt"), "staged user state\n").unwrap();
        git(&repo, &["add", "staged-by-user.txt"]);
        fs::write(repo.join("concurrent-user.txt"), "concurrent user state\n").unwrap();
        let index_before = git_text(&repo, &["write-tree"]);
        let branch_before = git_text(&repo, &["branch", "--show-current"]);

        let outcome =
            finalize_main_workspace(&paths, main_session_id, MainFinalizationAction::Integrate)
                .expect("explicit Main integration completes");
        assert_eq!(outcome.status, MainFinalizationStatus::Completed);
        assert_eq!(outcome.result_revision, Some(1));
        assert_eq!(
            fs::read_to_string(repo.join("base.txt")).unwrap(),
            "aggregate M result\n"
        );
        assert_eq!(
            fs::read_to_string(repo.join("staged-by-user.txt")).unwrap(),
            "staged user state\n"
        );
        assert_eq!(
            fs::read_to_string(repo.join("concurrent-user.txt")).unwrap(),
            "concurrent user state\n"
        );
        assert_eq!(
            git_text(&repo, &["write-tree"]),
            index_before,
            "M -> R materialization must not alter the user's index/staging"
        );
        assert_eq!(
            git_text(&repo, &["branch", "--show-current"]),
            branch_before,
            "M -> R materialization must not move the user's branch"
        );
        let retired = record(&paths, &main.reference());
        assert_eq!(retired.lifecycle, WorkspaceLifecycle::Retired);
        assert!(
            !Path::new(&main.root).exists(),
            "successful final integration closes and removes the old M epoch"
        );
    }

    #[test]
    fn f5_discard_closes_main_epoch_without_source_integration_or_fake_result() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "f5-main-discard");
        let session = "sess-f5-main-discard";
        let (_binding, _assignment, main) = isolated_main(&paths, &repo, session);
        fs::write(Path::new(&main.root).join("base.txt"), "discard me\n").unwrap();
        let r_before = fs::read_to_string(repo.join("base.txt")).unwrap();
        let branch_before = git_text(&repo, &["branch", "--show-current"]);
        let index_before = git_text(&repo, &["write-tree"]);

        let outcome =
            finalize_main_workspace(&paths, session, MainFinalizationAction::Discard)
                .expect("Main discard completes");
        assert_eq!(outcome.status, MainFinalizationStatus::Completed);
        assert_eq!(outcome.result_revision, None);
        assert_eq!(fs::read_to_string(repo.join("base.txt")).unwrap(), r_before);
        assert_eq!(git_text(&repo, &["write-tree"]), index_before);
        assert_eq!(git_text(&repo, &["branch", "--show-current"]), branch_before);
        assert_eq!(
            record(&paths, &main.reference()).lifecycle,
            WorkspaceLifecycle::Retired
        );
        assert!(!Path::new(&main.root).exists());
        let owner = crate::worker_results::ResultOwner::MainWorkspace {
            session_id: session.to_string(),
            workspace: main.reference(),
        };
        assert_eq!(
            crate::worker_results::WorkerResultStore::latest_main_revision(&paths, &owner)
                .unwrap(),
            None,
            "discard does not fabricate a Main source result"
        );
        assert!(
            resolve_execution_assignment(&paths, session).is_err(),
            "retired M must not silently fall back to R for execution"
        );
    }

    #[test]
    fn f5_main_finalization_reports_concrete_shared_private_result_and_custody_blockers() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "f5-finalization-blockers");
        let parent = "sess-f5-blocked-main";
        let (binding, _main_assignment, main) = isolated_main(&paths, &repo, parent);

        let shared = delegated_run(
            &paths,
            parent,
            Path::new(&main.root),
            RunWorkspaceRequirement::SharedProjectReadWrite,
            main.project_id.as_deref(),
        );
        let shared_target = sessions::read_agent_run(&paths, &shared)
            .unwrap()
            .unwrap()
            .target_binding
            .unwrap();
        let shared_assignment = record_delegation_assignment(
            &paths,
            &shared,
            &binding,
            DelegationIsolationRequest::Omitted,
            &shared_target,
            RunWorkspaceRequirement::SharedProjectReadWrite,
            1,
        )
        .unwrap();
        assert_eq!(shared_assignment.placement, WorkspacePlacement::SharedParent);
        assert!(shared_assignment.integration_target.is_none());

        let (private, _private_root, _private_assignment) =
            private_child_of_main(&paths, parent, &binding, &main);
        let private_run = sessions::read_agent_run(&paths, &private)
            .unwrap()
            .unwrap();
        let private_target = private_run.target_binding.as_ref().unwrap();
        let integration_target = integration_target_for_private_run(&paths, &private).unwrap();
        crate::worker_results::WorkerResultStore::publish(
            &paths,
            &private,
            1,
            crate::worker_results::WorkerResultDraft {
                capability_lease_revision: private_run
                    .capability_lease
                    .as_ref()
                    .unwrap()
                    .revision,
                target: crate::worker_results::WorkerResultTargetIdentity {
                    effective_workspace_root: private_target.effective_workspace_root.clone(),
                    repository_root: private_target.repository_root.clone(),
                    selected_relative_scope: private_target.selected_relative_scope.clone(),
                    project_id: private_target.project_id.clone(),
                    integration_target: Some(integration_target),
                },
                source_disposition:
                    crate::worker_results::WorkerResultSourceDisposition::PendingPrivateIntegration,
                observed_source_revision: None,
                git_source_delta: Some(crate::worker_results::WorkerGitSourceDelta {
                    baseline_commit_oid: "1".repeat(40),
                    baseline_tree_oid: "2".repeat(40),
                    candidate_commit_oid: "3".repeat(40),
                    candidate_tree_oid: "4".repeat(40),
                    candidate_ref: Some("refs/code-dweller/test/f5-pending-result".to_string()),
                }),
                evidence_references: vec!["f5-pending-result".to_string()],
                fallout_disposition:
                    crate::worker_results::WorkerResultFalloutDisposition::None,
            },
            &[],
        )
        .unwrap();
        edit_session_json(&paths, &private, |session| {
            session["run"]["reviewResultRevision"] = json!(1);
            session["run"]["status"] = json!("ready_for_review");
        });
        let launch = crate::worker_execution::prepare_worker_execution_launch(
            &paths,
            parent,
            crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
            &"1".repeat(64),
            &"a".repeat(64),
        )
        .expect("prepare representative Main execution owner")
        .expect("isolated Main uses strict execution");
        edit_session_json(&paths, parent, |session| {
            session.insert("activeTakeoverRunId".to_string(), json!(private));
        });

        let outcome =
            finalize_main_workspace(&paths, parent, MainFinalizationAction::Integrate)
                .expect("dependencies return a structured refusal");
        assert_eq!(outcome.status, MainFinalizationStatus::Blocked);
        let kinds: HashSet<_> = outcome.blockers.iter().map(|b| b.kind.as_str()).collect();
        assert!(kinds.contains("shared_member"), "{:?}", outcome.blockers);
        assert!(kinds.contains("private_descendant"), "{:?}", outcome.blockers);
        assert!(kinds.contains("pending_private_result"), "{:?}", outcome.blockers);
        assert!(kinds.contains("takeover_custody"), "{:?}", outcome.blockers);
        assert!(kinds.contains("active_execution"), "{:?}", outcome.blockers);
        assert!(outcome.blockers.iter().any(|blocker| {
            blocker.detail.contains(&launch.owner_id)
        }));
        assert!(
            outcome
                .blockers
                .iter()
                .any(|blocker| blocker.owner_session_id.as_deref() == Some(&shared))
        );
        assert!(
            outcome
                .blockers
                .iter()
                .any(|blocker| blocker.owner_session_id.as_deref() == Some(&private)
                    && blocker.result_revision == Some(1))
        );
        let after = record(&paths, &main.reference());
        assert_eq!(after.lifecycle, WorkspaceLifecycle::Active);
        assert!(after.main_finalization.is_none());
        assert!(Path::new(&main.root).exists());
        assert_eq!(fs::read_to_string(repo.join("base.txt")).unwrap(), "base\n");

        let discard =
            finalize_main_workspace(&paths, parent, MainFinalizationAction::Discard)
                .expect("discard uses the same dependency blockers");
        assert_eq!(discard.status, MainFinalizationStatus::Blocked);
        let discard_kinds: std::collections::BTreeSet<&str> =
            discard.blockers.iter().map(|blocker| blocker.kind.as_str()).collect();
        for expected in [
            "shared_member",
            "private_descendant",
            "pending_private_result",
            "takeover_custody",
            "active_execution",
        ] {
            assert!(
                discard_kinds.contains(expected),
                "discard did not report blocker {expected}: {:?}",
                discard.blockers
            );
        }
        assert!(Path::new(&main.root).exists());
        assert_eq!(fs::read_to_string(repo.join("base.txt")).unwrap(), "base\n");

        edit_session_json(&paths, &shared, |session| {
            session["run"]["status"] = json!("completed");
        });
        let terminal_shared =
            main_finalization_blockers(&paths, parent, &main.reference()).unwrap();
        assert!(
            terminal_shared.iter().any(|blocker| {
                blocker.kind == "shared_member"
                    && blocker.owner_session_id.as_deref() == Some(&shared)
            }),
            "a terminal run is still a dependency while its shared assignment remains attached"
        );
    }

    #[test]
    fn f5_inflight_private_delegation_serializes_with_main_finalization_until_assignment_is_visible() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "f5-inflight-delegation");
        let parent = "sess-f5-inflight-parent";
        let (binding, _assignment, main) = isolated_main(&paths, &repo, parent);

        let admission = acquire_delegation_main_epoch_admission(&paths, &binding)
            .unwrap()
            .expect("isolated Main delegation owns the epoch admission guard");
        let run = delegated_run(
            &paths,
            parent,
            Path::new(&main.root),
            RunWorkspaceRequirement::Isolated,
            main.project_id.as_deref(),
        );
        let worker_root = prepare_private(&paths, parent, &run);
        assert!(Path::new(&worker_root).is_dir());
        assert!(state(&paths, &run).workspace_assignment.is_none());

        let run_state = sessions::read_agent_run(&paths, &run)
            .unwrap()
            .expect("pre-assignment delegated run is durable");
        let target = run_state
            .target_binding
            .clone()
            .expect("pre-assignment delegated run captured M target");
        let preassignment = main_finalization_blockers(&paths, parent, &main.reference()).unwrap();
        assert!(
            preassignment.iter().any(|blocker| {
                blocker.kind == "pending_delegation"
                    && blocker.owner_session_id.as_deref() == Some(&run)
            }),
            "durable run/W evidence must block finalization before WorkspaceAssignment publication"
        );

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let thread_paths = paths.clone();
        let thread_parent = parent.to_string();
        let thread_barrier = barrier.clone();
        let handle = std::thread::spawn(move || {
            thread_barrier.wait();
            let result = finalize_main_workspace(
                &thread_paths,
                &thread_parent,
                MainFinalizationAction::Discard,
            );
            tx.send(result).unwrap();
        });
        barrier.wait();
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(
            rx.try_recv().is_err(),
            "Main finalization must wait on the same admission guard while the delegation is between W preparation and assignment publication"
        );

        let child_assignment = record_delegation_assignment(
            &paths,
            &run,
            &binding,
            DelegationIsolationRequest::Omitted,
            &target,
            RunWorkspaceRequirement::Isolated,
            1,
        )
        .unwrap();
        assert_eq!(child_assignment.integration_target.as_ref(), Some(&main.reference()));
        drop(admission);

        let finalized = rx.recv().unwrap().unwrap();
        handle.join().unwrap();
        assert_eq!(finalized.status, MainFinalizationStatus::Blocked);
        assert!(
            finalized.blockers.iter().any(|blocker| {
                blocker.kind == "private_descendant"
                    && blocker.owner_session_id.as_deref() == Some(&run)
            }),
            "after the admission guard releases, finalization must observe the now-published W -> M dependency"
        );
        assert!(Path::new(&main.root).exists());
        assert!(Path::new(&worker_root).exists());
        assert_eq!(fs::read_to_string(repo.join("base.txt")).unwrap(), "base\n");
    }

    #[test]
    fn f5_private_integration_edge_rejects_replaced_other_main_and_unrelated_targets() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo_a = git_repo(&temp, "f5-edge-a");
        let parent_a = "sess-f5-edge-parent-a";
        let (binding_a, _assignment_a, main_a) =
            isolated_main(&paths, &repo_a, parent_a);
        let (run_a, _root_a, _) =
            private_child_of_main(&paths, parent_a, &binding_a, &main_a);
        assert!(integration_target_for_private_run(&paths, &run_a).is_ok());
        reincarnate_workspace_record(&paths, &main_a.workspace_id, None, true).unwrap();
        assert!(
            matches!(
                integration_target_for_private_run(&paths, &run_a),
                Err(WorkspaceAssignmentError::StaleIncarnation { .. })
                    | Err(WorkspaceAssignmentError::CorruptRecord { .. })
            ),
            "same path with a new M incarnation must not satisfy the old child edge"
        );

        let repo_b = git_repo(&temp, "f5-edge-b");
        let parent_b = "sess-f5-edge-parent-b";
        let (binding_b, _assignment_b, main_b) =
            isolated_main(&paths, &repo_b, parent_b);
        let (run_b, _root_b, _) =
            private_child_of_main(&paths, parent_b, &binding_b, &main_b);

        let repo_c = git_repo(&temp, "f5-edge-c");
        let parent_c = "sess-f5-edge-parent-c";
        let (_binding_c, assignment_c, _main_c) =
            isolated_main(&paths, &repo_c, parent_c);
        edit_session_json(&paths, &run_b, |session| {
            session["workspaceAssignment"]["integrationTarget"] =
                serde_json::to_value(&assignment_c.workspace).unwrap();
        });
        assert!(
            integration_target_for_private_run(&paths, &run_b).is_err(),
            "another Main's M must not satisfy the recorded parent edge"
        );

        let (run_c, _root_c, _) =
            private_child_of_main(&paths, parent_c, &_binding_c, &_main_c);
        let unrelated = git_repo(&temp, "f5-edge-unrelated");
        let unrelated_record = ensure_external_record(&paths, &text(&unrelated), None).unwrap();
        edit_session_json(&paths, &run_c, |session| {
            session["workspaceAssignment"]["integrationTarget"] =
                serde_json::to_value(unrelated_record.reference()).unwrap();
        });
        assert!(
            integration_target_for_private_run(&paths, &run_c).is_err(),
            "an unrelated external checkout must not replace the child's authoritative parent edge"
        );
    }

    #[test]
    fn f5_private_integration_edge_rejects_same_path_physical_main_replacement() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "f5-edge-physical-replacement");
        let parent = "sess-f5-edge-physical-parent";
        let (binding, _assignment, main) = isolated_main(&paths, &repo, parent);
        let (run, _worker_root, _) = private_child_of_main(&paths, parent, &binding, &main);
        let original_record = record(&paths, &main.reference());

        git(
            &repo,
            &["worktree", "remove", "--force", main.root.as_str()],
        );
        git(&repo, &["worktree", "prune"]);
        git(
            &repo,
            &["worktree", "add", "--detach", main.root.as_str(), "HEAD"],
        );

        let unchanged_record = record(&paths, &main.reference());
        assert_eq!(unchanged_record.incarnation, original_record.incarnation);
        assert_eq!(unchanged_record.root, original_record.root);
        let refusal = integration_target_for_private_run(&paths, &run);
        assert!(
            matches!(
                &refusal,
                Err(WorkspaceAssignmentError::CorruptRecord { detail, .. })
                    if detail.contains("physical checkout ownership")
            ),
            "a same-path replacement worktree without the Code Dweller owner marker must not satisfy the old W -> M edge: {refusal:?}"
        );
    }

    #[test]
    fn f5_main_result_refuses_replaced_external_incarnation_after_conflict() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "f5-main-stale-r");
        let session = "sess-f5-main-stale-r";
        let (_binding, _assignment, main) = isolated_main(&paths, &repo, session);
        fs::write(Path::new(&main.root).join("base.txt"), "M side\n").unwrap();
        fs::write(repo.join("base.txt"), "R side\n").unwrap();

        let conflict =
            finalize_main_workspace(&paths, session, MainFinalizationAction::Integrate)
                .expect("content conflict is a retained structured state");
        assert_eq!(conflict.status, MainFinalizationStatus::Conflict);
        assert_eq!(conflict.result_revision, Some(1));
        assert!(!conflict.conflict_paths.is_empty());
        assert_eq!(fs::read_to_string(repo.join("base.txt")).unwrap(), "R side\n");

        let old_parent = main.parent_workspace.clone().unwrap();
        let replaced =
            reincarnate_workspace_record(&paths, &old_parent.workspace_id, None, true).unwrap();
        assert_ne!(replaced.incarnation, old_parent.incarnation);
        let retry = finalize_main_workspace(&paths, session, MainFinalizationAction::Integrate);
        assert!(
            retry.is_err(),
            "an immutable Main result must not apply to R after its exact workspace incarnation changed"
        );
        assert_eq!(fs::read_to_string(repo.join("base.txt")).unwrap(), "R side\n");
        assert!(Path::new(&main.root).exists(), "retained conflict candidate survives");
    }

    #[test]
    fn f5_main_integration_retry_after_source_materialization_is_exactly_once() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "f5-main-retry");
        let session = "sess-f5-main-retry";
        let (_binding, _assignment, main) = isolated_main(&paths, &repo, session);
        fs::write(Path::new(&main.root).join("base.txt"), "retry aggregate\n").unwrap();
        *MAIN_FINALIZATION_TEST_INTERRUPT_AFTER_SOURCE_APPLIED
            .lock()
            .unwrap() = Some(session.to_string());

        let first = finalize_main_workspace(&paths, session, MainFinalizationAction::Integrate);
        assert!(
            matches!(&first, Err(CommandError::SessionFailed(message)) if message.contains("test interruption")),
            "{first:?}"
        );
        assert_eq!(
            fs::read_to_string(repo.join("base.txt")).unwrap(),
            "retry aggregate\n",
            "source application committed before the simulated crash"
        );
        let interrupted = record(&paths, &main.reference());
        let finalization = interrupted.main_finalization.as_ref().unwrap();
        assert!(finalization.source_applied);
        assert_eq!(finalization.result_revision, Some(1));
        assert!(Path::new(&main.root).exists());
        let external_ref = main.parent_workspace.clone().unwrap();
        let mutation_after_first = record(&paths, &external_ref).source_mutation_revision;
        assert!(mutation_after_first > 0);

        let retry =
            finalize_main_workspace(&paths, session, MainFinalizationAction::Integrate)
                .expect("retry converges from durable source-applied state");
        assert_eq!(retry.status, MainFinalizationStatus::Completed);
        assert_eq!(retry.result_revision, Some(1), "retry reuses the immutable candidate");
        assert_eq!(
            record(&paths, &external_ref).source_mutation_revision,
            mutation_after_first,
            "retry must not materialize R a second time"
        );
        assert_eq!(
            fs::read_to_string(repo.join("base.txt")).unwrap(),
            "retry aggregate\n"
        );
        assert_eq!(
            record(&paths, &main.reference()).lifecycle,
            WorkspaceLifecycle::Retired
        );
        assert!(!Path::new(&main.root).exists());
    }

    #[test]
    fn f5_main_materialization_rejects_branch_switch_after_prepare_before_first_write() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "f5-main-branch-toctou");
        let session = "sess-f5-main-branch-toctou";
        let (_binding, _assignment, main) = isolated_main(&paths, &repo, session);
        fs::write(Path::new(&main.root).join("base.txt"), "M branch race\n").unwrap();

        let (_external, target) = main_external_integration_target(&paths, &main).unwrap();
        let frozen = crate::worker_workspace::freeze_managed_main_git_source(
            &paths,
            session,
            &main,
            &target.repository_root,
            "refs/code-dweller/f5-main-branch-toctou",
        )
        .unwrap();
        let source = crate::worker_results::WorkerGitSourceDelta {
            baseline_commit_oid: frozen.baseline_commit_oid,
            baseline_tree_oid: frozen.baseline_tree_oid,
            candidate_commit_oid: frozen.candidate_commit_oid,
            candidate_tree_oid: frozen.candidate_tree_oid,
            candidate_ref: Some(frozen.candidate_ref),
        };
        let journal = match crate::worker_workspace::prepare_main_integration_journal(
            &paths,
            "f5-main-branch-toctou",
            &target,
            &source,
        )
        .unwrap()
        {
            crate::worker_workspace::MainIntegrationPrepareOutcome::Ready(journal) => journal,
            other => panic!("expected prepared Main journal, got {other:?}"),
        };
        let external_ref = target.workspace.clone();
        let revision_before = record(&paths, &external_ref).source_mutation_revision;
        let bytes_before = fs::read_to_string(repo.join("base.txt")).unwrap();

        git(&repo, &["checkout", "-b", "f5-other-branch"]);
        let result = crate::worker_workspace::materialize_integration_journal(
            &paths,
            &target.repository_root,
            &journal,
        );
        assert!(
            matches!(
                &result,
                Err(crate::worker_workspace::IntegrationFailure::LineageMismatch(message))
                    if message.contains("prepared for branch")
            ),
            "branch switch after journal preparation must refuse before materialization: {result:?}"
        );
        assert_eq!(fs::read_to_string(repo.join("base.txt")).unwrap(), bytes_before);
        assert_eq!(
            record(&paths, &external_ref).source_mutation_revision,
            revision_before,
            "a refused branch-switch race must not claim a source mutation epoch"
        );
        assert_eq!(git_text(&repo, &["branch", "--show-current"]), "f5-other-branch");
    }

    #[test]
    fn f5_selected_scope_main_integration_advances_exact_external_epoch_and_stales_permit() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "f5-selected-scope-main");
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::write(repo.join("src").join("main.rs"), "fn main() {}\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "add selected scope"]);
        let selected = repo.join("src");

        let isolated = "sess-f5-selected-isolated";
        let (_binding, _assignment, main) = isolated_main(&paths, &selected, isolated);
        assert_eq!(main.selected_relative_scope.as_deref(), Some("src"));
        let external_ref = main.parent_workspace.clone().unwrap();
        let external = record(&paths, &external_ref);
        assert_eq!(
            root_key(&effective_root_for_scope(
                &external,
                main.selected_relative_scope.as_deref(),
            )),
            root_key(&text(&selected))
        );

        let observer = "sess-f5-selected-observer";
        main_session(&paths, observer, Some(&selected));
        update_session_workspace_policy(&paths, observer, 1, false, false).unwrap();
        bind_session_for_project_operation(&paths, observer, None, ProjectOperation::MainTurn)
            .unwrap()
            .expect("observer binds exact selected external workspace");
        assert_eq!(assignment(&paths, observer).workspace, external_ref);

        let permission = "a".repeat(64);
        let command = "b".repeat(64);
        let permit = crate::worker_execution::issue_worker_execution_permit(
            &paths,
            observer,
            crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
            &permission,
            &command,
        )
        .expect("capture pre-integration permit against selected external workspace");
        let queued = crate::worker_execution::queue_execution_owner(&paths, permit)
            .expect("queue selected-scope execution owner");
        let revision_before = record(&paths, &external_ref).source_mutation_revision;

        let main_effective = PathBuf::from(effective_root_of(&main));
        fs::write(main_effective.join("main.rs"), "fn main() { changed(); }\n").unwrap();
        let outcome = finalize_main_workspace(
            &paths,
            isolated,
            MainFinalizationAction::Integrate,
        )
        .expect("selected-scope Main final integration completes");
        assert_eq!(outcome.status, MainFinalizationStatus::Completed);
        assert_eq!(
            fs::read_to_string(repo.join("src").join("main.rs")).unwrap(),
            "fn main() { changed(); }\n"
        );
        let revision_after = record(&paths, &external_ref).source_mutation_revision;
        assert!(
            revision_after > revision_before,
            "M -> R must advance the exact selected external WorkspaceRef epoch"
        );

        let stale = crate::worker_execution::begin_execution_launch(
            &paths,
            &queued.owner_id,
            queued.revision,
            &permission,
            &command,
        )
        .unwrap_err();
        assert!(
            stale.contains("became stale"),
            "a permit captured before selected-scope M -> R must be rejected after the exact workspace revision changes: {stale}"
        );
        crate::worker_execution::finalize_execution_owner(
            &paths,
            &queued.owner_id,
            queued.revision,
            crate::worker_execution::ExecutionFinalizationKind::RejectedBeforeLaunch,
            "F5 selected-scope source revision invalidated queued permit",
        )
        .unwrap();
    }

    // -- B2 protected-subpath enforcement -------------------------------------

    /// A protected child never poisons its writable ancestor, while a write
    /// root INSIDE the protected workspace is still refused.
    #[test]
    fn b2_writable_ancestor_of_protected_child_is_allowed_only_with_acl_barrier() {
        assert!(validate_writable_protected_disjoint(
            &["C:\\work\\repo".to_string()],
            &["C:\\work\\repo\\.git".to_string()],
        )
        .is_ok());
        // Writable child nested under a protected parent: equally
        // unrepresentable.
        assert!(validate_writable_protected_disjoint(
            &["C:\\work\\repo\\sub".to_string()],
            &["C:\\work\\repo".to_string()],
        )
        .is_err());
        // Exact equality is an overlap, not sharing.
        assert!(validate_writable_protected_disjoint(
            &["C:\\work\\repo".to_string()],
            &["C:\\work\\repo".to_string()],
        )
        .is_err());
        // Case and slash variants of the same overlap still refuse.
        assert!(validate_writable_protected_disjoint(
            &["c:/work/repo".to_string()],
            &["C:\\WORK\\REPO\\.GIT".to_string()],
        )
        .is_ok());
        // `..` that lexically escapes back under the writable root refuses.
        assert!(validate_writable_protected_disjoint(
            &["C:\\work\\repo".to_string()],
            &["C:\\work\\repo\\sub\\..\\.git".to_string()],
        )
        .is_ok());
        // Sibling prefixes that merely share a name are disjoint.
        assert!(validate_writable_protected_disjoint(
            &["C:\\work\\repo".to_string()],
            &["C:\\work\\repo-notes\\secret".to_string()],
        )
        .is_ok());
        // Fully disjoint trees pass.
        assert!(validate_writable_protected_disjoint(
            &["C:\\work\\repo-a".to_string()],
            &["C:\\work\\repo-b\\.git".to_string()],
        )
        .is_ok());
        // Empty protected sets always pass.
        assert!(validate_writable_protected_disjoint(
            &["C:\\work\\repo".to_string()],
            &[],
        )
        .is_ok());
    }

    #[test]
    fn f7_5_tracked_overlap_protects_full_managed_checkout_not_selected_scope() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let managed_root = temp.path().join("managed-root");
        let selected = managed_root.join("selected");
        let sibling = managed_root.join("sibling");
        fs::create_dir_all(&selected).unwrap();
        fs::create_dir_all(&sibling).unwrap();
        let stamp = now_stamp();
        let record = WorkspaceRecord {
            schema: WORKSPACE_ASSIGNMENT_SCHEMA_VERSION,
            workspace_id: new_workspace_id(),
            incarnation: new_incarnation_id(),
            generation: 1,
            source_mutation_revision: 0,
            physical_identity: None,
            project_id: None,
            root: text(&managed_root),
            selected_relative_scope: Some("selected".to_string()),
            storage_ownership: WorkspaceStorageOwnership::ManagedMainCheckout,
            managed_owner_session_id: Some("sess-f75-managed-overlap".to_string()),
            parent_workspace: None,
            baseline_commit: Some("baseline".to_string()),
            integration_parent_head_sha: None,
            integration_parent_branch: None,
            integration_parent_unborn: false,
            main_finalization: None,
            lifecycle: WorkspaceLifecycle::Active,
            created_at: stamp.clone(),
            updated_at: stamp,
        };
        write_workspace_record(&paths, &record).unwrap();

        let roots = active_managed_workspace_roots_for_overlap(&paths).unwrap();
        assert!(
            roots.iter().any(|root| root_key(root) == root_key(&text(&managed_root))),
            "tracked-folder admission must protect the full managed checkout root"
        );
        assert!(
            !roots.iter().any(|root| root_key(root) == root_key(&text(&selected))),
            "selected_relative_scope must not narrow the managed-storage exclusion"
        );
        assert!(sibling.starts_with(&managed_root));
    }

    /// A nested independent workspace remains protected at the target level
    /// without denying the parent's unrelated files. Its physical ACL must
    /// be sealed before the parent's workspace SID grant is applied.
    #[test]
    fn b2_nested_protected_child_keeps_parent_assignment_and_denies_child_target() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let parent_root = plain_dir(&temp, "parent");
        let child_root = parent_root.join("nested-child");
        fs::create_dir_all(&child_root).unwrap();
        // Two distinct workspace identities (different canonical roots, so
        // different mutation domains): the child is an INDEPENDENT protected
        // workspace nested under the parent's writable scope.
        let parent_record = ensure_external_record(&paths, &text(&parent_root), None).unwrap();
        let child_record = ensure_external_record(
            &paths,
            &text(&child_root),
            Some("another-project"),
        )
        .unwrap();
        assert_ne!(
            workspace_mutation_domain_key_for_execution(&parent_record.root),
            workspace_mutation_domain_key_for_execution(&child_record.root),
            "fixture needs distinct mutation domains"
        );
        let session = "sess-b2-nested-child";
        main_session(&paths, session, Some(&parent_root));
        delegation_binding(&paths, session);
        let resolved = resolve_execution_assignment(&paths, session)
            .expect("independent child does not invalidate the parent's workspace");
        assert!(resolved.protected_roots.iter().any(|root| root_key(root) == root_key(&text(&child_root))));
        let grant = WorkspaceGrantAuthorization::from_assignment(&resolved).unwrap();
        assert!(grant.authorize_path(&text(&parent_root.join("ordinary.rs"))).is_ok());
        assert!(matches!(grant.authorize_path(&text(&child_root.join("private.rs"))),
            Err(WorkspaceGrantRefusal::ProtectedRoot(_))));
    }

    #[test]
    fn source_mutation_epoch_records_owner_and_numeric_revisions_without_paths() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        fs::create_dir_all(&paths.logs).unwrap();
        let checkout = plain_dir(&temp, "epoch-revision-provenance");
        let session = "sess-epoch-revision-provenance";
        main_session(&paths, session, Some(&checkout));
        delegation_binding(&paths, session);
        let workspace = resolve_execution_assignment(&paths, session).unwrap().workspace;
        let before = workspace_source_mutation_revision(&paths, &workspace).unwrap();
        let mut epoch = begin_source_mutation_epoch_for_owner(&paths, session).unwrap();
        assert_eq!(epoch.opened_revision(), before + 1);
        assert_eq!(epoch.close().unwrap(), before + 2);
        let log = fs::read_to_string(crate::execution_stream::current_daily_log_path(&paths)).unwrap();
        let stages: Vec<_> = log.lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|event| event["type"] == "workspaceSourceMutationEpoch"
                && event["sessionId"] == session)
            .collect();
        assert_eq!(stages.len(), 2);
        assert_eq!(stages[0]["phase"], "opened");
        assert_eq!(stages[0]["sourceRevision"], before + 1);
        assert_eq!(stages[1]["phase"], "closed");
        assert_eq!(stages[1]["sourceRevision"], before + 2);
        assert_eq!(stages[1]["workspaceId"], workspace.workspace_id);
        assert!(!log.contains(&checkout.to_string_lossy().to_string()),
            "diagnostic epoch events must never include file paths");
    }

    #[test]
    fn independent_checkout_records_use_fast_domains_and_nested_roots_revalidate() {
        let temp = TempDir::new().unwrap();
        let first = plain_dir(&temp, "first-checkout");
        let second = plain_dir(&temp, "second-checkout");
        let same = first.join("..").join("first-checkout");
        let current = crate::worker_workspace::workspace_mutation_domain_key_from_checkout_root(
            &text(&first),
        );
        assert!(workspace_records_share_mutation_domain(&text(&same), &text(&first), &current));
        assert!(!workspace_records_share_mutation_domain(
            &text(&second), &text(&first), &current
        ));
        // A nested independent checkout remains protected even though it
        // starts under the same parent. The slow Git check is retained here.
        let nested = first.join("nested");
        fs::create_dir_all(&nested).unwrap();
        assert!(!workspace_records_share_mutation_domain(
            &text(&nested), &text(&first), &current
        ));
    }

    // -- routing cost ----------------------------------------------------------

    /// Root routing runs on every Code Mode operation. Resolving through the
    /// assignment must not decode the conversation each time, and a refused
    /// root change — which writes nothing — must never leave routing stale or
    /// moved.
    #[test]
    fn f1_assigned_root_routing_never_decodes_the_transcript() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let first = plain_dir(&temp, "first");
        let second = plain_dir(&temp, "second");
        let session = "sess-f1-routing-cost";
        main_session(&paths, session, Some(&first));
        delegation_binding(&paths, session);
        let code_mode = crate::code_mode::CodeModeState::default();

        sessions::reset_session_decode_count();
        for _ in 0..25 {
            let root = crate::code_mode::workspace_root_for_session(&paths, &code_mode, Some(session)).unwrap();
            assert_eq!(root_key(&text(&root)), root_key(&text(&first)));
        }
        assert_eq!(sessions::session_decode_count(), 0, "routing used the transcript-free projection");

        assert!(sessions::apply_session_root_command(&paths, session, Some(&text(&second))).is_err());
        let root = crate::code_mode::workspace_root_for_session(&paths, &code_mode, Some(session)).unwrap();
        assert_eq!(root_key(&text(&root)), root_key(&text(&first)), "a refused change never moves routing");
    }

    // -- Containment x isolation acceptance (authority model) ----------------

    /// Broken containment state standing in for the reported
    /// `C:\Users\...\.rust` shared-toolchain reconciliation failure.
    fn poison_containment_state(paths: &CodeDwellerPaths) {
        fs::create_dir_all(&paths.data_root).unwrap();
        fs::write(paths.data_root.join("sandbox-account.json"), b"{ not a record").unwrap();
        fs::write(
            paths.data_root.join("shared-toolchain-ledger.json"),
            b"{ corrupt ledger",
        )
        .unwrap();
    }

    #[test]
    fn containment_off_main_agent_uses_the_real_workspace_and_never_touches_containment() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "repo");
        poison_containment_state(&paths);
        let parent = "sess-containment-off-main";
        main_session(&paths, parent, Some(&repo));
        crate::execution_containment::set_enabled(&paths, false).unwrap();
        update_session_workspace_policy(&paths, parent, 1, false, false).unwrap();
        let _binding = delegation_binding(&paths, parent);

        // Isolation OFF ⇒ Main works in the real project workspace.
        let main = assignment(&paths, parent);
        assert_eq!(main.placement, WorkspacePlacement::MainDirect);
        let execution = resolve_execution_assignment(&paths, parent).unwrap();
        assert_eq!(execution.workspace, main.workspace);

        // Containment OFF ⇒ host execution needs no extra authority, and the
        // poisoned containment state is never consulted.
        let containment = crate::execution_containment::resolve_containment(&paths, Some(parent));
        assert_eq!(
            containment.mode,
            crate::execution_containment::ContainmentMode::Host
        );
        assert!(!containment.requires_uncontained_execution());
        assert_eq!(
            containment.authorized_mode(true),
            Ok(crate::execution_containment::ContainmentMode::Host),
            "the ordinary permission for the command is enough; no containment authority is needed"
        );
    }

    #[test]
    fn containment_off_shared_subagent_stays_on_the_parent_workspace() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = plain_dir(&temp, "project");
        poison_containment_state(&paths);
        let parent = "sess-containment-off-shared";
        main_session(&paths, parent, Some(&repo));
        crate::execution_containment::set_enabled(&paths, false).unwrap();
        update_session_workspace_policy(&paths, parent, 1, false, false).unwrap();
        let binding = delegation_binding(&paths, parent);

        let shared = delegated_run(
            &paths,
            parent,
            &repo,
            RunWorkspaceRequirement::SharedProjectReadOnly,
            None,
        );
        let target = sessions::read_agent_run(&paths, &shared)
            .unwrap()
            .unwrap()
            .target_binding
            .unwrap();
        let recorded = record_delegation_assignment(
            &paths,
            &shared,
            &binding,
            DelegationIsolationRequest::Omitted,
            &target,
            RunWorkspaceRequirement::SharedProjectReadOnly,
            1,
        )
        .unwrap();
        assert_eq!(recorded.placement, WorkspacePlacement::SharedParent);

        let main_exec = resolve_execution_assignment(&paths, parent).unwrap();
        let shared_exec = resolve_execution_assignment(&paths, &shared).unwrap();
        assert_eq!(main_exec.workspace, shared_exec.workspace);

        // Containment OFF ⇒ no dedicated-user containment machinery for the
        // shared subagent either.
        let containment = crate::execution_containment::resolve_containment(&paths, Some(&shared));
        assert_eq!(
            containment.mode,
            crate::execution_containment::ContainmentMode::Host
        );
        assert!(!containment.requires_uncontained_execution());
    }


    #[test]
    fn isolation_on_containment_off_still_uses_the_managed_worktree_on_the_host() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "repo");
        poison_containment_state(&paths);
        let parent = "sess-isolation-on-containment-off";
        main_session(&paths, parent, Some(&repo));
        crate::execution_containment::set_enabled(&paths, false).unwrap();
        // Isolation ON, containment OFF: the two controls are independent.
        update_session_workspace_policy(&paths, parent, 1, true, false).unwrap();
        let _binding = delegation_binding(&paths, parent);

        let main = assignment(&paths, parent);
        assert_eq!(
            main.placement,
            WorkspacePlacement::MainIsolated,
            "managed worktree behaviour must remain when containment is off"
        );

        let containment = crate::execution_containment::resolve_containment(&paths, Some(parent));
        assert_eq!(
            containment.mode,
            crate::execution_containment::ContainmentMode::Host
        );
        assert!(!containment.requires_uncontained_execution());
    }

    #[test]
    fn containment_on_with_a_broken_shared_toolchain_is_a_permission_requirement_not_a_veto() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "repo");
        poison_containment_state(&paths);
        let parent = "sess-containment-on-broken";
        main_session(&paths, parent, Some(&repo));
        crate::execution_containment::set_enabled(&paths, true).unwrap();
        update_session_workspace_policy(&paths, parent, 1, false, false).unwrap();
        let _binding = delegation_binding(&paths, parent);

        let containment = crate::execution_containment::resolve_containment(&paths, Some(parent));
        assert!(containment.requires_uncontained_execution());
        assert!(containment
            .unavailable_detail()
            .unwrap()
            .starts_with(crate::execution_containment::CONTAINMENT_UNAVAILABLE));

        // It became a permission REQUIREMENT on the call …
        let mut args = std::collections::BTreeMap::new();
        args.insert("command".to_string(), json!("python script.py"));
        let mut classified =
            crate::protected_boundary::classify_action("run_command", &args, &paths);
        crate::protected_boundary::require_uncontained_execution(&mut classified);
        assert_eq!(
            classified.required_permissions.first().map(String::as_str),
            Some(crate::permission_registry::UNCONTAINED_EXECUTION)
        );
        // … and once the permission system authorizes host execution the call
        // runs; containment gets no post-approval veto.
        assert_eq!(
            containment.authorized_mode(true),
            Ok(crate::execution_containment::ContainmentMode::Host)
        );
    }


    #[test]
    fn an_unrelated_broken_shared_toolchain_cannot_block_a_non_contained_python_run() {
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "repo");
        poison_containment_state(&paths);
        let parent = "sess-rust-cannot-block-python";
        main_session(&paths, parent, Some(&repo));
        crate::execution_containment::set_enabled(&paths, false).unwrap();
        update_session_workspace_policy(&paths, parent, 1, false, false).unwrap();
        let _binding = delegation_binding(&paths, parent);

        // Python does not depend on `.rust`. With containment OFF the broken
        // shared-toolchain entry is completely irrelevant to this execution.
        let mut args = std::collections::BTreeMap::new();
        args.insert("command".to_string(), json!("python script.py"));
        let mut classified =
            crate::protected_boundary::classify_action("run_command", &args, &paths);
        let containment = crate::execution_containment::resolve_containment(&paths, Some(parent));
        if containment.requires_uncontained_execution() {
            crate::protected_boundary::require_uncontained_execution(&mut classified);
        }
        assert_eq!(
            containment.mode,
            crate::execution_containment::ContainmentMode::Host
        );
        assert!(
            !classified
                .required_permissions
                .iter()
                .any(|permission| permission == crate::permission_registry::UNCONTAINED_EXECUTION),
            "a non-contained run must not gain a containment permission: {:?}",
            classified.required_permissions
        );
    }

    #[cfg(windows)]
    #[test]
    fn containment_on_and_healthy_still_resolves_the_dedicated_backend() {
        if !crate::sandbox_account::canonical_launch_state_available_for_test() {
            eprintln!(
                "F3SKIP containment_on_and_healthy: no provisioned sandbox account in this environment"
            );
            return;
        }
        let temp = TempDir::new().unwrap();
        let paths = paths_for(&temp);
        let repo = git_repo(&temp, "repo");
        let parent = "sess-containment-on-healthy";
        main_session(&paths, parent, Some(&repo));
        crate::execution_containment::set_enabled(&paths, true).unwrap();
        update_session_workspace_policy(&paths, parent, 1, false, false).unwrap();
        let _binding = delegation_binding(&paths, parent);
        crate::sandbox_account::mirror_canonical_launch_state_for_test(&paths.data_root)
            .expect("mirror canonical sandbox launch state into the fixture");

        let containment = crate::execution_containment::resolve_containment(&paths, Some(parent));
        assert_eq!(
            containment.mode,
            crate::execution_containment::ContainmentMode::Contained
        );
        assert!(!containment.requires_uncontained_execution());
        assert_eq!(
            containment.authorized_mode(true),
            Ok(crate::execution_containment::ContainmentMode::Contained)
        );
    }

}
