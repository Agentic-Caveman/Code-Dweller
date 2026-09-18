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
pub(crate) const WORKSPACE_ASSIGNMENT_SCHEMA_VERSION: u32 = 1;

const WORKSPACE_RECORDS_DIR: &str = "workspace-records";
const RECORD_INDEX_FILE: &str = "index.json";
const WORKSPACE_ID_PREFIX: &str = "workspace-";
const INCARNATION_ID_PREFIX: &str = "workspace-incarnation-";

/// Serializes find-or-create and every other write to the shared record
/// store, so two owners binding the same root cannot mint two identities.
static WORKSPACE_RECORD_STORE_LOCK: Mutex<()> = Mutex::new(());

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
    /// Main isolation is recorded but this build cannot create a managed Main
    /// worktree (F4). Refused instead of silently operating on the real project.
    MainIsolationUnavailable {
        session_id: String,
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
            Self::PolicyAlreadyBound { .. } => "policy_already_bound",
            Self::WorkspaceAlreadyBound { .. } => "workspace_already_bound",
            Self::StalePolicyRevision { .. } => "stale_policy_revision",
            Self::MainIsolationUnavailable { .. } => "main_isolation_unavailable",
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
                "session {session_id} requests an isolated Main Agent workspace, which this build cannot create; start a new session with Isolate Main Agent off"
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
    /// Written by session creation: the compatibility choices Main OFF /
    /// Subagents ON, still editable until the session binds.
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
    /// lineage authority for private workers in F1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_commit: Option<String>,
    pub lifecycle: WorkspaceLifecycle,
    pub created_at: String,
    pub updated_at: String,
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
    pub source_access: SourceAccess,
    pub placement: WorkspacePlacement,
    pub placement_reason: PlacementReason,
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
    /// Assignment identity this authorization was taken under; `None` for the
    /// non-assignment origins. Read by `is_current_for` to refuse a grant
    /// taken under a replaced assignment.
    workspace_id: Option<String>,
    workspace_incarnation: Option<String>,
    assignment_revision: Option<u32>,
    source_access: SourceAccess,
    /// Normalized absolute roots a grant ACE may be added beneath.
    grantable_roots: Vec<String>,
    /// Normalized absolute roots that are protected for this owner: never
    /// grantable. B2 keeps these disjoint from `grantable_roots` at assignment
    /// resolution, so an overlap reaching here is a fail-closed condition.
    protected_roots: Vec<String>,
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

impl WorkspaceGrantAuthorization {
    /// The F3 production route: authorization derived solely from the
    /// authoritative resolved execution assignment. Grantable roots are the
    /// assignment's writable source scope plus the permission-backed
    /// additional writable locations admitted for Main sessions; protected
    /// roots are the assignment's protected roots.
    pub(crate) fn from_assignment(
        assignment: &ResolvedExecutionAssignment,
    ) -> WAResult<Self> {
        let mut grantable = assignment.writable_scopes.clone();
        if assignment.owner_kind == AssignmentOwnerKind::MainSession {
            // Additional writable locations admitted by the permission
            // authority for this project root (the same set the Main
            // execution route grants). This is permission authority, not an
            // allowlist: it is read from the authoritative resolved
            // assignment's project identity.
            let root_id = crate::tool_loop::project_root_id(std::path::Path::new(
                &assignment.effective_root,
            ));
            grantable.extend(crate::path_authority::additional_root_identities(&root_id));
        }
        let grantable_roots = normalize_grant_roots(&grantable)
            .map_err(|detail| WorkspaceAssignmentError::Storage { detail })?;
        let protected_roots = normalize_grant_roots(&assignment.protected_roots)
            .map_err(|detail| WorkspaceAssignmentError::Storage { detail })?;
        // B2 already refuses a writable/protected overlap at assignment
        // resolution; reaching it again here means the assignment changed
        // shape mid-flight, so fail closed rather than guessing.
        for grantable_root in &grantable_roots {
            for protected_root in &protected_roots {
                if crate::path_safety::is_within(grantable_root, protected_root)
                    || crate::path_safety::is_within(protected_root, grantable_root)
                {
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
            workspace_id: Some(assignment.workspace.workspace_id.clone()),
            workspace_incarnation: Some(assignment.workspace.incarnation.clone()),
            assignment_revision: Some(assignment.assignment_revision),
            source_access: assignment.source_access,
            grantable_roots,
            protected_roots,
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
            workspace_id: None,
            workspace_incarnation: None,
            assignment_revision: None,
            source_access: SourceAccess::ReadWrite,
            grantable_roots,
            protected_roots: Vec::new(),
        })
    }

    /// Harness-owned or disposable state only. Every root must already be
    /// absolute and must provably lie under a Code Dweller-owned/disposable
    /// root (the app-data tree, `%TEMP%`/`%TMP%`, or
    /// `CODE_DWELLER_DISPOSABLE_TEST_ROOT`); otherwise the authorization is
    /// refused at construction. This origin can never authorize an external
    /// project root, the profile, AppData, Startup, or a system location.
    pub(crate) fn for_owned_or_disposable_state(
        owner_session_id: &str,
        roots: &[String],
    ) -> Result<Self, String> {
        let mut grantable_roots = Vec::with_capacity(roots.len());
        for root in roots {
            let normalized = crate::path_safety::normalize(root);
            if !is_absolute_root_form(&normalized) {
                return Err(format!(
                    "owned/disposable grant roots must be absolute local paths: {root}"
                ));
            }
            if !is_owned_or_disposable_root(&normalized) {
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
            workspace_id: None,
            workspace_incarnation: None,
            assignment_revision: None,
            source_access: SourceAccess::ReadWrite,
            grantable_roots,
            protected_roots: Vec::new(),
        })
    }

    /// The grantable roots, normalized. `reconcile_execution_containment_
    /// identity` uses this as the authoritative expected grant set so the
    /// authorization and the recorded containment identity always agree.
    pub(crate) fn grantable_roots(&self) -> &[String] {
        &self.grantable_roots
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
        let normalized = crate::path_safety::normalize(path);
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
            || is_owned_or_disposable_root(&normalized);
        if !exempt {
            if let Some(refusal) = classify_profile_host_danger(&normalized) {
                return Err(refusal);
            }
        }
        // A read-only owner never receives a source-write grant.
        if self.source_access == SourceAccess::ReadOnly {
            return Err(WorkspaceGrantRefusal::ReadOnlyOwner);
        }
        // Never beneath a protected root.
        for protected_root in &self.protected_roots {
            if crate::path_safety::is_within(&normalized, protected_root) {
                return Err(WorkspaceGrantRefusal::ProtectedRoot(path.to_string()));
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
        normalized.push(normalized_root);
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

/// True when a normalized path is Code Dweller-owned or disposable: under the
/// app-data root, `%TEMP%`/`%TMP%`, or `CODE_DWELLER_DISPOSABLE_TEST_ROOT`.
fn is_owned_or_disposable_root(normalized: &str) -> bool {
    let mut roots: Vec<String> = Vec::new();
    if let Ok(root) = std::env::var("CODE_DWELLER_APP_DATA_ROOT") {
        if !root.trim().is_empty() {
            roots.push(crate::path_safety::normalize(&root));
        }
    }
    if let Ok(home) = std::env::var("USERPROFILE") {
        if !home.trim().is_empty() {
            let mut owned = crate::path_safety::normalize(&home);
            owned.push_str("\\.codedweller");
            roots.push(owned);
        }
    }
    for key in ["TEMP", "TMP"] {
        if let Ok(temp) = std::env::var(key) {
            if !temp.trim().is_empty() {
                roots.push(crate::path_safety::normalize(&temp));
            }
        }
    }
    if let Ok(test_root) = std::env::var("CODE_DWELLER_DISPOSABLE_TEST_ROOT") {
        if !test_root.trim().is_empty() {
            roots.push(crate::path_safety::normalize(&test_root));
        }
    }
    roots.iter()
        .any(|root| crate::path_safety::is_within(normalized, root))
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
        if normalized == marker {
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
    let corrupt = |detail: &str| WorkspaceAssignmentError::CorruptRecord {
        record: label.clone(),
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
    Ok(Some(assignment))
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
    fs::write(&temp, &body).map_err(|error| storage_error("write workspace record", error))?;
    fs::rename(&temp, path).map_err(|error| {
        let _ = fs::remove_file(&temp);
        storage_error("commit workspace record", error)
    })
}

/// Load one record by identity. `Ok(None)` only when no record file exists.
pub(crate) fn load_workspace_record(
    paths: &CodeDwellerPaths,
    workspace_id: &str,
) -> WAResult<Option<WorkspaceRecord>> {
    let path = record_path(paths, workspace_id)?;
    let body = match fs::read_to_string(&path) {
        Ok(body) => body,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(storage_error("read workspace record", error)),
    };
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
    Ok(Some(record))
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

/// Rebuildable lookup cache from index key to the active record for it.
#[derive(Debug, Default, Serialize, Deserialize)]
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
        WorkspaceStorageOwnership::ManagedMainCheckout => None,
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

fn read_index(paths: &CodeDwellerPaths) -> RecordIndex {
    fs::read_to_string(index_path(paths))
        .ok()
        .and_then(|body| serde_json::from_str::<RecordIndex>(&body).ok())
        .unwrap_or_else(|| rebuild_index(paths))
}

fn write_index(paths: &CodeDwellerPaths, index: &RecordIndex) -> WAResult<()> {
    let value = serde_json::to_value(index).map_err(|error| storage_error("serialize workspace record index", error))?;
    write_json_atomic(&index_path(paths), &value)
}

/// The newest retired managed record owned by one run. Caller holds the
/// store lock.
fn retired_managed_record(paths: &CodeDwellerPaths, run_session_id: &str) -> Option<WorkspaceRecord> {
    let entries = fs::read_dir(records_dir(paths)).ok()?;
    entries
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

/// Reuse-or-create the identity of an external user checkout. Every owner
/// binding the same canonical root shares one workspace identity.
pub(crate) fn ensure_external_record(
    paths: &CodeDwellerPaths,
    root: &str,
    project_id: Option<&str>,
) -> WAResult<WorkspaceRecord> {
    let _guard = store_guard()?;
    let key = external_index_key(root);
    let mut index = read_index(paths);
    if let Some(record) = lookup_active_record(paths, &mut index, &key)? {
        return Ok(record);
    }
    let stamp = now_stamp();
    let record = WorkspaceRecord {
        schema: WORKSPACE_ASSIGNMENT_SCHEMA_VERSION,
        workspace_id: new_workspace_id(),
        incarnation: new_incarnation_id(),
        generation: 1,
        source_mutation_revision: 0,
        project_id: project_id.map(str::to_string).filter(|id| !id.trim().is_empty()),
        root: crate::worker_workspace::canonical_root_str(root).unwrap_or_else(|| root.trim().to_string()),
        selected_relative_scope: None,
        storage_ownership: WorkspaceStorageOwnership::ExternalUserCheckout,
        managed_owner_session_id: None,
        parent_workspace: None,
        baseline_commit: None,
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
        project_id: meta.project_id.clone(),
        root: meta.worktree_path.clone(),
        selected_relative_scope: scope,
        storage_ownership: WorkspaceStorageOwnership::ManagedSubagentCheckout,
        managed_owner_session_id: Some(run_session_id.to_string()),
        parent_workspace,
        baseline_commit: Some(meta.baseline_commit.clone()),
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

/// Replace a workspace's incarnation (its filesystem was replaced). Existing
/// references stay pointed at the old incarnation and therefore resolve as
/// `StaleIncarnation`; nothing on disk is touched.
// Consumed by F4/F8 replacement detection; F1 proves the invalidation contract.
#[allow(dead_code)]
pub(crate) fn reincarnate_workspace_record(
    paths: &CodeDwellerPaths,
    workspace_id: &str,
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
    record.incarnation = new_incarnation_id();
    record.generation = record.generation.saturating_add(1);
    record.source_mutation_revision = 0;
    record.updated_at = now_stamp();
    write_workspace_record(paths, &record)?;
    Ok(record)
}

/// Retire a workspace identity (its filesystem is gone). Membership never
/// implied deletion ownership: retiring flips only this record and removes it
/// from lookup, so a later workspace at the same path gets a new identity.
// Consumed by F6 cleanup ownership; F1 proves the identity contract.
#[allow(dead_code)]
pub(crate) fn retire_workspace_record(paths: &CodeDwellerPaths, workspace_id: &str) -> WAResult<()> {
    let _guard = store_guard()?;
    let Some(mut record) = load_workspace_record(paths, workspace_id)? else {
        return Err(WorkspaceAssignmentError::MissingWorkspaceRecord {
            workspace_id: workspace_id.to_string(),
        });
    };
    if record.lifecycle == WorkspaceLifecycle::Retired {
        return Ok(());
    }
    record.lifecycle = WorkspaceLifecycle::Retired;
    record.updated_at = now_stamp();
    write_workspace_record(paths, &record)?;
    let mut index = read_index(paths);
    if index
        .entries
        .values()
        .any(|indexed| indexed.as_str() == workspace_id)
    {
        index.entries.retain(|_, indexed| indexed.as_str() != workspace_id);
        write_index(paths, &index)?;
    }
    Ok(())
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
/// must hold the physical workspace mutation-domain lease for the entire
/// lifetime of this guard. Opening advances the workspace candidate before
/// mutation starts; closing advances it again before the lease is released.
/// A permit captured while another writer is active therefore cannot observe
/// the same candidate after that writer finishes.
pub(crate) struct WorkspaceSourceMutationEpoch {
    paths: CodeDwellerPaths,
    workspace: WorkspaceRef,
    opened_revision: u64,
    closed: bool,
}

impl WorkspaceSourceMutationEpoch {
    fn begin(paths: &CodeDwellerPaths, workspace: WorkspaceRef) -> WAResult<Self> {
        let opened_revision = claim_workspace_source_mutation_revision(paths, &workspace)?;
        Ok(Self {
            paths: paths.clone(),
            workspace,
            opened_revision,
            closed: false,
        })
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
        Ok(revision)
    }
}

impl Drop for WorkspaceSourceMutationEpoch {
    fn drop(&mut self) {
        if !self.closed {
            let _ = claim_workspace_source_mutation_revision(&self.paths, &self.workspace);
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
    WorkspaceSourceMutationEpoch::begin(paths, resolved.effective_workspace)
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
pub(crate) fn effective_root_of(record: &WorkspaceRecord) -> String {
    match record.selected_relative_scope.as_deref() {
        Some(scope) if !scope.is_empty() => Path::new(&record.root)
            .join(scope)
            .to_string_lossy()
            .replace('\\', "/"),
        _ => record.root.clone(),
    }
}

// ---------------------------------------------------------------------------
// Policy
// ---------------------------------------------------------------------------

/// The policy written by session creation: compatibility choices Main OFF /
/// Subagents ON, unbound. Written as data, never manufactured at read time.
pub(crate) fn new_session_policy() -> SessionWorkspacePolicy {
    SessionWorkspacePolicy {
        schema: WORKSPACE_ASSIGNMENT_SCHEMA_VERSION,
        isolate_main_agent: false,
        isolate_mutating_subagents: true,
        revision: 1,
        bound: false,
        bound_workspace: None,
        provenance: PolicyProvenance::NewSessionCompatibility,
        updated_at: None,
    }
}

pub(crate) fn new_session_policy_value() -> Value {
    serde_json::to_value(new_session_policy()).expect("the compatibility policy always serializes")
}

/// The policy written by the explicit v2→v3 session migration. Deterministic
/// (no timestamps) so re-reading an unmigrated file yields identical JSON.
/// `bound` records whether the session already has project-scoped history.
pub(crate) fn migrated_compatibility_policy_value(bound: bool) -> Value {
    serde_json::to_value(SessionWorkspacePolicy {
        bound,
        provenance: PolicyProvenance::MigratedCompatibility,
        ..new_session_policy()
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
    captured_policy: CapturedWorkspacePolicy,
    placement_reason: PlacementReason,
) -> WorkspaceAssignment {
    WorkspaceAssignment {
        schema: WORKSPACE_ASSIGNMENT_SCHEMA_VERSION,
        owner_session_id: state.session_id.clone(),
        owner_kind: AssignmentOwnerKind::MainSession,
        parent_session_id: None,
        assignment_revision: 1,
        workspace,
        source_access: SourceAccess::ReadWrite,
        placement: WorkspacePlacement::MainDirect,
        placement_reason,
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

/// Under custody the parent's session root is the taken-over checkout, so its
/// BASE workspace must come from the run's durable origin, never from the
/// overwritten session root.
fn base_root_under_custody(paths: &CodeDwellerPaths, custody_run_id: &str) -> WAResult<String> {
    if let Some(meta) = load_worker_meta(paths, custody_run_id)? {
        return Ok(meta.workspace_root);
    }
    if let Some(target) = sessions::read_session_workspace_state(paths, custody_run_id)?
        .and_then(|run_state| run_state.run)
        .and_then(|run| run.target_binding)
    {
        return Ok(target.effective_workspace_root);
    }
    Err(WorkspaceAssignmentError::CustodyMismatch {
        session_id: custody_run_id.to_string(),
        detail: "the taken-over run has no durable origin workspace".to_string(),
    })
}

/// The identity of a taken-over run's private workspace: its recorded
/// assignment when present, else derived from its durable worker metadata.
fn custody_workspace_for_run(paths: &CodeDwellerPaths, run_session_id: &str) -> WAResult<WorkspaceRef> {
    if let Some(run_state) = sessions::read_session_workspace_state(paths, run_session_id)? {
        if let Some(assignment) = decode_assignment(&run_state)? {
            if assignment.placement == WorkspacePlacement::PrivateChild {
                return Ok(assignment.workspace);
            }
        }
    }
    let meta = load_worker_meta(paths, run_session_id)?.ok_or_else(|| {
        WorkspaceAssignmentError::CustodyMismatch {
            session_id: run_session_id.to_string(),
            detail: "the taken-over run has no private workspace".to_string(),
        }
    })?;
    let parent = ensure_external_record(paths, &meta.workspace_root, meta.project_id.as_deref())?;
    Ok(ensure_managed_subagent_record(paths, run_session_id, &meta, Some(parent.reference()))?.reference())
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
        return Ok(false);
    }
    assignment.custody = desired;
    assignment.assignment_revision = assignment.assignment_revision.saturating_add(1);
    assignment.updated_at = Some(now_stamp());
    state.workspace_assignment = Some(encode_record(&assignment)?);
    Ok(true)
}

// ---------------------------------------------------------------------------
// Explicit migration / reconciliation (plan §8.1)
// ---------------------------------------------------------------------------

/// Materialize the Main assignment of a BOUND ordinary session from durable
/// evidence: its recorded root, or the custody run's recorded origin while
/// custody is active. Never binds an unbound session and never rewrites a
/// present assignment beyond its custody overlay.
fn materialize_main_assignment(paths: &CodeDwellerPaths, state: &mut SessionWorkspaceState) -> WAResult<bool> {
    if state.run.is_some() {
        return Ok(false);
    }
    if decode_assignment(state)?.is_some() {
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
        Some(run_session_id) => base_root_under_custody(paths, &run_session_id)?,
        None => match normalized_root(&state.workspace_root) {
            Some(root) => root,
            None => return Ok(false),
        },
    };
    if policy.isolate_main_agent {
        return Err(WorkspaceAssignmentError::MainIsolationUnavailable {
            session_id: state.session_id.clone(),
        });
    }
    let record = ensure_external_record(paths, &base_root, state.project_id.as_deref())?;
    if policy.bound_workspace.is_none() {
        policy.bound_workspace = Some(record.reference());
        state.workspace_policy = Some(encode_record(&policy)?);
    }
    let reason = if policy.provenance == PolicyProvenance::MigratedCompatibility {
        PlacementReason::LegacyPreserved
    } else {
        PlacementReason::SessionPolicy
    };
    let assignment = main_assignment(state, record.reference(), policy.captured(), reason);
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
    let private = |meta: &crate::worker_workspace::WorkerWorkspaceMeta, access: SourceAccess| -> WAResult<_> {
        let parent = ensure_external_record(paths, &meta.workspace_root, meta.project_id.as_deref())?;
        let record = ensure_managed_subagent_record(paths, &state.session_id, meta, Some(parent.reference()))?;
        Ok((
            WorkspacePlacement::PrivateChild,
            access,
            record.reference(),
            Some(parent.reference()),
        ))
    };
    let shared = |root: &str| -> WAResult<_> {
        let parent = ensure_external_record(paths, root, state.project_id.as_deref())?;
        Ok((WorkspacePlacement::SharedParent, SourceAccess::ReadOnly, parent.reference(), None))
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
                    let parent = ensure_external_record(paths, &root, state.project_id.as_deref())?;
                    (
                        WorkspacePlacement::SharedParent,
                        SourceAccess::ReadWrite,
                        parent.reference(),
                        None,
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
    let (placement, source_access, workspace, integration_target) = derived;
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
        source_access,
        placement,
        placement_reason: PlacementReason::LegacyPreserved,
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
    if policy.isolate_main_agent {
        // Refused before anything is bound, so the user can still turn Main
        // isolation off for this session.
        return Err(WorkspaceAssignmentError::MainIsolationUnavailable {
            session_id: state.session_id.clone(),
        });
    }
    let record = ensure_external_record(paths, &root, state.project_id.as_deref())?;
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
    let assignment = main_assignment(state, record.reference(), policy.captured(), reason);
    state.workspace_policy = Some(encode_record(&policy)?);
    state.workspace_assignment = Some(encode_record(&assignment)?);
    // Project the bound root into the session record so a later picker
    // activation re-sends the root this assignment is bound to.
    if state.workspace_root.as_deref().map(root_key) != Some(root_key(&root)) {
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
        let (placement, source_access, workspace, integration_target) = match requirement {
            RunWorkspaceRequirement::Isolated => {
                let meta = load_worker_meta(paths, run_session_id)?
                    .ok_or_else(|| corrupt("an isolated run has no worker workspace metadata"))?;
                let record = ensure_managed_subagent_record(paths, run_session_id, &meta, Some(parent.clone()))?;
                let access = if may_mutate_project_or_execute {
                    SourceAccess::ReadWrite
                } else {
                    SourceAccess::ReadOnly
                };
                (WorkspacePlacement::PrivateChild, access, record.reference(), Some(parent))
            }
            // Shared membership points at the parent's already-authoritative
            // workspace identity. It never manufactures an integration edge:
            // shared source effects already exist in the parent workspace
            // (plan §2.1). A mutating member's read-write access is exactly
            // its semantic capability — placement never grants authority.
            RunWorkspaceRequirement::SharedProjectReadWrite => {
                (WorkspacePlacement::SharedParent, SourceAccess::ReadWrite, parent, None)
            }
            RunWorkspaceRequirement::SharedProjectReadOnly => {
                (WorkspacePlacement::SharedParent, SourceAccess::ReadOnly, parent, None)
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
            source_access,
            placement,
            placement_reason,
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
    if assignment.placement != WorkspacePlacement::MainDirect {
        return Err(WorkspaceAssignmentError::MainIsolationUnavailable {
            session_id: state.session_id.clone(),
        });
    }
    // An assignment exists only because the session bound its workspace
    // epoch, so the selected project/root is fixed (plan §2.2).
    let current = validated_record(paths, &assignment.workspace)?;
    let effective_root = effective_root_of(&current);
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
            if normalized_root(&state.workspace_root).as_deref().map(root_key) != Some(root_key(&effective_root)) {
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
    /// applied). F2 uses it as the conservative checkout-wide mutation-domain
    /// key: aliases and overlapping subdirectories of one checkout must not
    /// acquire independent mutation domains.
    pub base_workspace_root: String,
    pub base_root: String,
    pub effective_workspace: WorkspaceRef,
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
) -> WAResult<ResolvedWorkspace> {
    let base = validated_record(paths, &assignment.workspace)?;
    check_placement_ownership(assignment, &base)?;
    let effective = match &assignment.custody {
        Some(custody) => validated_record(paths, &custody.workspace)?,
        None => base.clone(),
    };
    Ok(ResolvedWorkspace {
        owner_session_id: assignment.owner_session_id.clone(),
        project_id: state.project_id.clone().or_else(|| base.project_id.clone()),
        workspace: base.reference(),
        base_workspace_root: base.root.clone(),
        base_root: effective_root_of(&base),
        effective_workspace: effective.reference(),
        effective_root: effective_root_of(&effective),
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
    })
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
        return Ok(EffectiveWorkspace::Assigned(resolve_assignment(paths, state, &assignment)?));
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

/// Resolve the complete assignment identity consumed by execution admission.
/// No worker metadata is required to establish filesystem identity. Private
/// worker metadata remains a compatibility source for its environment
/// generation, but the durable workspace assignment is the authority.
pub(crate) fn resolve_execution_assignment(
    paths: &CodeDwellerPaths,
    owner_session_id: &str,
) -> WAResult<ResolvedExecutionAssignment> {
    let EffectiveWorkspace::Assigned(resolved) = resolve_effective_workspace(paths, owner_session_id, None)? else {
        return Err(WorkspaceAssignmentError::UnassignedOwner {
            session_id: owner_session_id.to_string(),
        });
    };
    let state = sessions::read_session_workspace_state(paths, owner_session_id)?
        .ok_or_else(|| WorkspaceAssignmentError::UnassignedOwner {
            session_id: owner_session_id.to_string(),
        })?;
    let assignment = decode_assignment(&state)?.ok_or_else(|| {
        WorkspaceAssignmentError::UnassignedOwner {
            session_id: owner_session_id.to_string(),
        }
    })?;
    let workspace_record = validated_record(paths, &resolved.effective_workspace)?;
    let authorized_source_scope = resolved.effective_root.clone();
    let writable_scopes = match resolved.source_access {
        SourceAccess::ReadWrite => vec![authorized_source_scope.clone()],
        SourceAccess::ReadOnly => Vec::new(),
    };
    let mut protected_roots = Vec::new();
    for workspace_id in read_index(paths).entries.into_values() {
        let Some(record) = load_workspace_record(paths, &workspace_id)? else {
            continue;
        };
        if record.lifecycle != WorkspaceLifecycle::Active
            || record.reference() == resolved.effective_workspace
            || workspace_mutation_domain_key_for_execution(&record.root)
                == workspace_mutation_domain_key_for_execution(&workspace_record.root)
        {
            continue;
        }
        protected_roots.push(record.root);
    }
    protected_roots.sort();
    protected_roots.dedup();
    // B2 protected-subpath enforcement: a recursively granted writable root
    // must never implicitly authorize an independently protected descendant.
    // A protected child nested under (or equal to, or aliasing) a writable
    // root cannot be represented safely with an inheritable allow ACE, and a
    // writable root nested under a protected root is equally ambiguous — so
    // the assignment fails closed here, before any SID/ACE mutation or
    // process launch. Shared-workspace membership is preserved: roots in the
    // same mutation domain are already excluded from `protected_roots` above,
    // so only genuinely independent workspaces can trigger this refusal.
    validate_writable_protected_disjoint(&writable_scopes, &protected_roots)?;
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
    Ok(ResolvedExecutionAssignment {
        process_owner: resolved.owner_session_id.clone(),
        owner_session_id: resolved.owner_session_id,
        owner_kind: assignment.owner_kind,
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
        permission_state_fingerprint: crate::tool_loop::effective_policy_fingerprint(paths),
        permission_revision: crate::permissions::execution_permission_revision(paths),
        backend_policy_revision: crate::sandbox_account::DEDICATED_USER_BACKEND_POLICY_REVISION,
        custody_run_session_id: resolved.custody_run_session_id,
    })
}

fn workspace_mutation_domain_key_for_execution(root: &str) -> String {
    crate::worker_workspace::workspace_mutation_domain_key(root)
}

/// B2: fail closed when a writable scope and an independently protected root
/// overlap in either direction. A writable parent with an inheritable allow
/// ACE would implicitly authorize a protected child; a writable child under
/// a protected parent is an equally unrepresentable boundary. Comparison is
/// filesystem-aware (symlink/junction-safe via `path_safety::contains` with
/// a lexical fallback for not-yet-existing roots) so:
///
/// - a non-inheriting child ACL does not save the layout: the overlap is
///   refused regardless of the child's current inheritance flags, because a
///   later inheritance/pushdown change could silently re-expose it;
/// - symlinks/junctions/reparse points resolving across the boundary are
///   caught on the canonicalized identities, not the apparent strings;
/// - moved files/directories retaining their ACLs stay inside the granted
///   ancestor only when that ancestor is wholly outside every protected
///   root — the boundary is about grant inheritance, not file identity, so
///   any overlap refuses the whole assignment;
/// - hardlinks share one file boundary: a hardlink inside the granted tree
///   to bytes also linked under a protected root is still a protected-root
///   overlap at the path level, and alternate-data-stream writes follow the
///   same file boundary as the base file, so refusing the overlapping grant
///   covers both without a separate ADS mechanism;
/// - atomic replacement (rename-into-tree) lands inside the granted root, so
///   it inherits exactly the authority the disjoint boundary proves.
///
/// Intentional shared-workspace semantics are preserved by the caller: roots
/// in the same mutation domain never reach this check as protected pairs.
/// There is deliberately no ACL-exception machinery here — an ambiguous
/// layout is refused, never patched around.
fn validate_writable_protected_disjoint(
    writable_scopes: &[String],
    protected_roots: &[String],
) -> WAResult<()> {
    use std::path::Path;
    for writable in writable_scopes {
        let writable_path = Path::new(writable);
        for protected in protected_roots {
            let protected_path = Path::new(protected);
            // Filesystem-aware check first: resolves symlinks/junctions on
            // the existing portions of both paths.
            let canonical_overlap = crate::path_safety::contains(writable_path, protected_path)
                || crate::path_safety::contains(protected_path, writable_path);
            // Lexical fallback for not-yet-existing roots (contains fails
            // closed on an uncanonicalizable root, which would otherwise
            // silently pass a never-created protected path).
            let lexical_overlap = {
                let a = crate::path_safety::normalize(writable);
                let b = crate::path_safety::normalize(protected);
                crate::path_safety::is_within(&a, &b) || crate::path_safety::is_within(&b, &a)
            };
            if canonical_overlap || lexical_overlap {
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
    pub assignment: Option<ResolvedWorkspace>,
}

fn snake_name<T: Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default()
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
        assignment: None,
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
    match resolve_state(paths, &state, None) {
        Ok(EffectiveWorkspace::Assigned(resolved)) => {
            status.resolution = "assigned".to_string();
            status.assignment = Some(resolved);
        }
        Ok(EffectiveWorkspace::Unassigned(reason)) => {
            status.resolution = "unassigned".to_string();
            status.reason = Some(snake_name(&reason));
        }
        Ok(EffectiveWorkspace::Rootless) => status.resolution = "rootless".to_string(),
        Ok(EffectiveWorkspace::NotApplicable) => {}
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

    /// A committed Git checkout, returned in canonical (verbatim-free) form.
    fn git_repo(temp: &TempDir, name: &str) -> PathBuf {
        let repo = temp.path().join(name);
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "--initial-branch=main"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        git(&repo, &["config", "user.name", "Code Dweller Test"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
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

    #[test]
    fn b2_protected_root_overlap_is_refused() {
        // A protected root nested under the writable scope is an ambiguous,
        // unrepresentable boundary: construction fails closed.
        let error = WorkspaceGrantAuthorization::from_assignment(&resolved_assignment(
            "sess-owner",
            "ws-9",
            "inc-9",
            1,
            "E:\\some-project",
            SourceAccess::ReadWrite,
            &["E:\\some-project\\protected"],
        ))
        .expect_err("overlapping protected root must fail closed");
        assert!(error.to_string().contains("overlaps protected root"), "{error}");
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
            "sess-owner",
            &["E:\\some-project".to_string()],
        )
        .expect_err("external project must not be owned/disposable state");
        assert!(error.contains("not Code Dweller-owned"), "{error}");
    }

    #[test]
    fn b2_owned_or_disposable_origin_authorizes_managed_and_temp_roots() {
        let temp = TempDir::new().unwrap();
        let managed = temp.path().join("workspaces").join("run-1");
        std::fs::create_dir_all(&managed).unwrap();
        let auth = WorkspaceGrantAuthorization::for_owned_or_disposable_state(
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
            "run-prep",
            &["not-absolute".to_string()]
        )
        .is_err());
        assert!(WorkspaceGrantAuthorization::for_managed_checkout_preparation(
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
                (false, true, false, PolicyProvenance::NewSessionCompatibility),
                "creation writes the explicit compatibility policy"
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

        let replaced = reincarnate_workspace_record(&paths, &captured.workspace_id).unwrap();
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
    fn f1_active_takeover_survives_migration_with_its_base_assignment_retained() {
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

        assert!(reconcile_persisted(&paths, parent).unwrap());
        let migrated = assignment(&paths, parent);
        assert_eq!(migrated.placement, WorkspacePlacement::MainDirect);
        assert_eq!(
            root_key(&record(&paths, &migrated.workspace).root),
            root_key(&text(&repo)),
            "the base is the run's recorded origin, not the overwritten session root"
        );
        let custody = migrated.custody.clone().expect("custody overlay");
        assert_eq!(custody.run_session_id, run);
        let under_custody = resolved(&paths, parent);
        assert_eq!(root_key(&under_custody.effective_root), root_key(&routed));
        assert_eq!(root_key(&under_custody.base_root), root_key(&text(&repo)));
        assert_eq!(under_custody.custody_run_session_id.as_deref(), Some(run.as_str()));

        // No root command may retarget a session that holds custody.
        let mut custody_state = state(&paths, parent);
        assert!(matches!(
            apply_root_change(&paths, &mut custody_state, RootChange::Select(&text(&repo))),
            Err(WorkspaceAssignmentError::CustodyActive { .. })
        ));
        assert_eq!(
            apply_root_change(&paths, &mut custody_state, RootChange::Select(&routed)),
            Ok(RootChangeOutcome::Unchanged),
            "re-selecting the custody root is a no-op"
        );
        // The organization move is admitted by the same custody overlay: it
        // is refused while custody is held and never treated as a user root
        // change of the base assignment.
        let mut custody_session = load_session(&paths, parent);
        let custody_move =
            sessions::apply_organization_root_move(&paths, &mut custody_session, Some(text(&repo)));
        assert!(
            matches!(&custody_move, Err(CommandError::WorkspaceAssignmentRefused(message))
                if message.starts_with("custody_active: ")),
            "{custody_move:?}"
        );
        assert_eq!(assignment(&paths, parent), migrated, "custody refused the move");

        // Ending custody clears the overlay in the marker's own write and
        // routes back to the retained base.
        sessions::set_session_active_takeover_run_id(&paths, parent, None).unwrap();
        let returned = assignment(&paths, parent);
        assert!(returned.custody.is_none());
        assert_eq!(returned.workspace, migrated.workspace, "the base assignment never moved");
        assert_eq!(root_key(&resolved(&paths, parent).effective_root), root_key(&text(&repo)));

        // Taking custody again records the overlay atomically with the marker.
        sessions::set_session_active_takeover_run_id(&paths, parent, Some(run.clone())).unwrap();
        assert_eq!(assignment(&paths, parent).custody, Some(custody));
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
                update_session_workspace_policy(&set_paths, &set_id, 1, false, false)
            });
            let binding = binder.join().unwrap().unwrap().unwrap();
            let set_outcome = setter.join().unwrap();
            let durable = policy(&paths, &racer);
            assert!(durable.bound);
            match set_outcome {
                Ok(_) => {
                    assert!(!durable.isolate_mutating_subagents, "the change committed before binding");
                    assert!(!binding.captured_policy.isolate_mutating_subagents);
                    assert_eq!(durable.revision, 3);
                }
                Err(WorkspaceAssignmentError::PolicyAlreadyBound { .. }) => {
                    assert!(durable.isolate_mutating_subagents, "binding won; the change never landed");
                    assert!(binding.captured_policy.isolate_mutating_subagents);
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
            session["workspacePolicy"]["schema"] = json!(2);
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

        // Main isolation that this build cannot create is still refused
        // BEFORE binding, so the user can turn the flag back off.
        let isolated = "sess-f1-main-on";
        main_session(&paths, isolated, Some(&first));
        update_session_workspace_policy(&paths, isolated, 1, true, true).unwrap();
        assert!(matches!(
            bind_session_for_project_operation(&paths, isolated, None, ProjectOperation::MainTurn),
            Err(WorkspaceAssignmentError::MainIsolationUnavailable { .. })
        ));
        assert!(!policy(&paths, isolated).bound, "the refused session can still change its flags");
        assert!(crate::code_mode::current_root(&paths, &code_mode, Some(isolated)).is_err());
    }

    // -- B2 protected-subpath enforcement -------------------------------------

    /// B2: the validator itself is filesystem-free-testable. A protected
    /// root nested under a writable scope, a writable scope nested under a
    /// protected root, exact equality, case/alias variants, and sibling
    /// prefixes that merely share a name must all behave: overlap refuses,
    /// disjoint allows.
    #[test]
    fn b2_writable_protected_overlap_fails_closed_and_siblings_pass() {
        // Protected child nested under a writable parent: the inheritable
        // allow ACE would flow into it, so refuse.
        assert!(validate_writable_protected_disjoint(
            &["C:\\work\\repo".to_string()],
            &["C:\\work\\repo\\.git".to_string()],
        )
        .is_err());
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
        .is_err());
        // `..` that lexically escapes back under the writable root refuses.
        assert!(validate_writable_protected_disjoint(
            &["C:\\work\\repo".to_string()],
            &["C:\\work\\repo\\sub\\..\\.git".to_string()],
        )
        .is_err());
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

    /// B2 end-to-end: a protected child workspace nested under an otherwise
    /// writable parent workspace fails assignment resolution closed, before
    /// any grant mutation. Uses two external records sharing one canonical
    /// root prefix but distinct mutation domains — which is exactly the
    /// ambiguous layout the validator must refuse.
    #[test]
    fn b2_nested_protected_child_refuses_assignment_resolution() {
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
        let error = resolve_execution_assignment(&paths, session).unwrap_err();
        let detail = format!("{error:?}");
        assert!(
            detail.contains("overlaps protected root"),
            "nested protected child must fail closed, got: {detail}"
        );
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
}
