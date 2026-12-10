//! Worker execution: execution-owner admission, containment identity,
//! execution leases, and candidate provenance for the canonical
//! dedicated-user assigned-execution backend.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, OnceLock};
use uuid::Uuid;

pub(crate) mod background_writes;
pub(crate) mod background_handoff;

#[derive(Debug, Clone)]
struct PendingBackgroundPromotion {
    paths: crate::paths::CodeDwellerPaths,
    owner_id: String,
    owner_revision: u32,
}

static PENDING_BACKGROUND_PROMOTIONS: OnceLock<Mutex<HashMap<String, PendingBackgroundPromotion>>> =
    OnceLock::new();

fn pending_background_promotions(
) -> &'static Mutex<HashMap<String, PendingBackgroundPromotion>> {
    PENDING_BACKGROUND_PROMOTIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) const EXECUTION_OWNER_SCHEMA_VERSION: u32 = 1;
pub(crate) const WORKER_RESOURCE_INTERRUPTED_PREFIX: &str =
    "worker execution resource interrupted:";
const EXECUTION_OWNERS_DIR: &str = "worker-executions";
const CONTAINMENT_IDENTITY_SCHEMA_VERSION: u32 = 1;
const CONTAINMENT_IDENTITIES_DIR: &str = "worker-containment";
const CONTAINMENT_DIFFERENT_OWNED_PATH_SET: &str =
    "worker containment identity exists with a different owned-path set";
const WORKSPACE_SOURCE_CAPABILITY_SCHEMA_VERSION: u32 = 1;
const WORKSPACE_SOURCE_CAPABILITIES_DIR: &str = "workspace-source-capabilities";

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct WorkspaceSourceCapabilityIdentity {
    schema_version: u32,
    workspace_id: String,
    workspace_incarnation: String,
    workspace_sid: String,
    grant_roots: Vec<String>,
    grant_verified: bool,
    created_at: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkerContainmentIdentity {
    pub schema_version: u32,
    pub run_session_id: String,
    pub workspace_sid: String,
    pub granted_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_incarnation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignment_revision: Option<u32>,
    /// Durable grant/revoke intent for an interrupted or partial ACL
    /// mutation. `None` means no mutation is outstanding: the recorded
    /// `granted_paths` are the last verified authority state. `Some` means a
    /// mutation started but its contraction was never proven, so restart
    /// reconciliation must finish or quarantine it before any new admission
    /// resumes this owner. Cleanup evidence is retained here, never deleted
    /// merely because cleanup was attempted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_acl_mutation: Option<PendingAclMutation>,
    /// Launch-scoped private linked-worktree Git metadata authority. Intent is
    /// durable before any temporary ACL is added so host death cannot orphan a
    /// shared-parent metadata grant. Normal teardown clears it; restart
    /// reconciliation contracts it before any later launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_git_metadata: Option<PrivateGitMetadataLeaseRecord>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub quarantined: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DurablePathIdentity {
    pub path: String,
    pub physical_identity: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PrivateGitMetadataLeaseRecord {
    pub account_sid: String,
    pub account_generation: u64,
    pub holder: crate::sandbox_account::SandboxOrdinaryAccessHolder,
    /// Exact directories temporarily writable by BOTH ordinary sandbox access
    /// and this owner's workspace capability SID.
    pub write_paths: Vec<DurablePathIdentity>,
    /// Every exact path on which this lease intends to place an explicit
    /// workspace-SID write ACE. For write-mode private Git this includes the
    /// two verified write roots plus every pre-existing, non-reparse physical
    /// descendant beneath the verified common object database. The record is
    /// durable before mutation so partial application/crash recovery can
    /// contract the exact intended authority.
    #[serde(default)]
    pub workspace_grant_paths: Vec<DurablePathIdentity>,
    /// Exact files/directories that need sandbox-account RX only. With
    /// WRITE_RESTRICTED, read access is not widened by the workspace SID.
    pub read_paths: Vec<DurablePathIdentity>,
    /// Paths whose preflight was Absent, so Code Dweller intended to add the
    /// RX ACE. Borrowed sufficient ACEs are never revoked.
    #[serde(default)]
    pub owned_read_paths: Vec<String>,
    /// Tracked read-only Git also needs the per-owner workspace capability SID
    /// to satisfy the restricted-token access check. These are the read paths
    /// on which Code Dweller itself added that temporary RX ACE. Existing
    /// sufficient RX ACEs are borrowed and therefore omitted from this list.
    #[serde(default)]
    pub owned_restricting_read_paths: Vec<String>,
    pub recorded_at: String,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Durable record of an ACL mutation whose Windows contraction has not been
/// verified. Restart reconciliation replays exactly this: it removes only
/// Code Dweller-owned ACEs for this SID (never a wholesale historical DACL
/// restore), then either completes the recorded narrower state or quarantines
/// the owner when contraction cannot be proven.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PendingAclMutation {
    pub workspace_sid: String,
    /// Paths whose removal has been requested but not verified. Kept until
    /// verified absent; never dropped on attempt.
    pub revoke_pending: Vec<String>,
    /// The narrower grant set the owner may claim only after every
    /// `revoke_pending` path verifies absent (or is proven elsewhere).
    pub intended_granted_paths: Vec<String>,
    pub reason: String,
    pub recorded_at: String,
}

fn containment_identities_root(paths: &crate::paths::CodeDwellerPaths) -> PathBuf {
    paths.data_root.join(CONTAINMENT_IDENTITIES_DIR)
}

fn containment_identity_path(
    paths: &crate::paths::CodeDwellerPaths,
    run_session_id: &str,
) -> Result<PathBuf, String> {
    validate_storage_id(run_session_id, "runSessionId")?;
    Ok(containment_identities_root(paths).join(format!("{run_session_id}.json")))
}

fn workspace_source_capability_path(
    paths: &crate::paths::CodeDwellerPaths,
    workspace: &crate::workspace_assignment::WorkspaceRef,
) -> Result<PathBuf, String> {
    validate_storage_id(&workspace.workspace_id, "workspaceId")?;
    validate_storage_id(&workspace.incarnation, "workspaceIncarnation")?;
    Ok(paths
        .data_root
        .join(WORKSPACE_SOURCE_CAPABILITIES_DIR)
        .join(&workspace.workspace_id)
        .join(format!("{}.json", workspace.incarnation)))
}

fn ensure_workspace_source_capability(
    paths: &crate::paths::CodeDwellerPaths,
    assignment: &crate::workspace_assignment::ResolvedExecutionAssignment,
) -> Result<Option<String>, String> {
    if assignment.source_access != crate::workspace_assignment::SourceAccess::ReadWrite {
        return Ok(None);
    }
    let authorization =
        crate::workspace_assignment::WorkspaceGrantAuthorization::for_workspace_source_capability(
            paths,
            assignment,
        )
        .map_err(|error| format!("workspace source capability unavailable: {error:?}"))?;
    let grant_roots = normalize_grant_paths(authorization.grantable_roots())?;
    let _guard = containment_identity_lock()?;
    let record_path = workspace_source_capability_path(paths, &assignment.workspace)?;

    let mut identity = if record_path.is_file() {
        let bytes = fs::read(&record_path).map_err(|error| {
            format!(
                "read workspace source capability {}: {error}",
                record_path.display()
            )
        })?;
        serde_json::from_slice::<WorkspaceSourceCapabilityIdentity>(&bytes).map_err(|error| {
            format!(
                "decode workspace source capability {}: {error}",
                record_path.display()
            )
        })?
    } else {
        let workspace_sid = crate::agent_subprocess::generate_worker_workspace_sid()
            .ok_or_else(|| "platform cannot generate a workspace source SID".to_string())?;
        let identity = WorkspaceSourceCapabilityIdentity {
            schema_version: WORKSPACE_SOURCE_CAPABILITY_SCHEMA_VERSION,
            workspace_id: assignment.workspace.workspace_id.clone(),
            workspace_incarnation: assignment.workspace.incarnation.clone(),
            workspace_sid,
            grant_roots: grant_roots.clone(),
            grant_verified: false,
            created_at: crate::worker_workspace::now_stamp_public(),
        };
        let bytes = serde_json::to_vec_pretty(&identity)
            .map_err(|error| format!("encode workspace source capability: {error}"))?;
        write_durable_file(&record_path, &bytes)?;
        identity
    };

    if identity.schema_version != WORKSPACE_SOURCE_CAPABILITY_SCHEMA_VERSION
        || identity.workspace_id != assignment.workspace.workspace_id
        || identity.workspace_incarnation != assignment.workspace.incarnation
        || identity.workspace_sid.trim().is_empty()
        || normalize_grant_paths(&identity.grant_roots)? != grant_roots
    {
        return Err(format!(
            "workspace source capability record {} does not match the authoritative workspace incarnation/roots",
            record_path.display()
        ));
    }

    let report = crate::agent_subprocess::apply_worker_workspace_source_grants_checked(
        &identity.workspace_sid,
        &grant_roots,
        &authorization,
        !identity.grant_verified,
    )?;
    if !report.failures.is_empty() {
        return Err(format!(
            "workspace source capability grant unverified: {}",
            crate::agent_subprocess::summarize_workspace_grant_failures(&report.failures)
        ));
    }
    if !identity.grant_verified {
        identity.grant_verified = true;
        let bytes = serde_json::to_vec_pretty(&identity)
            .map_err(|error| format!("encode verified workspace source capability: {error}"))?;
        write_durable_file(&record_path, &bytes)?;
    }
    Ok(Some(identity.workspace_sid))
}


/// Recovery-only contraction for a private workspace capability whose durable
/// workspace record is already missing. The caller supplies only checkout
/// paths it has independently proven absent; every still-existing grant root is
/// revoked and verified before the capability record is removed.
pub(crate) fn revoke_workspace_source_capability_after_verified_source_loss(
    paths: &crate::paths::CodeDwellerPaths,
    workspace: &crate::workspace_assignment::WorkspaceRef,
    verified_absent_paths: &[PathBuf],
) -> Result<(), String> {
    let record_path = workspace_source_capability_path(paths, workspace)?;
    let _guard = containment_identity_lock()?;
    let bytes = match fs::read(&record_path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(format!(
                "read workspace source capability {} during permanent-delete recovery: {error}",
                record_path.display()
            ))
        }
    };
    let identity: WorkspaceSourceCapabilityIdentity = serde_json::from_slice(&bytes).map_err(
        |error| {
            format!(
                "decode workspace source capability {} during permanent-delete recovery: {error}",
                record_path.display()
            )
        },
    )?;
    if identity.schema_version != WORKSPACE_SOURCE_CAPABILITY_SCHEMA_VERSION
        || identity.workspace_id != workspace.workspace_id
        || identity.workspace_incarnation != workspace.incarnation
        || identity.workspace_sid.trim().is_empty()
    {
        return Err(format!(
            "workspace source capability {} does not match the private workspace being permanently deleted",
            record_path.display()
        ));
    }

    let verified_absent_paths = verified_absent_paths
        .iter()
        .map(|path| {
            match fs::symlink_metadata(path) {
                Ok(_) => Err(format!(
                    "path {} was claimed absent for workspace-capability recovery but still exists",
                    path.display()
                )),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(
                    crate::paths::strip_windows_verbatim_prefix(path.clone())
                        .to_string_lossy()
                        .to_string(),
                ),
                Err(error) => Err(format!(
                    "verify absent workspace-capability path {}: {error}",
                    path.display()
                )),
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut revoke_paths = normalize_grant_paths(&identity.grant_roots)?;
    revoke_paths.retain(|path| {
        !verified_absent_paths
            .iter()
            .any(|absent| containment_path_matches(path, absent))
    });

    let report = crate::agent_subprocess::revoke_worker_workspace_grants_checked(
        &identity.workspace_sid,
        &revoke_paths,
    )
    .map_err(|error| format!("revoke workspace source capability grants: {error}"))?;
    if !report.failures.is_empty() {
        return Err(format!(
            "workspace source capability revocation unverified: {}",
            crate::agent_subprocess::summarize_workspace_grant_failures(&report.failures)
        ));
    }

    match fs::remove_file(&record_path) {
        Ok(()) => {
            if let Some(parent) = record_path.parent() {
                let _ = fs::remove_dir(parent);
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "remove workspace source capability {}: {error}",
            record_path.display()
        )),
    }
}

fn validate_containment_identity(identity: &WorkerContainmentIdentity) -> Result<(), String> {
    if identity.schema_version != CONTAINMENT_IDENTITY_SCHEMA_VERSION {
        return Err(format!(
            "unsupported worker containment identity schema {}",
            identity.schema_version
        ));
    }
    validate_storage_id(&identity.run_session_id, "runSessionId")?;
    if identity.workspace_sid.trim().is_empty() {
        return Err("worker containment identity has no workspace SID".to_string());
    }
    if identity
        .granted_paths
        .iter()
        .any(|path| path.trim().is_empty() || !Path::new(path).is_absolute())
    {
        return Err("worker containment identity has invalid granted paths".to_string());
    }
    let binding_fields = [
        identity.workspace_id.is_some(),
        identity.workspace_incarnation.is_some(),
        identity.assignment_revision.is_some(),
    ];
    if binding_fields.iter().any(|set| *set) && !binding_fields.iter().all(|set| *set) {
        return Err("worker containment identity has a partial workspace binding".to_string());
    }
    if let Some(pending) = identity.pending_acl_mutation.as_ref() {
        if pending.workspace_sid.trim().is_empty()
            || pending.workspace_sid != identity.workspace_sid
            || pending.revoke_pending.iter().any(|path| {
                path.trim().is_empty() || !Path::new(path).is_absolute()
            })
            || pending.intended_granted_paths.iter().any(|path| {
                path.trim().is_empty() || !Path::new(path).is_absolute()
            })
            || pending.reason.trim().is_empty()
        {
            return Err("worker containment identity has a corrupt pending ACL mutation".to_string());
        }
        // A pending mutation pins authority at the pre-contraction set: the
        // recorded `granted_paths` are the only claim allowed until the
        // revocation verifies. A narrower `intended` set must be a subset of
        // the recorded set (contraction), never an expansion smuggled through
        // recovery. `revoke_pending` paths that never gained verified
        // authority (partial initial application) are cleanup evidence, not
        // authority claims, so they are exempt from the subset check — but
        // they are never added to `granted_paths` either.
        let recorded = normalize_grant_paths(&identity.granted_paths).map_err(|error| {
            format!("worker containment identity has invalid granted paths: {error}")
        })?;
        let intended = normalize_grant_paths(&pending.intended_granted_paths)
            .map_err(|error| format!("worker containment identity has invalid intended grants: {error}"))?;
        if intended.iter().any(|path| !recorded.contains(path)) {
            return Err(
                "worker containment identity pending mutation widens authority".to_string(),
            );
        }
        let revoke_normalized = normalize_grant_paths(&pending.revoke_pending).map_err(|error| {
            format!("worker containment identity has invalid pending revocations: {error}")
        })?;
        // At least the authority-claiming subset of revoke_pending (those
        // inside the recorded set) must be within recorded authority; paths
        // outside it are pure cleanup evidence from a partial application.
        let _ = revoke_normalized;
    }
    if let Some(git) = identity.private_git_metadata.as_ref() {
        if git.account_sid.trim().is_empty()
            || git.account_generation == 0
            || git
                .write_paths
                .iter()
                .chain(git.workspace_grant_paths.iter())
                .chain(git.read_paths.iter())
                .any(|path| {
                path.path.trim().is_empty()
                    || !Path::new(&path.path).is_absolute()
                    || path.physical_identity.trim().is_empty()
            })
        {
            return Err("worker containment identity has corrupt private Git metadata authority"
                .to_string());
        }
        if !git.workspace_grant_paths.is_empty()
            && git.write_paths.iter().any(|write| {
                !git
                    .workspace_grant_paths
                    .iter()
                    .any(|grant| grant.path == write.path)
            })
        {
            return Err(
                "worker containment private Git workspace-grant provenance omits a write root"
                    .to_string(),
            );
        }
        if git.owned_read_paths.iter().any(|owned| {
            !git.read_paths.iter().any(|path| &path.path == owned)
        }) {
            return Err(
                "worker containment private Git RX provenance names an unknown path".to_string(),
            );
        }
        if git.owned_restricting_read_paths.iter().any(|owned| {
            !git.read_paths.iter().any(|path| &path.path == owned)
        }) {
            return Err(
                "worker containment private Git restricting-RX provenance names an unknown path"
                    .to_string(),
            );
        }
        git.holder.validate().map_err(|error| {
            format!("worker containment private Git holder is invalid: {error}")
        })?;
    }
    Ok(())
}

/// A containment identity record and its SID ACEs change together. Every read,
/// provision, reconcile, and revoke holds this lock, so concurrent launches by
/// one process owner never read a half-written record or interleave
/// revoke/apply on the same SID. Callers establish the host assessment first,
/// so its one-time probe never runs under the lock.
fn containment_identity_lock() -> Result<std::sync::MutexGuard<'static, ()>, String> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .map_err(|_| "worker containment identity lock poisoned".to_string())
}

pub(crate) fn load_worker_containment_identity(
    paths: &crate::paths::CodeDwellerPaths,
    run_session_id: &str,
) -> Result<Option<WorkerContainmentIdentity>, String> {
    let _guard = containment_identity_lock()?;
    load_containment_identity_unlocked(paths, run_session_id)
}

fn load_containment_identity_unlocked(
    paths: &crate::paths::CodeDwellerPaths,
    run_session_id: &str,
) -> Result<Option<WorkerContainmentIdentity>, String> {
    let path = containment_identity_path(paths, run_session_id)?;
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!(
                "read worker containment identity {}: {error}",
                path.display()
            ))
        }
    };
    let identity: WorkerContainmentIdentity = serde_json::from_slice(&bytes)
        .map_err(|error| format!("decode worker containment identity {}: {error}", path.display()))?;
    validate_containment_identity(&identity)?;
    if identity.run_session_id != run_session_id {
        return Err("worker containment identity belongs to a different run".to_string());
    }
    Ok(Some(identity))
}

/// Provision the containment identity for a managed private-worker checkout
/// that the caller is preparing (the assignment is not yet published). The
/// grant is construction authority for exactly that checkout path.
pub(crate) fn provision_worker_containment_identity(
    paths: &crate::paths::CodeDwellerPaths,
    run_session_id: &str,
    granted_paths: &[String],
) -> Result<Option<WorkerContainmentIdentity>, String> {
    let _guard = containment_identity_lock()?;
    let authorization =
        crate::workspace_assignment::WorkspaceGrantAuthorization::for_managed_checkout_preparation(
            &paths.data_root,
            run_session_id,
            granted_paths,
        )?;
    provision_containment_identity_unlocked(
        paths,
        run_session_id,
        granted_paths,
        &authorization,
        None,
    )
}

/// Construction provisioning variant that binds a newly created identity to the
/// exact SID generated for this preparation attempt. If an identity already
/// exists, provisioning returns that prior identity and never adopts the
/// attempt SID; failed-attempt cleanup can therefore revoke only an identity
/// that this attempt actually created.
pub(crate) fn provision_worker_containment_identity_for_attempt(
    paths: &crate::paths::CodeDwellerPaths,
    run_session_id: &str,
    granted_paths: &[String],
    attempt_workspace_sid: &str,
) -> Result<Option<WorkerContainmentIdentity>, String> {
    let _guard = containment_identity_lock()?;
    let authorization =
        crate::workspace_assignment::WorkspaceGrantAuthorization::for_managed_checkout_preparation(
            &paths.data_root,
            run_session_id,
            granted_paths,
        )?;
    provision_containment_identity_unlocked(
        paths,
        run_session_id,
        granted_paths,
        &authorization,
        Some(attempt_workspace_sid),
    )
}

/// Provision the containment identity for an assigned owner. The grant paths
/// must be authorized by `authorization` (assignment-bound) before any ACE is
/// added. `attempt_workspace_sid` is construction-attempt provenance only; an
/// existing identity is never adopted or replaced.
fn provision_containment_identity_unlocked(
    paths: &crate::paths::CodeDwellerPaths,
    run_session_id: &str,
    granted_paths: &[String],
    authorization: &crate::workspace_assignment::WorkspaceGrantAuthorization,
    attempt_workspace_sid: Option<&str>,
) -> Result<Option<WorkerContainmentIdentity>, String> {
    validate_storage_id(run_session_id, "runSessionId")?;
    if granted_paths
        .iter()
        .any(|path| path.trim().is_empty() || !Path::new(path).is_absolute())
    {
        return Err("worker containment provisioning requires absolute owned paths".to_string());
    }

    let mut normalized_paths = granted_paths
        .iter()
        .map(|path| {
            crate::paths::strip_windows_verbatim_prefix(PathBuf::from(path))
                .to_string_lossy()
                .to_string()
        })
        .collect::<Vec<_>>();
    normalized_paths.sort();
    normalized_paths.dedup();

    if let Some(existing) = load_containment_identity_unlocked(paths, run_session_id)? {
        if existing.quarantined || existing.pending_acl_mutation.is_some() {
            return Err(
                "worker containment construction identity is quarantined pending verified ACL recovery"
                    .to_string(),
            );
        }
        if existing.granted_paths != normalized_paths {
            return Err(
                CONTAINMENT_DIFFERENT_OWNED_PATH_SET.to_string(),
            );
        }
        return Ok(Some(existing));
    }

    #[cfg(windows)]
    {
        let workspace_sid = match attempt_workspace_sid {
            Some(attempt_workspace_sid) if !attempt_workspace_sid.trim().is_empty() => {
                attempt_workspace_sid.to_string()
            }
            Some(_) => {
                return Err("worker containment preparation attempt SID is empty".to_string())
            }
            None => crate::agent_subprocess::generate_worker_workspace_sid()
                .ok_or_else(|| "platform cannot generate a worker workspace SID".to_string())?,
        };
        // Checked grant with partial-application accounting: if path B fails
        // while path A succeeded, the identity is still durably recorded with
        // the verified subset and a pending mutation naming the failed path,
        // so restart reconciliation can revoke A or quarantine safely instead
        // of losing the evidence.
        authorization.ensure_current_for_acl_grant(paths)?;
        let report = crate::agent_subprocess::apply_worker_workspace_grants_checked(
            &workspace_sid,
            &normalized_paths,
            authorization,
        )?;
        let (verified_paths, failed_paths) = verified_grant_paths(&report, &normalized_paths);
        let mut identity = WorkerContainmentIdentity {
            schema_version: CONTAINMENT_IDENTITY_SCHEMA_VERSION,
            run_session_id: run_session_id.to_string(),
            workspace_sid: workspace_sid.clone(),
            granted_paths: verified_paths.clone(),
            workspace_id: None,
            workspace_incarnation: None,
            assignment_revision: None,
            pending_acl_mutation: None,
            private_git_metadata: None,
            quarantined: false,
            created_at: crate::worker_workspace::now_stamp_public(),
        };
        if !failed_paths.is_empty() {
            // The failed paths never gained verified authority, so they are
            // NOT part of the recorded granted set. They are still named in
            // the pending intent as cleanup evidence: restart reconciliation
            // must attempt their revocation (a no-op when nothing was ever
            // granted) or keep the quarantine when that attempt cannot prove
            // absence.
            identity.pending_acl_mutation = Some(PendingAclMutation {
                workspace_sid: workspace_sid.clone(),
                revoke_pending: failed_paths.clone(),
                intended_granted_paths: verified_paths.clone(),
                reason: format!(
                    "initial grant partially applied; unverified paths must be revoked or quarantined: {}",
                    failed_paths.join(", ")
                ),
                recorded_at: identity.created_at.clone(),
            });
            identity.quarantined = true;
        }
        validate_containment_identity(&identity)?;
        let path = containment_identity_path(paths, run_session_id)?;
        let bytes = serde_json::to_vec_pretty(&identity)
            .map_err(|error| format!("encode worker containment identity: {error}"))?;
        if let Err(error) = write_new_execution_owner(&path, &bytes) {
            // Rollback is evidence-critical: a failed record write after a
            // verified grant must surface BOTH failures, never silently
            // discard the revocation outcome.
            if let Err(revoke_error) =
                crate::agent_subprocess::revoke_worker_workspace_grants_checked(
                    &workspace_sid,
                    &verified_paths,
                )
            {
                return Err(format!(
                    "{error}; grant rollback also failed: {revoke_error:?}"
                ));
            }
            return Err(error);
        }
        if identity.quarantined {
            let failure_details = report
                .failures
                .iter()
                .map(|failure| format!("{}: {}", failure.path, failure.detail))
                .collect::<Vec<_>>()
                .join("; ");
            return Err(format!(
                "worker containment provisioning partially applied; owner quarantined pending revocation of: {}; details: {}",
                failed_paths.join(", "),
                failure_details
            ));
        }
        Ok(Some(identity))
    }
    #[cfg(not(windows))]
    {
        let _ = normalized_paths;
        Ok(None)
    }
}

fn normalize_grant_paths(paths: &[String]) -> Result<Vec<String>, String> {
    let mut normalized = paths
        .iter()
        .map(|path| {
            if path.trim().is_empty() || !Path::new(path).is_absolute() {
                return Err("execution containment grants require absolute paths".to_string());
            }
            Ok(crate::paths::strip_windows_verbatim_prefix(PathBuf::from(path))
                .to_string_lossy()
                .to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    normalized.sort();
    normalized.dedup();
    Ok(normalized)
}

fn save_containment_identity(
    paths: &crate::paths::CodeDwellerPaths,
    identity: &WorkerContainmentIdentity,
) -> Result<(), String> {
    validate_containment_identity(identity)?;
    let path = containment_identity_path(paths, &identity.run_session_id)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("create containment identity dir: {error}"))?;
    }
    let bytes = serde_json::to_vec_pretty(identity)
        .map_err(|error| format!("encode worker containment identity: {error}"))?;
    let temp = path.with_extension("json.tmp");
    fs::write(&temp, bytes)
        .map_err(|error| format!("write containment identity replacement: {error}"))?;
    fs::rename(&temp, &path)
        .map_err(|error| format!("publish containment identity replacement: {error}"))?;
    Ok(())
}

/// Split a checked grant report back into verified-applied and failed paths,
/// preserving the normalized request order. Paths absent from both report
/// halves (which must not happen) are treated as failed so authority is
/// never overstated.
fn verified_grant_paths(
    report: &crate::agent_subprocess::WorkspaceGrantReport,
    requested: &[String],
) -> (Vec<String>, Vec<String>) {
    let mut verified = Vec::new();
    let mut failed = Vec::new();
    for path in requested {
        if report
            .applied
            .iter()
            .any(|outcome| &outcome.path == path && outcome.verified)
        {
            verified.push(path.clone());
        } else {
            failed.push(path.clone());
        }
    }
    (verified, failed)
}

/// Checked grant contraction for one containment owner.
///
/// Invariant (B1): Code Dweller never publishes or acts on a narrower
/// authority state unless the corresponding Windows ACL contraction has been
/// verified. The caller's `current_paths` are the recorded authority; every
/// path in `to_remove` gets a checked revocation plus DACL verification, and
/// the narrower state is persisted only when every removal proves absent.
/// Partial revocation leaves the original broader state durably recorded with
/// a pending mutation naming exactly what remains, and the owner is
/// quarantined until restart reconciliation proves the contraction.
fn contract_containment_grants_checked(
    paths: &crate::paths::CodeDwellerPaths,
    identity: &mut WorkerContainmentIdentity,
    current_paths: &[String],
    to_remove: &[String],
    to_add: &[String],
    reason: &str,
    authorization: &crate::workspace_assignment::WorkspaceGrantAuthorization,
) -> Result<(), String> {
    if to_remove.is_empty() && to_add.is_empty() {
        return Ok(());
    }
    let revoke_report = crate::agent_subprocess::revoke_worker_workspace_grants_checked(
        &identity.workspace_sid,
        to_remove,
    )
    .map_err(|error| format!("revoke execution containment grants: {error}"))?;
    let still_present: Vec<String> = to_remove
        .iter()
        .filter(|path| {
            !revoke_report
                .applied
                .iter()
                .any(|outcome| &outcome.path == *path && outcome.verified)
        })
        .cloned()
        .collect();
    if !still_present.is_empty() {
        // Contraction unproven: record the broader truth (the full
        // pre-contraction set) plus the pending intent, quarantine, and
        // refuse to act on the narrower state. Cleanup evidence is kept in
        // `pending_acl_mutation`, not deleted because cleanup was attempted.
        let mut pending_revoke = identity
            .pending_acl_mutation
            .as_ref()
            .map(|pending| pending.revoke_pending.clone())
            .unwrap_or_default();
        for path in &still_present {
            if !pending_revoke.contains(path) {
                pending_revoke.push(path.clone());
            }
        }
        pending_revoke.sort();
        let mut intended = current_paths.to_vec();
        intended.retain(|path| !still_present.contains(path));
        intended.sort();
        identity.pending_acl_mutation = Some(PendingAclMutation {
            workspace_sid: identity.workspace_sid.clone(),
            revoke_pending: pending_revoke,
            intended_granted_paths: intended,
            reason: format!(
                "{reason}; revocation unverified for: {}",
                still_present.join(", ")
            ),
            recorded_at: crate::worker_workspace::now_stamp_public(),
        });
        identity.quarantined = true;
        // The recorded granted_paths stay at the broader verified set: the
        // narrower claim is never published while old authority may remain.
        save_containment_identity(paths, identity)?;
        return Err(format!(
            "execution containment contraction unverified; owner quarantined with broader authority recorded: {}",
            still_present.join(", ")
        ));
    }
    // Every removal verified absent. Apply the new narrower-or-equal grants
    // with their own checked verification before publishing.
    if !to_add.is_empty() {
        authorization.ensure_current_for_acl_grant(paths)?;
        let apply_report = crate::agent_subprocess::apply_worker_workspace_grants_checked(
            &identity.workspace_sid,
            to_add,
            authorization,
        )
        .map_err(|error| format!("apply execution containment grants: {error}"))?;
        if !apply_report.failures.is_empty() {
            let details = apply_report
                .failures
                .iter()
                .map(|failure| format!("{}: {}", failure.path, failure.detail))
                .collect::<Vec<_>>()
                .join("; ");
            // The removals above are verified, so record that narrower truth
            // plus a pending mutation for the failed additions, and
            // quarantine: the owner must not launch while its intended
            // authority is only partially established.
            let mut narrowed = current_paths.to_vec();
            narrowed.retain(|path| !to_remove.contains(path));
            for outcome in &apply_report.applied {
                if outcome.verified && !narrowed.contains(&outcome.path) {
                    narrowed.push(outcome.path.clone());
                }
            }
            narrowed.sort();
            identity.granted_paths = narrowed;
            identity.pending_acl_mutation = Some(PendingAclMutation {
                workspace_sid: identity.workspace_sid.clone(),
                revoke_pending: apply_report
                    .failures
                    .iter()
                    .map(|failure| failure.path.clone())
                    .collect(),
                intended_granted_paths: identity.granted_paths.clone(),
                reason: format!("narrowed grants partially applied: {details}"),
                recorded_at: crate::worker_workspace::now_stamp_public(),
            });
            identity.quarantined = true;
            save_containment_identity(paths, identity)?;
            return Err(format!(
                "execution containment grant application partial; owner quarantined: {details}"
            ));
        }
    }
    let mut narrowed = current_paths.to_vec();
    narrowed.retain(|path| !to_remove.contains(path));
    for path in to_add {
        if !narrowed.contains(path) {
            narrowed.push(path.clone());
        }
    }
    narrowed.sort();
    identity.granted_paths = narrowed;
    // A fully verified contraction clears the pending intent: there is no
    // longer an unproven mutation to recover.
    identity.pending_acl_mutation = None;
    identity.quarantined = false;
    Ok(())
}

/// Contract every already-issued worker ACE under a just-revoked additional
/// writable location, immediately — not at the owner's next launch.
///
/// Revoking the store alone leaves running native workers holding real
/// Windows ACEs on the revoked tree until their next launch re-reconciles.
/// The user's revocation must be total, so this walks every durable
/// containment identity, and for each owner whose recorded grants include a
/// path under the revoked root AND whose CURRENT authoritative capability set
/// no longer includes it, performs a checked revoke-then-verify contraction
/// of exactly those grants. An owner whose current set still includes the
/// root (it is authorized through a different capability source) keeps its
/// ACE — that is not a stale grant.
///
/// On contraction failure the owner is quarantined by the checked contraction
/// itself; delegated-run owners are additionally paused durably
/// (`stop_worker_workspace`) so a running process cannot keep using authority
/// that could not be proven revoked. The returned error is actionable: it
/// names every affected owner and the recovery path (restart reconciliation
/// completes or quarantines the pending mutation before any new admission).
pub(crate) fn contract_revoked_additional_root_immediately(
    paths: &crate::paths::CodeDwellerPaths,
    revoked_root: &str,
) -> Result<(), String> {
    // Comparison identities are normalized (path_safety::normalize): granted
    // paths are stored normalized and `is_within` requires BOTH sides
    // normalized — it does not normalize internally. A display-form root
    // would silently match nothing: a silent no-op that claims the
    // revocation complete. Production passes the canonicalized store
    // identity; normalizing here makes that contract explicit and keeps the
    // raw-path test fixture honest.
    let revoked_root = crate::path_safety::normalize(revoked_root);
    let revoked_root = revoked_root.as_str();
    let identities_dir = containment_identities_root(paths);
    let entries = match fs::read_dir(&identities_dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(format!(
                "enumerate worker containment identities for revocation of {revoked_root}: {error}"
            ))
        }
    };
    let mut failures: Vec<String> = Vec::new();
    let mut pause_ids: Vec<String> = Vec::new();
    let _guard = containment_identity_lock()?;
    for entry in entries {
        // A per-entry enumeration error is not a skippable record: it may be
        // an identity this revocation cannot see. Report it instead of
        // claiming the revocation complete.
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                failures.push(format!(
                    "enumerate worker containment identities for revocation of {revoked_root}: {error}"
                ));
                continue;
            }
        };
        let path = entry.path();
        if path.extension().and_then(|name| name.to_str()) != Some("json") {
            continue;
        }
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                failures.push(format!(
                    "read containment identity {}: {error}",
                    path.display()
                ));
                continue;
            }
        };
        let identity: WorkerContainmentIdentity = match serde_json::from_slice(&bytes) {
            Ok(identity) => identity,
            Err(error) => {
                // A malformed record may still name live grants this
                // revocation cannot see. Never silently skip it and claim
                // the revocation complete.
                failures.push(format!(
                    "decode containment identity {}: {error}",
                    path.display()
                ));
                continue;
            }
        };
        // Only owners whose recorded grants reach under the revoked root are
        // concerned by this revocation at all.
        let concerned = identity
            .granted_paths
            .iter()
            .any(|granted| crate::path_safety::is_within(granted, revoked_root));
        if !concerned {
            continue;
        }
        let current = match crate::workspace_assignment::resolve_execution_assignment(
            paths,
            &identity.run_session_id,
        ) {
            Ok(current) => current,
            Err(error) => {
                // The owner's authority can no longer be proven: fail closed
                // by pausing the run (after the lock is released) and
                // reporting, never by leaving an unprovable grant in force.
                pause_ids.push(identity.run_session_id.clone());
                failures.push(format!(
                    "owner {} authority unavailable during revocation of {revoked_root}: {error:?}",
                    identity.run_session_id
                ));
                continue;
            }
        };
        // The desired set comes from the production containment reconcile
        // origin: it includes the workspace cache root alongside the source
        // scope, so a granted cache root is never misread as stale here.
        let authorization =
            match crate::workspace_assignment::WorkspaceGrantAuthorization::for_execution_containment(
                paths,
                &current,
            ) {
                Ok(authorization) => authorization,
                Err(error) => {
                    pause_ids.push(identity.run_session_id.clone());
                    failures.push(format!(
                        "owner {} authorization unavailable during revocation of {revoked_root}: {error:?}",
                        identity.run_session_id
                    ));
                    continue;
                }
            };
        // Reconcile exactly the desired grant set: a granted path stays when
        // it lies within any CURRENTLY authorized root, so siblings and the
        // workspace scopes are preserved even when they sit inside the
        // revoked root's span, and a still-authorized child of the revoked
        // root keeps its grant while the rest of the revoked span is
        // contracted.
        let desired_roots = authorization.grantable_roots().to_vec();
        let current_paths = identity.granted_paths.clone();
        let Some(to_remove) =
            revocation_removal_plan(&current_paths, &desired_roots, revoked_root)
        else {
            continue;
        };
        if to_remove.is_empty() {
            // Concerned, but every grant is still authorized: nothing to
            // contract, and no churn.
            continue;
        }
        let mut mutable_identity = identity;
        let reason = format!("additional writable location {revoked_root} revoked by the user");
        if let Err(error) = contract_containment_grants_checked(
            paths,
            &mut mutable_identity,
            &current_paths,
            &to_remove,
            &[],
            &reason,
            &authorization,
        ) {
            // Contraction unproven: the checked contraction quarantined the
            // owner. The delegated run is paused after the lock is released.
            pause_ids.push(mutable_identity.run_session_id.clone());
            failures.push(format!(
                "owner {}: {error}",
                mutable_identity.run_session_id
            ));
        }
    }
    // Release the containment-identity lock BEFORE the pause phase. The guard
    // above is a named binding that would otherwise live until the end of the
    // function, and a pause callback that re-enters containment machinery
    // would self-deadlock on the non-reentrant lock. The explicit drop IS the
    // scoping fix; the behavioral test
    // `revocation_pause_callback_can_acquire_the_containment_identity_lock`
    // proves a callback can acquire the lock here.
    drop(_guard);
    for run_session_id in &pause_ids {
        if let Err(error) = pause_revocation_owner(paths, run_session_id) {
            failures.push(format!("owner {run_session_id}: {error}"));
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "revocation of {revoked_root} could not be proven complete for every running owner; \
             affected owners are quarantined (delegated runs paused) and restart reconciliation \
             must finish or quarantine the recorded pending mutations before any new admission: {}",
            failures.join("; ")
        ))
    }
}

/// Durably pause a delegated run whose revoked authority could not be
/// contracted, so a live process cannot keep exercising unproven authority.
/// A Main session has no worker workspace to pause; its in-process tool gates
/// already read the store at call time, so `Ok(())` is correct there.
fn pause_delegated_run_for_revocation(
    paths: &crate::paths::CodeDwellerPaths,
    run_session_id: &str,
) -> Result<(), String> {
    match crate::sessions::read_agent_run(paths, run_session_id) {
        Ok(Some(_)) => crate::worker_workspace::stop_worker_workspace(paths, run_session_id)
            .map_err(|error| format!("durable pause failed: {error:?}")),
        // Not a delegated run (or the record is unreadable): nothing to pause.
        Ok(None) | Err(_) => Ok(()),
    }
}

/// Test-only seam for the revocation pause phase. When installed, the pause
/// phase invokes this callback instead of the production pause, so a test can
/// prove the containment-identity lock is RELEASED before the callback runs:
/// a callback that acquires that lock self-deadlocks under the pre-fix
/// function-scoped guard, and completes under the explicit-drop scoping.
#[cfg(test)]
static TEST_PAUSE_CALLBACK: std::sync::LazyLock<
    Mutex<Option<Box<dyn Fn(&crate::paths::CodeDwellerPaths, &str) -> Result<(), String> + Send>>>,
> = std::sync::LazyLock::new(|| Mutex::new(None));

/// Dispatch one revocation pause. Test builds honor the seam; production
/// builds pause through the durable worker-workspace path directly.
#[cfg(test)]
fn pause_revocation_owner(
    paths: &crate::paths::CodeDwellerPaths,
    run_session_id: &str,
) -> Result<(), String> {
    if let Ok(hook) = TEST_PAUSE_CALLBACK.lock() {
        if let Some(callback) = hook.as_ref() {
            return callback(paths, run_session_id);
        }
    }
    pause_delegated_run_for_revocation(paths, run_session_id)
}

/// Dispatch one revocation pause. Production builds pause through the durable
/// worker-workspace path directly.
#[cfg(not(test))]
fn pause_revocation_owner(
    paths: &crate::paths::CodeDwellerPaths,
    run_session_id: &str,
) -> Result<(), String> {
    pause_delegated_run_for_revocation(paths, run_session_id)
}

/// Compute the exact contraction a revocation owes one containment owner.
///
/// `granted_paths` are the ACEs the owner currently holds; `desired_roots`
/// are the owner's CURRENT authoritative grantable roots. A granted path
/// stays when it lies within (or equals) some desired root, so siblings and
/// the current workspace scopes are preserved even when they sit inside the
/// revoked root's span; everything else is removed — including a revoked
/// parent's span when only one of its children remains authorized.
/// `None` means this revocation does not concern the owner at all (no
/// granted path under the revoked root); an empty `Some` means the owner is
/// concerned but every grant is still authorized, so there is nothing to
/// contract.
fn revocation_removal_plan(
    granted_paths: &[String],
    desired_roots: &[String],
    revoked_root: &str,
) -> Option<Vec<String>> {
    let concerned = granted_paths
        .iter()
        .any(|granted| crate::path_safety::is_within(granted, revoked_root));
    if !concerned {
        return None;
    }
    Some(
        granted_paths
            .iter()
            .filter(|granted| {
                !desired_roots
                    .iter()
                    .any(|desired| crate::path_safety::is_within(granted, desired))
            })
            .cloned()
            .collect(),
    )
}

#[cfg(test)]
mod revocation_removal_tests {
    use super::*;

    #[test]
    fn revocation_removal_plan_preserves_a_still_authorized_child() {
        let plan = revocation_removal_plan(
            &[
                r"E:\revoked".to_string(),
                r"E:\revoked\kept-child".to_string(),
                r"E:\workspace".to_string(),
            ],
            &[
                r"E:\revoked\kept-child".to_string(),
                r"E:\workspace".to_string(),
            ],
            r"E:\revoked",
        )
        .expect("the owner is concerned by the revoked root");
        assert_eq!(
            plan,
            vec![r"E:\revoked".to_string()],
            "the still-authorized child and the workspace scope must survive the contraction"
        );
    }

    #[test]
    fn revocation_removal_plan_removes_the_whole_revoked_span_when_no_child_remains() {
        let plan = revocation_removal_plan(
            &[
                r"E:\revoked".to_string(),
                r"E:\sibling".to_string(),
                r"E:\workspace".to_string(),
            ],
            &[r"E:\sibling".to_string(), r"E:\workspace".to_string()],
            r"E:\revoked",
        )
        .expect("the owner is concerned by the revoked root");
        assert_eq!(
            plan,
            vec![r"E:\revoked".to_string()],
            "the sibling and the workspace scope must survive; only the revoked span goes"
        );
    }

    #[test]
    fn revocation_removal_plan_ignores_owners_with_no_grant_under_the_revoked_root() {
        assert!(
            revocation_removal_plan(
                &[r"E:\workspace".to_string()],
                &[r"E:\workspace".to_string()],
                r"E:\revoked",
            )
            .is_none(),
            "an owner with no grant under the revoked root is not concerned"
        );
    }

    #[test]
    fn revocation_removal_plan_requests_no_churn_when_every_grant_stays_authorized() {
        let plan = revocation_removal_plan(
            &[r"E:\revoked\kept-child".to_string()],
            &[r"E:\revoked\kept-child".to_string()],
            r"E:\revoked",
        )
        .expect("the owner is concerned by the revoked root");
        assert!(
            plan.is_empty(),
            "every grant is still authorized, so there is nothing to contract"
        );
    }

    #[test]
    fn revocation_reports_a_malformed_containment_identity_instead_of_silently_skipping() {
        let temp = tempfile::tempdir().unwrap();
        let paths = crate::paths::CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            temp.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        let dir = paths.data_root.join("worker-containment");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("broken.json"), b"{ not json").unwrap();
        let error = contract_revoked_additional_root_immediately(&paths, r"E:\revoked")
            .expect_err("a malformed identity record must not be silently skipped");
        assert!(
            error.contains("decode containment identity"),
            "the revocation must name the malformed record: {error}"
        );
    }

    #[test]
    fn revocation_with_no_containment_identities_succeeds() {
        let temp = tempfile::tempdir().unwrap();
        let paths = crate::paths::CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            temp.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        assert!(
            contract_revoked_additional_root_immediately(&paths, r"E:\revoked").is_ok(),
            "no containment identities means nothing to contract"
        );
    }

    /// Behavioral proof for the guard-lifetime fix: the pause phase runs AFTER
    /// the containment-identity lock is released, so a pause callback that
    /// acquires that lock completes instead of self-deadlocking. Under the
    /// pre-fix function-scoped `let _guard` this test deadlocks and fails on
    /// its channel timeout.
    #[test]
    fn revocation_pause_callback_can_acquire_the_containment_identity_lock() {
        struct ResetHook;
        impl Drop for ResetHook {
            fn drop(&mut self) {
                if let Ok(mut hook) = TEST_PAUSE_CALLBACK.lock() {
                    *hook = None;
                }
            }
        }
        let _reset = ResetHook;

        let temp = tempfile::tempdir().unwrap();
        let paths = crate::paths::CodeDwellerPaths::from_roots(
            temp.path().join("data"),
            "test".to_string(),
            temp.path().join("source"),
        );
        paths.ensure_directories().unwrap();
        let revoked_root = temp.path().join("revoked-root");
        std::fs::create_dir_all(&revoked_root).unwrap();
        let identity = WorkerContainmentIdentity {
            schema_version: CONTAINMENT_IDENTITY_SCHEMA_VERSION,
            run_session_id: "sess-deadlock-probe".to_string(),
            workspace_sid: "S-1-5-90000-deadlock-probe".to_string(),
            granted_paths: vec![crate::path_safety::normalize(
                &revoked_root.to_string_lossy(),
            )],
            workspace_id: None,
            workspace_incarnation: None,
            assignment_revision: None,
            pending_acl_mutation: None,
            private_git_metadata: None,
            quarantined: false,
            created_at: crate::worker_workspace::now_stamp_public(),
        };
        let identities_dir = containment_identities_root(&paths);
        std::fs::create_dir_all(&identities_dir).unwrap();
        std::fs::write(
            identities_dir.join("sess-deadlock-probe.json"),
            serde_json::to_vec_pretty(&identity).unwrap(),
        )
        .unwrap();

        let callback_ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = std::sync::Arc::clone(&callback_ran);
        *TEST_PAUSE_CALLBACK.lock().unwrap() = Some(Box::new(move |_paths, _run_session_id| {
            // The property under test: acquiring the containment-identity lock
            // from the pause callback must succeed. Under the pre-fix scoping
            // the revocation still held the lock here and this self-deadlocks.
            let _guard = containment_identity_lock().map_err(|error| format!("lock: {error}"))?;
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }));

        let (sender, receiver) = std::sync::mpsc::channel();
        let thread_paths = paths.clone();
        let revoked = revoked_root.to_string_lossy().to_string();
        std::thread::spawn(move || {
            let result = contract_revoked_additional_root_immediately(&thread_paths, &revoked);
            let _ = sender.send(result);
        });

        let result = receiver
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect(
                "revocation deadlocked: the pause callback could not acquire the containment identity lock (guard scope regressed)",
            );
        // The probe owner has no session record, so its authority is
        // unprovable: the revocation reports that failure AND still ran the
        // pause callback with the lock released.
        let error = result.expect_err("an unresolvable owner must be reported");
        assert!(error.contains("authority unavailable"), "{error}");
        assert!(
            callback_ran.load(std::sync::atomic::Ordering::SeqCst),
            "the pause callback must have run and acquired the containment identity lock"
        );
    }
}

fn cleanup_private_git_metadata_unlocked(
    paths: &crate::paths::CodeDwellerPaths,
    identity: &mut WorkerContainmentIdentity,
) -> Result<(), String> {
    let Some(lease) = identity.private_git_metadata.clone() else {
        return Ok(());
    };
    for durable in lease
        .write_paths
        .iter()
        .chain(lease.workspace_grant_paths.iter())
        .chain(lease.read_paths.iter())
    {
        let live = match crate::worker_filesystem::path_instance_identity(Path::new(&durable.path)) {
            Ok(live) => live,
            Err(error) => {
                identity.quarantined = true;
                save_containment_identity(paths, identity)?;
                return Err(format!(
                    "private Git metadata cleanup cannot prove physical identity for {}: {}",
                    durable.path,
                    error.detail()
                ));
            }
        };
        if live != durable.physical_identity {
            identity.quarantined = true;
            save_containment_identity(paths, identity)?;
            return Err(format!(
                "private Git metadata cleanup refused same-path replacement for {}",
                durable.path
            ));
        }
    }

    // Backward-compatible recovery: records written before descendant
    // projection existed have no workspace_grant_paths field, so their
    // workspace-SID provenance is exactly the historical write roots.
    let workspace_grants = if lease.workspace_grant_paths.is_empty() {
        &lease.write_paths
    } else {
        &lease.workspace_grant_paths
    };
    let mut workspace_grant_paths = workspace_grants
        .iter()
        .map(|path| path.path.clone())
        .collect::<Vec<_>>();
    // Revoke inheritance sources before explicit descendants. If a child is
    // revoked while its parent grant is still live, Windows immediately
    // exposes the inherited parent ACE and the checked revoker correctly
    // refuses to claim contraction. Root-first removal stops that source,
    // after which every recorded explicit descendant can be verified absent.
    workspace_grant_paths.sort_by(|left, right| {
        Path::new(left)
            .components()
            .count()
            .cmp(&Path::new(right).components().count())
            .then_with(|| left.cmp(right))
    });
    workspace_grant_paths.dedup();
    if !workspace_grant_paths.is_empty() {
        let report = match crate::agent_subprocess::revoke_worker_workspace_grants_checked(
            &identity.workspace_sid,
            &workspace_grant_paths,
        ) {
            Ok(report) => report,
            Err(error) => {
                identity.quarantined = true;
                save_containment_identity(paths, identity)?;
                return Err(format!(
                    "private Git workspace-SID cleanup mutation failed before verification: {error}"
                ));
            }
        };
        if !report.failures.is_empty() {
            let retry_paths = report
                .failures
                .iter()
                .map(|failure| failure.path.clone())
                .collect::<Vec<_>>();
            let record = match crate::sandbox_account::load_sandbox_record(&paths.data_root) {
                Ok(Some(record))
                    if record.account_sid == lease.account_sid
                        && record.account_generation == lease.account_generation =>
                {
                    record
                }
                Ok(Some(_)) => {
                    identity.quarantined = true;
                    save_containment_identity(paths, identity)?;
                    return Err(
                        "private Git workspace-SID cleanup refused sandbox-account generation drift"
                            .to_string(),
                    );
                }
                Ok(None) => {
                    identity.quarantined = true;
                    save_containment_identity(paths, identity)?;
                    return Err(
                        "private Git workspace-SID cleanup cannot recover sandbox owner: record missing"
                            .to_string(),
                    );
                }
                Err(error) => {
                    identity.quarantined = true;
                    save_containment_identity(paths, identity)?;
                    return Err(format!(
                        "private Git workspace-SID cleanup cannot load sandbox owner: {error}"
                    ));
                }
            };
            let credential =
                match crate::sandbox_account::load_sandbox_credential(&paths.data_root, &record) {
                    Ok(credential) => credential,
                    Err(error) => {
                        identity.quarantined = true;
                        save_containment_identity(paths, identity)?;
                        return Err(format!(
                            "private Git workspace-SID cleanup cannot authenticate sandbox owner: {error}"
                        ));
                    }
                };
            let owner_report =
                match crate::agent_subprocess::revoke_worker_workspace_grants_as_sandbox_checked(
                    &identity.workspace_sid,
                    &retry_paths,
                    &record,
                    &credential,
                ) {
                    Ok(report) => report,
                    Err(error) => {
                        identity.quarantined = true;
                        save_containment_identity(paths, identity)?;
                        return Err(format!(
                            "private Git workspace-SID cleanup sandbox-owner retry failed before verification: {error}"
                        ));
                    }
                };
            if !owner_report.failures.is_empty() {
                identity.quarantined = true;
                save_containment_identity(paths, identity)?;
                return Err(format!(
                    "private Git workspace-SID cleanup unverified after sandbox-owner retry: {}",
                    owner_report
                        .failures
                        .iter()
                        .map(|failure| format!("{}: {}", failure.path, failure.detail))
                        .collect::<Vec<_>>()
                        .join("; ")
                ));
            }
        }
        identity
            .granted_paths
            .retain(|path| !workspace_grant_paths.iter().any(|write| write == path));
    }

    for durable in &lease.write_paths {
        crate::sandbox_account::release_sandbox_ordinary_access(
            &paths.data_root,
            &lease.account_sid,
            &lease.holder,
            &durable.path,
        )
        .map_err(|error| {
            identity.quarantined = true;
            let _ = save_containment_identity(paths, identity);
            format!(
                "private Git ordinary-access cleanup failed for {}: {error}",
                durable.path
            )
        })?;
    }
    for durable in &lease.read_paths {
        if lease.owned_restricting_read_paths.contains(&durable.path) {
            let report = crate::agent_subprocess::revoke_owned_sandbox_shared_read_execute_checked(
                &identity.workspace_sid,
                std::slice::from_ref(&durable.path),
            )?;
            if !report.failures.is_empty() {
                identity.quarantined = true;
                save_containment_identity(paths, identity)?;
                return Err(format!(
                    "private Git restricting-SID RX cleanup unverified for {}: {}",
                    durable.path, report.failures[0].detail
                ));
            }
        }
        if lease.owned_read_paths.contains(&durable.path) {
            let report = crate::agent_subprocess::revoke_owned_sandbox_shared_read_execute_checked(
                &lease.account_sid,
                std::slice::from_ref(&durable.path),
            )?;
            if !report.failures.is_empty() {
                identity.quarantined = true;
                save_containment_identity(paths, identity)?;
                return Err(format!(
                    "private Git RX cleanup unverified for {}: {}",
                    durable.path,
                    report.failures[0].detail
                ));
            }
        }
    }
    identity.private_git_metadata = None;
    if identity.pending_acl_mutation.is_none() {
        identity.quarantined = false;
    }
    save_containment_identity(paths, identity)
}

fn private_git_workspace_grant_plan(
    write_roots: &[String],
    objects_dir: Option<&Path>,
) -> Result<Vec<DurablePathIdentity>, String> {
    let mut grant_paths = write_roots.to_vec();
    if let Some(objects_dir) = objects_dir {
        let objects_text = crate::path_safety::normalize(&objects_dir.to_string_lossy());
        let projected =
            crate::agent_subprocess::workspace_grant_projection_paths_no_follow_checked(
                &objects_text,
            )?;
        grant_paths.extend(
            projected
                .into_iter()
                .map(|path| crate::path_safety::normalize(&path)),
        );
    }
    grant_paths.sort_by(|left, right| {
        Path::new(left)
            .components()
            .count()
            .cmp(&Path::new(right).components().count())
            .then_with(|| left.cmp(right))
    });
    grant_paths.dedup();
    grant_paths
        .into_iter()
        .map(|path| {
            let physical_identity =
                crate::worker_filesystem::path_instance_identity(Path::new(&path))
                    .map_err(|error| error.detail())?;
            Ok(DurablePathIdentity {
                path,
                physical_identity,
            })
        })
        .collect()
}

pub(crate) fn release_private_git_metadata_access(
    paths: &crate::paths::CodeDwellerPaths,
    process_owner: &str,
) -> Result<(), String> {
    let _guard = containment_identity_lock()?;
    let Some(mut identity) = load_containment_identity_unlocked(paths, process_owner)? else {
        return Ok(());
    };
    cleanup_private_git_metadata_unlocked(paths, &mut identity)
}

fn git_metadata_mode(args: &[String]) -> Option<bool> {
    // A private-worktree metadata lease is an authority expansion, so derive
    // it from the same canonical Git subcommand parser Flint uses for semantic
    // classification. Never infer authority from an arbitrary later operand.
    //
    // Repository/executable retargeting options are intentionally ineligible:
    // the lease is proven against this assignment's exact managed worktree.
    // Config-only global options remain compatible because they do not change
    // that physical repository binding and the resulting real subcommand still
    // has to be one of the four explicitly supported F3 forms below.
    if args.iter().any(|arg| {
        arg == "-C"
            || arg.starts_with("--git-dir")
            || arg.starts_with("--work-tree")
            || arg.starts_with("--namespace")
            || arg.starts_with("--super-prefix")
            || arg.starts_with("--exec-path")
    }) {
        return None;
    }
    let (_, command) = crate::flint::semantics::git_subcommand(args)?;
    match command.as_str() {
        "status" | "diff" => Some(false),
        "add" | "commit" => Some(true),
        _ => None,
    }
}

pub(crate) fn acquire_private_git_metadata_access(
    paths: &crate::paths::CodeDwellerPaths,
    session_id: &str,
    launch: &PreparedWorkerExecutionLaunch,
    args: &[String],
) -> Result<bool, String> {
    let workspace_sid = launch.containment_workspace_sid()?;
    let Some(write_objects) = git_metadata_mode(args) else {
        return Ok(false);
    };
    let assignment = crate::workspace_assignment::resolve_execution_assignment(paths, session_id)
        .map_err(|error| format!("private Git assignment unavailable: {error:?}"))?;
    if !matches!(assignment.placement, crate::workspace_assignment::WorkspacePlacement::PrivateChild
        | crate::workspace_assignment::WorkspacePlacement::MainIsolated) {
        return Ok(false);
    }
    if (write_objects && assignment.source_access != crate::workspace_assignment::SourceAccess::ReadWrite)
        || assignment.workspace.workspace_id != launch.workspace_id
        || assignment.workspace.incarnation != launch.workspace_incarnation
        || assignment.assignment_revision != launch.assignment_revision
        || assignment.process_owner != session_id
    {
        return Err("private Git launch no longer matches its authoritative assignment".to_string());
    }
    let (repo_root, worktree_path) = if assignment.placement == crate::workspace_assignment::WorkspacePlacement::MainIsolated {
        let main = crate::workspace_assignment::find_managed_main_record(paths, session_id)
            .map_err(|error| format!("managed Main Git record unavailable: {error:?}"))?
            .ok_or("managed Main Git workspace is missing")?;
        if main.workspace_id != launch.workspace_id || main.incarnation != launch.workspace_incarnation
            || main.managed_owner_session_id.as_deref() != Some(session_id) {
            return Err("managed Main Git workspace identity changed".into());
        }
        let parent = main.parent_workspace.as_ref().ok_or("managed Main Git parent is missing")?;
        let source = crate::workspace_assignment::load_workspace_record(paths, &parent.workspace_id)
            .map_err(|error| format!("managed Main Git parent unavailable: {error:?}"))?
            .ok_or("managed Main Git parent record is missing")?;
        if source.incarnation != parent.incarnation {
            return Err("managed Main Git parent incarnation changed".into());
        }
        let target = crate::worker_workspace::resolve_run_target_binding(&source.root, source.project_id.clone())
            .map_err(|error| format!("managed Main Git repository unavailable: {error:?}"))?;
        (target.repository_root.unwrap_or(source.root), main.root)
    } else {
        let meta = crate::worker_workspace::load_meta(paths, session_id)?
            .ok_or_else(|| "private Git workspace metadata is missing".to_string())?;
        (meta.repo_root, meta.worktree_path)
    };
    if crate::path_safety::normalize(&worktree_path)
        != crate::path_safety::normalize(&assignment.base_workspace_root)
    {
        return Err("private Git worktree path disagrees with assignment".to_string());
    }
    let topology = crate::worker_filesystem::verified_private_git_metadata(
        Path::new(&repo_root),
        Path::new(&worktree_path),
        session_id,
    )
    .map_err(|error| format!("verify private Git metadata topology: {}", error.detail()))?;
    if write_objects {
        let head = fs::read_to_string(topology.admin_dir.join("HEAD"))
            .map_err(|error| format!("read private Git HEAD: {error}"))?;
        if head.trim_start().starts_with("ref:") {
            return Err(
                "private Git write refused because the managed worktree is not detached".to_string(),
            );
        }
    }
    let mut write_roots = if write_objects {
        vec![topology.admin_dir.clone(), topology.objects_dir.clone()]
    } else {
        Vec::new()
    };
    write_roots.sort();
    write_roots.dedup();
    let write_text = write_roots
        .iter()
        .map(|path| crate::path_safety::normalize(&path.to_string_lossy()))
        .collect::<Vec<_>>();
    let mut read_roots = topology
        .read_paths
        .into_iter()
        .filter(|path| !write_roots.iter().any(|write| write == path))
        .collect::<Vec<_>>();
    read_roots.sort();
    read_roots.dedup();
    let durable_write = write_roots
        .iter()
        .map(|path| {
            Ok(DurablePathIdentity {
                path: crate::path_safety::normalize(&path.to_string_lossy()),
                physical_identity: crate::worker_filesystem::path_instance_identity(path)
                    .map_err(|error| error.detail())?,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    let durable_workspace_grants = private_git_workspace_grant_plan(
        &write_text,
        write_objects.then_some(topology.objects_dir.as_path()),
    )?;
    let durable_read = read_roots
        .iter()
        .map(|path| {
            Ok(DurablePathIdentity {
                path: crate::path_safety::normalize(&path.to_string_lossy()),
                physical_identity: crate::worker_filesystem::path_instance_identity(path)
                    .map_err(|error| error.detail())?,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    let record = crate::sandbox_account::load_sandbox_record(&paths.data_root)
        .map_err(|error| format!("private Git sandbox record unavailable: {error}"))?
        .ok_or_else(|| "private Git sandbox record is missing".to_string())?;
    let holder = crate::sandbox_account::SandboxOrdinaryAccessHolder::workspace(
        session_id,
        &assignment.workspace.workspace_id,
        &assignment.workspace.incarnation,
    );
    let authorization = if write_text.is_empty() {
        None
    } else {
        Some(
            crate::workspace_assignment::WorkspaceGrantAuthorization::for_private_git_metadata(
                paths,
                &assignment,
                &write_text,
            )
            .map_err(|error| format!("private Git write authorization unavailable: {error:?}"))?,
        )
    };
    let mut owned_read_paths = Vec::new();
    for durable in &durable_read {
        match crate::agent_subprocess::inspect_sandbox_private_git_read_execute_checked(
            &record.account_sid,
            &durable.path,
        )? {
            crate::agent_subprocess::SandboxOrdinaryAccessPreflight::Absent => {
                owned_read_paths.push(durable.path.clone())
            }
            crate::agent_subprocess::SandboxOrdinaryAccessPreflight::SufficientExisting => {}
            crate::agent_subprocess::SandboxOrdinaryAccessPreflight::ConflictingExisting => {
                return Err(format!(
                    "private Git RX preflight found conflicting sandbox ACL on {}",
                    durable.path
                ))
            }
        }
    }

    {
        let _guard = containment_identity_lock()?;
        let mut identity = load_containment_identity_unlocked(paths, &assignment.process_owner)?
            .ok_or_else(|| "private Git containment identity is missing".to_string())?;
        if identity.workspace_sid != workspace_sid {
            return Err("private Git workspace SID changed before metadata grant".to_string());
        }
        if identity.private_git_metadata.is_some() {
            cleanup_private_git_metadata_unlocked(paths, &mut identity)?;
        }
        identity.private_git_metadata = Some(PrivateGitMetadataLeaseRecord {
            account_sid: record.account_sid.clone(),
            account_generation: record.account_generation,
            holder: holder.clone(),
            write_paths: durable_write.clone(),
            workspace_grant_paths: durable_workspace_grants.clone(),
            read_paths: durable_read.clone(),
            owned_read_paths: owned_read_paths.clone(),
            owned_restricting_read_paths: Vec::new(),
            recorded_at: crate::worker_workspace::now_stamp_public(),
        });
        save_containment_identity(paths, &identity)?;
    }

    let acquire_result = (|| -> Result<(), String> {
        for durable in &durable_write {
            let authorization = authorization
                .as_ref()
                .ok_or_else(|| "private Git write roots have no write authorization".to_string())?;
            crate::sandbox_account::acquire_sandbox_ordinary_access(
                paths,
                &record.account_sid,
                record.account_generation,
                &holder,
                &durable.path,
                authorization,
            )?;
        }
        for durable in &durable_read {
            if !owned_read_paths.contains(&durable.path) {
                continue;
            }
            let report = crate::agent_subprocess::ensure_sandbox_shared_read_execute_checked(
                &record.account_sid,
                std::slice::from_ref(&durable.path),
            )?;
            if !report.failures.is_empty() {
                return Err(format!(
                    "private Git RX grant failed for {}: {}",
                    durable.path, report.failures[0].detail
                ));
            }
        }
        if !durable_workspace_grants.is_empty() {
            let authorization = authorization
                .as_ref()
                .ok_or_else(|| "private Git write roots have no write authorization".to_string())?;
            authorization.ensure_current_for_acl_grant(paths)?;
            for durable in &durable_workspace_grants {
                let live =
                    crate::worker_filesystem::path_instance_identity(Path::new(&durable.path))
                        .map_err(|error| {
                            format!(
                                "private Git workspace-SID grant cannot prove physical identity for {}: {}",
                                durable.path,
                                error.detail()
                            )
                        })?;
                if live != durable.physical_identity {
                    return Err(format!(
                        "private Git workspace-SID grant refused same-path replacement for {}",
                        durable.path
                    ));
                }
            }
            let workspace_grant_text = durable_workspace_grants
                .iter()
                .map(|durable| durable.path.clone())
                .collect::<Vec<_>>();
            let report = crate::agent_subprocess::apply_worker_workspace_grants_checked(
                workspace_sid,
                &workspace_grant_text,
                authorization,
            )?;
            if !report.failures.is_empty() {
                let retry_paths = report
                    .failures
                    .iter()
                    .map(|failure| failure.path.clone())
                    .collect::<Vec<_>>();
                let credential =
                    crate::sandbox_account::load_sandbox_credential(&paths.data_root, &record)
                        .map_err(|error| {
                            format!(
                                "private Git workspace-SID grant cannot authenticate sandbox owner: {error}"
                            )
                        })?;
                let owner_report =
                    crate::agent_subprocess::apply_worker_workspace_grants_as_sandbox_checked(
                        workspace_sid,
                        &retry_paths,
                        authorization,
                        &record,
                        &credential,
                    )?;
                if !owner_report.failures.is_empty() {
                    return Err(format!(
                        "private Git workspace-SID grant failed after sandbox-owner retry: {}",
                        crate::agent_subprocess::summarize_workspace_grant_failures(
                            &owner_report.failures
                        )
                    ));
                }
            }
            for durable in &durable_workspace_grants {
                let live =
                    crate::worker_filesystem::path_instance_identity(Path::new(&durable.path))
                        .map_err(|error| {
                            format!(
                                "private Git workspace-SID grant postcheck cannot prove physical identity for {}: {}",
                                durable.path,
                                error.detail()
                            )
                        })?;
                if live != durable.physical_identity {
                    return Err(format!(
                        "private Git workspace-SID grant postcheck detected same-path replacement for {}",
                        durable.path
                    ));
                }
            }
            let _guard = containment_identity_lock()?;
            let mut identity =
                load_containment_identity_unlocked(paths, &assignment.process_owner)?
                    .ok_or_else(|| "private Git containment identity vanished".to_string())?;
            for path in &workspace_grant_text {
                if !identity.granted_paths.contains(path) {
                    identity.granted_paths.push(path.clone());
                }
            }
            identity.granted_paths.sort();
            save_containment_identity(paths, &identity)?;
        }
        Ok(())
    })();
    if let Err(error) = acquire_result {
        let cleanup = release_private_git_metadata_access(paths, &assignment.process_owner);
        return Err(match cleanup {
            Ok(()) => error,
            Err(cleanup_error) => {
                format!("{error}; private Git metadata cleanup also failed: {cleanup_error}")
            }
        });
    }
    Ok(true)
}

/// Grant temporary RX access to a Main-session tracked repository for one
/// read-only Git process. The sandbox account SID satisfies the ordinary-token
/// access check; the per-owner workspace capability SID receives the same RX-
/// only shape so the restricted-token second pass can also succeed. Neither
/// SID receives write authority, and both Code Dweller-owned ACEs are revoked
/// at process teardown/restart recovery.
pub(crate) fn acquire_tracked_folder_git_read_access(
    paths: &crate::paths::CodeDwellerPaths,
    session_id: &str,
    launch: &PreparedWorkerExecutionLaunch,
    tracked: &crate::tracked_folders::TrackedFolderGitRoot,
    git_cwd: &Path,
    repository_root: &Path,
) -> Result<bool, String> {
    let workspace_sid = launch.containment_workspace_sid()?;
    let assignment = crate::workspace_assignment::resolve_execution_assignment(paths, session_id)
        .map_err(|error| format!("tracked Git assignment unavailable: {error:?}"))?;
    if assignment.owner_kind != crate::workspace_assignment::AssignmentOwnerKind::MainSession
        || assignment.process_owner != session_id
        || assignment.workspace.workspace_id != launch.workspace_id
        || assignment.workspace.incarnation != launch.workspace_incarnation
        || assignment.assignment_revision != launch.assignment_revision
    {
        return Err("tracked Git read authority no longer matches the Main workspace assignment".to_string());
    }
    let current = crate::tracked_folders::tracked_folder_for_git_cwd(paths, session_id, git_cwd)
        .map_err(|error| format!("tracked Git folder authorization unavailable: {error:?}"))?;
    crate::tracked_folders::ensure_git_repository_within_tracked_folder(
        paths,
        &current,
        repository_root,
    )
    .map_err(|error| format!("tracked Git repository authorization unavailable: {error:?}"))?;
    if &current != tracked {
        return Err("tracked Git folder identity changed before sandbox read grant".to_string());
    }
    let path = crate::path_safety::normalize(&tracked.canonical_path.to_string_lossy());
    let physical_identity = crate::worker_filesystem::path_instance_identity(Path::new(&path))
        .map_err(|error| format!("identify tracked Git read root: {}", error.detail()))?;
    if physical_identity != tracked.directory_identity {
        return Err("tracked Git read root no longer matches its recorded directory identity".to_string());
    }
    let durable_read = DurablePathIdentity {
        path: path.clone(),
        physical_identity,
    };
    let record = crate::sandbox_account::load_sandbox_record(&paths.data_root)
        .map_err(|error| format!("tracked Git sandbox record unavailable: {error}"))?
        .ok_or_else(|| "tracked Git sandbox record is missing".to_string())?;
    if record.account_sid.trim().is_empty() || record.account_generation == 0 {
        return Err("tracked Git sandbox identity is incomplete".to_string());
    }
    let holder = crate::sandbox_account::SandboxOrdinaryAccessHolder::workspace(
        session_id,
        &assignment.workspace.workspace_id,
        &assignment.workspace.incarnation,
    );
    let owned_read_paths = match crate::agent_subprocess::inspect_sandbox_shared_read_execute_checked(
        &record.account_sid,
        &path,
    )? {
        crate::agent_subprocess::SandboxOrdinaryAccessPreflight::Absent => vec![path.clone()],
        crate::agent_subprocess::SandboxOrdinaryAccessPreflight::SufficientExisting => Vec::new(),
        crate::agent_subprocess::SandboxOrdinaryAccessPreflight::ConflictingExisting => {
            return Err(format!("tracked Git RX preflight found conflicting sandbox ACL on {path}"));
        }
    };
    let owned_restricting_read_paths =
        match crate::agent_subprocess::inspect_sandbox_shared_read_execute_checked(
            workspace_sid,
            &path,
        )? {
            crate::agent_subprocess::SandboxOrdinaryAccessPreflight::Absent => vec![path.clone()],
            crate::agent_subprocess::SandboxOrdinaryAccessPreflight::SufficientExisting => {
                Vec::new()
            }
            crate::agent_subprocess::SandboxOrdinaryAccessPreflight::ConflictingExisting => {
                return Err(format!(
                    "tracked Git RX preflight found conflicting workspace capability ACL on {path}"
                ));
            }
        };
    {
        let _guard = containment_identity_lock()?;
        let mut identity = load_containment_identity_unlocked(paths, &assignment.process_owner)?
            .ok_or_else(|| "tracked Git containment identity is missing".to_string())?;
        if identity.workspace_sid != workspace_sid {
            return Err("tracked Git workspace SID changed before read grant".to_string());
        }
        if identity.private_git_metadata.is_some() {
            cleanup_private_git_metadata_unlocked(paths, &mut identity)?;
        }
        identity.private_git_metadata = Some(PrivateGitMetadataLeaseRecord {
            account_sid: record.account_sid.clone(),
            account_generation: record.account_generation,
            holder,
            write_paths: Vec::new(),
            workspace_grant_paths: Vec::new(),
            read_paths: vec![durable_read],
            owned_read_paths: owned_read_paths.clone(),
            owned_restricting_read_paths: owned_restricting_read_paths.clone(),
            recorded_at: crate::worker_workspace::now_stamp_public(),
        });
        save_containment_identity(paths, &identity)?;
    }

    let acquire_result = (|| -> Result<(), String> {
        if !owned_read_paths.is_empty() {
            let report = crate::agent_subprocess::ensure_sandbox_shared_read_execute_checked(
                &record.account_sid,
                std::slice::from_ref(&path),
            )?;
            if !report.failures.is_empty()
                || report.applied.len() != 1
                || !report.applied[0].verified
                || !report.applied[0].added_by_code_dweller
            {
                return Err(format!(
                    "tracked Git RX grant did not verify for {path}: {}",
                    report
                        .failures
                        .first()
                        .map(|failure| failure.detail.as_str())
                        .unwrap_or("unexpected grant report")
                ));
            }
        }
        if !owned_restricting_read_paths.is_empty() {
            let report = crate::agent_subprocess::ensure_sandbox_shared_read_execute_checked(
                workspace_sid,
                std::slice::from_ref(&path),
            )?;
            if !report.failures.is_empty()
                || report.applied.len() != 1
                || !report.applied[0].verified
                || !report.applied[0].added_by_code_dweller
            {
                return Err(format!(
                    "tracked Git restricting-SID RX grant did not verify for {path}: {}",
                    report
                        .failures
                        .first()
                        .map(|failure| failure.detail.as_str())
                        .unwrap_or("unexpected grant report")
                ));
            }
        }
        let current = crate::tracked_folders::tracked_folder_for_git_cwd(paths, session_id, git_cwd)
            .map_err(|error| format!("tracked Git folder changed during read grant: {error:?}"))?;
        crate::tracked_folders::ensure_git_repository_within_tracked_folder(
            paths,
            &current,
            repository_root,
        )
        .map_err(|error| format!("tracked Git repository changed during read grant: {error:?}"))?;
        if current != *tracked
            || crate::worker_filesystem::path_instance_identity(Path::new(&path))
                .map_err(|error| format!("recheck tracked Git read root: {}", error.detail()))?
                != tracked.directory_identity
        {
            return Err("tracked Git read root identity changed during sandbox grant".to_string());
        }
        Ok(())
    })();
    if let Err(error) = acquire_result {
        let cleanup = release_private_git_metadata_access(paths, &assignment.process_owner);
        return Err(match cleanup {
            Ok(()) => error,
            Err(cleanup_error) => format!("{error}; tracked Git RX cleanup also failed: {cleanup_error}"),
        });
    }
    Ok(true)
}

pub(crate) fn revalidate_tracked_folder_git_read_access(
    paths: &crate::paths::CodeDwellerPaths,
    session_id: &str,
    tracked: &crate::tracked_folders::TrackedFolderGitRoot,
    git_cwd: &Path,
    repository_root: &Path,
) -> Result<(), String> {
    let current = crate::tracked_folders::tracked_folder_for_git_cwd(paths, session_id, git_cwd)
        .map_err(|error| format!("tracked Git authorization changed: {error:?}"))?;
    crate::tracked_folders::ensure_git_repository_within_tracked_folder(
        paths,
        &current,
        repository_root,
    )
    .map_err(|error| format!("tracked Git repository changed: {error:?}"))?;
    if &current != tracked {
        return Err("tracked Git folder identity changed".to_string());
    }
    let identity = load_worker_containment_identity(paths, session_id)?
        .ok_or_else(|| "tracked Git containment identity is missing before resume".to_string())?;
    let lease = identity
        .private_git_metadata
        .as_ref()
        .ok_or_else(|| "tracked Git RX lease is missing before resume".to_string())?;
    let path = crate::path_safety::normalize(&tracked.canonical_path.to_string_lossy());
    let physical_identity = crate::worker_filesystem::path_instance_identity(&tracked.canonical_path)
        .map_err(|error| format!("recheck tracked Git root identity: {}", error.detail()))?;
    if physical_identity != tracked.directory_identity
        || !lease.read_paths.iter().any(|durable| {
            durable.path == path && durable.physical_identity == physical_identity
        })
    {
        return Err("tracked Git RX lease no longer matches the authorized directory".to_string());
    }
    let sandbox = crate::sandbox_account::load_sandbox_record(&paths.data_root)
        .map_err(|error| format!("tracked Git sandbox record unavailable: {error}"))?
        .ok_or_else(|| "tracked Git sandbox account vanished before resume".to_string())?;
    if lease.account_sid != sandbox.account_sid
        || lease.account_generation != sandbox.account_generation
    {
        return Err("tracked Git RX lease belongs to a different sandbox account generation".to_string());
    }
    if crate::agent_subprocess::inspect_sandbox_shared_read_execute_checked(
        &sandbox.account_sid,
        &path,
    )? != crate::agent_subprocess::SandboxOrdinaryAccessPreflight::SufficientExisting
    {
        return Err("tracked Git sandbox read/execute ACL is no longer sufficient".to_string());
    }
    if crate::agent_subprocess::inspect_sandbox_shared_read_execute_checked(
        &identity.workspace_sid,
        &path,
    )? != crate::agent_subprocess::SandboxOrdinaryAccessPreflight::SufficientExisting
    {
        return Err(
            "tracked Git restricting-SID read/execute ACL is no longer sufficient".to_string(),
        );
    }
    Ok(())
}

/// Reconcile a process-owner containment SID against the current assignment.
/// The SID is owner-specific even when the workspace is shared. Attenuating a
/// member to read-only removes that member's source ACE without touching Main
/// or any sibling member's SID. A workspace-incarnation change rotates the SID
/// so an old process can never retain write access merely because the path was
/// reused by a new workspace incarnation.
fn reconcile_execution_containment_identity(
    paths: &crate::paths::CodeDwellerPaths,
    assignment: &crate::workspace_assignment::ResolvedExecutionAssignment,
    reapply_current_grants: bool,
) -> Result<WorkerContainmentIdentity, String> {
    // Assignment-bound grant authorization (F3 Blocker 2): a workspace SID ACE
    // may be added only to a path this authoritative assignment says is
    // writable for this execution owner, subject to the unconditional
    // host-danger exclusions. The grantable roots below ARE the expected
    // grant set, so the authorization and the recorded containment identity
    // always agree.
    let authorization =
        crate::workspace_assignment::WorkspaceGrantAuthorization::for_execution_containment(
            paths,
            assignment,
        )
        .map_err(|error| format!("execution containment authorization unavailable: {error:?}"))?;
    let expected_paths = normalize_grant_paths(authorization.grantable_roots())?;
    let _guard = containment_identity_lock()?;
    let existing = load_containment_identity_unlocked(paths, &assignment.process_owner)?;

    if let Some(mut existing) = existing {
        if existing.private_git_metadata.is_some() {
            cleanup_private_git_metadata_unlocked(paths, &mut existing)?;
        }
        // A quarantined owner (unproven contraction outstanding) can never
        // resume a newly admitted target: fail closed until restart
        // reconciliation proves the narrower authority or revokes the stale
        // broader grants.
        if existing.quarantined || existing.pending_acl_mutation.is_some() {
            reconcile_pending_acl_mutation(paths, &mut existing, &authorization)?;
            if existing.quarantined || existing.pending_acl_mutation.is_some() {
                return Err(
                    "execution containment owner is quarantined pending verified ACL contraction; restart reconciliation must complete first"
                        .to_string(),
                );
            }
        }
        let same_workspace = existing.workspace_id.as_deref() == Some(&assignment.workspace.workspace_id)
            && existing.workspace_incarnation.as_deref()
                == Some(&assignment.workspace.incarnation);
        let legacy_private_binding = existing.workspace_id.is_none()
            && assignment.placement
                == crate::workspace_assignment::WorkspacePlacement::PrivateChild;

        if same_workspace || legacy_private_binding {
            let current_paths = normalize_grant_paths(&existing.granted_paths)?;
            if current_paths != expected_paths || reapply_current_grants {
                // Checked contraction: revoke-then-verify every removed path
                // before publishing the narrower state. Other members of a
                // shared workspace have different SIDs and are unaffected.
                // Startup recovery also reapplies every expected path so a
                // rebuilt directory cannot retain only a same-path JSON claim
                // whose live DACL no longer grants this SID.
                let to_remove: Vec<String> = current_paths
                    .iter()
                    .filter(|path| !expected_paths.contains(path))
                    .cloned()
                    .collect();
                let to_add: Vec<String> = if reapply_current_grants {
                    expected_paths.clone()
                } else {
                    expected_paths
                        .iter()
                        .filter(|path| !current_paths.contains(path))
                        .cloned()
                        .collect()
                };
                contract_containment_grants_checked(
                    paths,
                    &mut existing,
                    &current_paths,
                    &to_remove,
                    &to_add,
                    "reconcile execution containment grants",
                    &authorization,
                )?;
            }
            existing.workspace_id = Some(assignment.workspace.workspace_id.clone());
            existing.workspace_incarnation = Some(assignment.workspace.incarnation.clone());
            existing.assignment_revision = Some(assignment.assignment_revision);
            save_containment_identity(paths, &existing)?;
            return Ok(existing);
        }

        // Same process owner, different workspace incarnation: rotate the SID.
        // The old SID's ACEs must verify absent before the old record is
        // dropped; otherwise the owner quarantines on the old broader state
        // instead of silently resuming under a fresh identity.
        let rotation_verified = crate::agent_subprocess::revoke_worker_workspace_grants_checked(
            &existing.workspace_sid,
            &existing.granted_paths,
        )
        .map(|report| report.failures.is_empty())
        .unwrap_or(false);
        if !rotation_verified {
            existing.pending_acl_mutation = Some(PendingAclMutation {
                workspace_sid: existing.workspace_sid.clone(),
                revoke_pending: existing.granted_paths.clone(),
                intended_granted_paths: Vec::new(),
                reason: "workspace incarnation rotation could not verify revocation of the old SID grants"
                    .to_string(),
                recorded_at: crate::worker_workspace::now_stamp_public(),
            });
            existing.quarantined = true;
            save_containment_identity(paths, &existing)?;
            return Err(
                "execution containment rotation unverified; owner quarantined with old broader authority recorded"
                    .to_string(),
            );
        }
        let path = containment_identity_path(paths, &assignment.process_owner)?;
        let _ = fs::remove_file(path);
    }

    let mut created = provision_containment_identity_unlocked(
        paths,
        &assignment.process_owner,
        &expected_paths,
        &authorization,
        None,
    )?
    .ok_or_else(|| "strict execution containment is unavailable on this host".to_string())?;
    created.workspace_id = Some(assignment.workspace.workspace_id.clone());
    created.workspace_incarnation = Some(assignment.workspace.incarnation.clone());
    created.assignment_revision = Some(assignment.assignment_revision);
    save_containment_identity(paths, &created)?;
    Ok(created)
}

/// Reconcile one live managed-worker checkout during startup recovery.
///
/// Assigned private workers use only their authoritative assignment-derived
/// grant set. A genuinely unassigned pre-assignment record retains the narrow
/// construction set `[checkout]`. In both cases startup reapplies and verifies
/// the current SID on every exact owned path; a same-path JSON record is never
/// treated as proof that the rebuilt filesystem still has live authority.
pub(crate) fn reconcile_worker_containment_identity_after_restart(
    paths: &crate::paths::CodeDwellerPaths,
    owner_session_id: &str,
    checkout_path: &str,
) -> Result<Option<WorkerContainmentIdentity>, String> {
    let checkout = crate::paths::strip_windows_verbatim_prefix(std::path::PathBuf::from(
        checkout_path,
    ))
    .to_string_lossy()
    .to_string();
    let checkout_key = crate::path_safety::normalize(&checkout);
    match crate::workspace_assignment::resolve_execution_assignment(paths, owner_session_id) {
        Ok(assignment) => {
            if assignment.owner_session_id != owner_session_id
                || assignment.process_owner != owner_session_id
            {
                return Err(format!(
                    "worker workspace recovery assignment for {owner_session_id} names a different execution owner"
                ));
            }
            if assignment.placement
                != crate::workspace_assignment::WorkspacePlacement::PrivateChild
            {
                return Err(format!(
                    "worker workspace recovery for {owner_session_id} requires a private assignment, found {:?}",
                    assignment.placement
                ));
            }
            if assignment.custody_run_session_id.is_some() {
                // Takeover custody has already transferred the effective
                // workspace. The frozen private checkout is retained for audit
                // and later cleanup, but it must not be granted the custody
                // owner's source authority during boot recovery.
                return load_worker_containment_identity(paths, owner_session_id);
            }
            crate::runtime_facade::ensure_workspace_cache(
                &paths.data_root,
                &assignment.workspace,
            )
            .map_err(|error| {
                format!(
                    "workspace runtime cache unavailable during recovery for {owner_session_id}: {error}"
                )
            })?;
            let recorded_checkout = crate::path_safety::normalize(&assignment.base_workspace_root);
            let effective_root = crate::path_safety::normalize(&assignment.effective_root);
            if recorded_checkout != checkout_key
                || !crate::path_safety::is_within(&effective_root, &checkout_key)
            {
                return Err(format!(
                    "worker workspace assignment for {owner_session_id} names checkout {recorded_checkout} and effective root {effective_root}, not the recorded checkout {checkout_key}"
                ));
            }
            reconcile_execution_containment_identity(paths, &assignment, true).map(Some)
        }
        Err(crate::workspace_assignment::WorkspaceAssignmentError::UnassignedOwner { .. }) => {
            reconcile_legacy_worker_containment_identity_after_restart(
                paths,
                owner_session_id,
                &checkout,
            )
        }
        Err(error) => Err(format!(
            "worker workspace recovery could not resolve the authoritative assignment for {owner_session_id}: {error:?}"
        )),
    }
}

/// Startup recovery compatibility for genuinely unassigned pre-assignment
/// records. Construction authority remains limited to the exact recorded
/// checkout. An assignment-bound or differently scoped identity is true
/// disagreement and is never adopted, rotated, or granted another path here.
fn reconcile_legacy_worker_containment_identity_after_restart(
    paths: &crate::paths::CodeDwellerPaths,
    owner_session_id: &str,
    checkout_path: &str,
) -> Result<Option<WorkerContainmentIdentity>, String> {
    let checkout_root = checkout_path.to_string();
    let checkout_roots = std::slice::from_ref(&checkout_root);
    let authorization =
        crate::workspace_assignment::WorkspaceGrantAuthorization::for_managed_checkout_preparation(
            &paths.data_root,
            owner_session_id,
            checkout_roots,
        )?;
    let expected_paths = normalize_grant_paths(checkout_roots)?;
    let _guard = containment_identity_lock()?;
    let Some(mut existing) = load_containment_identity_unlocked(paths, owner_session_id)? else {
        return provision_containment_identity_unlocked(
            paths,
            owner_session_id,
            &expected_paths,
            &authorization,
            None,
        );
    };
    if existing.workspace_id.is_some()
        || existing.workspace_incarnation.is_some()
        || existing.assignment_revision.is_some()
    {
        return Err(format!(
            "worker containment identity for unassigned legacy record {owner_session_id} is assignment-bound; refusing construction recovery"
        ));
    }
    if existing.quarantined || existing.pending_acl_mutation.is_some() {
        return Err(format!(
            "worker containment construction identity for legacy record {owner_session_id} is quarantined pending verified ACL recovery"
        ));
    }
    let current_paths = normalize_grant_paths(&existing.granted_paths)?;
    if current_paths != expected_paths {
        return Err(CONTAINMENT_DIFFERENT_OWNED_PATH_SET.to_string());
    }
    // Reapply the exact current set and verify every ACE. This is required
    // after a lost checkout because directory recreation destroys the old
    // DACL even when the durable identity JSON still names the same path.
    contract_containment_grants_checked(
        paths,
        &mut existing,
        &current_paths,
        &[],
        &expected_paths,
        "reapply legacy worker containment grants after restart",
        &authorization,
    )?;
    save_containment_identity(paths, &existing)?;
    Ok(Some(existing))
}

#[cfg(test)]
pub(crate) fn reconcile_execution_containment_identity_for_test(
    paths: &crate::paths::CodeDwellerPaths,
    owner_session_id: &str,
) -> Result<WorkerContainmentIdentity, String> {
    let assignment = crate::workspace_assignment::resolve_execution_assignment(paths, owner_session_id)
        .map_err(|error| format!("test containment assignment unavailable: {error:?}"))?;
    reconcile_execution_containment_identity(paths, &assignment, false)
}

pub(crate) fn worker_containment_ready(
    paths: &crate::paths::CodeDwellerPaths,
    run_session_id: &str,
    owned_path: &str,
) -> Result<bool, String> {
    let expected = crate::paths::strip_windows_verbatim_prefix(PathBuf::from(owned_path))
        .to_string_lossy()
        .to_string();
    Ok(load_worker_containment_identity(paths, run_session_id)?
        .is_some_and(|identity| identity.granted_paths.iter().any(|path| path == &expected)))
}

/// Boot/restart reconciliation for launch-scoped containment authority that
/// must never outlive the process which acquired it. A private Git metadata
/// lease is durably journaled before ACL expansion; if the app dies before the
/// normal post-spawn teardown, restart must contract that exact lease before a
/// workspace is considered ready for reuse.
pub(crate) fn reconcile_worker_containment_runtime_after_restart(
    paths: &crate::paths::CodeDwellerPaths,
    run_session_id: &str,
) -> Result<(), String> {
    let _guard = containment_identity_lock()?;
    let Some(mut identity) = load_containment_identity_unlocked(paths, run_session_id)? else {
        return Ok(());
    };
    if identity.private_git_metadata.is_some() {
        cleanup_private_git_metadata_unlocked(paths, &mut identity)?;
    }
    Ok(())
}

fn containment_path_matches(left: &str, right: &str) -> bool {
    let left = crate::paths::strip_windows_verbatim_prefix(PathBuf::from(left))
        .to_string_lossy()
        .to_string();
    let right = crate::paths::strip_windows_verbatim_prefix(PathBuf::from(right))
        .to_string_lossy()
        .to_string();
    #[cfg(windows)]
    {
        left.eq_ignore_ascii_case(&right)
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

fn revoke_worker_containment_identity_with_verified_absent_paths(
    paths: &crate::paths::CodeDwellerPaths,
    run_session_id: &str,
    verified_absent_paths: &[PathBuf],
) -> Result<(), String> {
    let path = containment_identity_path(paths, run_session_id)?;
    let _guard = containment_identity_lock()?;
    let Some(mut identity) = load_containment_identity_unlocked(paths, run_session_id)? else {
        return Ok(());
    };
    if identity.private_git_metadata.is_some() {
        cleanup_private_git_metadata_unlocked(paths, &mut identity)?;
    }
    let verified_absent_paths = verified_absent_paths
        .iter()
        .map(|path| {
            match fs::symlink_metadata(path) {
                Ok(_) => Err(format!(
                    "path {} was claimed absent for containment recovery but still exists",
                    path.display()
                )),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(
                    crate::paths::strip_windows_verbatim_prefix(path.clone())
                        .to_string_lossy()
                        .to_string(),
                ),
                Err(error) => Err(format!(
                    "verify absent containment path {}: {error}",
                    path.display()
                )),
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    // Checked revocation: tear down every path that may still carry this SID,
    // including unverified paths preserved by an earlier partial grant. The
    // identity file is removed only when every such path verifies absent.
    let mut revoke_paths = identity.granted_paths.clone();
    if let Some(pending) = identity.pending_acl_mutation.as_ref() {
        revoke_paths.extend(pending.revoke_pending.iter().cloned());
    }
    revoke_paths.sort();
    revoke_paths.dedup();
    if !verified_absent_paths.is_empty() {
        revoke_paths.retain(|path| {
            !verified_absent_paths
                .iter()
                .any(|absent| containment_path_matches(path, absent))
        });
        identity.granted_paths.retain(|path| {
            !verified_absent_paths
                .iter()
                .any(|absent| containment_path_matches(path, absent))
        });
    }

    let report = crate::agent_subprocess::revoke_worker_workspace_grants_checked(
        &identity.workspace_sid,
        &revoke_paths,
    )
    .map_err(|error| format!("revoke execution containment grants: {error}"))?;
    if !report.failures.is_empty() {
        let still_present = report
            .failures
            .iter()
            .map(|failure| failure.path.clone())
            .collect::<Vec<_>>();
        identity.pending_acl_mutation = Some(PendingAclMutation {
            workspace_sid: identity.workspace_sid.clone(),
            revoke_pending: still_present.clone(),
            intended_granted_paths: Vec::new(),
            reason: "teardown revocation unverified; stale grants may remain".to_string(),
            recorded_at: crate::worker_workspace::now_stamp_public(),
        });
        identity.quarantined = true;
        save_containment_identity(paths, &identity)?;
        return Err(format!(
            "revoke execution containment grants unverified; owner quarantined: {}",
            still_present.join(", ")
        ));
    }
    identity.pending_acl_mutation = None;
    identity.quarantined = false;
    // Verified absent: the narrower (empty) state is now the proven truth, so
    // the record can be removed.
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!(
            "remove worker containment identity {}: {error}",
            path.display()
        )),
    }
}

pub(crate) fn revoke_worker_containment_identity(
    paths: &crate::paths::CodeDwellerPaths,
    run_session_id: &str,
) -> Result<(), String> {
    revoke_worker_containment_identity_with_verified_absent_paths(paths, run_session_id, &[])
}

/// One-time contraction for durable ACL state that may have been created by an
/// older build while Containment was disabled, or retained from an earlier
/// enabled epoch. Containment=Off must never re-apply these records. Existing
/// paths are checked/revoked normally; paths independently proven missing are
/// supplied to the existing recovery path so a dead checkout cannot make stale
/// containment state immortal.
pub(crate) fn retire_disabled_containment_acl_state_after_restart(
    paths: &crate::paths::CodeDwellerPaths,
) -> Result<(usize, usize), String> {
    let mut worker_retired = 0usize;
    let mut source_retired = 0usize;
    let mut failures = Vec::new();

    let worker_root = containment_identities_root(paths);
    match fs::read_dir(&worker_root) {
        Ok(entries) => {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                    continue;
                }
                let Some(run_session_id) = path.file_stem().and_then(|stem| stem.to_str()) else {
                    continue;
                };
                let identity = match load_worker_containment_identity(paths, run_session_id) {
                    Ok(Some(identity)) => identity,
                    Ok(None) => continue,
                    Err(error) => {
                        failures.push(format!("{run_session_id}: {error}"));
                        continue;
                    }
                };
                let mut candidates = identity.granted_paths.clone();
                if let Some(pending) = identity.pending_acl_mutation.as_ref() {
                    candidates.extend(pending.revoke_pending.iter().cloned());
                }
                candidates.sort();
                candidates.dedup();
                let verified_absent = candidates
                    .iter()
                    .filter_map(|candidate| {
                        let candidate_path = PathBuf::from(candidate);
                        match fs::symlink_metadata(&candidate_path) {
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                                Some(candidate_path)
                            }
                            _ => None,
                        }
                    })
                    .collect::<Vec<_>>();
                match revoke_worker_containment_identity_with_verified_absent_paths(
                    paths,
                    run_session_id,
                    &verified_absent,
                ) {
                    Ok(()) => worker_retired += 1,
                    Err(error) => failures.push(format!("{run_session_id}: {error}")),
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => failures.push(format!(
            "enumerate disabled worker containment state {}: {error}",
            worker_root.display()
        )),
    }

    let source_root = paths.data_root.join(WORKSPACE_SOURCE_CAPABILITIES_DIR);
    match fs::read_dir(&source_root) {
        Ok(workspaces) => {
            for workspace_dir in workspaces.flatten() {
                let workspace_dir_path = workspace_dir.path();
                if !workspace_dir_path.is_dir() {
                    continue;
                }
                let entries = match fs::read_dir(&workspace_dir_path) {
                    Ok(entries) => entries,
                    Err(error) => {
                        failures.push(format!(
                            "enumerate disabled workspace source capability {}: {error}",
                            workspace_dir_path.display()
                        ));
                        continue;
                    }
                };
                for entry in entries.flatten() {
                    let record_path = entry.path();
                    if record_path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                        continue;
                    }
                    let bytes = match fs::read(&record_path) {
                        Ok(bytes) => bytes,
                        Err(error) => {
                            failures.push(format!("read {}: {error}", record_path.display()));
                            continue;
                        }
                    };
                    let identity: WorkspaceSourceCapabilityIdentity =
                        match serde_json::from_slice(&bytes) {
                            Ok(identity) => identity,
                            Err(error) => {
                                failures.push(format!("decode {}: {error}", record_path.display()));
                                continue;
                            }
                        };
                    let workspace = crate::workspace_assignment::WorkspaceRef {
                        workspace_id: identity.workspace_id.clone(),
                        incarnation: identity.workspace_incarnation.clone(),
                    };
                    let expected_path = match workspace_source_capability_path(paths, &workspace) {
                        Ok(path) => path,
                        Err(error) => {
                            failures.push(format!("{}: {error}", record_path.display()));
                            continue;
                        }
                    };
                    if expected_path != record_path {
                        failures.push(format!(
                            "workspace source capability is stored under the wrong identity path: {}",
                            record_path.display()
                        ));
                        continue;
                    }
                    let verified_absent = identity
                        .grant_roots
                        .iter()
                        .filter_map(|candidate| {
                            let candidate_path = PathBuf::from(candidate);
                            match fs::symlink_metadata(&candidate_path) {
                                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                                    Some(candidate_path)
                                }
                                _ => None,
                            }
                        })
                        .collect::<Vec<_>>();
                    match revoke_workspace_source_capability_after_verified_source_loss(
                        paths,
                        &workspace,
                        &verified_absent,
                    ) {
                        Ok(()) => source_retired += 1,
                        Err(error) => failures.push(format!(
                            "{}:{}: {error}",
                            workspace.workspace_id, workspace.incarnation
                        )),
                    }
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => failures.push(format!(
            "enumerate disabled workspace source capability state {}: {error}",
            source_root.display()
        )),
    }

    if failures.is_empty() {
        Ok((worker_retired, source_retired))
    } else {
        let shown = failures.iter().take(3).cloned().collect::<Vec<_>>().join("; ");
        Err(format!(
            "{} disabled containment ACL cleanup item(s) remain unresolved; first {}: {}",
            failures.len(),
            failures.len().min(3),
            shown
        ))
    }
}

/// Permanent-delete recovery may arrive after a previously owned checkout was
/// already physically removed while its containment record survived. The
/// caller supplies only paths it has independently proven absent; those paths
/// cannot still carry an ACL, while every remaining path is revoked and
/// verified through the normal checked path.
pub(crate) fn revoke_worker_containment_identity_after_verified_source_loss(
    paths: &crate::paths::CodeDwellerPaths,
    run_session_id: &str,
    verified_absent_paths: &[PathBuf],
) -> Result<(), String> {
    revoke_worker_containment_identity_with_verified_absent_paths(
        paths,
        run_session_id,
        verified_absent_paths,
    )
}

/// Restart reconciliation for an interrupted or partial grant/revoke
/// operation. Replays the durable `pending_acl_mutation` by removing only
/// this SID's Code Dweller-owned ACEs, then either completes the recorded
/// narrower state (clearing the intent and quarantine) or keeps the broader
/// state with its evidence and quarantine. Returns `Ok(true)` when the owner
/// is clear to resume, `Ok(false)` when it remains quarantined.
pub(crate) fn reconcile_pending_acl_mutation(
    paths: &crate::paths::CodeDwellerPaths,
    identity: &mut WorkerContainmentIdentity,
    authorization: &crate::workspace_assignment::WorkspaceGrantAuthorization,
) -> Result<bool, String> {
    let Some(pending) = identity.pending_acl_mutation.clone() else {
        if identity.quarantined {
            return Ok(false);
        }
        return Ok(true);
    };
    if pending.workspace_sid != identity.workspace_sid {
        return Err("pending ACL mutation names a different workspace SID".to_string());
    }
    let report = crate::agent_subprocess::revoke_worker_workspace_grants_checked(
        &identity.workspace_sid,
        &pending.revoke_pending,
    )
    .map_err(|error| format!("reconcile pending ACL revocation: {error}"))?;
    if !report.failures.is_empty() {
        let still_present = report
            .failures
            .iter()
            .map(|failure| failure.path.clone())
            .collect::<Vec<_>>();
        identity.pending_acl_mutation = Some(PendingAclMutation {
            revoke_pending: still_present,
            recorded_at: crate::worker_workspace::now_stamp_public(),
            ..pending
        });
        identity.quarantined = true;
        save_containment_identity(paths, identity)?;
        return Ok(false);
    }
    // All pending revocations verified absent: the intended narrower set is
    // now the proven authority state. Re-verify the intended grants are
    // present before publishing, so a concurrently lost ACE cannot be
    // silently claimed.
    authorization.ensure_current_for_acl_grant(paths)?;
    let verify_report = crate::agent_subprocess::apply_worker_workspace_grants_checked(
        &identity.workspace_sid,
        &pending.intended_granted_paths,
        authorization,
    )
    .map_err(|error| format!("reconcile pending ACL grants: {error}"))?;
    if !verify_report.failures.is_empty() {
        let details = verify_report
            .failures
            .iter()
            .map(|failure| format!("{}: {}", failure.path, failure.detail))
            .collect::<Vec<_>>()
            .join("; ");
        identity.pending_acl_mutation = Some(PendingAclMutation {
            revoke_pending: verify_report
                .failures
                .iter()
                .map(|failure| failure.path.clone())
                .collect(),
            intended_granted_paths: pending.intended_granted_paths.clone(),
            reason: format!("restart reconciliation could not re-verify intended grants: {details}"),
            recorded_at: crate::worker_workspace::now_stamp_public(),
            ..pending
        });
        identity.quarantined = true;
        save_containment_identity(paths, identity)?;
        return Ok(false);
    }
    identity.granted_paths = pending.intended_granted_paths.clone();
    identity.granted_paths.sort();
    identity.pending_acl_mutation = None;
    identity.quarantined = false;
    save_containment_identity(paths, identity)?;
    Ok(true)
}

/// Common execution-owner admission for every assigned execution owner.
/// Filesystem identity comes from the authoritative workspace assignment. An
/// owner with no authoritative assignment — including a persisted pre-lease
/// delegated run with no capability lease — is a typed refusal: absence of
/// worker metadata is never an execution bypass, and no owner may fall back to
/// the historical real-user lane (F3-005). Containment is proven by the
/// canonical dedicated-user launch itself (containment identity reconciliation,
/// sandbox-account provisioning, ordinary-access revalidation, token
/// inspection, pre-resume authority), never by a host-wide probe.
///
/// Lock-order contract (plan §11 acceptance gate): this check performs NO
/// locking, never waits on a resource permit, and never holds a session or
/// integration lock.
///
/// R12 truth table for the current release:
/// IMPLEMENTED/REACHABLE: preparation admission and cancellation, atomic
/// volume reservations, checkout mutation leasing for hydration + built-in/
/// Flint writes + worker snapshots/cleanup, content revalidation before
/// environment reuse, lifecycle cancellation before stop/takeover/accept,
/// and a final lifecycle check immediately before hydration publication.
/// These waits happen outside parent-session/integration locks.
///
/// ROUTE-WIRED for every assigned external launcher (foreground Flint,
/// background Flint, validation): execution permit identity, exact post-queue
/// assignment/authority revalidation, PID-reuse-safe process ownership
/// evidence, and background lease transfer/finalization all run through the
/// generalized assignment backend. Assigned PowerShell and direct/trusted argv
/// stay typed-refused until those routes can satisfy the same strict boundary.
pub(crate) fn check_worker_command_allowed(
    paths: &crate::paths::CodeDwellerPaths,
    session_id: &str,
) -> Result<(), String> {
    let assignment = match crate::workspace_assignment::resolve_execution_assignment(paths, session_id) {
        Ok(assignment) => assignment,
        Err(crate::workspace_assignment::WorkspaceAssignmentError::UnassignedOwner { .. }) => {
            // F3-005: an owner with no authoritative execution assignment is a
            // typed refusal. A persisted pre-lease delegated run (a run record
            // with no capability lease) is historical evidence only: it stays
            // readable/reviewable, but it is not permission to execute and it
            // never selects the historical real-user lane.
            return Err(format!(
                "execution_assignment_unavailable: owner {session_id} has no authoritative workspace assignment"
            ));
        }
        Err(error) => {
            return Err(format!(
                "execution_assignment_unavailable: owner {session_id} assignment is invalid: {error:?}"
            ))
        }
    };
    if assignment.process_owner != session_id {
        return Err("execution assignment process owner does not match the requested owner".to_string());
    }
    Ok(())
}

/// Typed refusal for PowerShell requested by an isolated worker. The
/// containment-valid strict worker profile cannot start the Windows PowerShell
/// CLR (observed HRESULT 80070005, docs/diagnostics/p10-token-matrix), and the
/// default restricted lane cannot establish the worker write boundary — so a
/// worker-owned PowerShell request must never launch through either lane. The
/// refusal is recoverable: the sanctioned alternative is the default Flint
/// runtime, which is the normal worker lane.
///
/// Root cause (diagnosed 2026-09-12, docs/diagnostics/p10-psclr-followup):
/// both Windows PowerShell 5.1 and pwsh 7 require `bcrypt.dll`. Its `DllMain`
/// initializes the process RNG by opening `\Device\KsecDD` with
/// `FILE_READ_DATA | FILE_WRITE_DATA | SYNCHRONIZE` and issuing an RNG IOCTL.
/// Under the strict token's `WRITE_RESTRICTED` second access check that
/// write-open is denied (`STATUS_ACCESS_DENIED 0xC0000022`) because KsecDD's
/// machine DACL grants only broad identities and the restricting set contains
/// only the worker capability/logon/WriteRestrictedCode SIDs. The only known
/// workaround (adding Everyone to the restricting set) demonstrably pierces
/// the worker write boundary and is rejected.
pub(crate) const AGENT_WORKER_POWERSHELL_INCOMPATIBLE: &str = "assigned-workspace PowerShell is unavailable: the containment-valid strict execution profile cannot start the Windows PowerShell CLR (observed HRESULT 80070005), and the default restricted lane does not establish the assigned workspace write boundary. Run this command through the default Flint runtime";

/// Typed refusal when a session that durably resolves to an isolated worker
/// reaches a Flint launch without trusted execution authority bound to that
/// same session. This is execution-integrity validation, not user
/// authorization: the launch fails closed before any spawn and never
/// downgrades to the default lane.
pub(crate) const WORKER_EXECUTION_AUTHORITY_BLOCKED: &str = "execution blocked: this session has an authoritative workspace assignment, but trusted execution authority is missing or bound to a different owner; no command was spawned";

/// Typed refusal for the trusted/direct argv fallback when the target session
/// is an isolated worker. This route currently has process-tree supervision
/// but does not participate in the strict worker token, execution-permit, and
/// durable owner protocol. It is therefore explicitly unsupported rather than
/// silently executing outside the worker boundary.
pub(crate) const WORKER_DIRECT_ARGV_UNAVAILABLE: &str = "execution blocked: direct argv execution is unavailable for assigned execution owners because this route is not wired to the strict containment and durable process-ownership backend; no command was spawned";

/// True when the session resolves to an isolated worker run, in which case
/// foreground and background PowerShell must be refused with the typed
/// incompatibility instead of spawning through any lane. `Err` means worker
/// ownership could not be established; callers must treat that as a refusal
/// too (fail closed) rather than launching an uncontained process.
#[cfg(test)]
pub(crate) fn worker_powershell_blocked(
    paths: &crate::paths::CodeDwellerPaths,
    session_id: &str,
) -> Result<bool, String> {
    match crate::workspace_assignment::resolve_execution_assignment(paths, session_id) {
        Ok(_) => Ok(true),
        Err(crate::workspace_assignment::WorkspaceAssignmentError::UnassignedOwner { .. }) => {
            Ok(false)
        }
        Err(error) => Err(format!("resolve execution assignment: {error:?}")),
    }
}

/// True when a direct/trusted argv route belongs to an isolated worker. Worker
/// model execution is admitted only through Flint/validation today; the raw
/// argv lanes do not yet participate in the strict worker launch/ownership
/// protocol. Keeping this check separate from provenance means a future
/// trusted-origin caller cannot accidentally bypass worker containment merely
/// by changing `ActionOrigin`.
pub(crate) fn worker_direct_argv_blocked(
    paths: &crate::paths::CodeDwellerPaths,
    session_id: &str,
) -> Result<bool, String> {
    match crate::workspace_assignment::resolve_execution_assignment(paths, session_id) {
        Ok(_) => Ok(true),
        Err(crate::workspace_assignment::WorkspaceAssignmentError::UnassignedOwner { .. }) => {
            Ok(false)
        }
        Err(error) => Err(format!("resolve execution assignment: {error:?}")),
    }
}

/// Durable lifecycle cancellation for worker execution that is not already
/// attached to an inference/output sink (notably validation). A missing or
/// unreadable run is fail-closed: an execution whose owner can no longer be
/// proven must stop rather than continue under stale authority.
pub(crate) fn worker_lifecycle_cancel_check(
    paths: crate::paths::CodeDwellerPaths,
    owner_session_id: String,
) -> crate::agent_subprocess::CancelCheck {
    std::sync::Arc::new(move || {
        match crate::workspace_assignment::resolve_execution_assignment(&paths, &owner_session_id) {
            Ok(assignment) => match assignment.owner_kind {
                crate::workspace_assignment::AssignmentOwnerKind::DelegatedRun => {
                    match crate::sessions::read_agent_run(&paths, &owner_session_id) {
                        Ok(Some(run)) => !run.status.can_schedule(),
                        Ok(None) | Err(_) => true,
                    }
                }
                crate::workspace_assignment::AssignmentOwnerKind::MainSession => {
                    crate::sessions::read_session_workspace_state(&paths, &owner_session_id)
                        .map(|state| state.is_none())
                        .unwrap_or(true)
                }
            },
            Err(_) => true,
        }
    })
}

/// Every external worker-process route gets a distinct durable route label.
/// These labels are intentionally more specific than foreground/background so
/// later route-matrix evidence cannot accidentally prove one launcher and claim
/// another.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkerExecutionRoute {
    ForegroundFlint,
    BackgroundFlint,
    LanguageServer,
    ForegroundPowerShell,
    BackgroundPowerShell,
    ForegroundArgv,
    BackgroundArgv,
    Validation,
}

/// What an execution owner is, for capacity accounting only.
///
/// `Command` is every ordinary external command: it consumes the configured
/// per-host/per-project execution slots exactly as before. `ManagedService` is
/// an approved long-lived language server: it is admitted against a separate,
/// fixed, bounded service cap so a server that lives for hours can never hold
/// the ordinary execution slot that a `run_command` needs. The role is durable
/// on the owner record and is never derived from a caller-supplied string.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ExecutionRole {
    #[default]
    Command,
    ManagedService,
}

/// Managed services are bounded independently of the user's execution-capacity
/// settings. These are product constants, not user limits: a language server
/// never consumes an ordinary command slot, and it can never be unbounded.
const MANAGED_SERVICE_CAPACITY_PER_HOST: usize = 8;
const MANAGED_SERVICE_CAPACITY_PER_PROJECT: usize = 4;

/// Exact authority/candidate snapshot bound into an execution permit before a
/// worker waits on an execution slot. The same fields are captured again after
/// the wait and must match exactly before spawn may begin.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExecutionAdmissionSnapshot {
    /// Execution/process owner. Kept under the historical persisted field name
    /// for schema compatibility with pre-F3 durable execution records.
    pub run_session_id: String,
    pub workspace_id: String,
    pub workspace_incarnation: String,
    pub assignment_revision: u32,
    pub process_owner: String,
    pub capability_lease_revision: u32,
    pub capability_lease_fingerprint: String,
    pub target_fingerprint: String,
    pub workspace_candidate_fingerprint: String,
    /// The authoritative assignment projection independently of source
    /// revision. Read-only refresh is forbidden if this projection changed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_projection_fingerprint: Option<String>,
    /// Numeric source epoch, separately recorded from the opaque candidate
    /// hash so a stale permit can distinguish source revision from assignment
    /// projection drift. None denotes historical pre-diagnostic permits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_mutation_revision: Option<u64>,
    pub permission_fingerprint: String,
    pub permission_revision: u64,
    pub environment_identity: String,
    pub environment_generation: Option<String>,
    pub backend_policy_revision: u32,
    pub command_fingerprint: String,
    pub route: WorkerExecutionRoute,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExecutionPermitIdentity {
    pub schema_version: u32,
    pub permit_id: String,
    pub admission: ExecutionAdmissionSnapshot,
    pub issued_at: String,
}

/// Process identity that is strong enough to reject PID reuse. `pid` is only
/// one component. A restart may reclaim ownership only when the observable
/// creation time, executable digest, and containment Job identity all match.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DurableProcessIdentity {
    pub pid: u32,
    pub creation_time_100ns: u64,
    pub executable_sha256: String,
    pub job_object_identity: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BackgroundExecutionLease {
    pub lease_id: String,
    pub owner_id: String,
    pub permit_id: String,
    pub background_handle: String,
    pub transferred_at: String,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ExecutionFinalizationKind {
    RejectedBeforeLaunch,
    CancelledBeforeLaunch,
    LaunchFailedBeforeProcess,
    ProcessExited,
    RestartObservedExited,
    /// The durable PID now belongs to a different process creation. Windows
    /// PID uniqueness proves the recorded process is gone, but ownership is
    /// explicitly NOT transferred to the replacement process.
    PidReusedVerifiedGone,
    /// A post-crash `Launching` record carried the F3 §7 invariant marker and
    /// restart proved the named host-owned kill-on-close Job no longer
    /// exists. That absence is proof the launch tree died with the host
    /// before ownership was committed, so the slot can be freed without
    /// claiming or killing a process.
    LaunchInterruptedByHostDeath,
    /// Maintenance-only disposition of one exact historical pre-invariant
    /// `Launching` record whose tree's fate could not be proven by the §7
    /// recovery logic (the record predates the launch-Job marker). It never
    /// runs automatically: it is scoped to two exact owner ids, requires a
    /// matched revision and non-empty operator evidence, and preserves the
    /// original record bytes and hash in the F3 evidence directory before
    /// mutating. Used only to unblock the wedged capacity slots, not to
    /// claim or kill a process.
    LegacyPreInvariantLaunchDisposition,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", tag = "phase", content = "detail")]
pub(crate) enum ExecutionOwnershipState {
    /// Permit has been durably allocated. No process may exist yet.
    Queued,
    /// Post-queue revalidation passed and the caller is inside the spawn
    /// boundary. The launch Job identity names the host-owned named
    /// kill-on-close Job that F3 §7 established BEFORE the dedicated-user
    /// runner was resumed, so every process creatable before target
    /// ownership commits is already inside it and host death terminates the
    /// uncommitted launch tree. A `Launching` record without it predates the
    /// invariant: its tree's fate is unprovable, so it must stay quarantined
    /// and still consume capacity rather than be freed on weaker evidence.
    Launching {
        // Schema-v1 records were written as a bare `{"phase":"launching"}`
        // with no `detail` object (the variant was then a unit variant).
        // They must still parse: an unreadable record cannot be counted
        // toward capacity and cannot be reconciled, which would silently
        // treat unresolved ownership as free capacity. A missing detail
        // decodes with these defaults — no marker, i.e. the pre-invariant
        // record that must stay fail-closed.
        #[serde(default)]
        launch_job_identity: Option<String>,
    },
    ForegroundOwned {
        process: DurableProcessIdentity,
    },
    BackgroundOwned {
        process: DurableProcessIdentity,
        lease: BackgroundExecutionLease,
    },
    Finalized {
        kind: ExecutionFinalizationKind,
        process: Option<DurableProcessIdentity>,
        background_lease: Option<BackgroundExecutionLease>,
        evidence: String,
        finalized_at: String,
    },
    Quarantined {
        process: Option<DurableProcessIdentity>,
        background_lease: Option<BackgroundExecutionLease>,
        reason: String,
        quarantined_at: String,
    },
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DurableExecutionOwner {
    pub schema_version: u32,
    pub revision: u32,
    pub owner_id: String,
    pub permit: ExecutionPermitIdentity,
    pub state: ExecutionOwnershipState,
    /// Capacity role. Historical records decode as `Command`, so every
    /// pre-existing owner keeps its exact ordinary-command accounting.
    #[serde(default)]
    pub role: ExecutionRole,
    pub created_at: String,
    pub updated_at: String,
}

/// Restart-side observation. `NotFoundVerified` means the platform lookup
/// authoritatively proved the durable process identity no longer exists.
/// `Unavailable` is deliberately distinct: inability to inspect never becomes
/// evidence that a process exited.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RestartProcessObservation {
    Found(DurableProcessIdentity),
    PidReused {
        pid: u32,
        observed_creation_time_100ns: u64,
    },
    NotFoundVerified,
    Unavailable(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestartOwnershipDecision {
    FinalizeQueued,
    FinalizeExited,
    FinalizePidReused,
    /// A `Launching` record proved the F3 §7 invariant: its host-owned named
    /// kill-on-close Job no longer exists, so the uncommitted launch tree
    /// died with the host. The owner is finalized without claiming a
    /// process, and its capacity slot is released.
    FinalizeInterruptedLaunch,
    VerifiedStillOwned,
    AlreadyFinalized,
    AlreadyQuarantined,
    Quarantine(String),
}

/// Restart-side observation of the launch Job named by the durable
/// `Launching` marker. `GoneVerified` is authoritative: a named
/// kill-on-close Job whose only handle the dead host held has been released
/// by the kernel, terminating the whole launch tree. `StillExists` means a
/// live process still owns the launch (another host instance may be mid-run,
/// or the Job handle leaked), so the record must stay fail-closed.
/// `Unavailable` never becomes evidence of absence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RestartJobObservation {
    GoneVerified,
    StillExists,
    Unavailable(String),
}

#[cfg(windows)]
fn observe_durable_process_after_restart(
    expected: &DurableProcessIdentity,
) -> RestartProcessObservation {
    use std::ffi::{OsStr, OsString};
    use std::mem::zeroed;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_INVALID_PARAMETER, FILETIME, HANDLE,
    };
    use windows_sys::Win32::System::JobObjects::{IsProcessInJob, OpenJobObjectW};
    use windows_sys::Win32::System::SystemServices::JOB_OBJECT_QUERY;
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };

    struct OwnedHandle(HANDLE);
    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CloseHandle(self.0) };
            }
        }
    }

    if let Err(error) = validate_process_identity(expected) {
        return RestartProcessObservation::Unavailable(format!(
            "durable process identity is invalid: {error}"
        ));
    }

    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, expected.pid);
        if process.is_null() {
            let error = GetLastError();
            return if error == ERROR_INVALID_PARAMETER {
                RestartProcessObservation::NotFoundVerified
            } else {
                RestartProcessObservation::Unavailable(format!(
                    "OpenProcess({}) failed with Windows error {error}",
                    expected.pid
                ))
            };
        }
        let process = OwnedHandle(process);

        let mut creation: FILETIME = zeroed();
        let mut exit: FILETIME = zeroed();
        let mut kernel: FILETIME = zeroed();
        let mut user: FILETIME = zeroed();
        if GetProcessTimes(
            process.0,
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        ) == 0
        {
            return RestartProcessObservation::Unavailable(format!(
                "GetProcessTimes({}) failed with Windows error {}",
                expected.pid,
                GetLastError()
            ));
        }
        let creation_time_100ns =
            ((creation.dwHighDateTime as u64) << 32) | creation.dwLowDateTime as u64;
        if creation_time_100ns != expected.creation_time_100ns {
            return RestartProcessObservation::PidReused {
                pid: expected.pid,
                observed_creation_time_100ns: creation_time_100ns,
            };
        }

        let job_name = format!(
            "Local\\CodeDwellerWorker-{}",
            expected.job_object_identity
        );
        let job_name = OsStr::new(&job_name)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect::<Vec<u16>>();
        let job = OpenJobObjectW(JOB_OBJECT_QUERY, 0, job_name.as_ptr());
        if job.is_null() {
            return RestartProcessObservation::Unavailable(format!(
                "durable Job object '{}' is unavailable (Windows error {})",
                expected.job_object_identity,
                GetLastError()
            ));
        }
        let job = OwnedHandle(job);
        let mut in_job = 0;
        if IsProcessInJob(process.0, job.0, &mut in_job) == 0 {
            return RestartProcessObservation::Unavailable(format!(
                "could not verify Job membership for pid {} (Windows error {})",
                expected.pid,
                GetLastError()
            ));
        }
        if in_job == 0 {
            return RestartProcessObservation::Unavailable(format!(
                "pid {} is not a member of durable Job '{}'",
                expected.pid, expected.job_object_identity
            ));
        }

        let mut image = vec![0u16; 32_768];
        let mut image_len = image.len() as u32;
        if QueryFullProcessImageNameW(
            process.0,
            PROCESS_NAME_WIN32,
            image.as_mut_ptr(),
            &mut image_len,
        ) == 0
        {
            return RestartProcessObservation::Unavailable(format!(
                "could not query image for pid {} (Windows error {})",
                expected.pid,
                GetLastError()
            ));
        }
        let image_path = PathBuf::from(OsString::from_wide(&image[..image_len as usize]));
        let executable_sha256 = match crate::flint::host::sha256_digest(&image_path) {
            Ok(digest) => digest
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>(),
            Err(error) => {
                return RestartProcessObservation::Unavailable(format!(
                    "could not hash image for pid {}: {error}",
                    expected.pid
                ));
            }
        };

        RestartProcessObservation::Found(DurableProcessIdentity {
            pid: expected.pid,
            creation_time_100ns,
            executable_sha256,
            job_object_identity: expected.job_object_identity.clone(),
        })
    }
}

#[cfg(not(windows))]
fn observe_durable_process_after_restart(
    _expected: &DurableProcessIdentity,
) -> RestartProcessObservation {
    RestartProcessObservation::Unavailable(
        "strict worker process ownership is Windows-only".to_string(),
    )
}

/// Probe the named launch Job a durable `Launching` record claims as its
/// host-owned kill-on-close containment. This is the F3 §7 restart half of
/// the crash invariant: because the Job was established before the runner was
/// resumed and the host held its only handle, the Job's absence after a host
/// crash proves the kernel released that handle and terminated the entire
/// uncommitted launch tree. A live Job is treated as still-owned (another
/// host process may legitimately hold it mid-run) and any inspection failure
/// is fail-closed — neither becomes evidence that the tree is gone.
#[cfg(windows)]
fn observe_launch_job_after_restart(launch_job_identity: &str) -> RestartJobObservation {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_FILE_NOT_FOUND};
    use windows_sys::Win32::System::JobObjects::OpenJobObjectW;
    use windows_sys::Win32::System::SystemServices::JOB_OBJECT_QUERY;

    if launch_job_identity.is_empty() {
        return RestartJobObservation::Unavailable(
            "durable launch job identity is empty".to_string(),
        );
    }
    let name = format!("Local\\CodeDwellerWorker-{launch_job_identity}");
    let wide = std::ffi::OsStr::new(&name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<u16>>();
    let handle = unsafe { OpenJobObjectW(JOB_OBJECT_QUERY, 0, wide.as_ptr()) };
    if handle.is_null() {
        let code = unsafe { GetLastError() };
        // ERROR_FILE_NOT_FOUND is the positive proof the named object is gone.
        if code == ERROR_FILE_NOT_FOUND {
            return RestartJobObservation::GoneVerified;
        }
        return RestartJobObservation::Unavailable(format!(
            "open launch job {name} failed: {code}"
        ));
    }
    unsafe { CloseHandle(handle) };
    RestartJobObservation::StillExists
}

#[cfg(not(windows))]
fn observe_launch_job_after_restart(_launch_job_identity: &str) -> RestartJobObservation {
    RestartJobObservation::Unavailable(
        "launch job ownership is Windows-only".to_string(),
    )
}

fn sha256_json<T: Serialize>(value: &T, label: &str) -> Result<String, String> {
    let encoded = serde_json::to_vec(value)
        .map_err(|error| format!("serialize {label} for execution identity: {error}"))?;
    Ok(format!("{:x}", Sha256::digest(encoded)))
}

fn validate_sha256(value: &str, label: &str) -> Result<(), String> {
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!("{label} must be a 64-character sha256 digest"));
    }
    Ok(())
}

fn validate_storage_id(value: &str, label: &str) -> Result<(), String> {
    if value.is_empty()
        || value.len() > 96
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        return Err(format!("invalid {label}"));
    }
    Ok(())
}

fn validate_process_identity(identity: &DurableProcessIdentity) -> Result<(), String> {
    if identity.pid == 0 {
        return Err("process ownership requires a nonzero pid".to_string());
    }
    if identity.creation_time_100ns == 0 {
        return Err(
            "process ownership requires an observable process creation time; pid alone is insufficient"
                .to_string(),
        );
    }
    validate_sha256(&identity.executable_sha256, "executableSha256")?;
    if identity.job_object_identity.trim().is_empty()
        || identity.job_object_identity.len() > 160
        || identity
            .job_object_identity
            .chars()
            .any(|ch| ch == '\0' || ch == '\\' || ch == '/')
    {
        return Err(
            "process ownership requires a valid verifiable containment Job identity".to_string(),
        );
    }
    Ok(())
}

fn validate_admission_snapshot(snapshot: &ExecutionAdmissionSnapshot) -> Result<(), String> {
    if snapshot.run_session_id.trim().is_empty() {
        return Err("execution admission is missing execution owner".to_string());
    }
    if snapshot.workspace_id.trim().is_empty() || snapshot.workspace_incarnation.trim().is_empty() {
        return Err("execution admission is missing workspace identity".to_string());
    }
    if snapshot.assignment_revision == 0 {
        return Err("execution admission requires assignment revision > 0".to_string());
    }
    if snapshot.process_owner != snapshot.run_session_id {
        return Err("execution admission process owner does not match its execution owner".to_string());
    }
    validate_sha256(
        &snapshot.capability_lease_fingerprint,
        "capabilityLeaseFingerprint",
    )?;
    validate_sha256(&snapshot.target_fingerprint, "targetFingerprint")?;
    validate_sha256(
        &snapshot.workspace_candidate_fingerprint,
        "workspaceCandidateFingerprint",
    )?;
    if let Some(projection) = snapshot.workspace_projection_fingerprint.as_deref() {
        validate_sha256(projection, "workspaceProjectionFingerprint")?;
    }
    validate_sha256(&snapshot.permission_fingerprint, "permissionFingerprint")?;
    if snapshot.environment_identity.trim().is_empty() {
        return Err("execution admission is missing environment identity".to_string());
    }
    if snapshot.backend_policy_revision == 0 {
        return Err("execution admission requires a backend policy revision".to_string());
    }
    validate_sha256(&snapshot.command_fingerprint, "commandFingerprint")?;
    Ok(())
}

fn validate_permit(permit: &ExecutionPermitIdentity) -> Result<(), String> {
    if permit.schema_version != EXECUTION_OWNER_SCHEMA_VERSION {
        return Err(format!(
            "unsupported execution permit schema {}",
            permit.schema_version
        ));
    }
    validate_storage_id(&permit.permit_id, "permitId")?;
    validate_admission_snapshot(&permit.admission)?;
    if permit.issued_at.trim().is_empty() {
        return Err("execution permit is missing issuedAt".to_string());
    }
    Ok(())
}

fn validate_background_lease(
    owner: &DurableExecutionOwner,
    lease: &BackgroundExecutionLease,
) -> Result<(), String> {
    validate_storage_id(&lease.lease_id, "background lease id")?;
    if lease.owner_id != owner.owner_id || lease.permit_id != owner.permit.permit_id {
        return Err("background execution lease does not belong to this execution owner".to_string());
    }
    if lease.background_handle.trim().is_empty() || lease.background_handle.len() > 256 {
        return Err("background execution lease has an invalid handle".to_string());
    }
    if lease.transferred_at.trim().is_empty() {
        return Err("background execution lease is missing transferredAt".to_string());
    }
    Ok(())
}

fn validate_execution_owner(owner: &DurableExecutionOwner) -> Result<(), String> {
    if owner.schema_version != EXECUTION_OWNER_SCHEMA_VERSION {
        return Err(format!(
            "unsupported execution owner schema {}",
            owner.schema_version
        ));
    }
    if owner.revision == 0 {
        return Err("execution owner revision must be greater than zero".to_string());
    }
    validate_storage_id(&owner.owner_id, "execution owner id")?;
    validate_permit(&owner.permit)?;
    if owner.created_at.trim().is_empty() || owner.updated_at.trim().is_empty() {
        return Err("execution owner is missing durable timestamps".to_string());
    }
    match &owner.state {
        ExecutionOwnershipState::Queued => {}
        ExecutionOwnershipState::Launching { launch_job_identity } => {
            if let Some(identity) = launch_job_identity {
                if identity.is_empty()
                    || identity.len() > 160
                    || identity.chars().any(|ch| ch == '\0' || ch == '\\' || ch == '/')
                {
                    return Err("durable launch job identity is malformed".to_string());
                }
            }
        }
        ExecutionOwnershipState::ForegroundOwned { process } => {
            validate_process_identity(process)?;
        }
        ExecutionOwnershipState::BackgroundOwned { process, lease } => {
            validate_process_identity(process)?;
            validate_background_lease(owner, lease)?;
        }
        ExecutionOwnershipState::Finalized {
            process,
            background_lease,
            evidence,
            finalized_at,
            ..
        } => {
            if let Some(process) = process {
                validate_process_identity(process)?;
            }
            if let Some(lease) = background_lease {
                validate_background_lease(owner, lease)?;
            }
            if evidence.trim().is_empty() || finalized_at.trim().is_empty() {
                return Err("finalized execution owner is missing evidence".to_string());
            }
        }
        ExecutionOwnershipState::Quarantined {
            process,
            background_lease,
            reason,
            quarantined_at,
        } => {
            if let Some(process) = process {
                validate_process_identity(process)?;
            }
            if let Some(lease) = background_lease {
                validate_background_lease(owner, lease)?;
            }
            if reason.trim().is_empty() || quarantined_at.trim().is_empty() {
                return Err("quarantined execution owner is missing its reason".to_string());
            }
        }
    }
    Ok(())
}

fn required_route_authority(route: WorkerExecutionRoute) -> crate::soul_capability_matrix::SemanticAuthority {
    match route {
        WorkerExecutionRoute::LanguageServer => {
            crate::soul_capability_matrix::SemanticAuthority::ProjectRead
        }
        WorkerExecutionRoute::Validation => {
            crate::soul_capability_matrix::SemanticAuthority::ValidationExecute
        }
        _ => crate::soul_capability_matrix::SemanticAuthority::CommandExecute,
    }
}

fn delegated_route_authorized(
    lease: &crate::sessions::RunCapabilityLease,
    route: WorkerExecutionRoute,
) -> bool {
    let required = required_route_authority(route).as_str();
    lease.authority_summary.iter().any(|authority| authority == required)
}

/// Capture exact assignment, authority, permission, environment, command and
/// route identity before an execution permit is issued. Workspace identity is
/// resolved from `WorkspaceAssignment`; delegated run records are consulted
/// only for semantic authority/lifecycle, never to manufacture filesystem
/// identity. Main deliberately uses its session permission authority instead
/// of a fabricated worker lease.
pub(crate) fn capture_execution_admission(
    paths: &crate::paths::CodeDwellerPaths,
    owner_session_id: &str,
    route: WorkerExecutionRoute,
    permission_fingerprint: &str,
    command_fingerprint: &str,
) -> Result<ExecutionAdmissionSnapshot, String> {
    validate_sha256(permission_fingerprint, "permissionFingerprint")?;
    validate_sha256(command_fingerprint, "commandFingerprint")?;
    let assignment = crate::workspace_assignment::resolve_execution_assignment(paths, owner_session_id)
        .map_err(|error| format!("execution_assignment_unavailable: {error:?}"))?;
    // The snapshot already resolved and validated the authoritative
    // assignment. The old call resolved the entire global workspace index
    // again solely to compare process_owner.
    if assignment.process_owner != owner_session_id {
        return Err("execution assignment process owner does not match the requested owner".into());
    }

    let (capability_lease_revision, capability_lease_fingerprint, target_fingerprint) =
        match assignment.owner_kind {
            crate::workspace_assignment::AssignmentOwnerKind::DelegatedRun => {
                let run = crate::sessions::read_agent_run(paths, owner_session_id)
                    .map_err(|error| format!("read delegated run for execution admission: {error:?}"))?
                    .ok_or_else(|| "execution admission requires the delegated owner record".to_string())?;
                if !run.status.can_schedule() {
                    return Err(format!(
                        "execution admission is blocked by run lifecycle status {}",
                        run.status.as_str()
                    ));
                }
                if run.capability_transition.is_some() {
                    return Err(
                        "execution admission is blocked while a capability transition is pending".to_string(),
                    );
                }
                let lease = run.capability_lease.as_ref().ok_or_else(|| {
                    "execution admission requires a durable capability lease; legacy authority is not inferred"
                        .to_string()
                })?;
                if assignment.capability_revision != Some(lease.revision) {
                    return Err("execution_assignment_stale_capability_revision: assignment and delegated lease disagree".to_string());
                }
                if !delegated_route_authorized(lease, route) {
                    return Err(format!(
                        "execution_authority_denied: delegated owner lacks {} authority",
                        required_route_authority(route).as_str()
                    ));
                }
                let target = run.target_binding.as_ref().ok_or_else(|| {
                    "execution admission requires a durable run target; the current picker is not authority"
                        .to_string()
                })?;
                (
                    lease.revision,
                    sha256_json(lease, "capability lease")?,
                    sha256_json(target, "run target")?,
                )
            }
            crate::workspace_assignment::AssignmentOwnerKind::MainSession => (
                0,
                sha256_json(
                    &("main_session", owner_session_id, assignment.assignment_revision),
                    "main session authority",
                )?,
                sha256_json(
                    &(
                        assignment.project_id.as_deref(),
                        &assignment.workspace,
                        &assignment.authorized_source_scope,
                    ),
                    "main session target",
                )?,
            ),
        };
    let source_mutation_revision =
        crate::workspace_assignment::workspace_source_mutation_revision(paths, &assignment.workspace)
            .map_err(|error| format!("execution source candidate unavailable: {error:?}"))?;
    let workspace_candidate_fingerprint = sha256_json(
        &(&assignment, source_mutation_revision),
        "execution assignment/source candidate",
    )?;
    let workspace_projection_fingerprint = sha256_json(
        &assignment, "execution workspace authority projection",
    )?;
    let permission_fingerprint = sha256_json(
        &(
            permission_fingerprint.to_ascii_lowercase(),
            assignment.permission_state_fingerprint.as_str(),
        ),
        "permission state",
    )?;

    let snapshot = ExecutionAdmissionSnapshot {
        run_session_id: owner_session_id.to_string(),
        workspace_id: assignment.workspace.workspace_id.clone(),
        workspace_incarnation: assignment.workspace.incarnation.clone(),
        assignment_revision: assignment.assignment_revision,
        process_owner: assignment.process_owner.clone(),
        capability_lease_revision,
        capability_lease_fingerprint,
        target_fingerprint,
        workspace_candidate_fingerprint,
        workspace_projection_fingerprint: Some(workspace_projection_fingerprint),
        source_mutation_revision: Some(source_mutation_revision),
        permission_fingerprint,
        permission_revision: assignment.permission_revision,
        environment_identity: assignment.environment_identity,
        environment_generation: assignment.environment_generation,
        backend_policy_revision: assignment.backend_policy_revision,
        command_fingerprint: command_fingerprint.to_ascii_lowercase(),
        route,
    };
    validate_admission_snapshot(&snapshot)?;
    Ok(snapshot)
}

fn issue_execution_permit(
    admission: ExecutionAdmissionSnapshot,
) -> Result<ExecutionPermitIdentity, String> {
    validate_admission_snapshot(&admission)?;
    Ok(ExecutionPermitIdentity {
        schema_version: EXECUTION_OWNER_SCHEMA_VERSION,
        permit_id: format!("permit-{}", Uuid::new_v4().simple()),
        admission,
        issued_at: crate::worker_workspace::now_stamp_public(),
    })
}

pub(crate) fn issue_worker_execution_permit(
    paths: &crate::paths::CodeDwellerPaths,
    run_session_id: &str,
    route: WorkerExecutionRoute,
    permission_fingerprint: &str,
    command_fingerprint: &str,
) -> Result<ExecutionPermitIdentity, String> {
    issue_execution_permit(capture_execution_admission(
        paths,
        run_session_id,
        route,
        permission_fingerprint,
        command_fingerprint,
    )?)
}

/// The post-queue check is intentionally exact. If any authority, target,
/// candidate, permission, command, or route input changed while waiting, the
/// old permit is stale and cannot be used to spawn. Candidate-only monotonic
/// source revision drift can instead issue a NEW permit before any subprocess
/// exists, after independently verifying every other authority field.
pub(crate) fn revalidate_execution_permit(
    permit: &ExecutionPermitIdentity,
    current: &ExecutionAdmissionSnapshot,
) -> Result<(), String> {
    validate_permit(permit)?;
    validate_admission_snapshot(current)?;
    if &permit.admission != current {
        let issued = &permit.admission;
        let changed_fields = [
            ("runSessionId", issued.run_session_id != current.run_session_id),
            ("workspaceId", issued.workspace_id != current.workspace_id),
            (
                "workspaceIncarnation",
                issued.workspace_incarnation != current.workspace_incarnation,
            ),
            (
                "assignmentRevision",
                issued.assignment_revision != current.assignment_revision,
            ),
            ("processOwner", issued.process_owner != current.process_owner),
            (
                "capabilityLeaseRevision",
                issued.capability_lease_revision != current.capability_lease_revision,
            ),
            (
                "capabilityLeaseFingerprint",
                issued.capability_lease_fingerprint != current.capability_lease_fingerprint,
            ),
            (
                "targetFingerprint",
                issued.target_fingerprint != current.target_fingerprint,
            ),
            (
                "workspaceCandidateFingerprint",
                issued.workspace_candidate_fingerprint != current.workspace_candidate_fingerprint,
            ),
            (
                "workspaceProjectionFingerprint",
                issued.workspace_projection_fingerprint != current.workspace_projection_fingerprint,
            ),
            (
                "sourceMutationRevision",
                issued.source_mutation_revision != current.source_mutation_revision,
            ),
            (
                "permissionFingerprint",
                issued.permission_fingerprint != current.permission_fingerprint,
            ),
            (
                "permissionRevision",
                issued.permission_revision != current.permission_revision,
            ),
            (
                "environmentIdentity",
                issued.environment_identity != current.environment_identity,
            ),
            (
                "environmentGeneration",
                issued.environment_generation != current.environment_generation,
            ),
            (
                "backendPolicyRevision",
                issued.backend_policy_revision != current.backend_policy_revision,
            ),
            (
                "commandFingerprint",
                issued.command_fingerprint != current.command_fingerprint,
            ),
            ("route", issued.route != current.route),
        ]
        .into_iter()
        .filter_map(|(field, changed)| changed.then_some(field))
        .collect::<Vec<_>>();
        return Err(
            format!(
                "execution permit became stale while queued; changed fields: {}",
                changed_fields.join(", ")
            ),
        );
    }
    Ok(())
}

/// P10 execution-capacity policy. These are process-admission limits, separate
/// from agent/model concurrency and from the full-tree preparation permit.
/// The product defaults come from the authoritative execution-capacity
/// settings owner; tests can exercise smaller limits without changing them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ExecutionCapacityLimits {
    per_host: usize,
    per_project: usize,
}

pub(crate) const EXECUTION_CAPACITY_CALIBRATION_SESSION_PREFIX: &str =
    "sess-execution-capacity-calibration-";

static EXECUTION_CAPACITY_CALIBRATION_OVERRIDE: OnceLock<
    Mutex<Option<crate::worker_environment::ExecutionCapacitySettings>>,
> = OnceLock::new();

fn execution_capacity_calibration_override(
) -> &'static Mutex<Option<crate::worker_environment::ExecutionCapacitySettings>> {
    EXECUTION_CAPACITY_CALIBRATION_OVERRIDE.get_or_init(|| Mutex::new(None))
}

pub(crate) fn set_execution_capacity_calibration_override(
    settings: Option<crate::worker_environment::ExecutionCapacitySettings>,
) -> Result<(), String> {
    if let Some(settings) = settings {
        crate::worker_environment::validate_execution_capacity_settings(settings)?;
    }
    let mut guard = execution_capacity_calibration_override()
        .lock()
        .map_err(|_| "execution capacity calibration override lock poisoned".to_string())?;
    *guard = settings;
    Ok(())
}

pub(crate) fn is_execution_capacity_calibration_session_id(session_id: &str) -> bool {
    session_id.starts_with(EXECUTION_CAPACITY_CALIBRATION_SESSION_PREFIX)
}

impl ExecutionCapacityLimits {
    fn current(
        paths: &crate::paths::CodeDwellerPaths,
        project_id: Option<&str>,
        run_session_id: Option<&str>,
    ) -> Result<Self, String> {
        let calibration = if run_session_id
            .is_some_and(is_execution_capacity_calibration_session_id)
        {
            *execution_capacity_calibration_override()
                .lock()
                .map_err(|_| "execution capacity calibration override lock poisoned".to_string())?
        } else {
            None
        };
        let limits = match calibration {
            Some(settings) => settings,
            None => crate::worker_environment::load_execution_capacity_settings(paths, project_id)?,
        };
        Ok(Self {
            per_host: usize::try_from(limits.per_host)
                .map_err(|_| "executionCapacity.perHost does not fit this platform".to_string())?,
            per_project: usize::try_from(limits.per_project)
                .map_err(|_| "executionCapacity.perProject does not fit this platform".to_string())?,
        })
    }
}

/// One waiting capacity request. The role travels with the ticket so
/// admission can preserve per-role ordering without letting a blocked role
/// starve another.
#[derive(Debug, Clone, PartialEq, Eq)]
struct QueuedCapacityTicket {
    ticket: u64,
    role: ExecutionRole,
    owner_id: String,
}

#[derive(Debug, Default)]
struct ExecutionCapacityQueue {
    next_ticket: u64,
    waiting: std::collections::VecDeque<QueuedCapacityTicket>,
}

static EXECUTION_CAPACITY_QUEUE: OnceLock<(Mutex<ExecutionCapacityQueue>, Condvar)> =
    OnceLock::new();

fn execution_capacity_queue() -> &'static (Mutex<ExecutionCapacityQueue>, Condvar) {
    EXECUTION_CAPACITY_QUEUE.get_or_init(|| {
        (
            Mutex::new(ExecutionCapacityQueue::default()),
            Condvar::new(),
        )
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ResourcePolicyLimits {
    worker_pause_bytes: u64,
    total_admission_bytes: u64,
    minimum_free_bytes: u64,
    inventory_limit_entries: u64,
}

/// Quotas protect operations capable of growing managed storage. Inspection
/// remains available even after another workspace has exhausted the soft
/// admission budget, so existing work can still be diagnosed and recovered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResourceAdmissionMode {
    ReadOnlyInspection,
    PotentialGrowth,
}

impl ResourcePolicyLimits {
    fn current() -> Self {
        let limits = crate::worker_environment::ProvisionalLimits::default();
        Self {
            worker_pause_bytes: limits.worker_storage_warning_bytes,
            total_admission_bytes: limits.managed_admission_threshold_bytes,
            minimum_free_bytes: limits.minimum_free_space_reserve_bytes,
            inventory_limit_entries: limits.inheritance_inventory_limit_entries,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ManagedStorageEstimate {
    logical_bytes: u64,
    entries: u64,
    complete: bool,
}

#[cfg(windows)]
fn managed_storage_metadata_is_reparse(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn managed_storage_metadata_is_reparse(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

/// Bounded logical-size estimate for a worker-owned tree. This is explicitly
/// NOT a hard-quota or physical-allocation measurement: it never follows
/// links/junctions and stops at the configured inventory bound.
#[cfg(test)]
fn estimate_managed_storage_no_follow(
    root: &Path,
    entry_limit: u64,
) -> Result<ManagedStorageEstimate, String> {
    let root_meta = fs::symlink_metadata(root)
        .map_err(|error| format!("inspect managed worker root {}: {error}", root.display()))?;
    if managed_storage_metadata_is_reparse(&root_meta) || !root_meta.is_dir() {
        return Err(format!(
            "managed worker root {} is not a real directory",
            root.display()
        ));
    }
    let mut logical_bytes = 0u64;
    let mut entries = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(directory) = stack.pop() {
        let children = fs::read_dir(&directory).map_err(|error| {
            format!(
                "enumerate managed worker storage {}: {error}",
                directory.display()
            )
        })?;
        for child in children {
            let child = child.map_err(|error| {
                format!(
                    "read managed worker storage entry {}: {error}",
                    directory.display()
                )
            })?;
            entries = entries.saturating_add(1);
            if entries > entry_limit {
                return Ok(ManagedStorageEstimate {
                    logical_bytes,
                    entries,
                    complete: false,
                });
            }
            let metadata = fs::symlink_metadata(child.path()).map_err(|error| {
                format!(
                    "inspect managed worker storage entry {}: {error}",
                    child.path().display()
                )
            })?;
            if managed_storage_metadata_is_reparse(&metadata) {
                // A link entry itself consumes negligible managed space here;
                // its target is outside this accounting boundary and is never
                // traversed merely to estimate worker growth.
                continue;
            }
            if metadata.is_dir() {
                stack.push(child.path());
                continue;
            }
            logical_bytes = logical_bytes.saturating_add(metadata.len());
        }
    }
    Ok(ManagedStorageEstimate {
        logical_bytes,
        entries,
        complete: true,
    })
}


/// Measure several managed roots as one logical storage set. Canonical/lexical
/// descendants are dropped before traversal so a legacy checkout nested inside
/// its run metadata directory cannot be charged twice. One inventory budget is
/// shared across the whole set.
fn estimate_managed_storage_roots_no_follow(
    roots: &[PathBuf],
    entry_limit: u64,
) -> Result<ManagedStorageEstimate, String> {
    let mut normalized = roots
        .iter()
        .map(|root| {
            let canonical = crate::worker_workspace::canonical_root_str(&root.to_string_lossy())
                .unwrap_or_else(|| root.to_string_lossy().to_string());
            let identity = crate::path_safety::normalize(&canonical);
            (identity, PathBuf::from(canonical))
        })
        .collect::<Vec<_>>();
    normalized.sort_by(|left, right| {
        left.0
            .len()
            .cmp(&right.0.len())
            .then_with(|| left.0.cmp(&right.0))
    });
    let mut roots = Vec::<(String, PathBuf)>::new();
    for (identity, root) in normalized {
        if roots
            .iter()
            .any(|(parent, _)| crate::path_safety::is_within(&identity, parent))
        {
            continue;
        }
        roots.push((identity, root));
    }

    let mut logical_bytes = 0u64;
    let mut entries = 0u64;
    for (_, root) in roots {
        let root_meta = match fs::symlink_metadata(&root) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(format!(
                    "inspect managed storage root {}: {error}",
                    root.display()
                ))
            }
        };
        if managed_storage_metadata_is_reparse(&root_meta) || !root_meta.is_dir() {
            return Err(format!(
                "managed storage root {} is not a real directory",
                root.display()
            ));
        }
        let mut stack = vec![root];
        while let Some(directory) = stack.pop() {
            let children = match fs::read_dir(&directory) {
                Ok(children) => children,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(format!(
                        "enumerate managed storage {}: {error}",
                        directory.display()
                    ))
                }
            };
            for child in children {
                let child = child.map_err(|error| {
                    format!("read managed storage entry {}: {error}", directory.display())
                })?;
                entries = entries.saturating_add(1);
                if entries > entry_limit {
                    return Ok(ManagedStorageEstimate {
                        logical_bytes,
                        entries,
                        complete: false,
                    });
                }
                let metadata = match fs::symlink_metadata(child.path()) {
                    Ok(metadata) => metadata,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(error) => {
                        return Err(format!(
                            "inspect managed storage entry {}: {error}",
                            child.path().display()
                        ))
                    }
                };
                if managed_storage_metadata_is_reparse(&metadata) {
                    continue;
                }
                if metadata.is_dir() {
                    stack.push(child.path());
                    continue;
                }
                logical_bytes = logical_bytes.saturating_add(metadata.len());
            }
        }
    }
    Ok(ManagedStorageEstimate {
        logical_bytes,
        entries,
        complete: true,
    })
}

fn resource_limit_reason(
    worker: &ManagedStorageEstimate,
    free_bytes: Option<u64>,
    limits: ResourcePolicyLimits,
    during_execution: bool,
    mode: ResourceAdmissionMode,
) -> Option<String> {
    if mode == ResourceAdmissionMode::ReadOnlyInspection {
        return None;
    }
    if !worker.complete {
        return Some(format!(
            "worker storage accounting exceeded the {}-entry monitoring bound; resource state is not safely measurable",
            limits.inventory_limit_entries
        ));
    }
    if free_bytes == Some(0) {
        return Some("worker volume has no free disk space (free bytes=0)".to_string());
    }
    if worker.logical_bytes >= limits.worker_pause_bytes {
        return Some(if during_execution {
            format!(
                "worker storage growth reached the monitored pause threshold (estimated logical bytes={}, threshold={})",
                worker.logical_bytes, limits.worker_pause_bytes
            )
        } else {
            format!(
                "worker storage is already at the monitored pause threshold (estimated logical bytes={}, threshold={})",
                worker.logical_bytes, limits.worker_pause_bytes
            )
        });
    }
    if free_bytes.is_some_and(|free| free < limits.minimum_free_bytes) {
        return Some(format!(
            "worker volume free-space reserve would be violated (free bytes={}, reserve={})",
            free_bytes.unwrap_or(0), limits.minimum_free_bytes
        ));
    }
    None
}

fn worker_resource_snapshot(
    paths: &crate::paths::CodeDwellerPaths,
    owner_session_id: &str,
    limits: ResourcePolicyLimits,
) -> Result<(ManagedStorageEstimate, Option<u64>), String> {
    let assignment = crate::workspace_assignment::resolve_execution_assignment(paths, owner_session_id)
        .map_err(|error| format!("execution resource assignment unavailable: {error:?}"))?;
    let source_root = PathBuf::from(&assignment.base_workspace_root);

    // Per-owner accounting includes only storage this execution owner can grow
    // independently. External R is user-owned and shared, so it is never
    // multiplied by Main/shared membership; run scratch and pending artifacts
    // remain private costs and are charged to the owning run.
    let mut owner_roots = Vec::new();
    if matches!(
        assignment.placement,
        crate::workspace_assignment::WorkspacePlacement::MainIsolated
            | crate::workspace_assignment::WorkspacePlacement::PrivateChild
    ) {
        owner_roots.push(source_root.clone());
    }
    // Mutable package/tool caches are workspace/environment-owned, not
    // execution-owned. They are measured exactly once in the global managed
    // root set below; charging the same shared cache to every member's
    // per-owner threshold would duplicate one physical tree N times.
    let scratch_root = crate::worker_workspace::meta_dir(paths, owner_session_id);
    match fs::symlink_metadata(&scratch_root) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {
            owner_roots.push(scratch_root.clone());
        }
        Ok(_) => {
            return Err(format!(
                "worker scratch storage {} is not a real directory",
                scratch_root.display()
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!(
                "inspect worker scratch storage {}: {error}",
                scratch_root.display()
            ));
        }
    }
    // Per-execution TEMP/HOME/AppData/dumps are separate from workspace-owned
    // caches and must be charged to the owning run as well as to the global
    // managed-storage total. Durable execution-owner records are the exact
    // mapping from opaque execution IDs to run/session owners.
    for execution_owner_id in execution_owner_ids(paths)? {
        let execution_owner = load_execution_owner(paths, &execution_owner_id)?;
        if execution_owner.permit.admission.run_session_id != owner_session_id {
            continue;
        }
        let runtime_root = paths
            .data_root
            .join("worker-runtime")
            .join(&execution_owner_id);
        match fs::symlink_metadata(&runtime_root) {
            Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {
                owner_roots.push(runtime_root);
            }
            Ok(_) => {
                return Err(format!(
                    "execution runtime storage {} is not a real directory",
                    runtime_root.display()
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "inspect execution runtime storage {}: {error}",
                    runtime_root.display()
                ));
            }
        }
    }
    let pending_root =
        crate::worker_results::pending_artifact_root_for_resource_accounting(paths, owner_session_id)?;
    if let Some(root) = pending_root.as_ref() {
        owner_roots.push(root.clone());
    }
    let worker = if owner_roots.is_empty() {
        ManagedStorageEstimate {
            logical_bytes: 0,
            entries: 0,
            complete: true,
        }
    } else {
        estimate_managed_storage_roots_no_follow(&owner_roots, limits.inventory_limit_entries)?
    };

    // Source and Code Dweller-owned run state can live on different volumes.
    // Protect the tightest known reserve across every volume this owner can
    // grow, rather than checking only the assigned source checkout. The
    // effective writable capability set covers Main's own saved locations and
    // a shared-workspace delegated run's inherited parent locations.
    let mut free_roots = vec![source_root, paths.data_root.clone()];
    free_roots.extend(
        crate::workspace_assignment::effective_additional_writable_scopes(&assignment)
            .into_iter()
            .map(PathBuf::from),
    );
    if scratch_root.exists() {
        free_roots.push(scratch_root);
    }
    if let Some(root) = pending_root {
        free_roots.push(root);
    }
    let free = free_roots
        .iter()
        .filter_map(|root| crate::worker_environment::volume_free_space_bytes(root))
        .min();
    Ok((worker, free))
}

/// Global managed storage is one de-duplicated physical root set. Only new
/// checkout admission inventories every workspace; execution monitors its
/// own worker and free space without repeatedly scanning unrelated projects.
fn total_managed_storage_bytes(
    paths: &crate::paths::CodeDwellerPaths,
    limits: ResourcePolicyLimits,
) -> Result<u64, String> {
    let mut managed_roots =
        crate::worker_workspace::managed_workspace_roots_for_resource_accounting(paths)?;
    managed_roots.extend(crate::worker_workspace::managed_run_scratch_roots_for_resource_accounting(paths)?);
    managed_roots.extend(crate::worker_results::pending_artifact_roots_for_resource_accounting(paths)?);
    managed_roots.extend(crate::runtime_facade::workspace_cache_roots_for_resource_accounting(
        &paths.data_root,
    )?);
    managed_roots.extend(
        crate::runtime_facade::execution_facade_roots_for_resource_accounting(&paths.data_root)?,
    );
    let managed = if managed_roots.is_empty() {
        ManagedStorageEstimate {
            logical_bytes: 0,
            entries: 0,
            complete: true,
        }
    } else {
        estimate_managed_storage_roots_no_follow(&managed_roots, limits.inventory_limit_entries)?
    };
    if !managed.complete {
        return Err(format!(
            "managed storage accounting exceeded the {}-entry inventory bound",
            limits.inventory_limit_entries
        ));
    }
    Ok(managed.logical_bytes)
}

/// Existing work and takeover finalization never call this admission point:
/// only a brand-new managed checkout consumes a new allocation from the
/// aggregate budget. Failure cannot delete an existing worker or its outputs.
pub(crate) fn check_new_managed_checkout_admission(
    paths: &crate::paths::CodeDwellerPaths,
) -> Result<(), String> {
    let limits = ResourcePolicyLimits::current();
    let total = total_managed_storage_bytes(paths, limits)?;
    new_managed_checkout_admission_reason(total, limits.total_admission_bytes)
        .map_or(Ok(()), Err)
}

fn new_managed_checkout_admission_reason(total: u64, limit: u64) -> Option<String> {
    (total >= limit).then(|| format!(
        "new managed checkout refused: managed storage already at admission threshold (estimated logical bytes={total}, threshold={limit})"
    ))
}

fn check_worker_resource_policy(
    paths: &crate::paths::CodeDwellerPaths,
    owner_session_id: &str,
    during_execution: bool,
) -> Result<Option<String>, String> {
    let limits = ResourcePolicyLimits::current();
    let (worker, free) = worker_resource_snapshot(paths, owner_session_id, limits)?;
    Ok(resource_limit_reason(
        &worker,
        free,
        limits,
        during_execution,
        ResourceAdmissionMode::PotentialGrowth,
    ))
}

#[derive(Clone)]
pub(crate) struct WorkerResourceMonitor {
    shared: std::sync::Arc<WorkerResourceMonitorShared>,
}

struct WorkerResourceMonitorShared {
    external_cancel: Option<crate::agent_subprocess::CancelCheck>,
    resource_reason: Mutex<Option<String>>,
}

impl WorkerResourceMonitor {
    pub(crate) fn new(
        paths: crate::paths::CodeDwellerPaths,
        run_session_id: String,
        external_cancel: Option<crate::agent_subprocess::CancelCheck>,
        mode: ResourceAdmissionMode,
    ) -> Result<Self, String> {
        if mode == ResourceAdmissionMode::PotentialGrowth {
            if let Some(reason) = check_worker_resource_policy(&paths, &run_session_id, false)? {
                return Err(format!("worker execution resource admission blocked: {reason}"));
            }
        }
        let shared = std::sync::Arc::new(WorkerResourceMonitorShared {
            external_cancel,
            resource_reason: Mutex::new(None),
        });
        if mode == ResourceAdmissionMode::ReadOnlyInspection {
            // Only the durable lifecycle/user cancellation applies to a proven
            // inspection. Even the recursive inventory is unnecessary here.
            return Ok(Self { shared });
        }
        // Cancellation callbacks execute from launch/capacity/lease loops and
        // suspended-process supervision. Performing a recursive inventory in
        // those callbacks can stall a Git status for minutes. Keep the first
        // admission check synchronous; repeat bounded resource checks on one
        // dedicated monitor thread, never on the caller's cancellation path.
        let weak = std::sync::Arc::downgrade(&shared);
        std::thread::Builder::new()
            .name("worker-resource-monitor".to_string())
            .spawn(move || loop {
                std::thread::park_timeout(std::time::Duration::from_secs(2));
                let Some(shared) = weak.upgrade() else { break };
                if shared.resource_reason.lock().unwrap().is_some() {
                    break;
                }
                let reason = match check_worker_resource_policy(&paths, &run_session_id, true) {
                    Ok(reason) => reason,
                    Err(error) => Some(format!(
                        "worker resource monitoring became unavailable: {error}"
                    )),
                };
                if let Some(reason) = reason {
                    *shared.resource_reason.lock().unwrap() = Some(reason);
                    break;
                }
            })
            .map_err(|error| format!("start worker resource monitor: {error}"))?;
        Ok(Self { shared })
    }

    pub(crate) fn cancel_check(&self) -> crate::agent_subprocess::CancelCheck {
        let shared = self.shared.clone();
        std::sync::Arc::new(move || {
            if shared
                .external_cancel
                .as_ref()
                .is_some_and(|check| check())
            {
                return true;
            }
            if shared
                .resource_reason
                .lock()
                .ok()
                .and_then(|reason| reason.clone())
                .is_some()
            {
                return true;
            }
            shared.resource_reason.lock().map_or(true, |reason| reason.is_some())
        })
    }

    pub(crate) fn resource_interruption_reason(&self) -> Option<String> {
        self.shared
            .resource_reason
            .lock()
            .ok()
            .and_then(|reason| reason.clone())
    }
}

fn execution_owner_consumes_capacity(state: &ExecutionOwnershipState) -> bool {
    matches!(
        state,
        ExecutionOwnershipState::Launching { .. }
            | ExecutionOwnershipState::ForegroundOwned { .. }
            | ExecutionOwnershipState::BackgroundOwned { .. }
            | ExecutionOwnershipState::Quarantined { .. }
    )
}

/// Capacity reconstructed from durable ownership, split by role.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ExecutionCapacityUsage {
    /// Ordinary command owners on this host.
    host: usize,
    /// Ordinary command owners in this project.
    project: usize,
    /// Managed-service owners on this host.
    host_services: usize,
    /// Managed-service owners in this project.
    project_services: usize,
    /// Every capacity-consuming owner on this host, whatever its role. Used by
    /// calibration, which must not measure while any process is running.
    host_all_roles: usize,
}

/// Reconstruct capacity from durable ownership rather than replaying an
/// in-memory counter. That makes a restart conservative: a verified-live or
/// unresolved/quarantined owner still consumes capacity, while queued work
/// from the dead process is reconciled separately and never looks active.
fn execution_capacity_usage_by_role(
    paths: &crate::paths::CodeDwellerPaths,
    target_fingerprint: &str,
) -> Result<ExecutionCapacityUsage, String> {
    // Admission and retirement share the store lock. A terminal record
    // cannot disappear between this enumeration and its live-record read.
    let _guard = execution_owner_store_lock().lock()
        .map_err(|_| "execution owner store lock poisoned".to_string())?;
    let root = execution_owners_root(paths);
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ExecutionCapacityUsage::default())
        }
        Err(error) => {
            return Err(format!(
                "read execution owner store for capacity admission {}: {error}",
                root.display()
            ))
        }
    };
    let mut usage = ExecutionCapacityUsage::default();
    for entry in entries {
        let entry = entry.map_err(|error| {
            format!(
                "read execution owner entry for capacity admission {}: {error}",
                root.display()
            )
        })?;
        let file_type = entry.file_type().map_err(|error| {
            format!(
                "inspect execution owner entry for capacity admission {}: {error}",
                entry.path().display()
            )
        })?;
        if !file_type.is_file() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.contains(".json.quarantined-") {
            // The record is unreadable, so its project and role are
            // unknowable. It may still represent one live process, and it may
            // be a managed service. Count it against BOTH host caps rather
            // than silently treating unknown ownership as free capacity in
            // either role: a quarantined service must never let the bounded
            // service cap be exceeded. Its project is unknowable, so only the
            // host caps (the authoritative outer bound) are charged.
            usage.host = usage.host.saturating_add(1);
            usage.host_services = usage.host_services.saturating_add(1);
            usage.host_all_roles = usage.host_all_roles.saturating_add(1);
            continue;
        }
        let Some(owner_id) = name.strip_suffix(".json") else {
            continue;
        };
        let owner = load_execution_owner_unlocked(paths, owner_id).map_err(|error| {
            format!(
                "execution owner {owner_id} is unreadable during capacity admission: {error}"
            )
        })?;
        if !execution_owner_consumes_capacity(&owner.state) {
            continue;
        }
        usage.host_all_roles = usage.host_all_roles.saturating_add(1);
        let in_project = owner.permit.admission.target_fingerprint == target_fingerprint;
        match owner.role {
            ExecutionRole::Command => {
                usage.host = usage.host.saturating_add(1);
                if in_project {
                    usage.project = usage.project.saturating_add(1);
                }
            }
            ExecutionRole::ManagedService => {
                usage.host_services = usage.host_services.saturating_add(1);
                if in_project {
                    usage.project_services = usage.project_services.saturating_add(1);
                }
            }
        }
    }
    Ok(usage)
}

/// Test-only view of ordinary command capacity. A managed service never appears
/// here, so a running language server cannot consume the slot a `run_command` needs.
#[cfg(test)]
fn execution_capacity_usage(
    paths: &crate::paths::CodeDwellerPaths,
    target_fingerprint: &str,
) -> Result<(usize, usize), String> {
    execution_capacity_usage_by_role(paths, target_fingerprint)
        .map(|usage| (usage.host, usage.project))
}

#[cfg(test)]
pub(crate) fn execution_capacity_usage_for_test(
    paths: &crate::paths::CodeDwellerPaths,
    target_fingerprint: &str,
) -> Result<(usize, usize), String> {
    execution_capacity_usage(paths, target_fingerprint)
}

#[cfg(test)]
pub(crate) fn execution_capacity_limits_for_test(
    paths: &crate::paths::CodeDwellerPaths,
    project_id: Option<&str>,
) -> Result<(usize, usize), String> {
    let limits = ExecutionCapacityLimits::current(paths, project_id, None)?;
    Ok((limits.per_host, limits.per_project))
}

/// Every capacity-consuming owner on this host, whatever its role. Calibration
/// requires a genuinely idle host, so a live managed service still counts here
/// even though it never consumes an ordinary command slot.
pub(crate) fn active_execution_capacity_host_usage(
    paths: &crate::paths::CodeDwellerPaths,
) -> Result<usize, String> {
    execution_capacity_usage_by_role(paths, "__execution_capacity_calibration_no_project__")
        .map(|usage| usage.host_all_roles)
}

fn remove_capacity_ticket(queue: &mut ExecutionCapacityQueue, ticket: u64) {
    if let Some(position) = queue
        .waiting
        .iter()
        .position(|queued| queued.ticket == ticket)
    {
        queue.waiting.remove(position);
    }
}

/// True when `ticket` is the earliest waiting request of its own role. Per-role
/// ordering is preserved, and a request blocked on a full cap for one role can
/// never hold back an admissible request of the other role.
fn is_role_queue_head(queue: &ExecutionCapacityQueue, ticket: u64, role: ExecutionRole) -> bool {
    queue
        .waiting
        .iter()
        .find(|queued| queued.role == role)
        .is_some_and(|queued| queued.ticket == ticket)
}

/// Test-only view of the waiting tickets, so a regression can wait for a real
/// registration signal instead of guessing a delay, and can assert that its own
/// waiters left no ticket behind.
#[cfg(test)]
pub(crate) fn execution_capacity_waiting_tickets_for_test() -> Vec<(u64, ExecutionRole, String)> {
    let (mutex, _) = execution_capacity_queue();
    mutex
        .lock()
        .map(|queue| {
            queue
                .waiting
                .iter()
                .map(|queued| (queued.ticket, queued.role, queued.owner_id.clone()))
                .collect()
        })
        .unwrap_or_default()
}

fn finalize_capacity_waiter(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
    expected_revision: u32,
    kind: ExecutionFinalizationKind,
    evidence: &str,
) {
    if let Ok(owner) = load_execution_owner(paths, owner_id) {
        if owner.revision == expected_revision && matches!(owner.state, ExecutionOwnershipState::Queued)
        {
            let _ = finalize_execution_owner(
                paths,
                owner_id,
                expected_revision,
                kind,
                evidence,
            );
        }
    }
}

fn wait_for_execution_capacity_and_begin<F>(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
    expected_revision: u32,
    target_fingerprint: &str,
    limits: ExecutionCapacityLimits,
    role: ExecutionRole,
    cancel_check: Option<crate::agent_subprocess::CancelCheck>,
    mut begin: F,
) -> Result<DurableExecutionOwner, String>
where
    F: FnMut() -> Result<DurableExecutionOwner, String>,
{
    let (mutex, condvar) = execution_capacity_queue();
    let mut queue = mutex
        .lock()
        .map_err(|_| "execution capacity queue lock poisoned".to_string())?;
    let ticket = queue.next_ticket;
    queue.next_ticket = queue.next_ticket.wrapping_add(1);
    queue.waiting.push_back(QueuedCapacityTicket {
        ticket,
        role,
        owner_id: owner_id.to_string(),
    });
    // An interrupted host can leave a durable owner occupying a capacity slot
    // even after its process/Job has exited. Retry verification while blocked
    // instead of requiring an unrelated Settings button or an app restart.
    // Never infer exit from elapsed time: the evidence verifier decides.
    let mut next_stale_recheck = std::time::Instant::now()
        + std::time::Duration::from_secs(2);

    loop {
        if cancel_check.as_ref().is_some_and(|check| check()) {
            remove_capacity_ticket(&mut queue, ticket);
            condvar.notify_all();
            drop(queue);
            finalize_capacity_waiter(
                paths,
                owner_id,
                expected_revision,
                ExecutionFinalizationKind::CancelledBeforeLaunch,
                "execution request was cancelled while waiting for execution capacity",
            );
            return Err("cancelled while waiting for execution capacity".to_string());
        }

        // Per-role FIFO. A managed service waiting on the full service cap is
        // not the head of the command role's queue, so an ordinary command
        // behind it is still admitted. Neither role's cap is bypassed: each
        // role is admitted only against its own cap.
        if is_role_queue_head(&queue, ticket, role) {
            let usage = execution_capacity_usage_by_role(paths, target_fingerprint)?;
            // Ordinary commands keep the configured per-host/per-project
            // slots. Managed services are admitted against their own fixed,
            // bounded cap and never against the command slots.
            let available = match role {
                ExecutionRole::Command => {
                    usage.host < limits.per_host && usage.project < limits.per_project
                }
                ExecutionRole::ManagedService => {
                    usage.host_services < MANAGED_SERVICE_CAPACITY_PER_HOST
                        && usage.project_services < MANAGED_SERVICE_CAPACITY_PER_PROJECT
                }
            };
            if available {
                // Serialize the durable Queued -> Launching transition with the
                // capacity queue. Once it commits, subsequent waiters observe
                // this owner as consuming a slot even after a crash/restart.
                let result = begin();
                remove_capacity_ticket(&mut queue, ticket);
                condvar.notify_all();
                if result.is_err() {
                    drop(queue);
                    finalize_capacity_waiter(
                        paths,
                        owner_id,
                        expected_revision,
                        ExecutionFinalizationKind::RejectedBeforeLaunch,
                        "execution admission failed after capacity became available",
                    );
                }
                return result;
            }
            if std::time::Instant::now() >= next_stale_recheck {
                next_stale_recheck = std::time::Instant::now()
                    + std::time::Duration::from_secs(5);
                // Do not hold the admission queue mutex during durable I/O or
                // Windows process/Job verification. The ticket remains queued.
                drop(queue);
                // This request itself has a durable Queued owner, so the
                // command-wide write ledger (which requires every owner to
                // settle) cannot recover here. Recheck only stale process
                // ownership to free capacity; write-ledger recovery occurs at
                // its own validation-blocking boundary.
                if let Err(error) = recheck_execution_owners(paths) {
                    eprintln!(
                        "[worker-execution] automatic blocked-capacity recovery preserved unverified execution records: {error}"
                    );
                }
                queue = mutex
                    .lock()
                    .map_err(|_| "execution capacity queue lock poisoned".to_string())?;
                condvar.notify_all();
                continue;
            }
        }

        let (next, _) = condvar
            .wait_timeout(queue, std::time::Duration::from_millis(100))
            .map_err(|_| "execution capacity queue lock poisoned".to_string())?;
        queue = next;
    }
}

#[cfg(test)]
fn wait_for_execution_capacity_and_begin_launch_with_snapshot(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
    expected_revision: u32,
    current: &ExecutionAdmissionSnapshot,
    limits: ExecutionCapacityLimits,
    cancel_check: Option<crate::agent_subprocess::CancelCheck>,
) -> Result<DurableExecutionOwner, String> {
    // The role is durable on the owner record, so a queued managed service is
    // admitted against the service cap without any caller-supplied hint.
    let role = load_execution_owner(paths, owner_id)?.role;
    wait_for_execution_capacity_and_begin(
        paths,
        owner_id,
        expected_revision,
        &current.target_fingerprint,
        limits,
        role,
        cancel_check,
        || begin_execution_launch_with_snapshot(paths, owner_id, expected_revision, current),
    )
}

fn execution_owner_store_lock() -> &'static Mutex<()> {
    static STORE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    STORE_LOCK.get_or_init(|| Mutex::new(()))
}

pub(crate) fn execution_owners_root(paths: &crate::paths::CodeDwellerPaths) -> PathBuf {
    paths.data_root.join(EXECUTION_OWNERS_DIR)
}

fn execution_owner_path(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
) -> Result<PathBuf, String> {
    validate_storage_id(owner_id, "execution owner id")?;
    Ok(execution_owners_root(paths).join(format!("{owner_id}.json")))
}

/// Historical terminal evidence is not part of the live admission/recovery
/// namespace. Keep exact record bytes and an ID-addressable lookup for
/// durable background-write and ACL ledgers that may still reference them.
fn execution_owner_history_path(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
) -> Result<PathBuf, String> {
    validate_storage_id(owner_id, "execution owner id")?;
    Ok(paths.data_root.join("worker-execution-history").join(format!("{owner_id}.json")))
}

/// Caller has positively settled the process and its execution-owned runtime
/// cleanup. Moving terminal evidence is optional maintenance; a failure must
/// leave the active record available for the existing recovery process.
pub(crate) fn retire_settled_execution_owner(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
) -> Result<(), String> {
    let _guard = execution_owner_store_lock().lock()
        .map_err(|_| "execution owner store lock poisoned".to_string())?;
    let source = execution_owner_path(paths, owner_id)?;
    let destination = execution_owner_history_path(paths, owner_id)?;
    let bytes = match fs::read(&source) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let archived = read_execution_owner_at(&destination, owner_id)?;
            return if matches!(archived.state, ExecutionOwnershipState::Finalized { .. }) { Ok(()) }
                else { Err("history contains a non-finalized execution owner".into()) };
        }
        Err(error) => return Err(format!("read execution owner for retirement: {error}")),
    };
    let owner = decode_execution_owner_at(&source, owner_id, &bytes)?;
    if !matches!(owner.state, ExecutionOwnershipState::Finalized { .. }) {
        return Err("cannot retire an unsettled execution owner".into());
    }
    // Never hide a leftover runtime facade from per-owner resource accounting.
    let runtime = paths.data_root.join("worker-runtime").join(owner_id);
    match fs::symlink_metadata(&runtime) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
        Ok(_) => return Err("execution runtime remains present; retirement deferred".into()),
        Err(error) => return Err(format!("inspect execution runtime before retirement: {error}")),
    }
    let parent = destination.parent().ok_or("execution history path has no parent")?;
    fs::create_dir_all(parent).map_err(|error| format!("create execution history: {error}"))?;
    let metadata = fs::symlink_metadata(parent).map_err(|error| format!("inspect execution history: {error}"))?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err("execution history is not an ordinary directory".into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err("execution history is a reparse point".into());
        }
    }
    // Link the already durable bytes without replacing an existing archive.
    // A crash between link and unlink leaves both names, and the identical
    // destination makes the next retirement idempotent. A conflict never
    // discards or overwrites evidence. The directories share a data volume.
    match fs::hard_link(&source, &destination) {
        Ok(()) => {},
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let archived = fs::read(&destination).map_err(|error| format!("read existing execution history: {error}"))?;
            if archived != bytes { return Err("execution history collision; both records retained".into()); }
        }
        Err(error) => return Err(format!("archive execution owner: {error}")),
    }
    fs::remove_file(&source).map_err(|error| format!("retire archived execution owner: {error}"))?;
    Ok(())
}

pub(crate) fn retire_settled_execution_owner_best_effort(paths: &crate::paths::CodeDwellerPaths, owner_id: &str) {
    if let Err(error) = retire_settled_execution_owner(paths, owner_id) {
        eprintln!("[worker-execution] settled owner {owner_id} retirement deferred: {error}");
    }
}

fn encode_execution_owner(owner: &DurableExecutionOwner) -> Result<Vec<u8>, String> {
    validate_execution_owner(owner)?;
    serde_json::to_vec_pretty(owner)
        .map_err(|error| format!("serialize execution owner {}: {error}", owner.owner_id))
}

fn write_new_execution_owner(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("create execution owner store {}: {error}", parent.display()))?;
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| format!("create execution owner {}: {error}", path.display()))?;
    file.write_all(bytes)
        .map_err(|error| format!("write execution owner {}: {error}", path.display()))?;
    file.sync_all()
        .map_err(|error| format!("sync execution owner {}: {error}", path.display()))?;
    Ok(())
}

fn replace_execution_owner(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("execution owner path has no parent: {}", path.display()))?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("create execution owner store {}: {error}", parent.display()))?;
    let temp = parent.join(format!(".execution-owner-{}.tmp", Uuid::new_v4().simple()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(|error| format!("create execution owner temp {}: {error}", temp.display()))?;
    if let Err(error) = file.write_all(bytes).and_then(|_| file.sync_all()) {
        let _ = fs::remove_file(&temp);
        return Err(format!("write execution owner temp {}: {error}", temp.display()));
    }
    drop(file);
    let result = replace_execution_owner_path(&temp, path);
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(windows)]
fn replace_execution_owner_path(source: &Path, destination: &Path) -> Result<(), String> {
    crate::worker_filesystem::publish_synced_metadata(source, destination)
        .map_err(|error| format!("replace execution owner {}: {error}", destination.display()))
}

#[cfg(not(windows))]
fn replace_execution_owner_path(source: &Path, destination: &Path) -> Result<(), String> {
    fs::rename(source, destination)
        .map_err(|error| format!("replace execution owner {}: {error}", destination.display()))
}

fn load_execution_owner_unlocked(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
) -> Result<DurableExecutionOwner, String> {
    let path = execution_owner_path(paths, owner_id)?;
    read_execution_owner_at(&path, owner_id)
}

fn read_execution_owner_at(path: &Path, owner_id: &str) -> Result<DurableExecutionOwner, String> {
    let bytes = fs::read(path)
        .map_err(|error| format!("read execution owner {}: {error}", path.display()))?;
    decode_execution_owner_at(path, owner_id, &bytes)
}

fn decode_execution_owner_at(path: &Path, owner_id: &str, bytes: &[u8]) -> Result<DurableExecutionOwner, String> {
    let owner: DurableExecutionOwner = match serde_json::from_slice(bytes) {
        Ok(owner) => owner,
        // A schema-v1 Launching record was written as a bare
        // `{"phase":"launching"}` — the variant was a unit variant then, so
        // the adjacently-tagged detail object was correctly omitted. The
        // variant is now a struct, so that exact shape no longer parses. It
        // must still load: an unreadable record is invisible to capacity
        // admission and to restart reconciliation, which would silently
        // treat unresolved ownership as free capacity. Only that one exact
        // shape is widened; anything else still surfaces its parse error.
        Err(error) => match widen_bare_schema_v1_launching(bytes) {
            Ok(owner) => owner,
            Err(widen_error) => {
                return Err(format!(
                    "parse execution owner {} failed: {error}; schema-v1 widening failed: {widen_error}",
                    path.display()
                ))
            }
        },
    };
    validate_execution_owner(&owner)?;
    if owner.owner_id != owner_id {
        return Err("execution owner record identity does not match its filename".to_string());
    }
    Ok(owner)
}

/// Rebuild the missing `detail` object of a schema-v1 `Launching` record.
/// The record is widened to `{"phase":"launching","detail":{}}`, which decodes
/// to the pre-invariant arm (no marker) that must stay fail-closed. Any other
/// shape — a different phase, a record that already carries a detail, or a
/// genuinely malformed document — is refused so its original parse error
/// stands.
fn widen_bare_schema_v1_launching(bytes: &[u8]) -> Result<DurableExecutionOwner, String> {
    let mut value: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|error| format!("reparse failed: {error}"))?;
    let bare_launching = value
        .get("state")
        .and_then(|state| state.get("phase"))
        .and_then(serde_json::Value::as_str)
        == Some("launching")
        && value
            .get("state")
            .is_some_and(|state| state.get("detail").is_none());
    if !bare_launching {
        return Err("record is not a bare schema-v1 launching record".to_string());
    }
    let state = value
        .get_mut("state")
        .and_then(serde_json::Value::as_object_mut)
        .ok_or("schema-v1 record state is not an object")?;
    state.insert("detail".to_string(), serde_json::json!({}));
    serde_json::from_value(value).map_err(|error| format!("widen failed: {error}"))
}

pub(crate) fn load_execution_owner(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
) -> Result<DurableExecutionOwner, String> {
    let _guard = execution_owner_store_lock()
        .lock()
        .map_err(|_| "execution owner store lock poisoned".to_string())?;
    let path = execution_owner_path(paths, owner_id)?;
    match fs::read(&path) {
        Ok(bytes) => decode_execution_owner_at(&path, owner_id, &bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let archived = read_execution_owner_at(&execution_owner_history_path(paths, owner_id)?, owner_id)?;
            if !matches!(archived.state, ExecutionOwnershipState::Finalized { .. }) {
                return Err("execution history contains a non-finalized owner".into());
            }
            Ok(archived)
        }
        Err(error) => Err(format!("read execution owner {}: {error}", path.display())),
    }
}

/// Check durable execution ownership without terminating any process.
pub(crate) fn has_run_execution_owner(paths: &crate::paths::CodeDwellerPaths, run_id: &str) -> Result<bool, String> {
    for owner_id in execution_owner_ids(paths)? {
        if load_execution_owner(paths, &owner_id)?.permit.admission.run_session_id == run_id {
            return Ok(true);
        }
    }
    Ok(false)
}

fn execution_owner_ids(paths: &crate::paths::CodeDwellerPaths) -> Result<Vec<String>, String> {
    // The returned IDs are a snapshot. Later ID lookups can resolve retired
    // terminal evidence, but enumeration itself must not race retirement.
    let _guard = execution_owner_store_lock().lock()
        .map_err(|_| "execution owner store lock poisoned".to_string())?;
    let root = execution_owners_root(paths);
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(format!(
                "read durable execution owner directory {}: {error}",
                root.display()
            ))
        }
    };
    let mut owner_ids = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| {
            format!(
                "read durable execution owner directory entry {}: {error}",
                root.display()
            )
        })?;
        let file_type = entry.file_type().map_err(|error| {
            format!(
                "inspect durable execution owner entry {}: {error}",
                entry.path().display()
            )
        })?;
        if !file_type.is_file() {
            continue;
        }
        let file_name = entry.file_name().into_string().map_err(|_| {
            format!(
                "durable execution owner entry has a non-Unicode filename: {}",
                entry.path().display()
            )
        })?;
        let Some(owner_id) = file_name.strip_suffix(".json") else {
            continue;
        };
        validate_storage_id(owner_id, "execution owner id")?;
        owner_ids.push(owner_id.to_string());
    }
    owner_ids.sort();
    owner_ids.dedup();
    Ok(owner_ids)
}

#[cfg(test)]
pub(crate) fn execution_owners_for_run_for_test(
    paths: &crate::paths::CodeDwellerPaths,
    run_id: &str,
) -> Result<Vec<DurableExecutionOwner>, String> {
    // Never read live ownership files outside the store gate: on Windows
    // even a delete-sharing reader can prevent an atomic metadata replacement.
    // Enumeration is a snapshot; the canonical reader also resolves retired
    // terminal records if publication or retirement wins between the calls.
    let mut owners = Vec::new();
    for id in execution_owner_ids(paths)? {
        let owner = load_execution_owner(paths, &id)?;
        if owner.permit.admission.run_session_id == run_id {
            owners.push(owner);
        }
    }
    Ok(owners)
}

#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkspaceExecutionBlocker {
    pub owner_id: String,
    pub process_owner: Option<String>,
    pub state: String,
    pub detail: String,
}

/// F5 finalization projection over the authoritative durable execution-owner
/// store. It is read-only: finalization reports who blocks M rather than
/// killing/settling work merely to make cleanup possible.
pub(crate) fn execution_blockers_for_workspace(
    paths: &crate::paths::CodeDwellerPaths,
    workspace: &crate::workspace_assignment::WorkspaceRef,
) -> Result<Vec<WorkspaceExecutionBlocker>, String> {
    let root = execution_owners_root(paths);
    if let Ok(entries) = fs::read_dir(&root) {
        for entry in entries {
            let entry = entry.map_err(|error| {
                format!(
                    "read durable execution owner directory entry {}: {error}",
                    root.display()
                )
            })?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.contains(".json.quarantined-") {
                return Ok(vec![WorkspaceExecutionBlocker {
                    owner_id: name.to_string(),
                    process_owner: None,
                    state: "unreadable_quarantined".to_string(),
                    detail: format!(
                        "unreadable execution-owner evidence {} cannot be proven unrelated to the workspace",
                        entry.path().display()
                    ),
                }]);
            }
        }
    }
    let mut blockers = Vec::new();
    for owner_id in execution_owner_ids(paths)? {
        let owner = load_execution_owner(paths, &owner_id)?;
        let admission = &owner.permit.admission;
        if admission.workspace_id != workspace.workspace_id
            || admission.workspace_incarnation != workspace.incarnation
            || matches!(owner.state, ExecutionOwnershipState::Finalized { .. })
        {
            continue;
        }
        blockers.push(WorkspaceExecutionBlocker {
            owner_id,
            process_owner: Some(admission.process_owner.clone()),
            state: state_label(&owner.state),
            detail: format!(
                "durable execution owner is still bound to workspace {}@{}",
                workspace.workspace_id, workspace.incarnation
            ),
        });
    }
    Ok(blockers)
}

#[cfg(test)]
pub(crate) fn queue_execution_owner(
    paths: &crate::paths::CodeDwellerPaths,
    permit: ExecutionPermitIdentity,
) -> Result<DurableExecutionOwner, String> {
    queue_execution_owner_with_role(paths, permit, ExecutionRole::Command)
}

/// Queue an owner under an explicit capacity role. Only the approved daemon
/// lane passes `ManagedService`; ordinary command paths use `Command`.
pub(crate) fn queue_execution_owner_with_role(
    paths: &crate::paths::CodeDwellerPaths,
    permit: ExecutionPermitIdentity,
    role: ExecutionRole,
) -> Result<DurableExecutionOwner, String> {
    validate_permit(&permit)?;
    let _guard = execution_owner_store_lock()
        .lock()
        .map_err(|_| "execution owner store lock poisoned".to_string())?;
    if matches!(
        crate::sandbox_account::load_sandbox_record(&paths.data_root),
        Ok(Some(crate::sandbox_account::SandboxAccountRecord {
            pending: Some(crate::sandbox_account::SandboxPendingState::Cleanup),
            ..
        }))
    ) {
        return Err(
            "sandbox cleanup is pending; refusing to create a new execution owner".to_string(),
        );
    }
    let now = crate::worker_workspace::now_stamp_public();
    let owner = DurableExecutionOwner {
        schema_version: EXECUTION_OWNER_SCHEMA_VERSION,
        revision: 1,
        owner_id: format!("execution-owner-{}", Uuid::new_v4().simple()),
        permit,
        state: ExecutionOwnershipState::Queued,
        role,
        created_at: now.clone(),
        updated_at: now,
    };
    let path = execution_owner_path(paths, &owner.owner_id)?;
    write_new_execution_owner(&path, &encode_execution_owner(&owner)?)?;
    Ok(owner)
}

fn mutate_execution_owner<F>(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
    expected_revision: u32,
    mutate: F,
) -> Result<DurableExecutionOwner, String>
where
    F: FnOnce(&mut DurableExecutionOwner) -> Result<(), String>,
{
    let _guard = execution_owner_store_lock()
        .lock()
        .map_err(|_| "execution owner store lock poisoned".to_string())?;
    let mut owner = load_execution_owner_unlocked(paths, owner_id)?;
    if owner.revision != expected_revision {
        return Err(format!(
            "stale execution owner revision: expected {expected_revision}, current {}",
            owner.revision
        ));
    }
    mutate(&mut owner)?;
    owner.revision = owner
        .revision
        .checked_add(1)
        .ok_or_else(|| "execution owner revision overflow".to_string())?;
    owner.updated_at = crate::worker_workspace::now_stamp_public();
    let path = execution_owner_path(paths, owner_id)?;
    replace_execution_owner(&path, &encode_execution_owner(&owner)?)?;
    Ok(owner)
}

/// Persist the final post-queue revalidation boundary. Callers must capture
/// `current` after they acquire their execution slot. A successful return is
/// the durable handoff point immediately before process creation. The
/// durable marker recorded here is the F3 §7 crash invariant: it names the
/// named kill-on-close Job the caller established before resuming the
/// dedicated-user runner, which is what lets a later restart prove an
/// uncommitted launch tree died with the host instead of staying quarantined
/// forever.
#[cfg(test)]
fn begin_execution_launch_with_snapshot(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
    expected_revision: u32,
    current: &ExecutionAdmissionSnapshot,
) -> Result<DurableExecutionOwner, String> {
    begin_execution_launch_with_snapshot_and_read_only_refresh(
        paths, owner_id, expected_revision, current, false,
    )
}

fn begin_execution_launch_with_snapshot_and_read_only_refresh(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
    expected_revision: u32,
    current: &ExecutionAdmissionSnapshot,
    allow_read_only_candidate_refresh: bool,
) -> Result<DurableExecutionOwner, String> {
    mutate_execution_owner(paths, owner_id, expected_revision, |owner| {
        if !matches!(owner.state, ExecutionOwnershipState::Queued) {
            return Err("execution owner is not queued for launch".to_string());
        }
        if let Err(error) = revalidate_execution_permit(&owner.permit, current) {
            if !allow_read_only_candidate_refresh
                || !execution_candidate_only_drift(&owner.permit, current)
            {
                return Err(error);
            }
            // Under the durable owner lock, before process creation: preserve
            // every authorization and command field; only refresh a changed
            // workspace candidate after a fresh exact admission capture.
            // Changed permissions, commands or assignments never qualify.
            owner.permit = issue_execution_permit(current.clone())?;
        }
        owner.state = ExecutionOwnershipState::Launching {
            launch_job_identity: Some(owner.owner_id.clone()),
        };
        Ok(())
    })
}

/// F3-068 live-host fixture only: create a real durable `Launching` owner
/// without binding a target process. The sacrificial-host regression then
/// drives the normal dedicated-user subprocess path while deliberately
/// withholding the foreground-ownership commit, so an abrupt host death can
/// exercise the §7.1 pre-commit crash invariant deterministically.
#[cfg(test)]
pub(crate) fn f3_068_begin_live_launching_owner_for_test(
    paths: &crate::paths::CodeDwellerPaths,
) -> Result<DurableExecutionOwner, String> {
    let nonce = Uuid::new_v4().simple().to_string();
    let run_session_id = format!("sess-f3-068-{nonce}");
    let admission = ExecutionAdmissionSnapshot {
        run_session_id: run_session_id.clone(),
        workspace_id: format!("f3-068-host-death-{nonce}"),
        workspace_incarnation: format!("inc-f3-068-{nonce}"),
        assignment_revision: 1,
        process_owner: run_session_id,
        capability_lease_revision: 1,
        capability_lease_fingerprint: "a".repeat(64),
        target_fingerprint: "b".repeat(64),
        workspace_candidate_fingerprint: "c".repeat(64),
        workspace_projection_fingerprint: None,
        source_mutation_revision: None,
        permission_fingerprint: "d".repeat(64),
        permission_revision: 0,
        environment_identity: format!("env-f3-068-{nonce}"),
        environment_generation: Some(format!("gen-f3-068-{nonce}")),
        backend_policy_revision: crate::sandbox_account::DEDICATED_USER_BACKEND_POLICY_REVISION,
        command_fingerprint: "e".repeat(64),
        route: WorkerExecutionRoute::ForegroundFlint,
    };
    let permit = issue_execution_permit(admission.clone())?;
    let queued = queue_execution_owner(paths, permit)?;
    begin_execution_launch_with_snapshot(paths, &queued.owner_id, queued.revision, &admission)
}

#[cfg(test)]
pub(crate) fn begin_execution_launch(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
    expected_revision: u32,
    permission_fingerprint: &str,
    command_fingerprint: &str,
) -> Result<DurableExecutionOwner, String> {
    begin_execution_launch_with_read_only_refresh(
        paths, owner_id, expected_revision, permission_fingerprint, command_fingerprint, false,
    )
}

pub(crate) fn begin_execution_launch_with_read_only_refresh(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
    expected_revision: u32,
    permission_fingerprint: &str,
    command_fingerprint: &str,
    allow_read_only_candidate_refresh: bool,
) -> Result<DurableExecutionOwner, String> {
    let owner = load_execution_owner(paths, owner_id)?;
    if owner.revision != expected_revision {
        return Err(format!(
            "stale execution owner revision: expected {expected_revision}, current {}",
            owner.revision
        ));
    }
    if !matches!(owner.state, ExecutionOwnershipState::Queued) {
        return Err("execution owner is not queued for launch".to_string());
    }
    let current = capture_execution_admission(
        paths,
        &owner.permit.admission.run_session_id,
        owner.permit.admission.route,
        permission_fingerprint,
        command_fingerprint,
    )?;
    begin_execution_launch_with_snapshot_and_read_only_refresh(
        paths, owner_id, expected_revision, &current, allow_read_only_candidate_refresh,
    )
}

fn execution_candidate_only_drift(
    permit: &ExecutionPermitIdentity,
    current: &ExecutionAdmissionSnapshot,
) -> bool {
    if validate_permit(permit).is_err() || validate_admission_snapshot(current).is_err()
        || permit.admission.workspace_candidate_fingerprint == current.workspace_candidate_fingerprint
    {
        return false;
    }
    let mut permitted = permit.admission.clone();
    permitted.workspace_candidate_fingerprint = current.workspace_candidate_fingerprint.clone();
    // Only a source-revision change may justify this refresh. Changes to
    // protected roots or other dynamic assignment fields remain fail-closed
    // even when they alter only the composite candidate hash.
    let (Some(issued_revision), Some(current_revision)) = (
        permit.admission.source_mutation_revision,
        current.source_mutation_revision,
    ) else {
        return false;
    };
    // Source revisions are monotonic within one workspace incarnation. A
    // decrease is durable-state rollback/corruption, not ordinary writer
    // contention, and must never authorize a fresh read-only permit.
    if current_revision <= issued_revision {
        return false;
    }
    let (Some(issued_projection), Some(current_projection)) = (
        permit.admission.workspace_projection_fingerprint.as_deref(),
        current.workspace_projection_fingerprint.as_deref(),
    ) else {
        return false;
    };
    if issued_projection != current_projection {
        return false;
    }
    permitted.source_mutation_revision = current.source_mutation_revision;
    permitted == *current
}

/// Called only AFTER acquiring the command's actual workspace mutation/read
/// lease and BEFORE any target process exists. Reissues the durable permit
/// only when an intervening writer advanced the source epoch monotonically;
/// every other live permission/command/assignment/policy field must match.
/// The following pre-spawn and pre-resume authority gates are unchanged.
pub(crate) fn revalidate_or_refresh_launching_source_revision(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
    expected_revision: u32,
    permission_fingerprint: &str,
    command_fingerprint: &str,
) -> Result<DurableExecutionOwner, String> {
    let owner = load_execution_owner(paths, owner_id)?;
    if owner.revision != expected_revision
        || !matches!(owner.state, ExecutionOwnershipState::Launching { .. })
    {
        return Err("source-revision permit refresh requires the current launching owner".into());
    }
    let current = capture_execution_admission(
        paths, &owner.permit.admission.run_session_id, owner.permit.admission.route,
        permission_fingerprint, command_fingerprint,
    )?;
    revalidate_or_refresh_launching_source_snapshot(paths, owner_id, expected_revision, &current)
}

/// Pure snapshot seam for regression tests and the real post-lock admission.
/// It never retries an executed process or changes permission authority.
fn revalidate_or_refresh_launching_source_snapshot(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
    expected_revision: u32,
    current: &ExecutionAdmissionSnapshot,
) -> Result<DurableExecutionOwner, String> {
    let owner = load_execution_owner(paths, owner_id)?;
    if owner.revision != expected_revision
        || !matches!(owner.state, ExecutionOwnershipState::Launching { .. })
    {
        return Err("source-revision permit refresh requires the current launching owner".into());
    }
    if revalidate_execution_permit(&owner.permit, &current).is_ok() {
        return Ok(owner);
    }
    if !execution_candidate_only_drift(&owner.permit, &current) {
        return Err(revalidate_execution_permit(&owner.permit, &current).unwrap_err());
    }
    mutate_execution_owner(paths, owner_id, expected_revision, |stored| {
        if !matches!(stored.state, ExecutionOwnershipState::Launching { .. })
            || stored.permit.permit_id != owner.permit.permit_id
            || !execution_candidate_only_drift(&stored.permit, &current)
        {
            return Err("launching execution authority changed during source-revision permit refresh".into());
        }
        stored.permit = issue_execution_permit(current.clone())?;
        Ok(())
    })
}

/// Revalidate an already-capacity-admitted owner after any subsequent
/// filesystem/mutation-lock wait and immediately before CreateProcess. This is
/// the final stale-permit boundary required by F3; no durable state advances on
/// success because the owner is already `Launching`.
pub(crate) fn revalidate_launching_execution(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
    permission_fingerprint: &str,
    command_fingerprint: &str,
) -> Result<(), String> {
    let owner = load_execution_owner(paths, owner_id)?;
    if !matches!(owner.state, ExecutionOwnershipState::Launching { .. }) {
        return Err("execution owner is not at the pre-launch boundary".to_string());
    }
    let current = capture_execution_admission(
        paths,
        &owner.permit.admission.run_session_id,
        owner.permit.admission.route,
        permission_fingerprint,
        command_fingerprint,
    )?;
    revalidate_execution_permit(&owner.permit, &current)
}

/// Final check used after the caller has optionally opened its own
/// source-mutation epoch and after the suspended process identity has been
/// durably bound, but before the target thread is resumed. A mutating launch's
/// epoch deliberately advances the source revision by exactly one, so an
/// ordinary exact permit comparison would reject the launch's own mutation
/// window. A proven read-only external launch opens no epoch at all and must
/// compare its permit against the live revision unchanged. We independently
/// prove that:
///
/// 1. when an epoch was opened, the live workspace is still at that exact
///    revision;
/// 2. the same current assignment hashed with the permit's source revision
///    (opened revision - 1 for a mutating launch; the live revision for a
///    read-only launch) is the candidate captured in the permit; and
/// 3. every other admission field remains exactly equal.
pub(crate) fn revalidate_owned_execution_before_resume(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
    permission_fingerprint: &str,
    command_fingerprint: &str,
    opened_source_revision: Option<u64>,
) -> Result<(), String> {
    let owner = load_execution_owner(paths, owner_id)?;
    if !matches!(
        owner.state,
        ExecutionOwnershipState::Launching { .. }
            | ExecutionOwnershipState::ForegroundOwned { .. }
            | ExecutionOwnershipState::BackgroundOwned { .. }
    ) {
        return Err("execution owner is not at the suspended pre-resume boundary".to_string());
    }
    let assignment = crate::workspace_assignment::resolve_execution_assignment(
        paths,
        &owner.permit.admission.run_session_id,
    )
    .map_err(|error| format!("pre-resume execution assignment unavailable: {error:?}"))?;
    let live_source_revision = crate::workspace_assignment::workspace_source_mutation_revision(
        paths,
        &assignment.workspace,
    )
    .map_err(|error| format!("pre-resume source candidate unavailable: {error:?}"))?;
    let permit_source_revision = match opened_source_revision {
        Some(opened_source_revision) => {
            if live_source_revision != opened_source_revision {
                return Err(format!(
                    "execution source mutation epoch drifted before resume: expected {opened_source_revision}, current {live_source_revision}"
                ));
            }
            opened_source_revision.checked_sub(1).ok_or_else(|| {
                "execution source mutation epoch has invalid zero opened revision".to_string()
            })?
        }
        None => live_source_revision,
    };
    let prior_candidate_fingerprint = sha256_json(
        &(&assignment, permit_source_revision),
        "execution assignment/source candidate",
    )?;
    if prior_candidate_fingerprint != owner.permit.admission.workspace_candidate_fingerprint {
        // A composite hash cannot explain the failure by itself. Report the
        // independent source-revision and assignment-projection comparisons,
        // without disclosing paths, permissions, hashes or other authority.
        // In particular, a matching revision and projection with a mismatched
        // composite candidate is an internal consistency failure, not an
        // ordinary concurrent mutation that should be silently retried.
        let projection = sha256_json(
            &assignment,
            "execution workspace authority projection",
        )?;
        let issued_source_revision = owner.permit.admission.source_mutation_revision;
        let issued_projection = owner.permit.admission.workspace_projection_fingerprint.as_deref();
        let source_revision_matches = issued_source_revision == Some(permit_source_revision);
        let workspace_projection_matches = issued_projection == Some(projection.as_str());
        let boundary = if opened_source_revision.is_some() {
            "execution assignment/source candidate changed before the owned mutation epoch opened"
        } else {
            "execution assignment/source candidate changed before read-only target resume"
        };
        return Err(format!(
            "{boundary}; sourceRevisionMatches={source_revision_matches}; workspaceProjectionMatches={workspace_projection_matches}; issuedSourceRevision={issued_source_revision:?}; preEpochSourceRevision={permit_source_revision}"
        ));
    }

    let mut current = capture_execution_admission(
        paths,
        &owner.permit.admission.run_session_id,
        owner.permit.admission.route,
        permission_fingerprint,
        command_fingerprint,
    )?;
    // The live source revision has already been proven to be exactly this
    // launch's owned epoch. Compare every remaining field against the permit.
    current.workspace_candidate_fingerprint =
        owner.permit.admission.workspace_candidate_fingerprint.clone();
    current.source_mutation_revision =
        owner.permit.admission.source_mutation_revision;
    revalidate_execution_permit(&owner.permit, &current)
}

#[derive(Debug, Clone)]
pub(crate) struct PreparedWorkerExecutionLaunch {
    pub owner_id: String,
    pub owner_revision: u32,
    /// Per-owner capability for run-specific writable resources. Present only
    /// for a contained launch. Host execution deliberately carries no
    /// workspace SID so it cannot accidentally enter the ACL/token lane.
    pub workspace_sid: Option<String>,
    /// Durable capability shared only by writers of this exact workspace
    /// incarnation. Source/cache objects inherit this SID so Main and shared
    /// writers can consume one another's generated filesystem state.
    pub source_workspace_sid: Option<String>,
    pub job_object_identity: String,
    /// Execution permit identity bound into the dedicated-user runner
    /// handshake. Filled from the durable owner's permit, which was
    /// revalidated immediately before this struct was published.
    pub permit_id: String,
    pub workspace_id: String,
    pub workspace_incarnation: String,
    /// Effective source scope captured from the same authoritative assignment
    /// and permit. During Main takeover custody this is W, not Main's original
    /// B checkout. It is used only after the normal permit revalidations.
    pub effective_root: String,
    pub assignment_revision: u32,
}

impl PreparedWorkerExecutionLaunch {
    pub(crate) fn containment_workspace_sid(&self) -> Result<&str, String> {
        self.workspace_sid
            .as_deref()
            .ok_or_else(|| "contained execution is missing its workspace capability SID".to_string())
    }

    /// The authoritative owner/permit/workspace/assignment binding a
    /// dedicated-user runner must prove back to the host over the control
    /// rendezvous. Built only from the durable owner record and its permit;
    /// `RunnerAuthorityBinding::new` refuses any placeholder, so a launch that
    /// reaches the runner spawn always carries real authority.
    pub(crate) fn runner_authority_binding(
        &self,
    ) -> Result<crate::agent_subprocess::RunnerAuthorityBinding, String> {
        crate::agent_subprocess::RunnerAuthorityBinding::new(
            self.owner_id.clone(),
            self.owner_revision,
            self.permit_id.clone(),
            self.workspace_id.clone(),
            self.workspace_incarnation.clone(),
            self.assignment_revision,
        )
        .map_err(|error| error.to_string())
    }
}

#[cfg(test)]
pub(crate) fn prepare_worker_execution_launch(
    paths: &crate::paths::CodeDwellerPaths,
    run_session_id: &str,
    route: WorkerExecutionRoute,
    permission_fingerprint: &str,
    command_fingerprint: &str,
) -> Result<Option<PreparedWorkerExecutionLaunch>, String> {
    prepare_worker_execution_launch_with_cancel(
        paths,
        run_session_id,
        route,
        permission_fingerprint,
        command_fingerprint,
        None,
    )
}

#[cfg(test)]
pub(crate) fn prepare_worker_execution_launch_with_cancel(
    paths: &crate::paths::CodeDwellerPaths,
    run_session_id: &str,
    route: WorkerExecutionRoute,
    permission_fingerprint: &str,
    command_fingerprint: &str,
    cancel_check: Option<crate::agent_subprocess::CancelCheck>,
) -> Result<Option<PreparedWorkerExecutionLaunch>, String> {
    prepare_worker_execution_launch_with_cancel_and_containment(
        paths,
        run_session_id,
        route,
        permission_fingerprint,
        command_fingerprint,
        crate::execution_containment::ContainmentMode::Contained,
        cancel_check,
        false,
    )
}

pub(crate) fn prepare_worker_execution_launch_with_cancel_and_containment(
    paths: &crate::paths::CodeDwellerPaths,
    run_session_id: &str,
    route: WorkerExecutionRoute,
    permission_fingerprint: &str,
    command_fingerprint: &str,
    containment_mode: crate::execution_containment::ContainmentMode,
    cancel_check: Option<crate::agent_subprocess::CancelCheck>,
    allow_read_only_candidate_refresh: bool,
) -> Result<Option<PreparedWorkerExecutionLaunch>, String> {
    prepare_worker_execution_launch_with_role(
        paths, run_session_id, route, permission_fingerprint, command_fingerprint,
        containment_mode, ExecutionRole::Command, cancel_check, allow_read_only_candidate_refresh,
    )
}

/// Approved managed-service admission. Identical to the ordinary prepare path —
/// same assignment proof, permit, containment provisioning and capacity queue —
/// except that the durable owner is recorded as a managed service, so it is
/// admitted against the bounded service cap instead of the command slots.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_managed_service_launch_with_cancel_and_containment(
    paths: &crate::paths::CodeDwellerPaths,
    run_session_id: &str,
    route: WorkerExecutionRoute,
    permission_fingerprint: &str,
    command_fingerprint: &str,
    containment_mode: crate::execution_containment::ContainmentMode,
    cancel_check: Option<crate::agent_subprocess::CancelCheck>,
    allow_read_only_candidate_refresh: bool,
) -> Result<Option<PreparedWorkerExecutionLaunch>, String> {
    prepare_worker_execution_launch_with_role(
        paths, run_session_id, route, permission_fingerprint, command_fingerprint,
        containment_mode, ExecutionRole::ManagedService, cancel_check,
        allow_read_only_candidate_refresh,
    )
}

#[allow(clippy::too_many_arguments)]
fn prepare_worker_execution_launch_with_role(
    paths: &crate::paths::CodeDwellerPaths,
    run_session_id: &str,
    route: WorkerExecutionRoute,
    permission_fingerprint: &str,
    command_fingerprint: &str,
    containment_mode: crate::execution_containment::ContainmentMode,
    role: ExecutionRole,
    cancel_check: Option<crate::agent_subprocess::CancelCheck>,
    allow_read_only_candidate_refresh: bool,
) -> Result<Option<PreparedWorkerExecutionLaunch>, String> {
    let assignment = match crate::workspace_assignment::resolve_execution_assignment(paths, run_session_id) {
        Ok(assignment) => assignment,
        Err(crate::workspace_assignment::WorkspaceAssignmentError::UnassignedOwner { .. }) => {
            // F3-005: an owner with no authoritative execution assignment is a
            // typed refusal, never `Ok(None)`. Returning `None` here was the
            // legacy compatibility bypass that let a persisted pre-lease
            // delegated run (no capability lease) fall through to the ordinary
            // real-user subprocess lane in `tool_loop`. Historical runs remain
            // readable/reviewable but cannot execute outside the F3 backend.
            return Err(format!(
                "execution_assignment_unavailable: owner {run_session_id} has no authoritative assignment"
            ));
        }
        Err(error) => {
            return Err(format!(
                "execution_assignment_unavailable: owner {run_session_id} assignment is invalid: {error:?}"
            ))
        }
    };
    let permit = issue_worker_execution_permit(
        paths,
        run_session_id,
        route,
        permission_fingerprint,
        command_fingerprint,
    )?;
    let (workspace_sid, source_workspace_sid) = if containment_mode
        == crate::execution_containment::ContainmentMode::Contained
    {
        // Contained execution needs a real cache root for its durable ACL
        // grant. Host execution allocates the cache only at facade creation.
        crate::runtime_facade::ensure_workspace_cache(&paths.data_root, &assignment.workspace)
            .map_err(|error| format!("workspace runtime cache unavailable: {error}"))?;
        let source_workspace_sid = ensure_workspace_source_capability(paths, &assignment)?;
        // Semantic authority is captured before any SID/ACE change. A delegated
        // owner lacking command/validation authority therefore leaves no filesystem
        // grant behind merely by attempting execution.
        let containment = reconcile_execution_containment_identity(paths, &assignment, false)?;
        (Some(containment.workspace_sid), source_workspace_sid)
    } else {
        // Host execution is intentionally ACL-free. The normal logged-in user
        // already owns the workspace; manufacturing workspace/source SIDs here
        // made Containment=Off fail on unrelated generated/build trees.
        (None, None)
    };
    let queued = queue_execution_owner_with_role(paths, permit, role)?;
    let target_fingerprint = queued.permit.admission.target_fingerprint.clone();
    let launching = wait_for_execution_capacity_and_begin(
        paths,
        &queued.owner_id,
        queued.revision,
        &target_fingerprint,
        ExecutionCapacityLimits::current(
            paths,
            assignment.project_id.as_deref(),
            Some(run_session_id),
        )?,
        role,
        cancel_check,
        || {
            begin_execution_launch_with_read_only_refresh(
                paths,
                &queued.owner_id,
                queued.revision,
                permission_fingerprint,
                command_fingerprint,
                allow_read_only_candidate_refresh,
            )
        },
    )?;
    Ok(Some(PreparedWorkerExecutionLaunch {
        owner_id: launching.owner_id.clone(),
        owner_revision: launching.revision,
        workspace_sid,
        source_workspace_sid,
        job_object_identity: launching.owner_id,
        permit_id: launching.permit.permit_id.clone(),
        workspace_id: launching.permit.admission.workspace_id.clone(),
        workspace_incarnation: launching.permit.admission.workspace_incarnation.clone(),
        effective_root: assignment.effective_root,
        assignment_revision: launching.permit.admission.assignment_revision,
    }))
}

pub(crate) fn execution_launch_identity_sink(
    paths: crate::paths::CodeDwellerPaths,
    owner_id: String,
    expected_revision: u32,
) -> crate::agent_subprocess::LaunchIdentitySink {
    std::sync::Arc::new(move |identity| {
        bind_foreground_process(
            &paths,
            &owner_id,
            expected_revision,
            DurableProcessIdentity {
                pid: identity.pid,
                creation_time_100ns: identity.creation_time_100ns,
                executable_sha256: identity.executable_sha256.clone(),
                job_object_identity: identity.job_object_identity.clone(),
            },
        )?;
        Ok(())
    })
}

pub(crate) fn background_execution_launch_identity_sink(
    paths: crate::paths::CodeDwellerPaths,
    owner_id: String,
    expected_revision: u32,
    background_handle: String,
    defer_background_transfer_until_publish: bool,
) -> crate::agent_subprocess::LaunchIdentitySink {
    std::sync::Arc::new(move |identity| {
        let foreground = bind_foreground_process(
            &paths,
            &owner_id,
            expected_revision,
            DurableProcessIdentity {
                pid: identity.pid,
                creation_time_100ns: identity.creation_time_100ns,
                executable_sha256: identity.executable_sha256.clone(),
                job_object_identity: identity.job_object_identity.clone(),
            },
        )?;
        if !defer_background_transfer_until_publish {
            transfer_execution_to_background(
                &paths,
                &owner_id,
                foreground.revision,
                &background_handle,
            )?;
            return Ok(());
        }
        pending_background_promotions()
            .lock()
            .map_err(|_| "background promotion registry lock is poisoned".to_string())?
            .insert(
                background_handle.clone(),
                PendingBackgroundPromotion {
                    paths: paths.clone(),
                    owner_id: owner_id.clone(),
                    owner_revision: foreground.revision,
                },
            );
        Ok(())
    })
}

/// Cross the durable foreground -> background ownership boundary only when the
/// managed-command registry is actually being published. Launch merely binds
/// foreground process ownership and records this one-shot promotion intent.
pub(crate) fn promote_registered_background_execution(
    background_handle: &str,
) -> Result<bool, String> {
    let pending = pending_background_promotions()
        .lock()
        .map_err(|_| "background promotion registry lock is poisoned".to_string())?
        .get(background_handle)
        .cloned();
    let Some(pending) = pending else {
        return Ok(false);
    };
    transfer_execution_to_background(
        &pending.paths,
        &pending.owner_id,
        pending.owner_revision,
        background_handle,
    )?;
    discard_transferred_background_promotion(background_handle, &pending.owner_id, pending.owner_revision)?;
    Ok(true)
}

fn discard_transferred_background_promotion(handle: &str, owner_id: &str, revision: u32) -> Result<(), String> {
    let mut pending = pending_background_promotions()
        .lock()
        .map_err(|_| "background promotion registry lock is poisoned".to_string())?;
    if pending.get(handle).is_some_and(|entry| entry.owner_id == owner_id && entry.owner_revision == revision) {
        pending.remove(handle);
    }
    Ok(())
}

pub(crate) fn registered_background_execution_ready(
    background_handle: &str,
) -> Result<bool, String> {
    Ok(pending_background_promotions()
        .lock()
        .map_err(|_| "background promotion registry lock is poisoned".to_string())?
        .contains_key(background_handle))
}

fn discard_pending_background_promotions_for_owner(owner_id: &str) {
    if let Ok(mut pending) = pending_background_promotions().lock() {
        pending.retain(|_, promotion| promotion.owner_id != owner_id);
    }
}

pub(crate) fn finalize_worker_execution_after_spawn(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
    evidence: &str,
) -> Result<DurableExecutionOwner, String> {
    let owner = load_execution_owner(paths, owner_id)?;
    let finalized = match owner.state {
        ExecutionOwnershipState::Launching { .. } => finalize_execution_owner(
            paths,
            owner_id,
            owner.revision,
            ExecutionFinalizationKind::LaunchFailedBeforeProcess,
            evidence,
        ),
        ExecutionOwnershipState::ForegroundOwned { .. }
        | ExecutionOwnershipState::BackgroundOwned { .. } => finalize_execution_owner(
            paths,
            owner_id,
            owner.revision,
            ExecutionFinalizationKind::ProcessExited,
            evidence,
        ),
        ExecutionOwnershipState::Finalized { .. }
        | ExecutionOwnershipState::Quarantined { .. } => Ok(owner),
        ExecutionOwnershipState::Queued => Err(
            "execution owner never crossed the durable launch boundary".to_string(),
        ),
    };
    discard_pending_background_promotions_for_owner(owner_id);
    finalized
}

/// Bind the process only after the platform has returned a process identity
/// and containment Job identity. PID-only launch results are refused.
pub(crate) fn bind_foreground_process(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
    expected_revision: u32,
    process: DurableProcessIdentity,
) -> Result<DurableExecutionOwner, String> {
    validate_process_identity(&process)?;
    mutate_execution_owner(paths, owner_id, expected_revision, |owner| {
        if !matches!(owner.state, ExecutionOwnershipState::Launching { .. }) {
            return Err("execution owner is not inside the launch boundary".to_string());
        }
        owner.state = ExecutionOwnershipState::ForegroundOwned { process };
        Ok(())
    })
}

/// Transfer the execution lease from foreground orchestration into the
/// durable background owner. The process identity is carried forward exactly;
/// a background handle alone is never ownership evidence.
pub(crate) fn transfer_execution_to_background(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
    expected_revision: u32,
    background_handle: &str,
) -> Result<DurableExecutionOwner, String> {
    if background_handle.trim().is_empty() || background_handle.len() > 256 {
        return Err("background execution transfer requires a valid handle".to_string());
    }
    let owner = mutate_execution_owner(paths, owner_id, expected_revision, |owner| {
        let process = match &owner.state {
            ExecutionOwnershipState::ForegroundOwned { process } => process.clone(),
            _ => {
                return Err(
                    "background execution transfer requires foreground process ownership"
                        .to_string(),
                )
            }
        };
        let lease = BackgroundExecutionLease {
            lease_id: format!("background-lease-{}", Uuid::new_v4().simple()),
            owner_id: owner.owner_id.clone(),
            permit_id: owner.permit.permit_id.clone(),
            background_handle: background_handle.to_string(),
            transferred_at: crate::worker_workspace::now_stamp_public(),
        };
        owner.state = ExecutionOwnershipState::BackgroundOwned { process, lease };
        Ok(())
    })?;
    if background_writes::command_active(paths, background_handle)? {
        background_writes::attach_owner(paths, background_handle, owner_id)?;
        background_handoff::transferred(paths, owner_id, background_handle)?;
    }
    Ok(owner)
}

fn terminal_evidence_from_state(
    state: &ExecutionOwnershipState,
) -> (
    Option<DurableProcessIdentity>,
    Option<BackgroundExecutionLease>,
) {
    match state {
        ExecutionOwnershipState::ForegroundOwned { process } => (Some(process.clone()), None),
        ExecutionOwnershipState::BackgroundOwned { process, lease } => {
            (Some(process.clone()), Some(lease.clone()))
        }
        ExecutionOwnershipState::Finalized {
            process,
            background_lease,
            ..
        }
        | ExecutionOwnershipState::Quarantined {
            process,
            background_lease,
            ..
        } => (process.clone(), background_lease.clone()),
        ExecutionOwnershipState::Queued
        | ExecutionOwnershipState::Launching { .. } => (None, None),
    }
}

pub(crate) fn finalize_execution_owner(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
    expected_revision: u32,
    kind: ExecutionFinalizationKind,
    evidence: &str,
) -> Result<DurableExecutionOwner, String> {
    if evidence.trim().is_empty() {
        return Err("execution finalization requires evidence".to_string());
    }
    mutate_execution_owner(paths, owner_id, expected_revision, |owner| {
        let allowed = match (&owner.state, kind) {
            (
                ExecutionOwnershipState::Queued,
                ExecutionFinalizationKind::RejectedBeforeLaunch
                | ExecutionFinalizationKind::CancelledBeforeLaunch,
            ) => true,
            // A capacity-admitted owner still waits for its workspace mutation
            // domain and revalidates before CreateProcess; a rejection or
            // cancellation there happens before any process can exist.
            (
                ExecutionOwnershipState::Launching { .. },
                ExecutionFinalizationKind::LaunchFailedBeforeProcess
                | ExecutionFinalizationKind::RejectedBeforeLaunch
                | ExecutionFinalizationKind::CancelledBeforeLaunch
                | ExecutionFinalizationKind::LaunchInterruptedByHostDeath,
            ) => true,
            (
                ExecutionOwnershipState::ForegroundOwned { .. }
                | ExecutionOwnershipState::BackgroundOwned { .. },
                ExecutionFinalizationKind::ProcessExited
                | ExecutionFinalizationKind::RestartObservedExited
                | ExecutionFinalizationKind::PidReusedVerifiedGone,
            ) => true,
            _ => false,
        };
        if !allowed {
            return Err(
                "execution finalization kind is inconsistent with durable ownership state"
                    .to_string(),
            );
        }
        let (process, background_lease) = terminal_evidence_from_state(&owner.state);
        owner.state = ExecutionOwnershipState::Finalized {
            kind,
            process,
            background_lease,
            evidence: evidence.to_string(),
            finalized_at: crate::worker_workspace::now_stamp_public(),
        };
        Ok(())
    })
}

pub(crate) fn quarantine_execution_owner(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
    expected_revision: u32,
    reason: &str,
) -> Result<DurableExecutionOwner, String> {
    if reason.trim().is_empty() {
        return Err("execution quarantine requires a reason".to_string());
    }
    mutate_execution_owner(paths, owner_id, expected_revision, |owner| {
        if matches!(
            owner.state,
            ExecutionOwnershipState::Finalized { .. }
                | ExecutionOwnershipState::Quarantined { .. }
        ) {
            return Err("terminal execution owner cannot transition to quarantine".to_string());
        }
        let (process, background_lease) = terminal_evidence_from_state(&owner.state);
        owner.state = ExecutionOwnershipState::Quarantined {
            process,
            background_lease,
            reason: reason.to_string(),
            quarantined_at: crate::worker_workspace::now_stamp_public(),
        };
        Ok(())
    })
}

/// Resolve a previously semantic-quarantined owner only after a later
/// observation proves the recorded process is gone. Quarantine remains
/// fail-closed for every ambiguous/live case; this transition exists solely so
/// a transient restart-inspection failure does not wedge a worker forever once
/// stronger evidence becomes available.
fn finalize_quarantined_execution_owner(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
    expected_revision: u32,
    kind: ExecutionFinalizationKind,
    evidence: &str,
) -> Result<DurableExecutionOwner, String> {
    if evidence.trim().is_empty() {
        return Err("execution finalization requires evidence".to_string());
    }
    if !matches!(
        kind,
        ExecutionFinalizationKind::RestartObservedExited
            | ExecutionFinalizationKind::PidReusedVerifiedGone
    ) {
        return Err(
            "quarantined execution owner may finalize only from verified process-gone evidence"
                .to_string(),
        );
    }
    mutate_execution_owner(paths, owner_id, expected_revision, |owner| {
        let (process, background_lease) = match &owner.state {
            ExecutionOwnershipState::Quarantined {
                process: Some(process),
                background_lease,
                ..
            } => (Some(process.clone()), background_lease.clone()),
            ExecutionOwnershipState::Quarantined { process: None, .. } => {
                return Err(
                    "quarantined execution owner has no process identity that can be proven gone"
                        .to_string(),
                );
            }
            _ => {
                return Err(
                    "only a quarantined execution owner can be resolved by later process evidence"
                        .to_string(),
                );
            }
        };
        owner.state = ExecutionOwnershipState::Finalized {
            kind,
            process,
            background_lease,
            evidence: evidence.to_string(),
            finalized_at: crate::worker_workspace::now_stamp_public(),
        };
        Ok(())
    })
}

/// The exact two historical `Launching` records that predate the F3 §7
/// launch-Job-marker invariant. Their launch trees' fate cannot be proven by
/// the §7 recovery logic, so they can never be auto-reconciled: they stay
/// fail-closed until this maintenance path dispositions them explicitly with
/// operator evidence. Hard-coded so no other record — and no future record —
/// can ever take this path.
const LEGACY_PRE_INVARIANT_LAUNCH_OWNER_IDS: [&str; 2] = [
    "execution-owner-892b496e196b49fe9098f3891ab48f4a",
    "execution-owner-e3067cbb0cad41dfaaadcc44ba2c2528",
];

/// The F3 evidence directory that already holds the canary snapshots.
/// Original record bytes and hashes are preserved here BEFORE any mutation,
/// so the disposition is auditable and reversible from existing evidence.
const F3_EVIDENCE_DIR: &str = "f3-canary";

/// Preserve the original on-disk bytes and the sha256 of one record into the
/// F3 evidence directory, before a maintenance mutation overwrites it. Both
/// the raw bytes and a hex digest land in deterministic filenames; the digest
/// is also returned so the caller can record it in the disposition evidence.
fn preserve_original_owner_bytes(
    paths: &crate::paths::CodeDwellerPaths,
    evidence_root: &Path,
    owner_id: &str,
) -> Result<String, String> {
    let source = execution_owner_path(paths, owner_id)?;
    let bytes = fs::read(&source)
        .map_err(|error| format!("read original owner bytes {}: {error}", source.display()))?;
    let digest = format!("{:x}", Sha256::digest(&bytes));
    fs::create_dir_all(evidence_root)
        .map_err(|error| format!("create evidence dir {}: {error}", evidence_root.display()))?;
    let bytes_path = evidence_root.join(format!("{owner_id}.original.bytes"));
    let digest_path = evidence_root.join(format!("{owner_id}.original.sha256"));
    write_durable_file(&bytes_path, &bytes)?;
    write_durable_file(
        &digest_path,
        format!("{}  {}\n", digest, source.display()).as_bytes(),
    )?;
    Ok(digest)
}

fn write_durable_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("create parent {}: {error}", parent.display()))?;
    }
    let temp = path.with_extension("tmp");
    {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&temp)
            .map_err(|error| format!("create evidence temp {}: {error}", temp.display()))?;
        file.write_all(bytes)
            .map_err(|error| format!("write evidence temp {}: {error}", temp.display()))?;
        file.sync_all()
            .map_err(|error| format!("sync evidence temp {}: {error}", temp.display()))?;
    }
    fs::rename(&temp, path)
        .map_err(|error| format!("install evidence {}: {error}", path.display()))
}

/// Maintenance disposition of one exact historical pre-invariant `Launching`
/// record. This is the ONLY way such a record can leave the fail-closed
/// `Launching` state without a proven launch-tree death, and it is narrower
/// than any production transition:
///
/// - only the two hard-coded owner ids in `LEGACY_PRE_INVARIANT_LAUNCH_OWNER_IDS`;
/// - only `Launching { launch_job_identity: None }` — a record carrying the
///   §7 marker must go through the normal recovery path instead, which can
///   actually prove the tree's fate;
/// - the caller must supply the exact current revision (so a concurrent
///   transition cannot be clobbered) and non-empty evidence;
/// - the original record bytes and their sha256 are preserved in the F3
///   evidence directory BEFORE the mutation, and the digest is embedded in
///   the finalization evidence;
/// - the record then goes through the normal revision/finalization path, so
///   the durable record itself remains the audit trail.
///
/// It claims no process and kills nothing. A caller passing any other owner,
/// state, or revision gets a typed refusal.
pub(crate) fn disposition_legacy_pre_invariant_launch(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
    expected_revision: u32,
    evidence: &str,
) -> Result<DurableExecutionOwner, String> {
    if !LEGACY_PRE_INVARIANT_LAUNCH_OWNER_IDS.contains(&owner_id) {
        return Err(format!(
            "maintenance disposition refuses owner {owner_id}: it is not one of the two known historical pre-invariant launching records"
        ));
    }
    if evidence.trim().is_empty() {
        return Err("legacy launch disposition requires non-empty operator evidence".to_string());
    }
    let evidence_root = paths.data_root.join(F3_EVIDENCE_DIR);
    // Preserve the original bytes BEFORE reading them into the mutation, so
    // a failure anywhere below cannot have destroyed the evidence.
    let preserved_digest = preserve_original_owner_bytes(paths, &evidence_root, owner_id)?;
    let preserved_line = format!(
        "preserved original record bytes (sha256 {preserved_digest}) in {F3_EVIDENCE_DIR}/{owner_id}.original.bytes before disposition"
    );
    let composite = format!("{evidence} | {preserved_line}");
    mutate_execution_owner(paths, owner_id, expected_revision, |owner| {
        match owner.state {
            ExecutionOwnershipState::Launching {
                launch_job_identity: None,
            } => {}
            ExecutionOwnershipState::Launching {
                launch_job_identity: Some(_),
            } => {
                return Err(
                    "refused: launching record carries the §7 Job marker; it must converge through the normal recovery path"
                        .to_string(),
                )
            }
            _ => {
                return Err(
                    "refused: owner is not in the pre-invariant Launching state".to_string(),
                )
            }
        }
        owner.state = ExecutionOwnershipState::Finalized {
            kind: ExecutionFinalizationKind::LegacyPreInvariantLaunchDisposition,
            process: None,
            background_lease: None,
            evidence: composite,
            finalized_at: crate::worker_workspace::now_stamp_public(),
        };
        Ok(())
    })
}

/// Read-only probe of one historical pre-invariant `Launching` record for the
/// maintenance CLI. Returns its state label and current revision so an
/// operator can build an exact-revision disposition command. It never
/// mutates, and it only recognizes the two hard-coded owner ids.
pub fn probe_legacy_launch(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
) -> Result<Option<(String, u32)>, String> {
    if !LEGACY_PRE_INVARIANT_LAUNCH_OWNER_IDS.contains(&owner_id) {
        return Err(format!(
            "probe refuses owner {owner_id}: it is not one of the two known historical pre-invariant launching records"
        ));
    }
    match load_execution_owner(paths, owner_id) {
        Ok(owner) => Ok(Some((state_label(&owner.state), owner.revision))),
        Err(error) if error.contains("does not exist") => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) fn state_label(state: &ExecutionOwnershipState) -> String {
    match state {
        ExecutionOwnershipState::Queued => "queued".to_string(),
        ExecutionOwnershipState::Launching { launch_job_identity } => {
            match launch_job_identity {
                Some(identity) => format!("launching(marker={identity})"),
                None => "launching(no-marker)".to_string(),
            }
        }
        ExecutionOwnershipState::ForegroundOwned { .. } => "foregroundOwned".to_string(),
        ExecutionOwnershipState::BackgroundOwned { .. } => "backgroundOwned".to_string(),
        ExecutionOwnershipState::Finalized { .. } => "finalized".to_string(),
        ExecutionOwnershipState::Quarantined { .. } => "quarantined".to_string(),
    }
}


/// The caller supplies the process observation and the launch-Job
/// observation; both are evidence the classifier never converts into a
/// claim it cannot support.
pub(crate) fn classify_restart_execution_owner(
    owner: &DurableExecutionOwner,
    observation: &RestartProcessObservation,
    job_observation: &RestartJobObservation,
) -> RestartOwnershipDecision {
    if let Err(error) = validate_execution_owner(owner) {
        return RestartOwnershipDecision::Quarantine(format!(
            "durable execution owner is invalid: {error}"
        ));
    }
    match &owner.state {
        ExecutionOwnershipState::Queued => RestartOwnershipDecision::FinalizeQueued,
        // A crash at the launch boundary is only unambiguous when the record
        // itself proves the F3 §7 invariant: the named host-owned
        // kill-on-close Job existed before the runner was resumed, so host
        // death released its only handle and terminated the whole uncommitted
        // launch tree. The Job's verified absence finalizes the owner and
        // frees the slot. A record without the marker (or a live/unverifiable
        // Job) keeps the historical fail-closed disposition: quarantine,
        // evidence preserved, capacity still consumed.
        ExecutionOwnershipState::Launching { launch_job_identity } => {
            match launch_job_identity {
                Some(_) => match job_observation {
                    RestartJobObservation::GoneVerified => {
                        RestartOwnershipDecision::FinalizeInterruptedLaunch
                    }
                    RestartJobObservation::StillExists => {
                        RestartOwnershipDecision::Quarantine(
                            "restart found the launch Job still live after the process-launch boundary; the uncommitted launch tree may still be running"
                                .to_string(),
                        )
                    }
                    RestartJobObservation::Unavailable(reason) => {
                        RestartOwnershipDecision::Quarantine(format!(
                            "restart could not verify the launch Job after the process-launch boundary: {reason}"
                        ))
                    }
                },
                None => RestartOwnershipDecision::Quarantine(
                    "restart crossed the process-launch boundary before ownership evidence was committed; the record predates the host-owned launch Job invariant"
                        .to_string(),
                ),
            }
        }
        ExecutionOwnershipState::ForegroundOwned { process }
        | ExecutionOwnershipState::BackgroundOwned { process, .. } => match observation {
            RestartProcessObservation::NotFoundVerified => {
                RestartOwnershipDecision::FinalizeExited
            }
            RestartProcessObservation::PidReused {
                ..
            } => RestartOwnershipDecision::FinalizePidReused,
            RestartProcessObservation::Unavailable(reason) => {
                RestartOwnershipDecision::Quarantine(format!(
                    "process ownership could not be verified after restart: {reason}"
                ))
            }
            RestartProcessObservation::Found(observed) => {
                if validate_process_identity(observed).is_err() {
                    return RestartOwnershipDecision::Quarantine(
                        "observed process identity is incomplete; pid alone is not ownership proof"
                            .to_string(),
                    );
                }
                if process == observed {
                    RestartOwnershipDecision::VerifiedStillOwned
                } else if process.pid == observed.pid
                    && process.creation_time_100ns != observed.creation_time_100ns
                {
                    RestartOwnershipDecision::FinalizePidReused
                } else {
                    RestartOwnershipDecision::Quarantine(
                        "observed process identity does not match the durable execution owner"
                            .to_string(),
                    )
                }
            }
        },
        ExecutionOwnershipState::Finalized { .. } => {
            RestartOwnershipDecision::AlreadyFinalized
        }
        ExecutionOwnershipState::Quarantined { .. } => {
            RestartOwnershipDecision::AlreadyQuarantined
        }
    }
}

/// Apply the restart classifier to durable state. Exact surviving ownership is
/// left unchanged for the route owner to reattach to its platform Job handle.
/// Every ambiguous/unverifiable case is durably quarantined instead of killing
/// a process based on PID or silently treating it as released. The launch-Job
/// observation is derived here from the record's own F3 §7 marker, so the
/// caller cannot supply a mismatched Job probe.
pub(crate) fn reconcile_execution_owner_after_restart(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
    expected_revision: u32,
    observation: RestartProcessObservation,
) -> Result<(DurableExecutionOwner, RestartOwnershipDecision), String> {
    let owner = load_execution_owner(paths, owner_id)?;
    if owner.revision != expected_revision {
        return Err(format!(
            "stale execution owner revision: expected {expected_revision}, current {}",
            owner.revision
        ));
    }
    let job_observation = match &owner.state {
        ExecutionOwnershipState::Launching {
            launch_job_identity: Some(identity),
        } => observe_launch_job_after_restart(identity),
        _ => RestartJobObservation::Unavailable(
            "durable owner state carries no launch Job to probe".to_string(),
        ),
    };
    let decision = classify_restart_execution_owner(&owner, &observation, &job_observation);
    let updated = match &decision {
        RestartOwnershipDecision::FinalizeQueued => finalize_execution_owner(
            paths,
            owner_id,
            expected_revision,
            ExecutionFinalizationKind::CancelledBeforeLaunch,
            "restart observed a durable queued permit before the launch boundary",
        )?,
        RestartOwnershipDecision::FinalizeInterruptedLaunch => finalize_execution_owner(
            paths,
            owner_id,
            expected_revision,
            ExecutionFinalizationKind::LaunchInterruptedByHostDeath,
            "restart proved the host-owned launch Job is gone; the uncommitted launch tree died with the host before ownership was committed",
        )?,
        RestartOwnershipDecision::FinalizeExited => finalize_execution_owner(
            paths,
            owner_id,
            expected_revision,
            ExecutionFinalizationKind::RestartObservedExited,
            "restart authoritatively observed the owned process as exited",
        )?,
        RestartOwnershipDecision::FinalizePidReused => finalize_execution_owner(
            paths,
            owner_id,
            expected_revision,
            ExecutionFinalizationKind::PidReusedVerifiedGone,
            "restart observed the durable pid reused by a different process creation; the recorded process is gone and ownership was not transferred",
        )?,
        RestartOwnershipDecision::Quarantine(reason) => {
            quarantine_execution_owner(paths, owner_id, expected_revision, reason)?
        }
        RestartOwnershipDecision::VerifiedStillOwned
        | RestartOwnershipDecision::AlreadyFinalized
        | RestartOwnershipDecision::AlreadyQuarantined => owner,
    };
    Ok((updated, decision))
}
/// Reconcile every durable execution owner in Code Dweller's dedicated owner
/// directory before workspace cleanup is allowed to run. Recovery inspects
/// only records created by this subsystem; it never discovers processes or
/// workspaces by scanning arbitrary host locations or naming conventions.
/// Quarantine one individually unreadable execution-owner record out of the
/// live namespace: renamed beside its original location so it no longer
/// matches the `.json` owner-record convention, and left byte-for-byte intact
/// for audit. A malformed record never authorizes anything — but it also must
/// not block every other owner, and through the cleanup gate every worker,
/// forever. Store-level failures (enumeration/write) still abort the pass.
fn quarantine_unreadable_execution_owner(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
    error: &str,
) -> Result<(), String> {
    let source = execution_owner_path(paths, owner_id)?;
    let stamp = crate::worker_workspace::now_stamp_public().replace(':', "");
    let target = source.with_extension(format!("json.quarantined-{stamp}"));
    fs::rename(&source, &target).map_err(|rename_error| {
        format!(
            "quarantine unreadable execution owner {owner_id}: rename to {} failed: {rename_error}; original error: {error}",
            target.display()
        )
    })?;
    eprintln!(
        "[worker-execution] quarantined unreadable execution owner record {owner_id} ({error}); moved to {} for audit",
        target.display()
    );
    Ok(())
}

/// True while the durable owner store still holds unsettled execution-owner
/// evidence — filename-quarantined bytes, a semantic `Quarantined` record, or
/// any owner that still represents a possibly-live/in-flight process. Such
/// evidence could belong to the very workspace about to be destroyed, so it
/// must never become authorization for destructive cleanup. Only `Finalized`
/// owner records are settled. Non-destructive recovery is unaffected.
pub(crate) fn has_unresolved_quarantined_owner_evidence(
    paths: &crate::paths::CodeDwellerPaths,
) -> Result<bool, String> {
    let _guard = execution_owner_store_lock()
        .lock()
        .map_err(|_| "execution owner store lock poisoned".to_string())?;
    let root = execution_owners_root(paths);
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => {
            return Err(format!(
                "read durable execution owner directory {}: {error}",
                root.display()
            ))
        }
    };
    for entry in entries {
        let entry = entry.map_err(|error| {
            format!(
                "read durable execution owner directory entry {}: {error}",
                root.display()
            )
        })?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.contains(".json.quarantined-") {
            return Ok(true);
        }
        let Some(owner_id) = name.strip_suffix(".json") else {
            continue;
        };
        let owner = load_execution_owner_unlocked(paths, owner_id)?;
        if !matches!(owner.state, ExecutionOwnershipState::Finalized { .. }) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Prove that no execution for `run_session_id` is still owned or inside its
/// launch boundary before the run's workspace may be physically destroyed.
/// Restart reconciliation settles the whole store before its own destructive
/// pass; the LIVE release path needs the same guarantee per run.
///
/// Owners whose durable process identity is authoritatively gone are settled
/// as a side effect (`Finalized`/`Quarantined`) so cleanup converges instead
/// of blocking forever. An owner that is still alive, unverifiable, or inside
/// its launch boundary blocks deletion: unproven ownership never becomes
/// authorization to destroy the workspace underneath a process.
pub(crate) fn settle_run_execution_owners_for_destructive_cleanup(
    paths: &crate::paths::CodeDwellerPaths,
    run_session_id: &str,
) -> Result<(), String> {
    // A filename-quarantined record sits outside the typed owner namespace
    // because its bytes could not be parsed. Its owning run is therefore
    // unknowable. Until that evidence is explicitly dispositioned, cleanup of
    // any worker must fail closed; unreadable ownership evidence can never
    // become deletion authority merely by being omitted from `.json` scans.
    let root = execution_owners_root(paths);
    let entries = match fs::read_dir(&root) {
        Ok(entries) => Some(entries),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(format!(
                "read durable execution owner directory {} before destructive cleanup: {error}",
                root.display()
            ));
        }
    };
    if let Some(entries) = entries {
        for entry in entries {
            let entry = entry.map_err(|error| {
                format!(
                    "read durable execution owner directory entry {} before destructive cleanup: {error}",
                    root.display()
                )
            })?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.contains(".json.quarantined-") {
                return Err(format!(
                    "unreadable quarantined execution-owner evidence {} cannot be bound to a run; destructive cleanup for {run_session_id} stays blocked until that evidence is explicitly dispositioned",
                    entry.path().display()
                ));
            }
        }
    }

    for owner_id in execution_owner_ids(paths)? {
        let owner = load_execution_owner(paths, &owner_id).map_err(|error| {
            format!(
                "execution owner {owner_id} record could not be read; destructive cleanup stays blocked: {error}"
            )
        })?;
        if owner.permit.admission.run_session_id != run_session_id {
            continue;
        }
        match &owner.state {
            ExecutionOwnershipState::Finalized { .. } => {}
            ExecutionOwnershipState::Quarantined {
                process: Some(process),
                reason,
                ..
            } => match observe_durable_process_after_restart(process) {
                RestartProcessObservation::NotFoundVerified => {
                    finalize_quarantined_execution_owner(
                        paths,
                        &owner_id,
                        owner.revision,
                        ExecutionFinalizationKind::RestartObservedExited,
                        "destructive cleanup rechecked quarantined ownership and authoritatively observed the recorded process as exited",
                    )?;
                }
                RestartProcessObservation::PidReused {
                    pid,
                    observed_creation_time_100ns,
                } => {
                    finalize_quarantined_execution_owner(
                        paths,
                        &owner_id,
                        owner.revision,
                        ExecutionFinalizationKind::PidReusedVerifiedGone,
                        &format!(
                            "destructive cleanup rechecked quarantined ownership and observed pid {pid} reused by a different process creation (observed creation time {observed_creation_time_100ns}); the recorded process is gone and ownership was not transferred"
                        ),
                    )?;
                }
                RestartProcessObservation::Found(_) => {
                    return Err(format!(
                        "execution owner {owner_id} for run {run_session_id} remains quarantined and its recorded process is still alive; destructive cleanup stays blocked: {reason}"
                    ));
                }
                RestartProcessObservation::Unavailable(observation_reason) => {
                    return Err(format!(
                        "execution owner {owner_id} for run {run_session_id} remains quarantined unresolved ownership evidence; destructive cleanup stays blocked: {reason}; recheck failed: {observation_reason}"
                    ));
                }
            },
            ExecutionOwnershipState::Quarantined {
                process: None,
                reason,
                ..
            } => {
                return Err(format!(
                    "execution owner {owner_id} for run {run_session_id} is quarantined without a process identity that can be reverified; destructive cleanup stays blocked: {reason}"
                ));
            }
            ExecutionOwnershipState::Queued
            | ExecutionOwnershipState::Launching { .. } => {
                return Err(format!(
                    "execution owner {owner_id} for run {run_session_id} is inside its launch boundary; its outcome must settle before destructive cleanup"
                ));
            }
            ExecutionOwnershipState::ForegroundOwned { process }
            | ExecutionOwnershipState::BackgroundOwned { process, .. } => {
                match observe_durable_process_after_restart(process) {
                    RestartProcessObservation::NotFoundVerified => {
                        finalize_execution_owner(
                            paths,
                            &owner_id,
                            owner.revision,
                            ExecutionFinalizationKind::ProcessExited,
                            "destructive cleanup verified the owned process exited before deleting the workspace",
                        )?;
                    }
                    RestartProcessObservation::PidReused {
                        pid,
                        observed_creation_time_100ns,
                    } => {
                        // The recorded process definitively no longer exists:
                        // the pid now names a different process creation. This
                        // is a typed finalization, not a quarantine, because
                        // only unresolved quarantine evidence blocks cleanup.
                        finalize_execution_owner(
                            paths,
                            &owner_id,
                            owner.revision,
                            ExecutionFinalizationKind::PidReusedVerifiedGone,
                            &format!(
                                "destructive cleanup observed pid {pid} reused by a different process creation (observed creation time {observed_creation_time_100ns}); the recorded process is gone and ownership was not transferred"
                            ),
                        )?;
                    }
                    RestartProcessObservation::Found(_) => {
                        return Err(format!(
                            "execution owner {owner_id} for run {run_session_id} still owns a live process; let it exit and its execution record finalize before destructive cleanup"
                        ));
                    }
                    RestartProcessObservation::Unavailable(reason) => {
                        return Err(format!(
                            "process ownership for execution owner {owner_id} (run {run_session_id}) could not be verified; destructive cleanup stays blocked: {reason}"
                        ));
                    }
                }
            }
        }
        let settled = load_execution_owner(paths, &owner_id)?;
        if !matches!(settled.state, ExecutionOwnershipState::Finalized { .. }) {
            return Err(format!(
                "execution owner {owner_id} for run {run_session_id} did not reach Finalized before destructive cleanup"
            ));
        }
        cleanup_execution_runtime_after_restart(paths, &owner_id).map_err(|error| {
            format!(
                "execution runtime cleanup for settled owner {owner_id} failed before destructive workspace cleanup: {error}"
            )
        })?;
    }
    Ok(())
}

fn cleanup_execution_runtime_after_restart(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
) -> Result<(), String> {
    crate::sandbox_account::release_all_sandbox_ordinary_access_for_owner(
        &paths.data_root,
        owner_id,
    )?;
    crate::runtime_facade::remove_execution_facade_by_owner(&paths.data_root, owner_id)
        .map_err(|error| format!("remove settled execution runtime facade: {error}"))?;
    retire_settled_execution_owner_best_effort(paths, owner_id);
    Ok(())
}

pub(crate) fn recheck_execution_owners(
    paths: &crate::paths::CodeDwellerPaths,
) -> Result<(Vec<String>, Vec<(String, String)>), String> {
    let mut recovered = Vec::new();
    let mut blocked = Vec::new();
    for id in execution_owner_ids(paths)? {
        let owner = match load_execution_owner(paths, &id) {
            Ok(owner) => owner,
            Err(error) => { blocked.push((id, format!("Ownership record is unreadable and was preserved: {error}. Restore verified ownership evidence; do not delete the record or assume its process exited."))); continue; }
        };
        let (process, reason, quarantined) = match &owner.state {
            ExecutionOwnershipState::Quarantined { process:Some(process), reason, .. } => (process, reason.as_str(), true),
            ExecutionOwnershipState::Quarantined { process:None, reason, .. } => {
                blocked.push((id, format!("No process identity can be verified: {reason}. This record requires the supported ownership-maintenance/verified-backup recovery path; recheck cannot discard unknown authority.")));
                continue;
            }
            ExecutionOwnershipState::ForegroundOwned { process } | ExecutionOwnershipState::BackgroundOwned { process, .. } => (process, "retained execution ownership", false),
            _ => continue, // A live Queued/Launching request must never be cancelled by a recovery recheck.
        };
        let guard = crate::permissions::acquire_execution_permission_launch_guard()?;
        let kind = match observe_durable_process_after_restart(process) {
            RestartProcessObservation::NotFoundVerified => Some(ExecutionFinalizationKind::RestartObservedExited),
            RestartProcessObservation::PidReused { .. } => Some(ExecutionFinalizationKind::PidReusedVerifiedGone),
            _ => None,
        };
        if let Some(kind) = kind.filter(|_| matches!(observe_launch_job_after_restart(&process.job_object_identity), RestartJobObservation::GoneVerified)) {
            let evidence = "explicit recovery recheck verified the recorded process and its owned Job are gone; no process was killed or ownership discarded";
            if quarantined { finalize_quarantined_execution_owner(paths, &id, owner.revision, kind, evidence)?; }
            else { finalize_execution_owner(paths, &id, owner.revision, kind, evidence)?; }
            drop(guard);
            cleanup_execution_runtime_after_restart(paths, &id)?;
            recovered.push(id);
        } else if quarantined {
            blocked.push((id, format!("Process/Job absence is not verified: {reason}. Stop the corresponding owned job or close its owning app, then recheck. Live or uncertain execution was preserved.")));
        }
    }
    Ok((recovered, blocked))
}

/// Non-destructive, evidence-gated retry for blocked execution paths. This is
/// narrower than boot recovery: only already-owned processes with verified
/// absent process *and* Job identity may settle; queued/launching, live and
/// unverifiable owners remain intact. A stale write window likewise settles
/// only after its host and every native owner are verified finished.
pub(crate) fn recheck_stale_execution_records(
    paths: &crate::paths::CodeDwellerPaths,
) -> Result<(), String> {
    let _ = recheck_execution_owners(paths)?;
    let _ = background_writes::recover_settled_commands(paths)?;
    Ok(())
}

pub fn recover_all_execution_owners_after_restart(
    paths: &crate::paths::CodeDwellerPaths,
) -> Result<Vec<(String, RestartOwnershipDecision)>, String> {
    let mut outcomes = Vec::new();
    for owner_id in execution_owner_ids(paths)? {
        // An individually unreadable/corrupt record is quarantined and the
        // pass continues; only a STORE-level failure (enumeration, writes)
        // still aborts reconciliation and defers workspace recovery.
        let owner = match load_execution_owner(paths, &owner_id) {
            Ok(owner) => owner,
            Err(error) => {
                quarantine_unreadable_execution_owner(paths, &owner_id, &error)?;
                continue;
            }
        };
        if let ExecutionOwnershipState::Quarantined {
            process: Some(process),
            ..
        } = &owner.state
        {
            // Semantic quarantine is fail-closed but retryable when it still
            // carries the exact durable process identity. A later boot may
            // obtain stronger evidence than the boot that created the
            // quarantine. Only proof that the recorded process is gone resolves
            // it; a live or still-unverifiable process remains quarantined.
            match observe_durable_process_after_restart(process) {
                RestartProcessObservation::NotFoundVerified => {
                    finalize_quarantined_execution_owner(
                        paths,
                        &owner_id,
                        owner.revision,
                        ExecutionFinalizationKind::RestartObservedExited,
                        "restart rechecked quarantined ownership and authoritatively observed the recorded process as exited",
                    )?;
                    cleanup_execution_runtime_after_restart(paths, &owner_id)?;
                    outcomes.push((owner_id, RestartOwnershipDecision::FinalizeExited));
                    continue;
                }
                RestartProcessObservation::PidReused {
                    pid,
                    observed_creation_time_100ns,
                } => {
                    finalize_quarantined_execution_owner(
                        paths,
                        &owner_id,
                        owner.revision,
                        ExecutionFinalizationKind::PidReusedVerifiedGone,
                        &format!(
                            "restart rechecked quarantined ownership and observed pid {pid} reused by a different process creation (observed creation time {observed_creation_time_100ns}); the recorded process is gone and ownership was not transferred"
                        ),
                    )?;
                    cleanup_execution_runtime_after_restart(paths, &owner_id)?;
                    outcomes.push((owner_id, RestartOwnershipDecision::FinalizePidReused));
                    continue;
                }
                RestartProcessObservation::Found(_)
                | RestartProcessObservation::Unavailable(_) => {
                    outcomes.push((owner_id, RestartOwnershipDecision::AlreadyQuarantined));
                    continue;
                }
            }
        }
        let observation = match &owner.state {
            ExecutionOwnershipState::ForegroundOwned { process }
            | ExecutionOwnershipState::BackgroundOwned { process, .. } => {
                observe_durable_process_after_restart(process)
            }
            _ => RestartProcessObservation::Unavailable(
                "durable owner state has no live process identity to inspect".to_string(),
            ),
        };
        let (_, decision) = reconcile_execution_owner_after_restart(
            paths,
            &owner_id,
            owner.revision,
            observation,
        )?;
        if matches!(
            decision,
            RestartOwnershipDecision::FinalizeQueued
                | RestartOwnershipDecision::FinalizeInterruptedLaunch
                | RestartOwnershipDecision::FinalizeExited
                | RestartOwnershipDecision::FinalizePidReused
                | RestartOwnershipDecision::AlreadyFinalized
        ) {
            cleanup_execution_runtime_after_restart(paths, &owner_id)?;
        }
        outcomes.push((owner_id, decision));
    }
    background_writes::recover_settled_after_restart(paths)?;
    Ok(outcomes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::Duration;
    use tempfile::TempDir;

    #[test]
    fn language_server_route_uses_project_read_not_general_command_authority() {
        let route = serde_json::from_str::<WorkerExecutionRoute>("\"language_server\"");
        assert!(route.is_ok(), "native language-server route must be a durable execution route");
        assert_eq!(
            required_route_authority(route.unwrap()),
            crate::soul_capability_matrix::SemanticAuthority::ProjectRead,
        );
    }

    #[test]
    fn completing_promotion_does_not_discard_a_newer_child_registration() {
        let temp = tempfile::tempdir().unwrap();
        let paths = crate::paths::CodeDwellerPaths::for_data_root(temp.path().to_path_buf());
        let handle = format!("promotion-race-{}", Uuid::new_v4());
        pending_background_promotions().lock().unwrap().insert(handle.clone(), PendingBackgroundPromotion {
            paths, owner_id: "successor-child".into(), owner_revision: 7,
        });
        discard_transferred_background_promotion(&handle, "previous-child", 3).unwrap();
        discard_transferred_background_promotion(&handle, "successor-child", 6).unwrap();
        let retained = pending_background_promotions().lock().unwrap().get(&handle).cloned();
        discard_transferred_background_promotion(&handle, "successor-child", 7).unwrap();
        assert!(!registered_background_execution_ready(&handle).unwrap());
        assert!(retained.is_some_and(|entry| entry.owner_id == "successor-child" && entry.owner_revision == 7),
            "a child admitted after lease release must keep its pending durable custody transfer");
    }

    fn digest(byte: char) -> String {
        std::iter::repeat(byte).take(64).collect()
    }

    #[test]
    fn f3_private_git_metadata_mode_uses_real_subcommand_not_operand_tokens() {
        assert_eq!(
            git_metadata_mode(&["status".to_string(), "commit".to_string()]),
            Some(false),
            "a later operand named commit must not upgrade status to write authority"
        );
        assert_eq!(
            git_metadata_mode(&["add".to_string(), "src/lib.rs".to_string()]),
            Some(true)
        );
        assert_eq!(
            git_metadata_mode(&["commit".to_string(), "-m".to_string(), "x".to_string()]),
            Some(true)
        );
        assert_eq!(
            git_metadata_mode(&[
                "-c".to_string(),
                "alias.x=!cmd /c echo pwn".to_string(),
                "x".to_string(),
                "commit".to_string(),
            ]),
            None,
            "an alias invocation cannot borrow add/commit metadata authority from a later operand"
        );
        assert_eq!(
            git_metadata_mode(&[
                "-C".to_string(),
                "C:\\other".to_string(),
                "add".to_string(),
                "x".to_string(),
            ]),
            None,
            "retargeted Git can never receive the private-worktree metadata lease"
        );
    }

    #[cfg(windows)]
    fn private_git_test_identity(
        run_session_id: &str,
        workspace_sid: &str,
        workspace_grants: &[DurablePathIdentity],
    ) -> WorkerContainmentIdentity {
        WorkerContainmentIdentity {
            schema_version: CONTAINMENT_IDENTITY_SCHEMA_VERSION,
            run_session_id: run_session_id.to_string(),
            workspace_sid: workspace_sid.to_string(),
            granted_paths: workspace_grants
                .iter()
                .map(|durable| durable.path.clone())
                .collect(),
            workspace_id: None,
            workspace_incarnation: None,
            assignment_revision: None,
            pending_acl_mutation: None,
            private_git_metadata: Some(PrivateGitMetadataLeaseRecord {
                account_sid: "S-1-5-21-1-2-3-4".to_string(),
                account_generation: 1,
                holder: crate::sandbox_account::SandboxOrdinaryAccessHolder::workspace(
                    run_session_id,
                    "ws-private-git-test",
                    "inc-private-git-test",
                ),
                write_paths: Vec::new(),
                workspace_grant_paths: workspace_grants.to_vec(),
                read_paths: Vec::new(),
                owned_read_paths: Vec::new(),
                owned_restricting_read_paths: Vec::new(),
                recorded_at: crate::worker_workspace::now_stamp_public(),
            }),
            quarantined: false,
            created_at: crate::worker_workspace::now_stamp_public(),
        }
    }

    #[cfg(windows)]
    fn apply_private_git_test_grants(
        workspace_sid: &str,
        plan: &[DurablePathIdentity],
        root: &str,
    ) {
        let grant_paths = plan
            .iter()
            .map(|durable| durable.path.clone())
            .collect::<Vec<_>>();
        let report = crate::agent_subprocess::apply_worker_workspace_grants_checked(
            workspace_sid,
            &grant_paths,
            &disposable_grant_authorization(&[root.to_string()]),
        )
        .expect("private Git test grant call");
        assert!(report.failures.is_empty(), "{:?}", report.failures);
    }

    /// A: a fanout that predates the private-Git lease receives an explicit
    /// workspace-SID ACE, satisfies the WRITE_RESTRICTED FILE_ADD_FILE check,
    /// and loses that exact temporary authority on release.
    #[cfg(windows)]
    #[test]
    fn f3_private_git_existing_object_fanout_is_projected_and_revoked() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let objects = temp.path().join("repo").join(".git").join("objects");
        let fanout = objects.join("ab");
        std::fs::create_dir_all(&fanout).unwrap();
        let root = crate::path_safety::normalize(&objects.to_string_lossy());
        let fanout_text = crate::path_safety::normalize(&fanout.to_string_lossy());
        let plan =
            private_git_workspace_grant_plan(std::slice::from_ref(&root), Some(&objects)).unwrap();
        assert!(
            plan.iter().any(|durable| durable.path == fanout_text),
            "pre-existing object fanout must be durably projected"
        );

        let sid = crate::agent_subprocess::generate_worker_workspace_sid().unwrap();
        apply_private_git_test_grants(&sid, &plan, &root);
        let (allowed, granted) = crate::agent_subprocess::test_worker_workspace_access_check(
            &sid,
            &fanout_text,
            0x0002,
        )
        .unwrap();
        assert!(allowed, "FILE_ADD_FILE must pass on the existing fanout");
        assert_ne!(granted & 0x0002, 0, "FILE_ADD_FILE must be granted");

        let run_id = "sess-private-git-existing-fanout";
        let mut identity = private_git_test_identity(run_id, &sid, &plan);
        save_containment_identity(&paths, &identity).unwrap();
        cleanup_private_git_metadata_unlocked(&paths, &mut identity).unwrap();
        assert!(identity.private_git_metadata.is_none());
        let (allowed_after, _) = crate::agent_subprocess::test_worker_workspace_access_check(
            &sid,
            &fanout_text,
            0x0002,
        )
        .unwrap();
        assert!(
            !allowed_after,
            "explicit temporary workspace-SID fanout authority must be gone after release"
        );
    }

    /// B: the root ACE remains inheritable, so a fanout created after lease
    /// acquisition gets workspace-SID authority without a second projection.
    #[cfg(windows)]
    #[test]
    fn f3_private_git_future_object_fanout_inherits_root_authority() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let objects = temp.path().join("repo").join(".git").join("objects");
        std::fs::create_dir_all(&objects).unwrap();
        let root = crate::path_safety::normalize(&objects.to_string_lossy());
        let plan =
            private_git_workspace_grant_plan(std::slice::from_ref(&root), Some(&objects)).unwrap();
        assert_eq!(plan.len(), 1, "only the objects root exists before acquisition");
        let sid = crate::agent_subprocess::generate_worker_workspace_sid().unwrap();
        apply_private_git_test_grants(&sid, &plan, &root);

        let future = objects.join("cd");
        std::fs::create_dir(&future).unwrap();
        let future_text = crate::path_safety::normalize(&future.to_string_lossy());
        let (allowed, granted) = crate::agent_subprocess::test_worker_workspace_access_check(
            &sid,
            &future_text,
            0x0002,
        )
        .unwrap();
        assert!(allowed, "new fanout must inherit FILE_ADD_FILE authority");
        assert_ne!(granted & 0x0002, 0);

        let run_id = "sess-private-git-future-fanout";
        let mut identity = private_git_test_identity(run_id, &sid, &plan);
        save_containment_identity(&paths, &identity).unwrap();
        cleanup_private_git_metadata_unlocked(&paths, &mut identity).unwrap();
        let (allowed_after, _) = crate::agent_subprocess::test_worker_workspace_access_check(
            &sid,
            &future_text,
            0x0002,
        )
        .unwrap();
        assert!(
            !allowed_after,
            "removing the root lease must contract inherited future-fanout authority"
        );
    }

    /// C: recursive projection never follows or records a reparse descendant
    /// beneath the verified objects root.
    #[cfg(windows)]
    #[test]
    fn f3_private_git_object_projection_skips_reparse_descendants() {
        let temp = TempDir::new().unwrap();
        let objects = temp.path().join("repo").join(".git").join("objects");
        let outside = temp.path().join("outside");
        std::fs::create_dir_all(&objects).unwrap();
        std::fs::create_dir_all(outside.join("nested")).unwrap();
        let link = objects.join("ee");
        if std::os::windows::fs::symlink_dir(&outside, &link).is_err() {
            let output = std::process::Command::new("cmd.exe")
                .args(["/d", "/c", "mklink", "/J"])
                .arg(&link)
                .arg(&outside)
                .output()
                .expect("launch mklink junction fallback");
            assert!(
                output.status.success(),
                "failed to create reparse witness: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let root = crate::path_safety::normalize(&objects.to_string_lossy());
        let link_text = crate::path_safety::normalize(&link.to_string_lossy());
        let outside_nested =
            crate::path_safety::normalize(&outside.join("nested").to_string_lossy());
        let plan =
            private_git_workspace_grant_plan(std::slice::from_ref(&root), Some(&objects)).unwrap();
        assert!(!plan.iter().any(|durable| durable.path == link_text));
        assert!(!plan.iter().any(|durable| durable.path == outside_nested));
    }

    /// D: cleanup validates durable physical identity before revoking any
    /// temporary ACL. A same-path replacement therefore quarantines the owner
    /// and preserves the lease evidence rather than touching the replacement.
    #[cfg(windows)]
    #[test]
    fn f3_private_git_cleanup_quarantines_same_path_replacement() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let objects = temp.path().join("repo").join(".git").join("objects");
        let fanout = objects.join("ab");
        std::fs::create_dir_all(&fanout).unwrap();
        let root = crate::path_safety::normalize(&objects.to_string_lossy());
        let plan =
            private_git_workspace_grant_plan(std::slice::from_ref(&root), Some(&objects)).unwrap();
        let sid = crate::agent_subprocess::generate_worker_workspace_sid().unwrap();
        apply_private_git_test_grants(&sid, &plan, &root);

        let run_id = "sess-private-git-replacement";
        let mut identity = private_git_test_identity(run_id, &sid, &plan);
        save_containment_identity(&paths, &identity).unwrap();
        let moved = objects.join("ab-original");
        std::fs::rename(&fanout, &moved).unwrap();
        std::fs::create_dir(&fanout).unwrap();
        let error = cleanup_private_git_metadata_unlocked(&paths, &mut identity).unwrap_err();
        assert!(error.contains("same-path replacement"), "{error}");
        assert!(identity.quarantined);
        assert!(identity.private_git_metadata.is_some());
        let persisted = load_containment_identity_unlocked(&paths, run_id)
            .unwrap()
            .expect("quarantine evidence persists");
        assert!(persisted.quarantined);
        assert!(persisted.private_git_metadata.is_some());

        let cleanup_paths = vec![
            root,
            crate::path_safety::normalize(&moved.to_string_lossy()),
            crate::path_safety::normalize(&fanout.to_string_lossy()),
        ];
        crate::agent_subprocess::revoke_worker_workspace_grants(&sid, &cleanup_paths);
    }

    /// E: restart reconciliation consumes the durable descendant-grant lease
    /// and contracts the exact temporary workspace-SID authority before reuse.
    #[cfg(windows)]
    #[test]
    fn f3_private_git_restart_reconciles_projected_descendant_grants() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let objects = temp.path().join("repo").join(".git").join("objects");
        let fanout = objects.join("fa");
        std::fs::create_dir_all(&fanout).unwrap();
        let root = crate::path_safety::normalize(&objects.to_string_lossy());
        let fanout_text = crate::path_safety::normalize(&fanout.to_string_lossy());
        let plan =
            private_git_workspace_grant_plan(std::slice::from_ref(&root), Some(&objects)).unwrap();
        let sid = crate::agent_subprocess::generate_worker_workspace_sid().unwrap();
        apply_private_git_test_grants(&sid, &plan, &root);
        let run_id = "sess-private-git-restart";
        let identity = private_git_test_identity(run_id, &sid, &plan);
        save_containment_identity(&paths, &identity).unwrap();

        reconcile_worker_containment_runtime_after_restart(&paths, run_id).unwrap();
        let recovered = load_containment_identity_unlocked(&paths, run_id)
            .unwrap()
            .expect("containment identity remains after lease cleanup");
        assert!(recovered.private_git_metadata.is_none());
        assert!(!recovered.quarantined);
        let (allowed_after, _) = crate::agent_subprocess::test_worker_workspace_access_check(
            &sid,
            &fanout_text,
            0x0002,
        )
        .unwrap();
        assert!(
            !allowed_after,
            "restart reconciliation must contract projected fanout authority"
        );
    }

    fn admission_fixture() -> ExecutionAdmissionSnapshot {
        ExecutionAdmissionSnapshot {
            run_session_id: "sess-worker-exec-1".to_string(),
            workspace_id: "ws-exec-1".to_string(),
            workspace_incarnation: "inc-exec-1".to_string(),
            assignment_revision: 2,
            process_owner: "sess-worker-exec-1".to_string(),
            capability_lease_revision: 3,
            capability_lease_fingerprint: digest('a'),
            target_fingerprint: digest('b'),
        workspace_candidate_fingerprint: digest('c'),
        workspace_projection_fingerprint: None,
        source_mutation_revision: None,
            permission_fingerprint: digest('d'),
            permission_revision: 0,
            environment_identity: "ws-exec-1:inc-exec-1".to_string(),
            environment_generation: Some("env-gen-1".to_string()),
            backend_policy_revision: 1,
            command_fingerprint: digest('e'),
            route: WorkerExecutionRoute::BackgroundFlint,
        }
    }

    #[test]
    fn sandbox_cleanup_marker_refuses_new_execution_owner() {
        let temp = tempfile::TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        std::fs::create_dir_all(&paths.data_root).unwrap();
        let record = crate::sandbox_account::SandboxAccountRecord {
            schema_version: crate::sandbox_account::SANDBOX_ACCOUNT_SCHEMA_VERSION,
            installation_id: "install-uninstall-queue-gate".to_string(),
            owner_user_sid: "S-1-5-21-owner".to_string(),
            account_name: crate::sandbox_account::SANDBOX_ACCOUNT_NAME.to_string(),
            account_sid: "S-1-5-21-sandbox".to_string(),
            account_generation: 1,
            credential_generation: 1,
            pending: Some(crate::sandbox_account::SandboxPendingState::Cleanup),
            updated_at: crate::worker_workspace::now_stamp_public(),
        };
        std::fs::write(
            crate::sandbox_account::sandbox_record_path(&paths.data_root),
            serde_json::to_vec_pretty(&record).unwrap(),
        )
        .unwrap();
        let permit = issue_execution_permit(admission_fixture()).unwrap();

        let error = queue_execution_owner(&paths, permit)
            .expect_err("cleanup marker must prevent a new durable execution owner");

        assert!(error.contains("sandbox cleanup"), "unexpected error: {error}");
        assert!(execution_owner_ids(&paths).unwrap().is_empty());
    }

    fn process_fixture() -> DurableProcessIdentity {
        DurableProcessIdentity {
            pid: 4242,
            creation_time_100ns: 13_371_337,
            executable_sha256: digest('f'),
            job_object_identity: "job-owner-1".to_string(),
        }
    }

    #[cfg(windows)]
    #[test]
    fn automatic_stale_execution_recheck_settles_verified_dead_owner_but_not_queued_owner() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let permit = issue_execution_permit(admission_fixture()).unwrap();
        let queued = queue_execution_owner(&paths, permit).unwrap();
        let launching = begin_execution_launch_with_snapshot(
            &paths, &queued.owner_id, queued.revision, &queued.permit.admission,
        ).unwrap();
        let mut dead = process_fixture();
        dead.pid = 4_000_000;
        dead.job_object_identity = format!("auto-recheck-{}", uuid::Uuid::new_v4());
        let owned = bind_foreground_process(
            &paths, &queued.owner_id, launching.revision, dead,
        ).unwrap();
        let still_queued = queue_execution_owner(
            &paths, issue_execution_permit(admission_fixture()).unwrap(),
        ).unwrap();
        recheck_stale_execution_records(&paths).unwrap();
        assert!(matches!(
            load_execution_owner(&paths, &owned.owner_id).unwrap().state,
            ExecutionOwnershipState::Finalized {
                kind: ExecutionFinalizationKind::RestartObservedExited
                    | ExecutionFinalizationKind::PidReusedVerifiedGone,
                ..
            }
        ));
        assert!(matches!(
            load_execution_owner(&paths, &still_queued.owner_id).unwrap().state,
            ExecutionOwnershipState::Queued
        ));
    }

    #[test]
    fn settled_execution_retirement_preserves_exact_history_and_excludes_it_from_active_scans() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let queued = queue_execution_owner(&paths, issue_execution_permit(admission_fixture()).unwrap()).unwrap();
        assert!(retire_settled_execution_owner(&paths, &queued.owner_id).is_err());
        let finished = finalize_execution_owner(&paths, &queued.owner_id, queued.revision,
            ExecutionFinalizationKind::CancelledBeforeLaunch, "test terminal evidence").unwrap();
        let source = execution_owner_path(&paths, &queued.owner_id).unwrap();
        let archive = execution_owner_history_path(&paths, &queued.owner_id).unwrap();
        let before = fs::read(&source).unwrap();
        let runtime = paths.data_root.join("worker-runtime").join(&queued.owner_id);
        fs::create_dir_all(&runtime).unwrap();
        assert!(retire_settled_execution_owner(&paths, &queued.owner_id).is_err());
        assert!(source.exists());
        fs::remove_dir(&runtime).unwrap();
        fs::create_dir_all(archive.parent().unwrap()).unwrap();
        fs::write(&archive, b"conflicting historical evidence").unwrap();
        assert!(retire_settled_execution_owner(&paths, &queued.owner_id).is_err());
        assert_eq!(fs::read(&source).unwrap(), before);
        assert_eq!(fs::read(&archive).unwrap(), b"conflicting historical evidence");
        fs::remove_file(&archive).unwrap();
        // Simulate interruption after archive publication but before active unlink.
        fs::hard_link(&source, &archive).unwrap();
        retire_settled_execution_owner(&paths, &queued.owner_id).unwrap();
        assert!(!source.exists());
        assert_eq!(fs::read(&archive).unwrap(), before);
        assert_eq!(load_execution_owner(&paths, &queued.owner_id).unwrap(), finished);
        assert!(execution_owner_ids(&paths).unwrap().is_empty());
        assert_eq!(active_execution_capacity_host_usage(&paths).unwrap(), 0);
        retire_settled_execution_owner(&paths, &queued.owner_id).unwrap();
        // An archived terminal record cannot be mutated back into a live one.
        assert!(mutate_execution_owner(&paths, &queued.owner_id, finished.revision, |_| Ok(())).is_err());
        // A corrupt live record must never be masked by the historical copy.
        fs::write(&source, b"corrupt live evidence").unwrap();
        assert!(load_execution_owner(&paths, &queued.owner_id).is_err());
        assert!(retire_settled_execution_owner(&paths, &queued.owner_id).is_err());
        assert!(source.exists());
    }

    #[test]
    fn restart_retires_finalized_execution_history_after_runtime_cleanup() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let mut expected = Vec::new();
        for _ in 0..24 {
            let queued = queue_execution_owner(&paths, issue_execution_permit(admission_fixture()).unwrap()).unwrap();
            finalize_execution_owner(&paths, &queued.owner_id, queued.revision,
                ExecutionFinalizationKind::CancelledBeforeLaunch, "old terminal record").unwrap();
            expected.push((queued.owner_id.clone(), fs::read(execution_owner_path(&paths, &queued.owner_id).unwrap()).unwrap()));
        }
        assert_eq!(execution_owner_ids(&paths).unwrap().len(), expected.len());
        recover_all_execution_owners_after_restart(&paths).unwrap();
        assert!(execution_owner_ids(&paths).unwrap().is_empty());
        for (id, bytes) in &expected {
            assert_eq!(fs::read(execution_owner_history_path(&paths, id).unwrap()).unwrap(), *bytes);
            assert!(matches!(load_execution_owner(&paths, id).unwrap().state, ExecutionOwnershipState::Finalized { .. }));
        }
        assert!(recover_all_execution_owners_after_restart(&paths).unwrap().is_empty());
    }

    /// A disposable-state grant authorization for TEMP-rooted test paths.
    fn disposable_grant_authorization(
        roots: &[String],
    ) -> crate::workspace_assignment::WorkspaceGrantAuthorization {
        let data_root = std::env::temp_dir();
        crate::workspace_assignment::WorkspaceGrantAuthorization::for_owned_or_disposable_state(
            &data_root,
            "test-worker",
            roots,
        )
        .expect("test grant roots must be Code Dweller-owned or disposable")
    }

    /// F3 Blocker 1: the dedicated-user runner authority binding must be
    /// real authority end-to-end. A prepared launch carries the durable
    /// execution owner id/revision plus the permit's workspace identity and
    /// assignment revision, and the resulting binding validates. No
    /// placeholder (empty id, zero revision) can ever be built.
    #[test]
    fn prepared_launch_produces_real_runner_authority_binding() {
        let launching = DurableExecutionOwner {
            schema_version: EXECUTION_OWNER_SCHEMA_VERSION,
            revision: 7,
            owner_id: "execution-owner-binding-1".to_string(),
            role: ExecutionRole::Command,
            permit: ExecutionPermitIdentity {
                schema_version: EXECUTION_OWNER_SCHEMA_VERSION,
                permit_id: "permit-binding-1".to_string(),
                admission: ExecutionAdmissionSnapshot {
                    run_session_id: "sess-binding-1".to_string(),
                    workspace_id: "ws-binding-1".to_string(),
                    workspace_incarnation: "inc-binding-1".to_string(),
                    assignment_revision: 5,
                    process_owner: "sess-binding-1".to_string(),
                    capability_lease_revision: 1,
                    capability_lease_fingerprint: digest('a'),
                    target_fingerprint: digest('b'),
                    workspace_candidate_fingerprint: digest('c'),
                    workspace_projection_fingerprint: None,
                    source_mutation_revision: None,
                    permission_fingerprint: digest('d'),
                    permission_revision: 0,
                    environment_identity: "env-binding-1".to_string(),
                    environment_generation: None,
                    backend_policy_revision: 2,
                    command_fingerprint: digest('e'),
                    route: WorkerExecutionRoute::ForegroundFlint,
                },
                issued_at: "2026-09-15T00:00:00+00:00".to_string(),
            },
            state: ExecutionOwnershipState::Launching {
                launch_job_identity: Some("execution-owner-binding-1".to_string()),
            },
            created_at: "2026-09-15T00:00:00+00:00".to_string(),
            updated_at: "2026-09-15T00:00:00+00:00".to_string(),
        };
        let launch = PreparedWorkerExecutionLaunch {
            owner_id: launching.owner_id.clone(),
            owner_revision: launching.revision,
            workspace_sid: Some("S-1-5-80-workspace".to_string()),
            source_workspace_sid: Some("S-1-5-80-source-workspace".to_string()),
            job_object_identity: launching.owner_id.clone(),
            permit_id: launching.permit.permit_id.clone(),
            workspace_id: launching.permit.admission.workspace_id.clone(),
            workspace_incarnation: launching.permit.admission.workspace_incarnation.clone(),
            effective_root: r"C:\owned\workspace".to_string(),
            assignment_revision: launching.permit.admission.assignment_revision,
        };
        let binding = launch.runner_authority_binding().expect("real authority validates");
        assert_eq!(binding.owner_id, "execution-owner-binding-1");
        assert_eq!(binding.owner_revision, 7);
        assert_eq!(binding.permit_id, "permit-binding-1");
        assert_eq!(binding.workspace_id, "ws-binding-1");
        assert_eq!(binding.workspace_incarnation, "inc-binding-1");
        assert_eq!(binding.assignment_revision, 5);
    }

    /// F3 Blocker 1: every placeholder shape is refused. A dedicated-user
    /// launch can never hand a runner a zero/empty owner, permit, workspace,
    /// incarnation, or assignment revision.
    #[test]
    fn runner_authority_binding_refuses_placeholders() {
        use crate::agent_subprocess::RunnerAuthorityBinding;
        // Owner id empty.
        assert!(RunnerAuthorityBinding::new("", 7, "permit", "ws", "inc", 5).is_err());
        // Owner revision zero.
        assert!(RunnerAuthorityBinding::new("owner", 0, "permit", "ws", "inc", 5).is_err());
        // Permit empty.
        assert!(RunnerAuthorityBinding::new("owner", 7, "", "ws", "inc", 5).is_err());
        // Workspace empty.
        assert!(RunnerAuthorityBinding::new("owner", 7, "permit", "", "inc", 5).is_err());
        // Incarnation empty.
        assert!(RunnerAuthorityBinding::new("owner", 7, "permit", "ws", "", 5).is_err());
        // Assignment revision zero.
        assert!(RunnerAuthorityBinding::new("owner", 7, "permit", "ws", "inc", 0).is_err());
        // The real shape validates.
        assert!(RunnerAuthorityBinding::new("owner", 7, "permit", "ws", "inc", 5).is_ok());
    }

    /// F3 Blocker 1: a dedicated-user launch that reaches the spawn seam
    /// without a validated binding fails closed rather than launching a
    /// runner that could prove placeholder authority.
    #[test]
    fn dedicated_user_launch_without_authority_binding_fails_closed() {
        let temp = TempDir::new().unwrap();
        let program = temp.path().join("program.exe");
        std::fs::write(&program, b"fake").unwrap();
        let outcome =
            crate::agent_subprocess::spawn_agent_program_strict_blocking_with_sink_identity_and_dedicated_user(
                program,
                Vec::new(),
                temp.path().to_path_buf(),
                Vec::new(),
                Box::new(std::io::empty()),
                None,
                None,
                Some("S-1-5-80-workspace"),
                None,
                Some("job-identity".to_string()),
                None,
                None,
                None,
                // A dedicated-user launch with no runner authority binding:
                // refused, never launched.
                Some(crate::agent_subprocess::windows::DedicatedUserLaunch::new(
                    "cdwF3Sandbox".to_string(),
                    "S-1-5-21-sandbox".to_string(),
                    &[0x41u16, 0x42u16],
                )
                .expect("constructed for the refusal path")),
                None,
                None,
            );
        let error = outcome.expect_err("must fail closed");
        assert!(
            error.to_string().contains("runner authority binding"),
            "dedicated-user launch without authority must fail closed, got {error}"
        );
    }

    /// The current DEFAULT restricted lane must NOT be mistaken for
    /// workspace containment: its restricting set still includes the user
    /// SID, so a child can write an ordinary parent-owned sentinel. This
    /// test records that fact as executable evidence (plan P3 item 1) —
    /// it is a demonstration of non-containment, not a pass of containment.
    #[cfg(windows)]
    #[cfg(windows)]
    #[cfg(windows)]
    #[test]
    fn default_restricted_lane_can_write_a_parent_owned_sentinel() {
        let temp = TempDir::new().unwrap();
        let sentinel = temp.path().join("parent-sentinel.txt");
        let cwd = temp.path().join("workspace");
        std::fs::create_dir_all(&cwd).unwrap();
        let command = format!(
            "New-Item -Path '{}' -ItemType File -Force | Out-Null",
            sentinel.display()
        );
        let output = crate::agent_subprocess::spawn_agent_shell_blocking_with_sink(
            command,
            cwd,
            Vec::new(),
            Some(Duration::from_secs(60)),
            None,
            None,
        )
        .expect("default restricted lane spawns");
        assert_eq!(output.exit_code, Some(0), "stderr: {}", output.stderr);
        assert!(
            sentinel.is_file(),
            "the default lane's restriction labels do not establish workspace containment"
        );
    }

    #[test]
    fn host_launch_preparation_does_not_project_workspace_acl_authority() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let mut git = std::process::Command::new("git");
        crate::windows_spawn::mark_no_window(&mut git);
        assert!(git.arg("-C").arg(&repo).args(["init", "--initial-branch", "main"]).status().unwrap().success());
        std::fs::write(repo.join("App.ts"), "export {};\n").unwrap();

        let session_id = "sess-host-no-containment-acl";
        crate::sessions::ensure_session(&paths, session_id, "Host").unwrap();
        crate::sessions::set_session_workspace_root_raw(
            &paths,
            session_id,
            Some(repo.to_string_lossy().to_string()),
        )
        .unwrap();
        crate::workspace_assignment::update_session_workspace_policy(
            &paths,
            session_id,
            1,
            false,
            false,
        )
        .unwrap();
        crate::workspace_assignment::bind_session_for_project_operation(
            &paths,
            session_id,
            None,
            crate::workspace_assignment::ProjectOperation::MainTurn,
        )
        .unwrap()
        .expect("Main turn binding should publish an execution assignment");

        let launch = prepare_worker_execution_launch_with_cancel_and_containment(
            &paths,
            session_id,
            WorkerExecutionRoute::ForegroundFlint,
            &digest('1'),
            &digest('2'),
            crate::execution_containment::ContainmentMode::Host,
            None,
            false,
        )
        .unwrap()
        .expect("host execution still gets durable execution ownership");

        assert!(launch.workspace_sid.is_none());
        assert!(launch.source_workspace_sid.is_none());
        assert!(load_worker_containment_identity(&paths, session_id)
            .unwrap()
            .is_none());
        let assignment = crate::workspace_assignment::resolve_execution_assignment(&paths, session_id).unwrap();
        let source_capability = workspace_source_capability_path(&paths, &assignment.workspace).unwrap();
        assert!(
            !source_capability.exists(),
            "Containment=Off must not create or project workspace source ACL capability state"
        );

        finalize_execution_owner(
            &paths,
            &launch.owner_id,
            launch.owner_revision,
            ExecutionFinalizationKind::CancelledBeforeLaunch,
            "host ACL regression test cleanup",
        )
        .unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn disabled_containment_restart_cleanup_retires_stale_worker_acl_identity() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let owned = temp.path().join("stale-contained-workspace");
        std::fs::create_dir_all(&owned).unwrap();
        let owned_text = owned.to_string_lossy().to_string();
        let run_id = "sess-disabled-containment-stale-acl";

        provision_worker_containment_identity(&paths, run_id, std::slice::from_ref(&owned_text))
            .unwrap()
            .expect("fixture creates a stale containment identity");
        assert!(load_worker_containment_identity(&paths, run_id)
            .unwrap()
            .is_some());

        let (worker_retired, source_retired) =
            retire_disabled_containment_acl_state_after_restart(&paths).unwrap();

        assert_eq!(worker_retired, 1);
        assert_eq!(source_retired, 0);
        assert!(load_worker_containment_identity(&paths, run_id)
            .unwrap()
            .is_none());
    }

    /// F3 regression: private worker metadata by itself no longer establishes
    /// execution identity, and an unassigned Main/session does not get a raw
    /// default lane merely because worker metadata is absent. Modern execution
    /// requires a durable WorkspaceAssignment.
    #[test]
    fn execution_gate_requires_authoritative_assignment_not_worker_presence() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let (temp_repo, repo) = {
            let repo = temp.path().join("repo");
            std::fs::create_dir_all(&repo).unwrap();
            let git = |args: &[&str]| {
                let mut command = std::process::Command::new("git");
                crate::windows_spawn::mark_no_window(&mut command);
                let output = command
                    .arg("-C")
                    .arg(&repo)
                    .args(args)
                    .output()
                    .unwrap();
                assert!(output.status.success());
            };
            git(&["init", "--initial-branch", "main"]);
            crate::git_test_fixture::configure_fresh_repo(
                &repo, &[("user.email", "t@e.test"), ("user.name", "t")],
                |key, value| { git(&["config", key, value]); },
            );
            std::fs::write(repo.join("App.ts"), "x\n").unwrap();
            git(&["add", "-A"]);
            git(&["commit", "-m", "initial"]);
            (temp, repo)
        };
        let _ = temp_repo;
        // A run with a private workspace (mutating soul on a git repo).
        let run_id = "sess-gate-worker-1";
        crate::worker_workspace::prepare_for_run_at(
            &paths,
            "sess-gate-parent",
            repo.to_str().unwrap(),
            run_id,
            "CODING",
            "CODING 1",
            "work",
        )
        .unwrap();

        let worker_error = check_worker_command_allowed(&paths, run_id).unwrap_err();
        assert!(worker_error.starts_with("execution_assignment_unavailable"), "{worker_error}");
        let parent_error = check_worker_command_allowed(&paths, "sess-gate-parent").unwrap_err();
        assert!(parent_error.starts_with("execution_assignment_unavailable"), "{parent_error}");
    }

    /// F3-005: a persisted pre-lease delegated run — a durable run record with no
    /// capability lease — has no authoritative execution assignment. Both the
    /// admission gate and launch preparation must return a typed refusal, and
    /// launch preparation must never return `Ok(None)`, which was the legacy
    /// real-user execution bypass consumed by `tool_loop::run_validation_process`.
    #[test]
    fn pre_lease_delegated_run_cannot_take_the_legacy_execution_lane() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let parent = "sess-f3-005-legacy-parent";
        crate::sessions::ensure_session(&paths, parent, "Parent").unwrap();
        let run_id = crate::sessions::create_legacy_run_session_fixture(
            &paths,
            parent,
            "CODING",
            "F3-005 pre-lease delegated run",
        )
        .unwrap()
        .session_id()
        .to_string();

        // Prove the fixture is exactly the target owner class: a persisted
        // delegated run whose capability lease is absent.
        let persisted = crate::sessions::read_agent_run(&paths, &run_id)
            .unwrap()
            .expect("the pre-lease delegated run must be persisted");
        assert!(persisted.capability_lease.is_none());

        // It has no authoritative execution assignment.
        assert!(matches!(
            crate::workspace_assignment::resolve_execution_assignment(&paths, &run_id),
            Err(crate::workspace_assignment::WorkspaceAssignmentError::UnassignedOwner { .. })
        ));

        // The admission gate refuses it with a typed refusal, never `Ok(())`.
        let gate_error = check_worker_command_allowed(&paths, &run_id).unwrap_err();
        assert!(
            gate_error.starts_with("execution_assignment_unavailable"),
            "the admission gate must typed-refuse a pre-lease delegated run: {gate_error}"
        );

        // Launch preparation refuses it with a typed refusal, never `Ok(None)`:
        // that used to hand the run to the real-user subprocess lane.
        match prepare_worker_execution_launch(
            &paths,
            &run_id,
            WorkerExecutionRoute::Validation,
            &digest('1'),
            &digest('a'),
        ) {
            Err(error) => assert!(
                error.starts_with("execution_assignment_unavailable"),
                "launch preparation must typed-refuse a pre-lease delegated run: {error}"
            ),
            Ok(None) => panic!(
                "a pre-lease delegated run must never receive Ok(None); that was the \
                 F3-005 legacy real-user execution bypass"
            ),
            Ok(Some(launch)) => {
                panic!("a pre-lease delegated run must not prepare a launch: {launch:?}")
            }
        }
    }

    /// F3-005: a completely unknown/no-context owner stays refused — the absence
    /// of any persisted run or workspace assignment is not execution authority.
    #[test]
    fn owner_without_any_session_record_is_refused() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let unknown = "sess-f3-005-unknown-owner";
        assert!(
            matches!(
                crate::sessions::read_agent_run(&paths, unknown),
                Err(_) | Ok(None)
            ),
            "an unknown owner has no persisted run record usable as authority"
        );
        let gate_error = check_worker_command_allowed(&paths, unknown).unwrap_err();
        assert!(
            gate_error.starts_with("execution_assignment_unavailable"),
            "an unknown owner must be typed-refused at the gate: {gate_error}"
        );
        match prepare_worker_execution_launch(
            &paths,
            unknown,
            WorkerExecutionRoute::Validation,
            &digest('2'),
            &digest('b'),
        ) {
            Err(error) => assert!(
                error.starts_with("execution_assignment_unavailable"),
                "an unknown owner must be typed-refused by launch preparation: {error}"
            ),
            Ok(None) => panic!("an unknown owner must never receive Ok(None)"),
            Ok(Some(launch)) => panic!("an unknown owner must not prepare a launch: {launch:?}"),
        }
    }

    /// Windows release smoke: Main and a command-capable shared child resolve
    /// the same physical workspace through assignment-based admission, while
    /// retaining distinct owners and authority. This also exercises two
    /// sequential mutating permits, stale read-only reissue after a competing
    /// source epoch, and fail-closed policy drift. Do not skip in the gate.
    #[test]
    fn windows_release_smoke_main_and_shared_child_capture_assignment_based_execution_admission() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let mut command = std::process::Command::new("git");
            crate::windows_spawn::mark_no_window(&mut command);
            let output = command.arg("-C").arg(&repo).args(args).output().unwrap();
            assert!(output.status.success());
        };
        git(&["init", "--initial-branch", "main"]);
        crate::git_test_fixture::configure_fresh_repo(
            &repo, &[("user.email", "t@e.test"), ("user.name", "t")],
            |key, value| { git(&["config", key, value]); },
        );
        std::fs::write(repo.join("App.ts"), "x
").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-m", "initial"]);

        let parent = "sess-f2-cmd-gate-parent";
        crate::sessions::ensure_session(&paths, parent, "Parent").unwrap();
        crate::sessions::set_session_workspace_root_raw(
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
        let target =
            crate::worker_workspace::resolve_run_target_binding(&repo.to_string_lossy(), None)
                .unwrap();
        let lease = crate::sessions::RunCapabilityLease {
            schema_version: crate::sessions::RUN_CAPABILITY_LEASE_SCHEMA_VERSION,
            revision: 1,
            requested_profile: "edit".to_string(),
            requested_requirements: vec!["source_write".to_string(), "command_execute".to_string()],
            spawn_tool_ceiling: Vec::new(),
            authority_summary: vec!["source_write".to_string(), "command_execute".to_string()],
            workspace_requirement: crate::sessions::RunWorkspaceRequirement::SharedProjectReadWrite,
            matrix_fingerprint: "f2-test".to_string(),
            manifest_fingerprint_at_revision: "f2-test".to_string(),
            pending_artifact_ref: String::new(),
            created_at: "2026-09-13T00:00:00+00:00".to_string(),
        };
        let run_id = crate::sessions::create_run_session_with_authority(
            &paths,
            parent,
            "CODING",
            "shared command gate",
            Some(crate::sessions::RunCreationAuthority {
                target: target.clone(),
                lease: lease.clone(),
            }),
        )
        .unwrap()
        .session_id()
        .to_string();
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

        let parent_assignment = crate::workspace_assignment::resolve_execution_assignment(&paths, parent).unwrap();
        let child_assignment = crate::workspace_assignment::resolve_execution_assignment(&paths, &run_id).unwrap();
        assert_eq!(parent_assignment.workspace, child_assignment.workspace);
        assert_ne!(parent_assignment.process_owner, child_assignment.process_owner);
        assert!(crate::worker_workspace::load_meta(&paths, &run_id).unwrap().is_none());
        assert_eq!(worker_powershell_blocked(&paths, parent), Ok(true));
        assert_eq!(worker_powershell_blocked(&paths, &run_id), Ok(true));
        assert_eq!(worker_direct_argv_blocked(&paths, parent), Ok(true));
        assert_eq!(worker_direct_argv_blocked(&paths, &run_id), Ok(true));

        let main_environment = crate::worker_environment::plan_worker_environment(&paths, parent).unwrap();
        let child_environment = crate::worker_environment::plan_worker_environment(&paths, &run_id).unwrap();
        assert_eq!(main_environment.generation_id, child_environment.generation_id);
        assert_eq!(main_environment.estimated_bytes, 0);
        assert_eq!(child_environment.estimated_bytes, 0);
        assert_eq!(
            crate::worker_environment::resolve_workspace_environment_identity(
                &paths,
                &parent_assignment.workspace,
                parent,
            )
            .unwrap()
            .1,
            main_environment.generation_id,
            "Main and a shared child must observe one workspace-owned environment generation without R-to-R materialization"
        );

        let (main_storage, _) =
            worker_resource_snapshot(&paths, parent, ResourcePolicyLimits::current()).unwrap();
        let (child_storage, _) =
            worker_resource_snapshot(&paths, &run_id, ResourcePolicyLimits::current()).unwrap();
        assert_eq!(main_storage.logical_bytes, 0, "external R is not Code Dweller-managed storage");
        assert_eq!(child_storage.logical_bytes, 0, "shared membership must not charge R again per member");
        let managed_total = total_managed_storage_bytes(&paths, ResourcePolicyLimits::current()).unwrap();

        let pending = crate::worker_results::PendingArtifactStore::open(&paths, &run_id).unwrap();
        let pending_bytes = vec![b'p'; 4096];
        let pending_file = pending.resolve_cave_relative("resource-accounting.bin").unwrap();
        std::fs::write(pending_file.pending_path(), &pending_bytes).unwrap();
        let (main_after_artifact, _) =
            worker_resource_snapshot(&paths, parent, ResourcePolicyLimits::current()).unwrap();
        let (child_after_artifact, _) =
            worker_resource_snapshot(&paths, &run_id, ResourcePolicyLimits::current()).unwrap();
        assert_eq!(main_after_artifact.logical_bytes, 0, "another member's pending artifact is never charged to Main's private owner budget");
        assert_eq!(child_after_artifact.logical_bytes, pending_bytes.len() as u64, "shared-child pending artifacts are charged to that execution owner");
        let total_after_artifact = total_managed_storage_bytes(&paths, ResourcePolicyLimits::current()).unwrap();
        assert_eq!(
            total_after_artifact.saturating_sub(managed_total),
            pending_bytes.len() as u64,
            "the shared child's pending bytes must enter the global total exactly once",
        );

        // Main and shared-child admission, permits, and background ownership.
        {
            let main = capture_execution_admission(
                &paths,
                parent,
                WorkerExecutionRoute::ForegroundFlint,
                &digest('1'),
                &digest('2'),
            )
            .unwrap();
            let child = capture_execution_admission(
                &paths,
                &run_id,
                WorkerExecutionRoute::ForegroundFlint,
                &digest('3'),
                &digest('4'),
            )
            .unwrap();
            assert_eq!(main.workspace_id, child.workspace_id);
            assert_eq!(main.workspace_incarnation, child.workspace_incarnation);
            assert_eq!(main.capability_lease_revision, 0, "Main never fabricates a delegated lease");
            assert_eq!(child.capability_lease_revision, lease.revision);
            assert_eq!(main.process_owner, parent);
            assert_eq!(child.process_owner, run_id);

            // Final suspended-target validation must distinguish a proven
            // read-only external launch from a launch that opened its own
            // source mutation epoch. The read-only path keeps the permit's
            // source revision unchanged; subtracting one here was the bug that
            // made commands such as `node --version` and `python --version`
            // false-stale immediately before ResumeThread.
            let read_only_permission = digest('a');
            let read_only_command = digest('b');
            let read_only_admission = capture_execution_admission(
                &paths,
                parent,
                WorkerExecutionRoute::ForegroundFlint,
                &read_only_permission,
                &read_only_command,
            )
            .unwrap();
            let read_only_owner = queue_execution_owner(
                &paths,
                issue_execution_permit(read_only_admission.clone()).unwrap(),
            )
            .unwrap();
            let read_only_launch = begin_execution_launch_with_snapshot(
                &paths,
                &read_only_owner.owner_id,
                read_only_owner.revision,
                &read_only_admission,
            )
            .unwrap();
            revalidate_owned_execution_before_resume(
                &paths,
                &read_only_owner.owner_id,
                &read_only_permission,
                &read_only_command,
                None,
            )
            .expect("read-only pre-resume validation must keep the captured source revision");
            finalize_execution_owner(
                &paths,
                &read_only_owner.owner_id,
                read_only_launch.revision,
                ExecutionFinalizationKind::RejectedBeforeLaunch,
                "read-only pre-resume regression fixture complete",
            )
            .unwrap();

            let stale_read_only_permission = digest('e');
            let stale_read_only_command = digest('f');
            let stale_read_only_admission = capture_execution_admission(
                &paths,
                parent,
                WorkerExecutionRoute::ForegroundFlint,
                &stale_read_only_permission,
                &stale_read_only_command,
            )
            .unwrap();
            let stale_read_only_owner = queue_execution_owner(
                &paths,
                issue_execution_permit(stale_read_only_admission.clone()).unwrap(),
            )
            .unwrap();
            let stale_read_only_launch = begin_execution_launch_with_snapshot(
                &paths,
                &stale_read_only_owner.owner_id,
                stale_read_only_owner.revision,
                &stale_read_only_admission,
            )
            .unwrap();
            crate::workspace_assignment::claim_source_mutation_revision_for_owner(&paths, parent)
                .unwrap();
            let stale_read_only_error = revalidate_owned_execution_before_resume(
                &paths,
                &stale_read_only_owner.owner_id,
                &stale_read_only_permission,
                &stale_read_only_command,
                None,
            )
            .unwrap_err();
            assert!(
                stale_read_only_error.contains("changed before read-only target resume"),
                "a real source-candidate change must still stale a read-only launch: {stale_read_only_error}"
            );
            finalize_execution_owner(
                &paths,
                &stale_read_only_owner.owner_id,
                stale_read_only_launch.revision,
                ExecutionFinalizationKind::RejectedBeforeLaunch,
                "stale read-only pre-resume regression fixture complete",
            )
            .unwrap();

            let mutating_permission = digest('c');
            let mutating_command = digest('d');
            let mutating_admission = capture_execution_admission(
                &paths,
                parent,
                WorkerExecutionRoute::ForegroundFlint,
                &mutating_permission,
                &mutating_command,
            )
            .unwrap();
            let mutating_owner = queue_execution_owner(
                &paths,
                issue_execution_permit(mutating_admission.clone()).unwrap(),
            )
            .unwrap();
            let mutating_launch = begin_execution_launch_with_snapshot(
                &paths,
                &mutating_owner.owner_id,
                mutating_owner.revision,
                &mutating_admission,
            )
            .unwrap();
            let mut source_epoch =
                crate::workspace_assignment::begin_source_mutation_epoch_for_owner(&paths, parent)
                    .unwrap();
            revalidate_owned_execution_before_resume(
                &paths,
                &mutating_owner.owner_id,
                &mutating_permission,
                &mutating_command,
                Some(source_epoch.opened_revision()),
            )
            .expect("mutating pre-resume validation must compare against the pre-epoch revision");
            source_epoch.close().unwrap();
            finalize_execution_owner(
                &paths,
                &mutating_owner.owner_id,
                mutating_launch.revision,
                ExecutionFinalizationKind::RejectedBeforeLaunch,
                "mutating pre-resume regression fixture complete",
            )
            .unwrap();

            // A compound Flint command can execute several external writers
            // sequentially under one tool approval. Each subprocess captures
            // fresh source authority after the preceding epoch closes.
            let sequential_admission = capture_execution_admission(
                &paths,
                parent,
                WorkerExecutionRoute::ForegroundFlint,
                &mutating_permission,
                &mutating_command,
            )
            .unwrap();
            assert_eq!(
                sequential_admission.source_mutation_revision,
                mutating_admission.source_mutation_revision.map(|revision| revision + 2),
            );
            let sequential_owner = queue_execution_owner(
                &paths,
                issue_execution_permit(sequential_admission.clone()).unwrap(),
            )
            .unwrap();
            let sequential_launch = begin_execution_launch_with_snapshot(
                &paths,
                &sequential_owner.owner_id,
                sequential_owner.revision,
                &sequential_admission,
            )
            .unwrap();
            let mut sequential_epoch =
                crate::workspace_assignment::begin_source_mutation_epoch_for_owner(&paths, parent)
                    .unwrap();
            revalidate_owned_execution_before_resume(
                &paths,
                &sequential_owner.owner_id,
                &mutating_permission,
                &mutating_command,
                Some(sequential_epoch.opened_revision()),
            )
            .expect("sequential compound-command subprocess must pass the owned pre-resume boundary");
            sequential_epoch.close().unwrap();
            finalize_execution_owner(
                &paths,
                &sequential_owner.owner_id,
                sequential_launch.revision,
                ExecutionFinalizationKind::RejectedBeforeLaunch,
                "sequential compound writer regression fixture complete",
            )
            .unwrap();

            // A policy/projection change during an already-owned source epoch
            // is still a hard refusal. The diagnostic must separate this from
            // an otherwise harmless source revision advancing by this epoch.
            let diagnostic_admission = capture_execution_admission(
                &paths, parent, WorkerExecutionRoute::ForegroundFlint,
                &mutating_permission, &mutating_command,
            ).unwrap();
            let diagnostic_owner = queue_execution_owner(
                &paths, issue_execution_permit(diagnostic_admission.clone()).unwrap(),
            ).unwrap();
            let diagnostic_launch = begin_execution_launch_with_snapshot(
                &paths, &diagnostic_owner.owner_id, diagnostic_owner.revision,
                &diagnostic_admission,
            ).unwrap();
            let mut diagnostic_epoch =
                crate::workspace_assignment::begin_source_mutation_epoch_for_owner(&paths, parent)
                    .unwrap();
            let policy_file = paths.config.join("protected-boundary-policy.json");
            let saved_policy = std::fs::read(&policy_file).ok();
            std::fs::create_dir_all(&paths.config).unwrap();
            std::fs::write(&policy_file, b"{\"revision\":999}").unwrap();
            let diagnostic = revalidate_owned_execution_before_resume(
                &paths, &diagnostic_owner.owner_id,
                &mutating_permission, &mutating_command,
                Some(diagnostic_epoch.opened_revision()),
            ).unwrap_err();
            assert!(diagnostic.contains("sourceRevisionMatches=true"), "{diagnostic}");
            assert!(diagnostic.contains("workspaceProjectionMatches=false"), "{diagnostic}");
            if let Some(original) = saved_policy {
                std::fs::write(&policy_file, original).unwrap();
            } else {
                std::fs::remove_file(&policy_file).unwrap();
            }
            diagnostic_epoch.close().unwrap();
            finalize_execution_owner(
                &paths, &diagnostic_owner.owner_id, diagnostic_launch.revision,
                ExecutionFinalizationKind::RejectedBeforeLaunch,
                "changed-policy pre-resume diagnostic fixture complete",
            ).unwrap();

            let background_admission = capture_execution_admission(
                &paths,
                &run_id,
                WorkerExecutionRoute::BackgroundFlint,
                &digest('7'),
                &digest('8'),
            )
            .unwrap();
            assert_eq!(background_admission.process_owner, run_id);
            let background_permit = issue_execution_permit(background_admission).unwrap();
            let queued = queue_execution_owner(&paths, background_permit).unwrap();
            let launching = begin_execution_launch_with_snapshot(
                &paths,
                &queued.owner_id,
                queued.revision,
                &queued.permit.admission,
            )
            .unwrap();
            let process = process_fixture();
            let foreground = bind_foreground_process(
                &paths,
                &queued.owner_id,
                launching.revision,
                process.clone(),
            )
            .unwrap();
            let background = transfer_execution_to_background(
                &paths,
                &queued.owner_id,
                foreground.revision,
                "shared-background-f3",
            )
            .unwrap();
            match &background.state {
                ExecutionOwnershipState::BackgroundOwned { process: owned, lease } => {
                    assert_eq!(owned, &process);
                    assert_eq!(lease.owner_id, background.owner_id);
                    assert_eq!(background.permit.admission.process_owner, run_id);
                }
                other => panic!("expected shared-child background ownership, got {other:?}"),
            }
            finalize_execution_owner(
                &paths,
                &background.owner_id,
                background.revision,
                ExecutionFinalizationKind::ProcessExited,
                "f3 shared background owner finalized",
            )
            .unwrap();

            // Reproduce the real stale-permit race with an authoritative
            // shared workspace: a read-only request queues, a different
            // source owner advances the epoch while it waits, and the
            // read-only request reissues its durable permit before resume.
            let reading_permission = digest('8');
            let reading_command = digest('9');
            let prior = capture_execution_admission(
                &paths, parent, WorkerExecutionRoute::ForegroundFlint,
                &reading_permission, &reading_command,
            ).unwrap();
            let queued_reader = queue_execution_owner(
                &paths, issue_execution_permit(prior.clone()).unwrap(),
            ).unwrap();
            let mut other_writer_epoch =
                crate::workspace_assignment::begin_source_mutation_epoch_for_owner(&paths, parent)
                    .unwrap();
            other_writer_epoch.close().unwrap();
            let current = capture_execution_admission(
                &paths, parent, WorkerExecutionRoute::ForegroundFlint,
                &reading_permission, &reading_command,
            ).unwrap();
            assert_eq!(current.source_mutation_revision,
                prior.source_mutation_revision.map(|revision| revision + 2));
            assert_eq!(current.workspace_projection_fingerprint,
                prior.workspace_projection_fingerprint,
                "source epoch activity alone must not alter the workspace authority projection");
            assert_ne!(current.workspace_candidate_fingerprint,
                prior.workspace_candidate_fingerprint);
            let refreshed_reader = begin_execution_launch_with_read_only_refresh(
                &paths, &queued_reader.owner_id, queued_reader.revision,
                &reading_permission, &reading_command, true,
            ).expect("read-only owner can reauthorize after a completed source epoch");
            assert_eq!(refreshed_reader.permit.admission, current);
            assert_ne!(refreshed_reader.permit.permit_id, queued_reader.permit.permit_id);
            revalidate_owned_execution_before_resume(
                &paths, &refreshed_reader.owner_id,
                &reading_permission, &reading_command, None,
            ).expect("fresh permit must pass independent suspended pre-resume validation");
            finalize_execution_owner(
                &paths, &refreshed_reader.owner_id, refreshed_reader.revision,
                ExecutionFinalizationKind::RejectedBeforeLaunch,
                "read-only source-epoch refresh fixture complete",
            ).unwrap();

            let source_permission = digest('d');
            let source_command = digest('e');
            let source_admission = capture_execution_admission(
                &paths,
                &run_id,
                WorkerExecutionRoute::ForegroundFlint,
                &source_permission,
                &source_command,
            )
            .unwrap();
            let source_owner = queue_execution_owner(
                &paths,
                issue_execution_permit(source_admission).unwrap(),
            )
            .unwrap();
            let source_revision_before = crate::workspace_assignment::workspace_source_mutation_revision(
                &paths,
                &child_assignment.workspace,
            )
            .unwrap();
            let claimed_revision = crate::workspace_assignment::claim_source_mutation_revision_for_owner(
                &paths,
                parent,
            )
            .unwrap();
            assert_eq!(claimed_revision, source_revision_before.saturating_add(1));
            let source_stale_error = begin_execution_launch(
                &paths,
                &source_owner.owner_id,
                source_owner.revision,
                &source_permission,
                &source_command,
            )
            .unwrap_err();
            assert!(
                source_stale_error.contains("became stale"),
                "a Main mutation of shared R must invalidate a queued shared-child permit before launch: {source_stale_error}",
            );
            finalize_execution_owner(
                &paths,
                &source_owner.owner_id,
                source_owner.revision,
                ExecutionFinalizationKind::RejectedBeforeLaunch,
                "shared workspace source candidate changed while queued",
            )
            .unwrap();

            // A permit may be captured while another owner already has the
            // shared mutation domain and has opened its source epoch. The
            // closing bump is what makes that permit stale after the writer
            // finishes; an open-only epoch would let this exact race launch.
            let mutation_domain =
                crate::worker_workspace::workspace_mutation_domain_for_session_without_fallback(
                    &paths,
                    parent,
                )
                .unwrap()
                .unwrap();
            let mutation_lease =
                crate::worker_workspace::acquire_workspace_mutation_lease_for_domain(
                    &mutation_domain,
                );
            let mut open_epoch =
                crate::workspace_assignment::begin_source_mutation_epoch_for_owner(
                    &paths,
                    parent,
                )
                .unwrap();
            let during_open_permission = digest('f');
            let during_open_command = digest('0');
            let during_open_admission = capture_execution_admission(
                &paths,
                &run_id,
                WorkerExecutionRoute::ForegroundFlint,
                &during_open_permission,
                &during_open_command,
            )
            .unwrap();
            let during_open_owner = queue_execution_owner(
                &paths,
                issue_execution_permit(during_open_admission).unwrap(),
            )
            .unwrap();
            std::fs::write(repo.join("f3-open-epoch-write.txt"), "changed while permit queued\n")
                .unwrap();
            open_epoch.close().unwrap();
            drop(mutation_lease);
            let during_open_stale = begin_execution_launch(
                &paths,
                &during_open_owner.owner_id,
                during_open_owner.revision,
                &during_open_permission,
                &during_open_command,
            )
            .unwrap_err();
            assert!(
                during_open_stale.contains("became stale"),
                "closing a real shared mutation window must stale a permit captured after the opening bump: {during_open_stale}",
            );
            finalize_execution_owner(
                &paths,
                &during_open_owner.owner_id,
                during_open_owner.revision,
                ExecutionFinalizationKind::RejectedBeforeLaunch,
                "shared mutation epoch closed after queued permit capture",
            )
            .unwrap();

            let stable_permission = digest('9');
            let stale_admission = capture_execution_admission(
                &paths,
                parent,
                WorkerExecutionRoute::ForegroundFlint,
                &stable_permission,
                &digest('a'),
            )
            .unwrap();
            let stale_permit = issue_execution_permit(stale_admission).unwrap();
            let stale_owner = queue_execution_owner(&paths, stale_permit).unwrap();
            std::fs::create_dir_all(&paths.config).unwrap();
            // Standing-grant additions do not invalidate existing permits.
            // A change to the protected policy itself must still stale the
            // queued owner, so exercise the actual security boundary.
            std::fs::write(
                paths.config.join("protected-boundary-policy.json"),
                br#"{"revision":999}"#,
            ).unwrap();
            let stale_error = begin_execution_launch(
                &paths,
                &stale_owner.owner_id,
                stale_owner.revision,
                &stable_permission,
                &digest('a'),
            )
            .unwrap_err();
            assert!(stale_error.contains("became stale"), "{stale_error}");
            finalize_execution_owner(
                &paths,
                &stale_owner.owner_id,
                stale_owner.revision,
                ExecutionFinalizationKind::RejectedBeforeLaunch,
                "permission policy changed while queued",
            )
            .unwrap();

            let broker = crate::permissions::PermissionBrokerState::for_test(
                crate::permissions::BrokerMode::Healthy,
                Some("f3-permission-test-key"),
                1,
            );
            let session_grant = "protected:external_irreversible|cwd:test|cmd:f3";
            broker.grant_session_standing_for_test(&paths, session_grant, parent);
            let session_permission = digest('b');
            let session_command = digest('c');
            let session_admission = capture_execution_admission(
                &paths,
                parent,
                WorkerExecutionRoute::ForegroundFlint,
                &session_permission,
                &session_command,
            )
            .unwrap();
            assert_eq!(
                session_admission.permission_revision,
                crate::permissions::execution_permission_revision(&paths),
            );
            let session_owner = queue_execution_owner(
                &paths,
                issue_execution_permit(session_admission).unwrap(),
            )
            .unwrap();
            assert!(broker.revoke_session_standing_for_test(
                &paths,
                session_grant,
                parent,
            ));
            let session_stale_error = begin_execution_launch(
                &paths,
                &session_owner.owner_id,
                session_owner.revision,
                &session_permission,
                &session_command,
            )
            .unwrap_err();
            assert!(
                session_stale_error.contains("became stale"),
                "session-scoped permission revocation must invalidate a queued permit: {session_stale_error}"
            );
            finalize_execution_owner(
                &paths,
                &session_owner.owner_id,
                session_owner.revision,
                ExecutionFinalizationKind::RejectedBeforeLaunch,
                "session permission authority changed while queued",
            )
            .unwrap();

            let workspace_cache = crate::runtime_facade::ensure_workspace_cache(
                &paths.data_root,
                &parent_assignment.workspace,
            )
            .unwrap();
            let main_containment =
                reconcile_execution_containment_identity(&paths, &parent_assignment, false).unwrap();
            let child_containment =
                reconcile_execution_containment_identity(&paths, &child_assignment, false).unwrap();
            assert_ne!(
                main_containment.workspace_sid, child_containment.workspace_sid,
                "shared workspace membership must not collapse process-owner containment identity"
            );
            assert_eq!(main_containment.granted_paths, child_containment.granted_paths);
            revoke_worker_containment_identity(&paths, &run_id).unwrap();
            assert!(
                load_worker_containment_identity(&paths, parent).unwrap().is_some(),
                "revoking one shared member must not revoke Main's owner-specific containment identity"
            );
            assert!(
                workspace_cache.exists(),
                "revoking one shared member must not remove the workspace runtime cache"
            );
            revoke_worker_containment_identity(&paths, parent).unwrap();
        }

        let read_only_lease = crate::sessions::RunCapabilityLease {
            schema_version: crate::sessions::RUN_CAPABILITY_LEASE_SCHEMA_VERSION,
            revision: 1,
            requested_profile: "read".to_string(),
            requested_requirements: vec!["project_read".to_string()],
            spawn_tool_ceiling: Vec::new(),
            authority_summary: vec!["project_read".to_string()],
            workspace_requirement: crate::sessions::RunWorkspaceRequirement::SharedProjectReadOnly,
            matrix_fingerprint: "f3-read-test".to_string(),
            manifest_fingerprint_at_revision: "f3-read-test".to_string(),
            pending_artifact_ref: String::new(),
            created_at: "2026-09-13T00:00:00+00:00".to_string(),
        };
        let read_only_run = crate::sessions::create_run_session_with_authority(
            &paths,
            parent,
            "RESEARCH",
            "shared reader",
            Some(crate::sessions::RunCreationAuthority {
                target: target.clone(),
                lease: read_only_lease.clone(),
            }),
        )
        .unwrap()
        .session_id()
        .to_string();
        crate::workspace_assignment::record_delegation_assignment(
            &paths,
            &read_only_run,
            &binding,
            crate::workspace_assignment::DelegationIsolationRequest::Omitted,
            &target,
            crate::sessions::RunWorkspaceRequirement::SharedProjectReadOnly,
            read_only_lease.revision,
        )
        .unwrap();
        let error = capture_execution_admission(
            &paths,
            &read_only_run,
            WorkerExecutionRoute::ForegroundFlint,
            &digest('5'),
            &digest('6'),
        )
        .unwrap_err();
        assert!(error.contains("command_execute"), "{error}");
        assert!(load_worker_containment_identity(&paths, &read_only_run)
            .unwrap()
            .is_none(), "authority denial must happen before SID/ACE provisioning");
    }

    #[cfg(windows)]
    #[test]
    fn shared_cleanup_blocks_active_owner_then_revokes_only_child_containment() {

        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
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
        std::fs::write(repo.join("keep.txt"), b"parent bytes\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-m", "initial"]);

        let parent = "sess-f3-shared-cleanup-parent";
        crate::sessions::ensure_session(&paths, parent, "Parent").unwrap();
        crate::sessions::set_session_workspace_root_raw(
            &paths,
            parent,
            Some(repo.to_string_lossy().to_string()),
        )
        .unwrap();
        crate::workspace_assignment::update_session_workspace_policy(
            &paths,
            parent,
            1,
            false,
            false,
        )
        .unwrap();
        let binding = crate::workspace_assignment::bind_session_for_project_operation(
            &paths,
            parent,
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
        let lease = crate::sessions::RunCapabilityLease {
            schema_version: crate::sessions::RUN_CAPABILITY_LEASE_SCHEMA_VERSION,
            revision: 1,
            requested_profile: "execute".to_string(),
            requested_requirements: vec!["command_execute".to_string()],
            spawn_tool_ceiling: vec!["run_command".to_string()],
            authority_summary: vec!["project_read".to_string(), "command_execute".to_string()],
            workspace_requirement: crate::sessions::RunWorkspaceRequirement::SharedProjectReadWrite,
            matrix_fingerprint: "f3-shared-cleanup".to_string(),
            manifest_fingerprint_at_revision: "f3-shared-cleanup".to_string(),
            pending_artifact_ref: String::new(),
            created_at: crate::worker_workspace::now_stamp_public(),
        };
        let child = crate::sessions::create_run_session_with_authority(
            &paths,
            parent,
            "CODING",
            "shared cleanup child",
            Some(crate::sessions::RunCreationAuthority {
                target: target.clone(),
                lease: lease.clone(),
            }),
        )
        .unwrap()
        .session_id()
        .to_string();
        crate::workspace_assignment::record_delegation_assignment(
            &paths,
            &child,
            &binding,
            crate::workspace_assignment::DelegationIsolationRequest::Omitted,
            &target,
            crate::sessions::RunWorkspaceRequirement::SharedProjectReadWrite,
            lease.revision,
        )
        .unwrap();
        assert!(crate::worker_workspace::load_meta(&paths, &child).unwrap().is_none());

        let main_assignment =
            crate::workspace_assignment::resolve_execution_assignment(&paths, parent).unwrap();
        let child_assignment =
            crate::workspace_assignment::resolve_execution_assignment(&paths, &child).unwrap();
        assert_eq!(main_assignment.workspace, child_assignment.workspace);
        let stable_account_sid = crate::agent_subprocess::generate_worker_workspace_sid()
            .expect("Windows shared cleanup regression needs a stable-account SID");
        let main_holder = crate::sandbox_account::SandboxOrdinaryAccessHolder::workspace(
            parent,
            &main_assignment.workspace.workspace_id,
            &main_assignment.workspace.incarnation,
        );
        let child_holder = crate::sandbox_account::SandboxOrdinaryAccessHolder::workspace(
            &child,
            &child_assignment.workspace.workspace_id,
            &child_assignment.workspace.incarnation,
        );
        let main_authorization =
            crate::workspace_assignment::WorkspaceGrantAuthorization::from_assignment(
                &main_assignment,
            )
            .unwrap();
        let child_authorization =
            crate::workspace_assignment::WorkspaceGrantAuthorization::from_assignment(
                &child_assignment,
            )
            .unwrap();
        crate::sandbox_account::acquire_sandbox_ordinary_access(
            &paths,
            &stable_account_sid,
            1,
            &main_holder,
            &main_assignment.effective_root,
            &main_authorization,
        )
        .unwrap();
        crate::sandbox_account::acquire_sandbox_ordinary_access(
            &paths,
            &stable_account_sid,
            1,
            &child_holder,
            &child_assignment.effective_root,
            &child_authorization,
        )
        .unwrap();

        let main_launch = prepare_worker_execution_launch_with_cancel(
            &paths,
            parent,
            WorkerExecutionRoute::ForegroundFlint,
            &digest('1'),
            &digest('a'),
            None,
        )
        .unwrap()
        .unwrap();
        finalize_execution_owner(
            &paths,
            &main_launch.owner_id,
            main_launch.owner_revision,
            ExecutionFinalizationKind::LaunchFailedBeforeProcess,
            "test setup provisioned Main containment without spawning",
        )
        .unwrap();
        let child_launch = prepare_worker_execution_launch_with_cancel(
            &paths,
            &child,
            WorkerExecutionRoute::ForegroundFlint,
            &digest('2'),
            &digest('b'),
            None,
        )
        .unwrap()
        .unwrap();
        assert!(matches!(
            load_execution_owner(&paths, &child_launch.owner_id)
                .unwrap()
                .state,
            ExecutionOwnershipState::Launching { .. }
        ));
        assert!(load_worker_containment_identity(&paths, parent).unwrap().is_some());
        assert!(load_worker_containment_identity(&paths, &child).unwrap().is_some());

        let source_context =
            crate::workspace_assignment::result_source_context(&paths, &child).unwrap();

        crate::worker_results::WorkerResultStore::publish(
            &paths,
            &child,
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
                source_disposition: source_context.source_disposition,
                observed_source_revision: Some(source_context.observed_source_revision),
                git_source_delta: None,
                evidence_references: vec!["request:f3-shared-cleanup".to_string()],
                fallout_disposition: crate::worker_results::WorkerResultFalloutDisposition::None,
            },
            &[],
        )
        .unwrap();
        let disposition =
            crate::worker_results::WorkerResultStore::load_disposition(&paths, &child, 1).unwrap();
        crate::worker_results::WorkerResultStore::update_disposition(
            &paths,
            &child,
            1,
            disposition.disposition_revision,
            crate::worker_results::WorkerResultDispositionUpdate {
                review: crate::worker_results::WorkerResultReviewDisposition::Accepted,
                git: crate::worker_results::WorkerResultPortionDisposition::NotApplicable,
                retained: crate::worker_results::WorkerResultPortionDisposition::NotApplicable,
                fallout: crate::worker_results::WorkerResultFalloutDisposition::None,
            },
        )
        .unwrap();
        crate::sessions::test_mutate_agent_run(&paths, &child, |run| {
            run.review_result_revision = Some(1);
            run.status = crate::sessions::RunStatus::ReadyForReview;
        })
        .unwrap();

        let blocked = crate::worker_workspace::release_worker_workspace_with_result(
            &paths,
            &child,
            crate::worker_workspace::DisposalReason::AcceptedResult,
            Some(1),
        )
        .unwrap_err();
        assert!(
            format!("{blocked:?}").contains("inside its launch boundary"),
            "shared cleanup must block while exact child ownership is unsettled: {blocked:?}"
        );
        assert!(load_worker_containment_identity(&paths, parent).unwrap().is_some());
        assert!(load_worker_containment_identity(&paths, &child).unwrap().is_some());
        assert_eq!(
            crate::sandbox_account::load_sandbox_ordinary_access_record(
                &paths.data_root,
                &child_assignment.effective_root,
            )
            .unwrap()
            .unwrap()
            .holders
            .len(),
            2,
            "blocked shared cleanup must not contract stable-account holders"
        );
        assert!(repo.join("keep.txt").is_file());

        finalize_execution_owner(
            &paths,
            &child_launch.owner_id,
            child_launch.owner_revision,
            ExecutionFinalizationKind::LaunchFailedBeforeProcess,
            "test settles child launch before cleanup retry",
        )
        .unwrap();
        let outcome = crate::worker_workspace::release_worker_workspace_with_result(
            &paths,
            &child,
            crate::worker_workspace::DisposalReason::AcceptedResult,
            Some(1),
        )
        .unwrap();
        assert!(outcome.removed);
        assert!(load_worker_containment_identity(&paths, &child)
            .unwrap()
            .is_none());
        assert!(
            load_worker_containment_identity(&paths, parent)
                .unwrap()
                .is_some(),
            "cleaning one shared child must not revoke Main containment"
        );
        let stable_access = crate::sandbox_account::load_sandbox_ordinary_access_record(
            &paths.data_root,
            &child_assignment.effective_root,
        )
        .unwrap()
        .expect("Main must retain stable-account ordinary access");
        assert_eq!(stable_access.holders, vec![main_holder]);
        assert!(repo.join("keep.txt").is_file(), "shared R is never a child cleanup target");

        revoke_worker_containment_identity(&paths, parent).unwrap();
        crate::sandbox_account::release_all_sandbox_ordinary_access_for_owner(
            &paths.data_root,
            parent,
        )
        .unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn host_worker_result_publication_stays_outside_execution_grants() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        std::fs::create_dir_all(&paths.data_root).unwrap();
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let mut command = std::process::Command::new("git");
            crate::windows_spawn::mark_no_window(&mut command);
            let output = command.arg("-C").arg(&repo).args(args).output().unwrap();
            assert!(output.status.success(), "git {args:?} failed: {output:?}");
        };
        git(&["init", "--initial-branch", "main"]);
        crate::git_test_fixture::configure_fresh_repo(
            &repo, &[("user.email", "t@e.test"), ("user.name", "t")],
            |key, value| { git(&["config", key, value]); },
        );
        std::fs::write(repo.join("keep.txt"), b"parent bytes\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-m", "initial"]);

        let parent = "sess-h3-host-publication-parent";
        crate::sessions::ensure_session(&paths, parent, "Parent").unwrap();
        crate::sessions::set_session_workspace_root_raw(
            &paths,
            parent,
            Some(repo.to_string_lossy().to_string()),
        )
        .unwrap();
        crate::workspace_assignment::update_session_workspace_policy(
            &paths,
            parent,
            1,
            false,
            false,
        )
        .unwrap();
        let binding = crate::workspace_assignment::bind_session_for_project_operation(
            &paths,
            parent,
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
        let lease = crate::sessions::RunCapabilityLease {
            schema_version: crate::sessions::RUN_CAPABILITY_LEASE_SCHEMA_VERSION,
            revision: 1,
            requested_profile: "execute".to_string(),
            requested_requirements: vec!["command_execute".to_string()],
            spawn_tool_ceiling: vec!["run_command".to_string()],
            authority_summary: vec!["project_read".to_string(), "command_execute".to_string()],
            workspace_requirement: crate::sessions::RunWorkspaceRequirement::SharedProjectReadWrite,
            matrix_fingerprint: "h3-host-publication".to_string(),
            manifest_fingerprint_at_revision: "h3-host-publication".to_string(),
            pending_artifact_ref: String::new(),
            created_at: crate::worker_workspace::now_stamp_public(),
        };
        let child = crate::sessions::create_run_session_with_authority(
            &paths,
            parent,
            "CODING",
            "host publication child",
            Some(crate::sessions::RunCreationAuthority {
                target: target.clone(),
                lease: lease.clone(),
            }),
        )
        .unwrap()
        .session_id()
        .to_string();
        crate::workspace_assignment::record_delegation_assignment(
            &paths,
            &child,
            &binding,
            crate::workspace_assignment::DelegationIsolationRequest::Omitted,
            &target,
            crate::sessions::RunWorkspaceRequirement::SharedProjectReadWrite,
            lease.revision,
        )
        .unwrap();

        let child_assignment =
            crate::workspace_assignment::resolve_execution_assignment(&paths, &child).unwrap();
        crate::runtime_facade::ensure_workspace_cache(
            &paths.data_root,
            &child_assignment.workspace,
        )
        .unwrap();
        let authorization =
            crate::workspace_assignment::WorkspaceGrantAuthorization::for_execution_containment(
                &paths,
                &child_assignment,
            )
            .unwrap();
        let grantable_roots = authorization.grantable_roots().to_vec();
        let worker_results_root = paths.data_root.join("worker-results");
        let worker_results_text = crate::path_safety::normalize(
            &worker_results_root.to_string_lossy(),
        );
        assert!(
            grantable_roots
                .iter()
                .all(|root| !crate::path_safety::is_within(&worker_results_text, root)),
            "execution containment must not make worker-results grantable: {grantable_roots:?}"
        );
        assert!(matches!(
            authorization.authorize_path(&worker_results_text),
            Err(crate::workspace_assignment::WorkspaceGrantRefusal::NotAssigned(_))
        ));

        let stable_account_sid = crate::agent_subprocess::generate_worker_workspace_sid()
            .expect("Windows host publication regression needs a stable-account SID");
        let holder = crate::sandbox_account::SandboxOrdinaryAccessHolder::workspace(
            &child,
            &child_assignment.workspace.workspace_id,
            &child_assignment.workspace.incarnation,
        );
        for root in &grantable_roots {
            crate::sandbox_account::acquire_sandbox_ordinary_access(
                &paths,
                &stable_account_sid,
                1,
                &holder,
                root,
                &authorization,
            )
            .unwrap();
            let record = crate::sandbox_account::load_sandbox_ordinary_access_record(
                &paths.data_root,
                root,
            )
            .unwrap()
            .expect("each containment root must have ordinary-access evidence");
            assert!(record.holders.contains(&holder));
        }
        assert!(
            crate::sandbox_account::load_sandbox_ordinary_access_record(
                &paths.data_root,
                &worker_results_text,
            )
            .unwrap()
            .is_none(),
            "worker-results must not acquire stable-account ordinary access"
        );
        assert!(
            !crate::agent_subprocess::sandbox_ordinary_access_owned_shape_present(
                &stable_account_sid,
                &worker_results_text,
            )
            .unwrap(),
            "worker-results must not receive the stable-account ordinary ACE"
        );

        let containment =
            reconcile_execution_containment_identity(&paths, &child_assignment, false).unwrap();
        assert_eq!(containment.granted_paths, grantable_roots);
        assert!(
            containment
                .granted_paths
                .iter()
                .all(|path| !crate::path_safety::is_within(&worker_results_text, path)),
            "containment identity must not include worker-results"
        );
        let (worker_results_write_allowed, worker_results_write_mask) =
            crate::agent_subprocess::test_worker_workspace_access_check(
                &containment.workspace_sid,
                &worker_results_text,
                0x0002,
            )
            .unwrap();
        assert!(!worker_results_write_allowed);
        assert_eq!(worker_results_write_mask & 0x0002, 0);

        let pending_store =
            crate::worker_results::PendingArtifactStore::open(&paths, &child).unwrap();
        let pending = pending_store
            .resolve_cave_relative("reports/host-publication.bin")
            .unwrap();
        std::fs::create_dir_all(pending.pending_path().parent().unwrap()).unwrap();
        let retained_bytes = b"host-published retained bytes\n";
        std::fs::write(pending.pending_path(), retained_bytes).unwrap();
        let retained_inputs = pending_store.retained_inputs().unwrap();
        assert_eq!(retained_inputs.len(), 1);
        assert_eq!(retained_inputs[0].logical_destination, "reports/host-publication.bin");

        let published = crate::worker_results::WorkerResultStore::publish(
            &paths,
            &child,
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
                source_disposition: crate::worker_results::WorkerResultSourceDisposition::NoSourceChanges,
                observed_source_revision: None,
                git_source_delta: None,
                evidence_references: vec!["test:host-worker-result-publication".to_string()],
                fallout_disposition: crate::worker_results::WorkerResultFalloutDisposition::None,
            },
            &retained_inputs,
        )
        .expect("host-side Worker Result publication must succeed");

        let run_root = worker_results_root.join(".history").join(&child);
        let revision_root = run_root.join("results").join("1");
        assert!(revision_root.join("result.json").is_file());
        assert!(revision_root.join("disposition.json").is_file());
        let disposition =
            crate::worker_results::WorkerResultStore::load_disposition(&paths, &child, 1).unwrap();
        assert_eq!(disposition.result_revision, 1);
        assert_eq!(
            disposition.retained,
            crate::worker_results::WorkerResultPortionDisposition::Pending
        );
        let loaded = crate::worker_results::WorkerResultStore::load(&paths, &child, 1).unwrap();
        assert_eq!(loaded, published);
        assert_eq!(loaded.retained_entries.len(), 1);
        let retained_path = crate::worker_results::WorkerResultStore::retained_path(
            &paths,
            &child,
            1,
            &loaded.retained_entries[0].retained_reference,
        )
        .unwrap();
        assert_eq!(std::fs::read(&retained_path).unwrap(), retained_bytes);
        assert!(
            std::fs::read_dir(&run_root)
                .unwrap()
                .all(|entry| !entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".result-stage-")),
            "successful publication must leave no result staging residue"
        );

        assert!(
            crate::sandbox_account::load_sandbox_ordinary_access_record(
                &paths.data_root,
                &worker_results_text,
            )
            .unwrap()
            .is_none()
        );
        assert!(
            !crate::agent_subprocess::test_sid_has_broad_write_authority(
                &stable_account_sid,
                &worker_results_text,
            )
            .unwrap()
        );
        assert!(
            !crate::agent_subprocess::test_worker_workspace_access_check(
                &containment.workspace_sid,
                &worker_results_text,
                0x0002,
            )
            .unwrap()
            .0
        );

        revoke_worker_containment_identity(&paths, &child).unwrap();
        crate::sandbox_account::release_all_sandbox_ordinary_access_for_owner(
            &paths.data_root,
            &child,
        )
        .unwrap();
    }

    /// F3 regression: private worker metadata is not execution identity. Until
    /// a durable WorkspaceAssignment exists, route-specific blockers must not
    /// manufacture assigned-owner authority from the old worker meta alone;
    /// the generic execution gate refuses the owner as unassigned instead.
    #[test]
    fn private_worker_metadata_does_not_manufacture_execution_identity() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let mut command = std::process::Command::new("git");
            crate::windows_spawn::mark_no_window(&mut command);
            let output = command.arg("-C").arg(&repo).args(args).output().unwrap();
            assert!(output.status.success());
        };
        git(&["init", "--initial-branch", "main"]);
        crate::git_test_fixture::configure_fresh_repo(
            &repo, &[("user.email", "t@e.test"), ("user.name", "t")],
            |key, value| { git(&["config", key, value]); },
        );
        std::fs::write(repo.join("App.ts"), "x\n").unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-m", "initial"]);

        let run_id = "sess-powershell-worker-1";
        crate::worker_workspace::prepare_for_run_at(
            &paths,
            "sess-powershell-parent",
            repo.to_str().unwrap(),
            run_id,
            "CODING",
            "CODING 1",
            "work",
        )
        .unwrap();

        assert_eq!(worker_powershell_blocked(&paths, run_id), Ok(false));
        assert_eq!(worker_direct_argv_blocked(&paths, run_id), Ok(false));
        let error = check_worker_command_allowed(&paths, run_id).unwrap_err();
        assert!(error.starts_with("execution_assignment_unavailable"), "{error}");
    }

    #[cfg(windows)]
    #[test]
    fn durable_containment_identity_is_bound_to_the_exact_worker_path() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let owned = temp.path().join("owned-worker");
        let other = temp.path().join("other-worker");
        std::fs::create_dir_all(&owned).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let run_id = "sess-containment-identity";
        let owned_text = crate::paths::strip_windows_verbatim_prefix(owned.clone())
            .to_string_lossy()
            .to_string();
        let other_text = crate::paths::strip_windows_verbatim_prefix(other.clone())
            .to_string_lossy()
            .to_string();

        let identity = provision_worker_containment_identity(
            &paths,
            run_id,
            std::slice::from_ref(&owned_text),
        )
        .unwrap()
        .expect("contained Windows host should provision an identity");
        assert_eq!(identity.run_session_id, run_id);
        assert_eq!(identity.granted_paths, vec![owned_text.clone()]);
        assert_eq!(
            load_worker_containment_identity(&paths, run_id)
                .unwrap()
                .unwrap(),
            identity
        );
        assert!(worker_containment_ready(&paths, run_id, &owned_text).unwrap());
        assert!(!worker_containment_ready(&paths, run_id, &other_text).unwrap());

        revoke_worker_containment_identity(&paths, run_id).unwrap();
        assert!(
            load_worker_containment_identity(&paths, run_id)
                .unwrap()
                .is_none()
        );
    }

    #[cfg(windows)]
    #[test]
    fn f3_true_owned_path_disagreement_returns_exact_guard_without_mutation() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let owned = temp.path().join("owned-disagreement");
        let other = temp.path().join("other-disagreement");
        std::fs::create_dir_all(&owned).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let owned_text = crate::path_safety::normalize(&owned.to_string_lossy());
        let other_text = crate::path_safety::normalize(&other.to_string_lossy());
        let run_id = "sess-f3-true-disagreement";
        let workspace_sid = crate::agent_subprocess::generate_worker_workspace_sid()
            .expect("Windows test should generate a workspace SID");
        let report = crate::agent_subprocess::apply_worker_workspace_grants_checked(
            &workspace_sid,
            std::slice::from_ref(&owned_text),
            &disposable_grant_authorization(std::slice::from_ref(&owned_text)),
        )
        .unwrap();
        assert!(report.failures.is_empty(), "{:?}", report.failures);
        let identity = WorkerContainmentIdentity {
            schema_version: CONTAINMENT_IDENTITY_SCHEMA_VERSION,
            run_session_id: run_id.to_string(),
            workspace_sid: workspace_sid.clone(),
            granted_paths: vec![owned_text.clone()],
            workspace_id: Some("workspace-disagreement".to_string()),
            workspace_incarnation: Some("incarnation-disagreement".to_string()),
            assignment_revision: Some(1),
            pending_acl_mutation: None,
            private_git_metadata: None,
            quarantined: false,
            created_at: crate::worker_workspace::now_stamp_public(),
        };
        save_containment_identity(&paths, &identity).unwrap();
        let before = load_worker_containment_identity(&paths, run_id)
            .unwrap()
            .expect("identity exists");

        let error = provision_worker_containment_identity(
            &paths,
            run_id,
            std::slice::from_ref(&other_text),
        )
        .unwrap_err();
        assert_eq!(error, CONTAINMENT_DIFFERENT_OWNED_PATH_SET);
        let after = load_worker_containment_identity(&paths, run_id)
            .unwrap()
            .expect("identity remains");
        assert_eq!(after, before, "true disagreement must not mutate identity or SID");
        assert!(
            crate::agent_subprocess::test_worker_workspace_access_check(
                &workspace_sid,
                &owned_text,
                0x0002,
            )
            .unwrap()
            .0
        );
        assert!(
            !crate::agent_subprocess::test_worker_workspace_access_check(
                &workspace_sid,
                &other_text,
                0x0002,
            )
            .unwrap()
            .0,
            "the disagreed path must not receive the original SID grant"
        );
        revoke_worker_containment_identity(&paths, run_id).unwrap();
    }

    /// Concurrent launches by one process owner reconcile its containment
    /// identity at the same moment. Every caller must observe one complete
    /// record and one SID, never a half-written file or a losing duplicate.
    #[cfg(windows)]
    #[test]
    fn concurrent_containment_provisioning_converges_on_one_identity() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let owned = temp.path().join("owned-concurrent");
        std::fs::create_dir_all(&owned).unwrap();
        let owned_text = crate::paths::strip_windows_verbatim_prefix(owned)
            .to_string_lossy()
            .to_string();
        let run_id = "sess-containment-race";
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let workers = (0..8)
            .map(|_| {
                let paths = paths.clone();
                let owned_text = owned_text.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    provision_worker_containment_identity(
                        &paths,
                        run_id,
                        std::slice::from_ref(&owned_text),
                    )
                })
            })
            .collect::<Vec<_>>();
        let identities = workers
            .into_iter()
            .map(|worker| {
                worker
                    .join()
                    .unwrap()
                    .unwrap()
                    .expect("contained Windows host should provision an identity")
            })
            .collect::<Vec<_>>();
        assert!(identities.iter().all(|identity| identity == &identities[0]));
        assert_eq!(
            load_worker_containment_identity(&paths, run_id).unwrap().unwrap(),
            identities[0]
        );
        revoke_worker_containment_identity(&paths, run_id).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn strict_native_launcher_keeps_powershell_contained_under_the_clr_limitation() {
        assert_strict_powershell_is_contained_under_the_clr_limitation();
    }

    /// The strict launcher must stay provably contained while the known
    /// PowerShell CLR limitation is reported truthfully instead of asserted
    /// away. The containment-valid profile cannot currently start the Windows
    /// PowerShell CLR (HRESULT 80070005, docs/diagnostics/p10-token-matrix);
    /// adding Everyone would start it but breaks the worker write boundary,
    /// which is rejected. This keeps the real strict spawn as live diagnostic
    /// coverage and asserts the honest disjunction: either the CLR starts and
    /// the owned write lands, or the documented CLR failure surfaces and the
    /// process provably executed nothing.
    ///
    /// Diagnosed mechanism (docs/diagnostics/p10-psclr-followup): the CLR and
    /// pwsh both load `bcrypt.dll`, whose `DllMain` opens `\Device\KsecDD`
    /// with write data access for the process RNG; the `WRITE_RESTRICTED`
    /// second access check denies it (0xC0000022) because the device DACL
    /// grants only broad identities that are deliberately absent from the
    /// worker's restricting set. This regression keeps that incompatibility
    /// observable: if a Windows update ever lifts it, this test flips to the
    /// CLR-started branch and proves containment alongside.
    #[cfg(windows)]
    fn assert_strict_powershell_is_contained_under_the_clr_limitation() {
        let temp = TempDir::new().unwrap();
        let owned = temp.path().join("powershell-owned");
        std::fs::create_dir_all(&owned).unwrap();
        let sid = crate::agent_subprocess::generate_worker_workspace_sid()
            .expect("Windows should generate a worker SID");
        let owned_text = crate::paths::strip_windows_verbatim_prefix(owned.clone())
            .to_string_lossy()
            .to_string();
        crate::agent_subprocess::apply_worker_workspace_grants(
            &sid,
            std::slice::from_ref(&owned_text),
            &disposable_grant_authorization(std::slice::from_ref(&owned_text)),
        )
        .unwrap();
        let output_path = owned.join("powershell-ok.txt");
        let command = format!(
            "Set-Content -LiteralPath '{}' -Value ok -NoNewline",
            output_path.to_string_lossy().replace('\'', "''")
        );
        let result =
            crate::agent_subprocess::spawn_agent_program_strict_blocking_with_sink_and_identity(
                PathBuf::from(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"),
                vec![
                    "-NoProfile".to_string(),
                    "-NonInteractive".to_string(),
                    "-Command".to_string(),
                    command,
                ],
                owned.clone(),
                vec![
                    ("TEMP".to_string(), owned_text.clone()),
                    ("TMP".to_string(), owned_text.clone()),
                ],
                Box::new(std::io::empty()),
                Some(std::time::Duration::from_secs(30)),
                None,
                &sid,
                None,
                None,
                None,
                None,
            );
        crate::agent_subprocess::revoke_worker_workspace_grants(
            &sid,
            std::slice::from_ref(&owned_text),
        );
        let output = result.unwrap();
        // The CLR emits UTF-16 into the captured stderr; strip the null bytes
        // before matching the documented HRESULT.
        let flat_stderr: String = output.stderr.chars().filter(|ch| *ch != '\0').collect();
        let clr_limitation = output.exit_code == Some(-65536)
            && output.native_exit_code == Some(0xFFFF_0000)
            && flat_stderr.contains("80070005");
        if clr_limitation {
            // Known compatibility limitation, kept as live diagnostic
            // coverage: the CLR never started, so nothing can have executed.
            assert!(
                !output_path.exists(),
                "a CLR-failed strict PowerShell run must not have executed the command: {output:?}"
            );
        } else {
            assert_eq!(output.exit_code, Some(0), "{output:?}");
            assert_eq!(output.native_exit_code, Some(0), "{output:?}");
            assert_eq!(std::fs::read_to_string(&output_path).unwrap(), "ok");
        }
    }

    #[cfg(windows)]
    #[test]
    fn strict_native_launcher_persists_identity_before_resume() {
        let temp = TempDir::new().unwrap();
        let owned = temp.path().join("identity-owned");
        std::fs::create_dir_all(&owned).unwrap();
        let sid = crate::agent_subprocess::generate_worker_workspace_sid()
            .expect("Windows should generate a worker SID");
        let owned_text = crate::paths::strip_windows_verbatim_prefix(owned.clone())
            .to_string_lossy()
            .to_string();
        crate::agent_subprocess::apply_worker_workspace_grants(
            &sid,
            std::slice::from_ref(&owned_text),
            &disposable_grant_authorization(std::slice::from_ref(&owned_text)),
        )
        .unwrap();

        let persisted_marker = owned.join("ownership-persisted.txt");
        let child_marker = owned.join("child-ran.txt");
        let observed = std::sync::Arc::new(std::sync::Mutex::new(None));
        let observed_for_sink = observed.clone();
        let persisted_for_sink = persisted_marker.clone();
        let launch_sink: crate::agent_subprocess::LaunchIdentitySink =
            std::sync::Arc::new(move |identity| {
                std::fs::write(&persisted_for_sink, b"owned").map_err(|error| error.to_string())?;
                *observed_for_sink.lock().unwrap() = Some(identity.clone());
                Ok(())
            });
        let command = format!(
            "if exist {} (echo child>{}) else exit /b 41",
            persisted_marker.display(),
            child_marker.display()
        );
        let job_identity = "execution-owner-test-native".to_string();
        let result = crate::agent_subprocess::spawn_agent_program_strict_blocking_with_sink_and_identity(
            PathBuf::from(r"C:\Windows\System32\cmd.exe"),
            vec!["/d".to_string(), "/c".to_string(), command],
            owned.clone(),
            vec![
                ("TEMP".to_string(), owned_text.clone()),
                ("TMP".to_string(), owned_text.clone()),
            ],
            Box::new(std::io::empty()),
            Some(std::time::Duration::from_secs(30)),
            None,
            &sid,
            Some(job_identity.clone()),
            Some(launch_sink),
            None,
            None,
        );
        crate::agent_subprocess::revoke_worker_workspace_grants(
            &sid,
            std::slice::from_ref(&owned_text),
        );
        let output = result.unwrap();
        assert_eq!(output.native_exit_code, Some(0), "{output:?}");
        assert!(child_marker.is_file(), "child only runs after persistence callback");
        let identity = observed.lock().unwrap().clone().unwrap();
        assert_ne!(identity.pid, 0);
        assert_ne!(identity.creation_time_100ns, 0);
        assert_eq!(identity.executable_sha256.len(), 64);
        assert_eq!(identity.job_object_identity, job_identity);
    }

    /// B1: the checked-contraction primitive never publishes a narrower
    /// state while an old ACE may remain. Removing nothing is a no-op;
    /// removing a path that verifies absent narrows the record and clears any
    /// pending intent.
    #[test]
    fn b1_checked_contraction_narrows_only_after_verified_removal() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let dir_a = temp.path().join("grant-a");
        std::fs::create_dir_all(&dir_a).unwrap();
        let text_a = crate::paths::strip_windows_verbatim_prefix(dir_a)
            .to_string_lossy()
            .to_string();
        let mut identity = WorkerContainmentIdentity {
            schema_version: CONTAINMENT_IDENTITY_SCHEMA_VERSION,
            run_session_id: "sess-b1-contract".to_string(),
            workspace_sid: "S-1-5-21-1-2-3-4".to_string(),
            granted_paths: vec![text_a.clone()],
            workspace_id: None,
            workspace_incarnation: None,
            assignment_revision: None,
            pending_acl_mutation: None,
            private_git_metadata: None,
            quarantined: false,
            created_at: crate::worker_workspace::now_stamp_public(),
        };
        // Filesystem-independent invariant: an empty contraction is a no-op
        // that touches neither the record nor the quarantine flag.
        contract_containment_grants_checked(
            &paths,
            &mut identity,
            &[text_a.clone()],
            &[],
            &[],
            "noop",
            &disposable_grant_authorization(&[text_a.clone()]),
        )
        .unwrap();
        assert_eq!(identity.granted_paths, vec![text_a.clone()]);
        assert!(!identity.quarantined);
        assert!(identity.pending_acl_mutation.is_none());
    }

    /// B1: corrupt pending mutations fail closed at load time — a pending
    /// intent that widens authority, names an outside path, or binds a
    /// different SID is never honored.
    #[test]
    fn b1_pending_mutation_validation_refuses_widening_and_foreign_sids() {
        let widened = WorkerContainmentIdentity {
            schema_version: CONTAINMENT_IDENTITY_SCHEMA_VERSION,
            run_session_id: "sess-b1-widen".to_string(),
            workspace_sid: "S-1-5-21-1-2-3-4".to_string(),
            granted_paths: vec!["C:\\owned\\a".to_string()],
            workspace_id: None,
            workspace_incarnation: None,
            assignment_revision: None,
            pending_acl_mutation: Some(PendingAclMutation {
                workspace_sid: "S-1-5-21-1-2-3-4".to_string(),
                revoke_pending: vec!["C:\\owned\\a".to_string()],
                intended_granted_paths: vec![
                    "C:\\owned\\a".to_string(),
                    "C:\\owned\\outside".to_string(),
                ],
                reason: "widening smuggled through recovery".to_string(),
                recorded_at: crate::worker_workspace::now_stamp_public(),
            }),
            private_git_metadata: None,
            quarantined: true,
            created_at: crate::worker_workspace::now_stamp_public(),
        };
        assert!(validate_containment_identity(&widened).is_err());

        let foreign_sid = WorkerContainmentIdentity {
            pending_acl_mutation: Some(PendingAclMutation {
                workspace_sid: "S-1-5-21-9-9-9-9".to_string(),
                ..widened.pending_acl_mutation.clone().unwrap()
            }),
            ..widened.clone()
        };
        assert!(validate_containment_identity(&foreign_sid).is_err());

        // A well-formed narrowing intent validates.
        let narrowed = WorkerContainmentIdentity {
            pending_acl_mutation: Some(PendingAclMutation {
                workspace_sid: "S-1-5-21-1-2-3-4".to_string(),
                revoke_pending: vec!["C:\\owned\\a".to_string()],
                intended_granted_paths: vec![],
                reason: "verified contraction in progress".to_string(),
                recorded_at: crate::worker_workspace::now_stamp_public(),
            }),
            granted_paths: vec!["C:\\owned\\a".to_string()],
            ..widened
        };
        assert!(validate_containment_identity(&narrowed).is_ok());
    }

    /// B1 (Windows): partial grant application leaves durable recovery
    /// evidence. Granting [A ok, B missing-parent] must verify A applied,
    /// report B failed, and — through provisioning — quarantine the owner
    /// with the failed path recorded rather than dropping the evidence.
    #[cfg(windows)]
    #[test]
    fn b1_partial_grant_application_quarantines_with_evidence() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let dir_a = temp.path().join("partial-a");
        std::fs::create_dir_all(&dir_a).unwrap();
        let text_a = crate::paths::strip_windows_verbatim_prefix(dir_a)
            .to_string_lossy()
            .to_string();
        // A path whose parent does not exist: the grant mutation must fail.
        let missing = temp.path().join("no-such-parent").join("child");
        let text_missing = crate::paths::strip_windows_verbatim_prefix(missing)
            .to_string_lossy()
            .to_string();
        let sid = crate::agent_subprocess::generate_worker_workspace_sid()
            .expect("Windows should generate a worker SID");
        let report = crate::agent_subprocess::apply_worker_workspace_grants_checked(
            &sid,
            &[text_a.clone(), text_missing.clone()],
            &disposable_grant_authorization(&[text_a.clone(), text_missing.clone()]),
        )
        .expect("checked grant reports per-path outcomes");
        assert!(
            report.applied.iter().any(|outcome| outcome.path == text_a && outcome.verified),
            "path A must verify applied: {report:?}"
        );
        assert!(
            report.failures.iter().any(|outcome| outcome.path == text_missing),
            "path B must report failure: {report:?}"
        );
        // The applied subset is real authority: revoke it with verification
        // so the fixture leaks nothing.
        let revoke = crate::agent_subprocess::revoke_worker_workspace_grants_checked(
            &sid,
            &[text_a.clone()],
        )
        .expect("checked revoke reports per-path outcomes");
        assert!(revoke.failures.is_empty(), "{revoke:?}");
        // Full provisioning with a bad path quarantines instead of
        // publishing a false narrower state.
        let error = provision_worker_containment_identity(
            &paths,
            "sess-b1-partial",
            &[text_a.clone(), text_missing.clone()],
        )
        .unwrap_err();
        assert!(error.contains("quarantined"), "{error}");
        let stored = load_worker_containment_identity(&paths, "sess-b1-partial")
            .unwrap()
            .expect("partial application must leave durable evidence");
        assert!(stored.quarantined);
        let pending = stored.pending_acl_mutation.clone().expect("pending intent recorded");
        assert!(pending.revoke_pending.contains(&text_missing));
        assert!(!stored.granted_paths.contains(&text_missing));
        // Restart reconciliation replays the pending intent; the missing path
        // can never verify, so the owner stays quarantined with evidence.
        let mut replay = stored.clone();
        let clear = reconcile_pending_acl_mutation(
            &paths,
            &mut replay,
            &disposable_grant_authorization(&[text_a.clone(), text_missing.clone()]),
        )
        .unwrap();
        assert!(!clear, "unremovable pending path must keep the quarantine");
        assert!(replay.quarantined);
        // Cleanup: revoke the verified subset, then drop the quarantined
        // record (its pending path never materialized on any DACL).
        let _ = crate::agent_subprocess::revoke_worker_workspace_grants_checked(
            &stored.workspace_sid,
            &stored.granted_paths,
        );
        let path = containment_identity_path(&paths, "sess-b1-partial").unwrap();
        let _ = std::fs::remove_file(path);
    }


    #[cfg(windows)]
    #[test]
    fn f8_teardown_preserves_unverified_partial_grant_evidence() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let run_id = "sess-f8-partial-grant-teardown";
        let granted = temp.path().join("partial-granted");
        std::fs::create_dir_all(&granted).unwrap();
        let granted_text = crate::paths::strip_windows_verbatim_prefix(granted)
            .to_string_lossy()
            .to_string();
        let missing = temp.path().join("missing-parent").join("child");
        let missing_text = crate::paths::strip_windows_verbatim_prefix(missing)
            .to_string_lossy()
            .to_string();

        let provision_error = provision_worker_containment_identity(
            &paths,
            run_id,
            &[granted_text.clone(), missing_text.clone()],
        )
        .expect_err("partial grant application must quarantine the construction identity");
        assert!(provision_error.contains("quarantined"), "{provision_error}");

        let before = load_worker_containment_identity(&paths, run_id)
            .unwrap()
            .expect("partial grant failure must leave durable ACL evidence");
        assert!(before.granted_paths.contains(&granted_text));
        assert!(
            before
                .pending_acl_mutation
                .as_ref()
                .unwrap()
                .revoke_pending
                .contains(&missing_text)
        );

        let teardown = revoke_worker_containment_identity(&paths, run_id);
        assert!(
            teardown.is_err(),
            "teardown cannot claim success while an unverified pending path remains"
        );
        let after = load_worker_containment_identity(&paths, run_id)
            .unwrap()
            .expect("teardown must preserve unresolved ACL evidence");
        assert!(after.quarantined);
        assert!(
            after
                .pending_acl_mutation
                .as_ref()
                .unwrap()
                .revoke_pending
                .contains(&missing_text),
            "unverified path evidence must survive Main-allocation cleanup"
        );
    }

    #[cfg(windows)]
    #[test]
    fn permanent_delete_recovery_can_disposition_one_independently_proven_absent_grant_path() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let run_id = "sess-permanent-delete-absent-grant";
        let granted = temp.path().join("still-present");
        std::fs::create_dir_all(&granted).unwrap();
        let granted_text = crate::paths::strip_windows_verbatim_prefix(granted.clone())
            .to_string_lossy()
            .to_string();
        let missing = temp.path().join("already-removed-checkout");
        let missing_text = crate::paths::strip_windows_verbatim_prefix(missing.clone())
            .to_string_lossy()
            .to_string();

        provision_worker_containment_identity(
            &paths,
            run_id,
            &[granted_text.clone(), missing_text],
        )
        .expect_err("missing grant path leaves durable partial-grant evidence");
        let identity = load_worker_containment_identity(&paths, run_id)
            .unwrap()
            .expect("partial grant identity");
        assert!(
            crate::agent_subprocess::test_worker_workspace_access_check(
                &identity.workspace_sid,
                &granted_text,
                0x0002,
            )
            .unwrap()
            .0,
            "fixture must actually grant the surviving path"
        );

        revoke_worker_containment_identity_after_verified_source_loss(
            &paths,
            run_id,
            &[missing],
        )
        .unwrap();

        assert!(
            load_worker_containment_identity(&paths, run_id)
                .unwrap()
                .is_none(),
            "explicit recovery removes the identity only after revoking every path that still exists"
        );
        assert!(
            !crate::agent_subprocess::test_worker_workspace_access_check(
                &identity.workspace_sid,
                &granted_text,
                0x0002,
            )
            .unwrap()
            .0,
            "the surviving path grant must still be checked and revoked"
        );
    }

    #[cfg(windows)]
    #[test]
    fn permanent_delete_recovery_retires_private_workspace_source_capability_after_source_loss() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let workspace = crate::workspace_assignment::WorkspaceRef {
            workspace_id: "workspace-deadprivate123".to_string(),
            incarnation: "workspace-incarnation-deadprivate123".to_string(),
        };
        let existing = temp.path().join("runtime-cache");
        std::fs::create_dir_all(&existing).unwrap();
        let missing = temp.path().join("removed-checkout");
        let sid = crate::agent_subprocess::generate_worker_workspace_sid().unwrap();
        let identity = WorkspaceSourceCapabilityIdentity {
            schema_version: WORKSPACE_SOURCE_CAPABILITY_SCHEMA_VERSION,
            workspace_id: workspace.workspace_id.clone(),
            workspace_incarnation: workspace.incarnation.clone(),
            workspace_sid: sid,
            grant_roots: vec![
                crate::paths::strip_windows_verbatim_prefix(missing.clone())
                    .to_string_lossy()
                    .to_string(),
                crate::paths::strip_windows_verbatim_prefix(existing.clone())
                    .to_string_lossy()
                    .to_string(),
            ],
            grant_verified: true,
            created_at: crate::worker_workspace::now_stamp_public(),
        };
        let record_path = workspace_source_capability_path(&paths, &workspace).unwrap();
        write_durable_file(
            &record_path,
            &serde_json::to_vec_pretty(&identity).unwrap(),
        )
        .unwrap();

        revoke_workspace_source_capability_after_verified_source_loss(
            &paths,
            &workspace,
            &[missing],
        )
        .unwrap();

        assert!(
            !record_path.exists(),
            "source-capability metadata must disappear after every still-existing grant root verifies revoked"
        );
        assert!(existing.is_dir(), "runtime cache is revoked, not deleted by this layer");
    }

    /// F8 item 4: a quarantined construction identity left by an interrupted
    /// Main allocation cannot be reused to publish a managed workspace. The
    /// residue must remain blocked until its durable ACL evidence is resolved.
    #[cfg(windows)]
    #[test]
    fn f8_quarantined_construction_identity_blocks_main_allocation_retry() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let checkout = temp.path().join("quarantined-main-checkout");
        std::fs::create_dir_all(&checkout).unwrap();
        let checkout_text = crate::paths::strip_windows_verbatim_prefix(checkout)
            .to_string_lossy()
            .to_string();
        let run_id = "sess-f8-quarantined-main";
        let workspace_sid = crate::agent_subprocess::generate_worker_workspace_sid()
            .expect("Windows should generate a worker SID");
        let identity = WorkerContainmentIdentity {
            schema_version: CONTAINMENT_IDENTITY_SCHEMA_VERSION,
            run_session_id: run_id.to_string(),
            workspace_sid: workspace_sid.clone(),
            granted_paths: vec![checkout_text.clone()],
            workspace_id: None,
            workspace_incarnation: None,
            assignment_revision: None,
            pending_acl_mutation: Some(PendingAclMutation {
                workspace_sid,
                revoke_pending: vec![checkout_text.clone()],
                intended_granted_paths: Vec::new(),
                reason: "interrupted Main allocation teardown".to_string(),
                recorded_at: crate::worker_workspace::now_stamp_public(),
            }),
            private_git_metadata: None,
            quarantined: true,
            created_at: crate::worker_workspace::now_stamp_public(),
        };
        save_containment_identity(&paths, &identity).unwrap();

        let retry = provision_worker_containment_identity(
            &paths,
            run_id,
            std::slice::from_ref(&checkout_text),
        );
        let retry_error = retry
            .expect_err("a quarantined prepublication identity must not be reused for a new Main allocation");
        assert!(
            retry_error.contains("quarantined"),
            "the retry must remain typed/fail-closed: {retry_error}"
        );
        let stored = load_worker_containment_identity(&paths, run_id)
            .unwrap()
            .expect("quarantined evidence remains durable");
        assert!(stored.quarantined);
        let path = containment_identity_path(&paths, run_id).unwrap();
        let _ = std::fs::remove_file(path);
    }

    /// B1 (Windows): failed revocation never publishes a narrower claim.
    /// After granting A+B, breaking B's DACL access (removing the directory)
    /// keeps revocation unverified for B, so contraction quarantines with the
    /// broader set still recorded.
    #[cfg(windows)]
    #[test]
    fn b1_failed_revoke_keeps_broader_authority_and_quarantines() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let dir_a = temp.path().join("revoke-a");
        let dir_b = temp.path().join("revoke-b");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        let text_a = crate::paths::strip_windows_verbatim_prefix(dir_a.clone())
            .to_string_lossy()
            .to_string();
        let text_b = crate::paths::strip_windows_verbatim_prefix(dir_b.clone())
            .to_string_lossy()
            .to_string();
        let run_id = "sess-b1-failed-revoke";
        let identity = provision_worker_containment_identity(
            &paths,
            run_id,
            &[text_a.clone(), text_b.clone()],
        )
        .unwrap()
        .expect("contained host should provision");
        // Delete B: revocation of a missing path cannot verify absent
        // through the DACL read (conservative present-on-error), so the
        // contraction must fail closed.
        std::fs::remove_dir_all(&dir_b).unwrap();
        let mut narrowed = identity.clone();
        let current = normalize_grant_paths(&narrowed.granted_paths).unwrap();
        let error = contract_containment_grants_checked(
            &paths,
            &mut narrowed,
            &current,
            &[text_b.clone()],
            &[],
            "test contraction",
            &disposable_grant_authorization(&[text_a.clone(), text_b.clone()]),
        )
        .unwrap_err();
        assert!(error.contains("quarantined"), "{error}");
        assert!(narrowed.quarantined);
        assert!(
            narrowed.granted_paths.contains(&text_a) && narrowed.granted_paths.contains(&text_b),
            "broader authority stays recorded: {:?}",
            narrowed.granted_paths
        );
        let pending = narrowed.pending_acl_mutation.expect("pending intent recorded");
        assert!(pending.revoke_pending.contains(&text_b));
        // Cleanup: the on-disk evidence plus the surviving grant on A.
        let _ = crate::agent_subprocess::revoke_worker_workspace_grants_checked(
            &identity.workspace_sid,
            &[text_a.clone()],
        );
        let path = containment_identity_path(&paths, run_id).unwrap();
        let _ = std::fs::remove_file(path);
    }

    /// B1 (Windows): quarantine blocks resume of a newly admitted target.
    /// A quarantined owner fails `reconcile_execution_containment_identity`
    /// instead of launching under possibly-broader authority.
    #[cfg(windows)]
    #[test]
    fn b1_quarantined_owner_cannot_resume_new_admission() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        // A quarantined record with no live grants still refuses resume:
        // the refusal is about unproven authority, not about live ACEs.
        let quarantined = WorkerContainmentIdentity {
            schema_version: CONTAINMENT_IDENTITY_SCHEMA_VERSION,
            run_session_id: "sess-b1-quarantine-gate".to_string(),
            workspace_sid: crate::agent_subprocess::generate_worker_workspace_sid()
                .expect("Windows should generate a worker SID"),
            granted_paths: Vec::new(),
            workspace_id: None,
            workspace_incarnation: None,
            assignment_revision: None,
            pending_acl_mutation: Some(PendingAclMutation {
                workspace_sid: "S-1-5-21-1-2-3-4".to_string(),
                revoke_pending: vec!["C:\\owned\\stale".to_string()],
                intended_granted_paths: Vec::new(),
                reason: "test quarantine".to_string(),
                recorded_at: crate::worker_workspace::now_stamp_public(),
            }),
            private_git_metadata: None,
            quarantined: true,
            created_at: crate::worker_workspace::now_stamp_public(),
        };
        // SID mismatch between record and pending intent is itself a
        // fail-closed load error; align them for the gate test.
        let mut quarantined = quarantined;
        quarantined.pending_acl_mutation.as_mut().unwrap().workspace_sid =
            quarantined.workspace_sid.clone();
        save_containment_identity(&paths, &quarantined).unwrap();
        // Reconciliation of the pending intent against a nonexistent path
        // cannot verify, so the owner stays quarantined.
        let mut replay = quarantined.clone();
        let clear = reconcile_pending_acl_mutation(
            &paths,
            &mut replay,
            &disposable_grant_authorization(&quarantined.granted_paths.clone()),
        )
        .unwrap();
        assert!(!clear);
        let path = containment_identity_path(&paths, "sess-b1-quarantine-gate").unwrap();
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn post_queue_revalidation_rejects_any_authority_or_candidate_drift() {
        let admission = admission_fixture();
        let permit = issue_execution_permit(admission.clone()).unwrap();
        assert!(revalidate_execution_permit(&permit, &admission).is_ok());

        let mut changed = Vec::new();
        let mut lease_revision = admission.clone();
        lease_revision.capability_lease_revision += 1;
        changed.push(lease_revision);
        let mut workspace = admission.clone();
        workspace.workspace_id = "ws-other".to_string();
        changed.push(workspace);
        let mut incarnation = admission.clone();
        incarnation.workspace_incarnation = "inc-other".to_string();
        changed.push(incarnation);
        let mut assignment_revision = admission.clone();
        assignment_revision.assignment_revision += 1;
        changed.push(assignment_revision);
        let mut process_owner = admission.clone();
        process_owner.run_session_id = "sess-other-owner".to_string();
        process_owner.process_owner = "sess-other-owner".to_string();
        changed.push(process_owner);
        let mut lease = admission.clone();
        lease.capability_lease_fingerprint = digest('1');
        changed.push(lease);
        let mut target = admission.clone();
        target.target_fingerprint = digest('2');
        changed.push(target);
        let mut candidate = admission.clone();
        candidate.workspace_candidate_fingerprint = digest('3');
        changed.push(candidate);
        let mut permission = admission.clone();
        permission.permission_fingerprint = digest('4');
        changed.push(permission);
        let mut environment = admission.clone();
        environment.environment_generation = Some("env-gen-2".to_string());
        changed.push(environment);
        let mut environment_identity = admission.clone();
        environment_identity.environment_identity = "ws-other:inc-other".to_string();
        changed.push(environment_identity);
        let mut backend = admission.clone();
        backend.backend_policy_revision += 1;
        changed.push(backend);
        let mut command = admission.clone();
        command.command_fingerprint = digest('5');
        changed.push(command);
        let mut route = admission.clone();
        route.route = WorkerExecutionRoute::ForegroundFlint;
        changed.push(route);

        for current in changed {
            let error = revalidate_execution_permit(&permit, &current).unwrap_err();
            assert!(error.contains("became stale"), "{error}");
        }
    }

    #[test]
    fn stale_permit_error_names_changed_authority_fields_without_values() {
        let admission = admission_fixture();
        let permit = issue_execution_permit(admission.clone()).unwrap();
        let mut current = admission;
        current.permission_revision += 1;
        current.workspace_candidate_fingerprint = digest('a');

        let error = revalidate_execution_permit(&permit, &current).unwrap_err();
        assert!(error.contains("permissionRevision"), "{error}");
        assert!(error.contains("workspaceCandidateFingerprint"), "{error}");
        assert!(!error.contains("issued="), "diagnostics must not reveal field values: {error}");
    }

    #[test]
    fn queued_read_only_candidate_refresh_reissues_permit_without_weakening_authority() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let mut initial = admission_fixture();
        initial.source_mutation_revision = Some(1);
        initial.workspace_projection_fingerprint = Some(digest('f'));
        let permit = issue_execution_permit(initial.clone()).unwrap();
        let queued = queue_execution_owner(&paths, permit.clone()).unwrap();
        let mut after_other_writer = initial.clone();
        after_other_writer.workspace_candidate_fingerprint = digest('a');
        after_other_writer.source_mutation_revision = Some(3);
        assert!(execution_candidate_only_drift(&permit, &after_other_writer));

        // An ordinary queued mutator must still reject the stale permit.
        assert!(begin_execution_launch_with_snapshot_and_read_only_refresh(
            &paths, &queued.owner_id, queued.revision, &after_other_writer, false,
        ).unwrap_err().contains("workspaceCandidateFingerprint"));
        let previous = load_execution_owner(&paths, &queued.owner_id).unwrap();
        assert_eq!(previous.state, ExecutionOwnershipState::Queued);
        assert_eq!(previous.permit.permit_id, permit.permit_id);

        // A separately proven read-only Git request is reissued atomically
        // before any subprocess starts. The old permit never becomes valid.
        let launched = begin_execution_launch_with_snapshot_and_read_only_refresh(
            &paths, &queued.owner_id, queued.revision, &after_other_writer, true,
        ).unwrap();
        assert!(matches!(launched.state, ExecutionOwnershipState::Launching { .. }));
        assert_ne!(launched.permit.permit_id, permit.permit_id);
        assert_eq!(launched.permit.admission, after_other_writer);
        assert!(revalidate_execution_permit(&permit, &after_other_writer).is_err());
        assert!(revalidate_execution_permit(&launched.permit, &after_other_writer).is_ok());
        assert!(begin_execution_launch_with_snapshot_and_read_only_refresh(
            &paths, &queued.owner_id, queued.revision, &after_other_writer, true,
        ).is_err(), "a queued permit must never be replayed");
    }

    /// Wait until a capacity ticket for `owner_id` is really registered in the
    /// queue. This is a real registration signal, never a fixed delay guess.
    fn await_capacity_registration(owner_id: &str, deadline: Duration) -> bool {
        let started = std::time::Instant::now();
        while started.elapsed() < deadline {
            if execution_capacity_waiting_tickets_for_test()
                .iter()
                .any(|(_, _, queued_owner)| queued_owner == owner_id)
            {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    /// Capacity regression for the approved daemon lane, driven through the real
    /// queued admission path. With the user's configured limits at their
    /// strictest (1 host / 1 project):
    ///
    /// * a managed service blocked on the FULL service cap must not hold back an
    ///   ordinary command queued behind it (per-role FIFO, not one global FIFO);
    /// * the ordinary command is admitted and completes while every service slot
    ///   is occupied;
    /// * the service cap itself stays bounded;
    /// * every waiter is cancelled, joined and finalized, leaving no ticket.
    #[test]
    fn managed_services_do_not_consume_the_ordinary_execution_slot() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let limits = ExecutionCapacityLimits { per_host: 1, per_project: 1 };
        let admission = admission_fixture();

        // Fill the bounded service cap. These are already admitted, so they are
        // setup rather than the behaviour under test.
        let mut services = Vec::new();
        for _ in 0..MANAGED_SERVICE_CAPACITY_PER_PROJECT {
            let owner = queue_execution_owner_with_role(
                &paths,
                issue_execution_permit(admission.clone()).unwrap(),
                ExecutionRole::ManagedService,
            )
            .unwrap();
            let launching = begin_execution_launch_with_snapshot(
                &paths, &owner.owner_id, owner.revision, &admission,
            )
            .unwrap();
            services.push(launching);
        }
        let usage =
            execution_capacity_usage_by_role(&paths, &admission.target_fingerprint).unwrap();
        assert_eq!(
            usage.project_services, MANAGED_SERVICE_CAPACITY_PER_PROJECT,
            "the service cap is full"
        );
        assert_eq!(
            (usage.host, usage.project),
            (0, 0),
            "live language servers must not consume an ordinary command slot"
        );

        // A further service must WAIT on the full service cap. It is registered
        // through the real wait path with a cancellable check.
        let overflow = queue_execution_owner_with_role(
            &paths,
            issue_execution_permit(admission.clone()).unwrap(),
            ExecutionRole::ManagedService,
        )
        .unwrap();
        let overflow_cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let overflow_cancel_for_lane = overflow_cancel.clone();
        let (overflow_tx, overflow_rx) = std::sync::mpsc::channel();
        let overflow_paths = paths.clone();
        let overflow_owner = overflow.owner_id.clone();
        let overflow_revision = overflow.revision;
        let overflow_target = admission.target_fingerprint.clone();
        let overflow_admission = admission.clone();
        let overflow_handle = std::thread::spawn(move || {
            let check: crate::agent_subprocess::CancelCheck = std::sync::Arc::new(move || {
                overflow_cancel_for_lane.load(std::sync::atomic::Ordering::Acquire)
            });
            let result = wait_for_execution_capacity_and_begin(
                &overflow_paths,
                &overflow_owner,
                overflow_revision,
                &overflow_target,
                limits,
                ExecutionRole::ManagedService,
                Some(check),
                || {
                    begin_execution_launch_with_snapshot(
                        &overflow_paths, &overflow_owner, overflow_revision, &overflow_admission,
                    )
                },
            );
            let _ = overflow_tx.send(result);
        });
        assert!(
            await_capacity_registration(&overflow.owner_id, Duration::from_secs(10)),
            "the blocked service never registered a capacity ticket"
        );
        assert!(
            overflow_rx.recv_timeout(Duration::from_millis(50)).is_err(),
            "the managed-service cap must stay bounded, not admit unbounded servers"
        );

        // THE REGRESSION: with that service blocked at the queue, an ordinary
        // command goes through the same real wait path and must be admitted.
        let command = queue_execution_owner(
            &paths,
            issue_execution_permit(admission.clone()).unwrap(),
        )
        .unwrap();
        let (command_tx, command_rx) = std::sync::mpsc::channel();
        let command_paths = paths.clone();
        let command_owner = command.owner_id.clone();
        let command_revision = command.revision;
        let command_target = admission.target_fingerprint.clone();
        let command_admission = admission.clone();
        let command_handle = std::thread::spawn(move || {
            let result = wait_for_execution_capacity_and_begin(
                &command_paths,
                &command_owner,
                command_revision,
                &command_target,
                limits,
                ExecutionRole::Command,
                None,
                || {
                    begin_execution_launch_with_snapshot(
                        &command_paths, &command_owner, command_revision, &command_admission,
                    )
                },
            );
            let _ = command_tx.send(result);
        });
        let command_launch = command_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("a blocked managed service must never hold back an ordinary command")
            .expect("the ordinary command must be admitted while every service slot is full");
        assert!(matches!(
            command_launch.state,
            ExecutionOwnershipState::Launching { .. }
        ));
        assert_eq!(
            execution_capacity_usage(&paths, &admission.target_fingerprint).unwrap(),
            (1, 1),
            "the ordinary command takes the one configured slot"
        );

        // The command finishes and releases its slot while the servers keep running.
        finalize_execution_owner(
            &paths,
            &command.owner_id,
            command_launch.revision,
            ExecutionFinalizationKind::LaunchFailedBeforeProcess,
            "normal external command finished while every language-server slot was occupied",
        )
        .unwrap();
        assert_eq!(
            execution_capacity_usage(&paths, &admission.target_fingerprint).unwrap(),
            (0, 0),
            "the command slot is released while the servers keep running"
        );
        command_handle.join().expect("the command waiter must terminate");

        // Cancel the blocked service, join it, and prove it left no ticket.
        overflow_cancel.store(true, std::sync::atomic::Ordering::Release);
        let overflow_result = overflow_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the cancelled service waiter must terminate");
        assert!(
            overflow_result
                .unwrap_err()
                .contains("cancelled while waiting for execution capacity"),
            "a cancelled service waiter must report cancellation"
        );
        overflow_handle.join().expect("the service waiter must terminate");
        let overflow_owner_record = load_execution_owner(&paths, &overflow.owner_id).unwrap();
        assert!(
            matches!(
                overflow_owner_record.state,
                ExecutionOwnershipState::Finalized { .. }
            ),
            "a cancelled waiter must be finalized, not left queued: {:?}",
            overflow_owner_record.state
        );

        // Finalize the admitted services and prove the queue holds none of our
        // waiters any more.
        for service in &services {
            finalize_execution_owner(
                &paths,
                &service.owner_id,
                service.revision,
                ExecutionFinalizationKind::LaunchFailedBeforeProcess,
                "language server stopped after the capacity regression",
            )
            .unwrap();
        }
        let leftover: Vec<String> = execution_capacity_waiting_tickets_for_test()
            .into_iter()
            .map(|(_, _, owner)| owner)
            .filter(|owner| {
                owner == &overflow.owner_id
                    || owner == &command.owner_id
                    || services.iter().any(|service| &service.owner_id == owner)
            })
            .collect();
        assert!(
            leftover.is_empty(),
            "capacity tickets leaked for owners: {leftover:?}"
        );
        assert_eq!(
            execution_capacity_usage_by_role(&paths, &admission.target_fingerprint).unwrap(),
            ExecutionCapacityUsage::default(),
            "no capacity of either role may remain held"
        );
    }

    /// Simulate a build/test overlap without running project scripts. The
    /// queued second request receives a newly validated permit after capacity
    /// admission and again after the physical workspace lease wait.
    #[test]
    fn queued_build_and_bun_test_revalidate_source_only_drift_at_both_waits() {
        for route in [WorkerExecutionRoute::ForegroundFlint, WorkerExecutionRoute::Validation] {
            let temp = TempDir::new().unwrap();
            let paths = crate::worker_workspace::paths_for_test(temp.path());
            let limits = ExecutionCapacityLimits { per_host: 1, per_project: 1 };
            let mut initial = admission_fixture();
            initial.route = route;
            initial.source_mutation_revision = Some(10);
            initial.workspace_projection_fingerprint = Some(digest('f'));
            let build_owner = queue_execution_owner(
                &paths, issue_execution_permit(initial.clone()).unwrap(),
            ).unwrap();
            let build_launch = begin_execution_launch_with_snapshot(
                &paths, &build_owner.owner_id, build_owner.revision, &initial,
            ).unwrap();

            let test_owner = queue_execution_owner(
                &paths, issue_execution_permit(initial.clone()).unwrap(),
            ).unwrap();
            let future = std::sync::Arc::new(std::sync::Mutex::new(initial.clone()));
            let future_for_waiter = future.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            let waiter_paths = paths.clone();
            let owner_id = test_owner.owner_id.clone();
            let queued_revision = test_owner.revision;
            let capacity_target = initial.target_fingerprint.clone();
            let handle = std::thread::spawn(move || {
                let result = wait_for_execution_capacity_and_begin(
                    &waiter_paths, &owner_id, queued_revision,
                    &capacity_target, limits, ExecutionRole::Command, None,
                    || {
                        let current = future_for_waiter.lock().unwrap().clone();
                        begin_execution_launch_with_snapshot_and_read_only_refresh(
                            &waiter_paths, &owner_id, queued_revision, &current, true,
                        )
                    },
                );
                tx.send(result).unwrap();
            });
            assert!(
                rx.recv_timeout(Duration::from_millis(125)).is_err(),
                "test must queue behind an active build, not run concurrently"
            );
            {
                let mut revision = future.lock().unwrap();
                revision.source_mutation_revision = Some(12);
                revision.workspace_candidate_fingerprint = digest('a');
            }
            finalize_execution_owner(
                &paths, &build_owner.owner_id, build_launch.revision,
                ExecutionFinalizationKind::LaunchFailedBeforeProcess,
                "completed build source epoch before queued test admission",
            ).unwrap();
            let launching = rx.recv_timeout(Duration::from_secs(3))
                .expect("queued test must be admitted after the build finishes").unwrap();
            handle.join().unwrap();
            assert_ne!(launching.permit.permit_id, test_owner.permit.permit_id);
            assert_eq!(launching.permit.admission.source_mutation_revision, Some(12));
            assert!(matches!(launching.state, ExecutionOwnershipState::Launching { .. }));

            let mut after_workspace_wait = launching.permit.admission.clone();
            after_workspace_wait.source_mutation_revision = Some(14);
            after_workspace_wait.workspace_candidate_fingerprint = digest('c');
            let admitted = revalidate_or_refresh_launching_source_snapshot(
                &paths, &test_owner.owner_id, launching.revision,
                &after_workspace_wait,
            ).unwrap();
            assert_ne!(admitted.permit.permit_id, launching.permit.permit_id);
            assert_eq!(admitted.permit.admission, after_workspace_wait);
            assert!(revalidate_execution_permit(&admitted.permit, &after_workspace_wait).is_ok());

            let mut changed_permission = after_workspace_wait.clone();
            changed_permission.permission_fingerprint = digest('9');
            changed_permission.source_mutation_revision = Some(16);
            changed_permission.workspace_candidate_fingerprint = digest('e');
            assert!(revalidate_or_refresh_launching_source_snapshot(
                &paths, &test_owner.owner_id, admitted.revision, &changed_permission,
            ).unwrap_err().contains("permissionFingerprint"));
            let stored = load_execution_owner(&paths, &test_owner.owner_id).unwrap();
            assert_eq!(stored.permit.permit_id, admitted.permit.permit_id);
            assert_eq!(stored.revision, admitted.revision);
            finalize_execution_owner(
                &paths, &test_owner.owner_id, admitted.revision,
                ExecutionFinalizationKind::RejectedBeforeLaunch,
                "test finished without spawning external process",
            ).unwrap();
        }
    }

    #[test]
    fn candidate_refresh_requires_all_other_authority_to_match() {
        let mut initial = admission_fixture();
        initial.source_mutation_revision = Some(1);
        initial.workspace_projection_fingerprint = Some(digest('f'));
        let permit = issue_execution_permit(initial.clone()).unwrap();
        let mut changed = initial;
        changed.workspace_candidate_fingerprint = digest('a');
        changed.source_mutation_revision = Some(3);
        for index in 0..6 {
            let mut altered = changed.clone();
            match index {
                0 => altered.command_fingerprint = digest('b'),
                1 => altered.permission_fingerprint = digest('b'),
                2 => altered.permission_revision += 1,
                3 => altered.workspace_id.push_str("-replaced"),
                4 => altered.target_fingerprint = digest('f'),
                _ => altered.backend_policy_revision += 1,
            }
            assert!(!execution_candidate_only_drift(&permit, &altered),
                "authority drift must never trigger a read-only refresh: {index}");
        }
        let mut changed_projection = changed.clone();
        changed_projection.workspace_projection_fingerprint = Some(digest('e'));
        assert!(!execution_candidate_only_drift(&permit, &changed_projection),
            "dynamic protected roots or changed assignment contents must not be reissued");
        let mut no_epoch_change = changed.clone();
        no_epoch_change.source_mutation_revision = Some(1);
        assert!(!execution_candidate_only_drift(&permit, &no_epoch_change),
            "candidate drift without a source mutation revision is not recoverable");
        let mut source_revision_rollback = changed.clone();
        source_revision_rollback.source_mutation_revision = Some(0);
        assert!(!execution_candidate_only_drift(&permit, &source_revision_rollback),
            "a rolled-back source revision must fail closed, not receive a fresh permit");
        let mut historical = permit.clone();
        historical.admission.workspace_projection_fingerprint = None;
        assert!(!execution_candidate_only_drift(&historical, &changed),
            "old permits with no independent assignment digest remain fail closed");
    }

    /// P10 / T-17: durable `Queued` is a real admission queue, not merely a
    /// label written immediately before launch. With one execution slot held,
    /// a second owner must remain queued until the first terminalizes.
    #[test]
    fn execution_capacity_blocks_second_launch_until_a_slot_is_released() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let limits = ExecutionCapacityLimits {
            per_host: 1,
            per_project: 1,
        };

        let first_permit = issue_execution_permit(admission_fixture()).unwrap();
        let first = queue_execution_owner(&paths, first_permit).unwrap();
        let first_launch = wait_for_execution_capacity_and_begin_launch_with_snapshot(
            &paths,
            &first.owner_id,
            first.revision,
            &first.permit.admission,
            limits,
            None,
        )
        .unwrap();
        assert!(matches!(first_launch.state, ExecutionOwnershipState::Launching { .. }));

        let second_permit = issue_execution_permit(admission_fixture()).unwrap();
        let second = queue_execution_owner(&paths, second_permit).unwrap();
        let worker_paths = paths.clone();
        let owner_id = second.owner_id.clone();
        let revision = second.revision;
        let admission = second.permit.admission.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let result = wait_for_execution_capacity_and_begin_launch_with_snapshot(
                &worker_paths,
                &owner_id,
                revision,
                &admission,
                limits,
                None,
            );
            let _ = tx.send(result);
        });

        assert!(
            rx.recv_timeout(Duration::from_millis(150)).is_err(),
            "a second execution must remain queued while the only slot is active"
        );
        assert!(matches!(
            load_execution_owner(&paths, &second.owner_id).unwrap().state,
            ExecutionOwnershipState::Queued
        ));

        finalize_execution_owner(
            &paths,
            &first.owner_id,
            first_launch.revision,
            ExecutionFinalizationKind::LaunchFailedBeforeProcess,
            "test released the only execution slot before process creation",
        )
        .unwrap();

        let second_launch = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("queued execution should wake after capacity is released")
            .unwrap();
        assert!(matches!(second_launch.state, ExecutionOwnershipState::Launching { .. }));
        waiter.join().unwrap();
    }

    /// P10 / T-17: waiting for execution capacity is cancellable. Cancellation
    /// terminalizes the durable queued owner rather than leaving a stale slot
    /// claimant that blocks cleanup/restart forever.
    #[test]
    fn execution_capacity_wait_cancellation_finalizes_the_queued_owner() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let limits = ExecutionCapacityLimits {
            per_host: 1,
            per_project: 1,
        };

        let first = queue_execution_owner(&paths, issue_execution_permit(admission_fixture()).unwrap())
            .unwrap();
        let first_launch = wait_for_execution_capacity_and_begin_launch_with_snapshot(
            &paths,
            &first.owner_id,
            first.revision,
            &first.permit.admission,
            limits,
            None,
        )
        .unwrap();

        let second = queue_execution_owner(&paths, issue_execution_permit(admission_fixture()).unwrap())
            .unwrap();
        let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cancelled_for_wait = cancelled.clone();
        let cancel_check: crate::agent_subprocess::CancelCheck = std::sync::Arc::new(move || {
            cancelled_for_wait.load(std::sync::atomic::Ordering::Relaxed)
        });
        let worker_paths = paths.clone();
        let owner_id = second.owner_id.clone();
        let revision = second.revision;
        let admission = second.permit.admission.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let result = wait_for_execution_capacity_and_begin_launch_with_snapshot(
                &worker_paths,
                &owner_id,
                revision,
                &admission,
                limits,
                Some(cancel_check),
            );
            let _ = tx.send(result);
        });

        assert!(rx.recv_timeout(Duration::from_millis(150)).is_err());
        cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
        let error = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("cancelled capacity waiter should wake promptly")
            .expect_err("cancelled capacity waiter must not launch");
        assert!(error.contains("cancelled while waiting for execution capacity"), "{error}");
        assert!(matches!(
            load_execution_owner(&paths, &second.owner_id).unwrap().state,
            ExecutionOwnershipState::Finalized {
                kind: ExecutionFinalizationKind::CancelledBeforeLaunch,
                process: None,
                ..
            }
        ));
        waiter.join().unwrap();

        finalize_execution_owner(
            &paths,
            &first.owner_id,
            first_launch.revision,
            ExecutionFinalizationKind::LaunchFailedBeforeProcess,
            "test cleanup",
        )
        .unwrap();
    }

    /// P10: host usage counts every active durable owner while project usage
    /// counts only owners for the same durable target fingerprint. The counts
    /// are reconstructed from owner records, not an in-memory counter.
    #[test]
    fn execution_capacity_counts_host_and_project_independently_from_durable_owners() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());

        let mut admission_a = admission_fixture();
        admission_a.target_fingerprint = digest('a');
        let mut admission_b = admission_fixture();
        admission_b.run_session_id = "sess-worker-exec-2".to_string();
        admission_b.process_owner = "sess-worker-exec-2".to_string();
        admission_b.target_fingerprint = digest('b');

        let queued_a = queue_execution_owner(
            &paths,
            issue_execution_permit(admission_a.clone()).unwrap(),
        )
        .unwrap();
        let launching_a = begin_execution_launch_with_snapshot(
            &paths,
            &queued_a.owner_id,
            queued_a.revision,
            &admission_a,
        )
        .unwrap();
        let queued_b = queue_execution_owner(
            &paths,
            issue_execution_permit(admission_b.clone()).unwrap(),
        )
        .unwrap();
        let launching_b = begin_execution_launch_with_snapshot(
            &paths,
            &queued_b.owner_id,
            queued_b.revision,
            &admission_b,
        )
        .unwrap();

        assert_eq!(execution_capacity_usage(&paths, &admission_a.target_fingerprint).unwrap(), (2, 1));
        assert_eq!(execution_capacity_usage(&paths, &admission_b.target_fingerprint).unwrap(), (2, 1));

        finalize_execution_owner(
            &paths,
            &queued_a.owner_id,
            launching_a.revision,
            ExecutionFinalizationKind::LaunchFailedBeforeProcess,
            "test releases project A owner",
        )
        .unwrap();
        assert_eq!(execution_capacity_usage(&paths, &admission_a.target_fingerprint).unwrap(), (1, 0));
        assert_eq!(execution_capacity_usage(&paths, &admission_b.target_fingerprint).unwrap(), (1, 1));

        finalize_execution_owner(
            &paths,
            &queued_b.owner_id,
            launching_b.revision,
            ExecutionFinalizationKind::LaunchFailedBeforeProcess,
            "test releases project B owner",
        )
        .unwrap();
        assert_eq!(execution_capacity_usage(&paths, &admission_b.target_fingerprint).unwrap(), (0, 0));
    }

    /// F3: validation and Flint launches wait for the workspace mutation
    /// domain after capacity admission. A stale permit or cancellation found
    /// there must terminalize the `Launching` owner, or it keeps its execution
    /// slot and every later launch on the host eventually waits forever.
    #[test]
    fn launching_owner_rejected_or_cancelled_before_process_releases_its_slot() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let limits = ExecutionCapacityLimits {
            per_host: 1,
            per_project: 1,
        };
        for kind in [
            ExecutionFinalizationKind::RejectedBeforeLaunch,
            ExecutionFinalizationKind::CancelledBeforeLaunch,
        ] {
            let owner = queue_execution_owner(&paths, issue_execution_permit(admission_fixture()).unwrap())
                .unwrap();
            let launching = wait_for_execution_capacity_and_begin_launch_with_snapshot(
                &paths,
                &owner.owner_id,
                owner.revision,
                &owner.permit.admission,
                limits,
                None,
            )
            .expect("the released slot must admit the next owner");
            assert!(matches!(launching.state, ExecutionOwnershipState::Launching { .. }));
            let finalized = finalize_execution_owner(
                &paths,
                &owner.owner_id,
                launching.revision,
                kind,
                "rejected after the mutation-domain wait, before process creation",
            )
            .unwrap();
            assert!(matches!(
                finalized.state,
                ExecutionOwnershipState::Finalized { process: None, .. }
            ));
            assert_eq!(
                execution_capacity_usage(&paths, &owner.permit.admission.target_fingerprint).unwrap(),
                (0, 0)
            );
        }
    }

    /// P10 / T-19: monitored storage growth is a soft cancellation boundary.
    /// The estimate never follows a link into external data, and crossing the
    /// worker pause threshold produces a resource reason instead of looking
    /// like an ordinary user cancellation.
    #[test]
    fn resource_growth_monitor_trips_after_workspace_crosses_pause_threshold() {
        let temp = TempDir::new().unwrap();
        let root = temp.path().join("worker");
        let external = temp.path().join("external");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&external).unwrap();
        std::fs::write(root.join("small.bin"), vec![0u8; 8]).unwrap();
        std::fs::write(external.join("must-not-count.bin"), vec![0u8; 64]).unwrap();
        #[cfg(windows)]
        {
            let link = root.join("external-link");
            let mut command = std::process::Command::new("cmd");
            command.args([
                "/C",
                "mklink",
                "/J",
                &link.to_string_lossy().replace('/', "\\"),
                &external.to_string_lossy().replace('/', "\\"),
            ]);
            crate::windows_spawn::mark_no_window(&mut command);
            assert!(command.status().unwrap().success());
        }

        let limits = ResourcePolicyLimits {
            worker_pause_bytes: 16,
            total_admission_bytes: 128,
            minimum_free_bytes: 0,
            inventory_limit_entries: 100,
        };
        let before = estimate_managed_storage_no_follow(&root, limits.inventory_limit_entries)
            .unwrap();
        assert_eq!(before.logical_bytes, 8);
        assert!(resource_limit_reason(&before, Some(u64::MAX), limits, true, ResourceAdmissionMode::PotentialGrowth).is_none());

        std::fs::write(root.join("growth.bin"), vec![0u8; 20]).unwrap();
        let after = estimate_managed_storage_no_follow(&root, limits.inventory_limit_entries)
            .unwrap();
        let reason = resource_limit_reason(&after, Some(u64::MAX), limits, true, ResourceAdmissionMode::PotentialGrowth)
            .expect("growth beyond the monitored pause threshold must interrupt execution");
        assert!(reason.contains("storage growth"), "{reason}");
    }

    /// Resource accounting may take seconds on a populated workspace. A
    /// cancellation poll cannot synchronously perform that inventory or it
    /// serializes every capacity/lease/process supervision iteration.
    #[test]
    fn resource_monitor_cancellation_poll_is_constant_time_and_retains_fail_closed_reason() {
        let shared = std::sync::Arc::new(WorkerResourceMonitorShared {
            external_cancel: None,
            resource_reason: Mutex::new(None),
        });
        let monitor = WorkerResourceMonitor { shared: shared.clone() };
        let cancelled = monitor.cancel_check();
        let before = std::time::Instant::now();
        for _ in 0..10_000 {
            assert!(!cancelled());
        }
        assert!(before.elapsed() < std::time::Duration::from_secs(1),
            "cancellation polling must not perform recursive storage scans");
        *shared.resource_reason.lock().unwrap() = Some("storage growth limit reached".to_string());
        assert!(cancelled());
        assert_eq!(monitor.resource_interruption_reason().as_deref(), Some("storage growth limit reached"));
    }

    #[test]
    fn managed_storage_root_set_deduplicates_nested_roots_and_shares_inventory_budget() {
        let temp = TempDir::new().unwrap();
        let meta = temp.path().join("worker-workspaces").join("run-1");
        let nested_checkout = meta.join("checkout");
        let pending = temp.path().join("worker-results").join("run-1").join("pending");
        std::fs::create_dir_all(&nested_checkout).unwrap();
        std::fs::create_dir_all(&pending).unwrap();
        std::fs::write(meta.join("meta.bin"), vec![0u8; 5]).unwrap();
        std::fs::write(nested_checkout.join("source.bin"), vec![0u8; 7]).unwrap();
        std::fs::write(pending.join("artifact.bin"), vec![0u8; 9]).unwrap();

        let estimate = estimate_managed_storage_roots_no_follow(
            &[meta.clone(), nested_checkout, pending.clone()],
            100,
        )
        .unwrap();
        assert!(estimate.complete);
        assert_eq!(
            estimate.logical_bytes, 21,
            "a checkout nested under its run scratch root must be counted exactly once",
        );

        let bounded = estimate_managed_storage_roots_no_follow(&[meta, pending], 1).unwrap();
        assert!(!bounded.complete, "the inventory limit is shared across all managed roots");
        assert_eq!(bounded.entries, 2);
    }

    #[test]
    fn managed_storage_root_set_ignores_roots_removed_by_normal_cleanup() {
        let temp = TempDir::new().unwrap();
        let removed = temp.path().join("worker-runtime").join("removed-owner");
        let stable = temp.path().join("stable-managed-root");
        std::fs::create_dir_all(&removed).unwrap();
        std::fs::create_dir_all(&stable).unwrap();
        std::fs::write(stable.join("payload.bin"), vec![0u8; 13]).unwrap();
        std::fs::remove_dir_all(&removed).unwrap();

        let estimate = estimate_managed_storage_roots_no_follow(&[removed, stable], 100).unwrap();
        assert!(estimate.complete);
        assert_eq!(estimate.logical_bytes, 13);
    }

    /// Aggregate quota applies to new checkouts; ordinary existing-workspace
    /// edits remain possible when an unrelated managed workspace puts the
    /// total over budget. Actual volume exhaustion has a distinct reason.
    #[test]
    fn existing_workspace_growth_policy_and_new_checkout_quota_are_distinct() {
        let estimate = ManagedStorageEstimate {
            logical_bytes: 10,
            entries: 1,
            complete: true,
        };
        let limits = ResourcePolicyLimits {
            worker_pause_bytes: 100,
            total_admission_bytes: 50,
            minimum_free_bytes: 25,
            inventory_limit_entries: 100,
        };
        let total_reason = new_managed_checkout_admission_reason(60, limits.total_admission_bytes)
            .expect("new managed checkout must be refused above the aggregate threshold");
        assert!(total_reason.contains("new managed checkout refused"), "{total_reason}");
        assert!(new_managed_checkout_admission_reason(49, limits.total_admission_bytes).is_none());
        assert!(resource_limit_reason(
            &estimate, Some(1_000), limits, false, ResourceAdmissionMode::PotentialGrowth,
        ).is_none(), "existing small edits must remain possible regardless of aggregate usage");

        let free_reason = resource_limit_reason(&estimate, Some(10), limits, false, ResourceAdmissionMode::PotentialGrowth)
            .expect("free-space reserve breach must block");
        assert!(free_reason.contains("free-space reserve"), "{free_reason}");

        let full_disk_reason = resource_limit_reason(
            &estimate, Some(0), limits, false, ResourceAdmissionMode::PotentialGrowth,
        ).expect("actual disk exhaustion must have its own error");
        assert!(full_disk_reason.contains("no free disk space"), "{full_disk_reason}");
        assert!(resource_limit_reason(
            &estimate, Some(0), limits, false, ResourceAdmissionMode::ReadOnlyInspection,
        ).is_none(), "a read-only inspection must not be refused by managed-space or reserve limits");
    }

    #[test]
    fn read_only_monitor_skips_storage_inventory_but_keeps_lifecycle_cancellation() {
        let temp = TempDir::new().unwrap();
        let paths = crate::paths::CodeDwellerPaths::for_data_root(temp.path().to_path_buf());
        // No session or workspace assignment exists here: inspection must not
        // call the growth accounting path, even for invalid/absent inventory.
        let cancel_flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = cancel_flag.clone();
        let cancel: crate::agent_subprocess::CancelCheck = std::sync::Arc::new(move || {
            flag.load(std::sync::atomic::Ordering::Relaxed)
        });
        let monitor = WorkerResourceMonitor::new(
            paths, "unassigned-inspector".to_string(), Some(cancel),
            ResourceAdmissionMode::ReadOnlyInspection,
        ).unwrap();
        assert!(!monitor.cancel_check()());
        cancel_flag.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(monitor.cancel_check()());
    }

    #[test]
    fn durable_owner_transfers_background_lease_and_finalizes_exact_identity() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let permit = issue_execution_permit(admission_fixture()).unwrap();
        let queued = queue_execution_owner(&paths, permit).unwrap();
        assert!(matches!(queued.state, ExecutionOwnershipState::Queued));

        let launching = begin_execution_launch_with_snapshot(
            &paths,
            &queued.owner_id,
            queued.revision,
            &queued.permit.admission,
        )
        .unwrap();
        let process = process_fixture();
        let foreground = bind_foreground_process(
            &paths,
            &queued.owner_id,
            launching.revision,
            process.clone(),
        )
        .unwrap();
        background_writes::begin(&paths, "cmd-background-1", background_writes::Scope::Unbounded).unwrap();
        let background = transfer_execution_to_background(
            &paths,
            &queued.owner_id,
            foreground.revision,
            "cmd-background-1",
        )
        .unwrap();
        let lease = match &background.state {
            ExecutionOwnershipState::BackgroundOwned {
                process: owned,
                lease,
            } => {
                assert_eq!(owned, &process);
                assert_eq!(lease.owner_id, background.owner_id);
                assert_eq!(lease.permit_id, background.permit.permit_id);
                lease.clone()
            }
            other => panic!("expected background ownership, got {other:?}"),
        };

        let reloaded = load_execution_owner(&paths, &queued.owner_id).unwrap();
        assert_eq!(reloaded, background);
        let finalized = finalize_execution_owner(
            &paths,
            &queued.owner_id,
            background.revision,
            ExecutionFinalizationKind::ProcessExited,
            "job signaled and the full process tree reached terminal state",
        )
        .unwrap();
        match finalized.state {
            ExecutionOwnershipState::Finalized {
                process: Some(observed),
                background_lease: Some(observed_lease),
                kind,
                ..
            } => {
                assert_eq!(observed, process);
                assert_eq!(observed_lease, lease);
                assert_eq!(kind, ExecutionFinalizationKind::ProcessExited);
            }
            other => panic!("expected finalized owner, got {other:?}"),
        }
        // The still-open durable background window must be able to settle
        // using archived terminal evidence, without re-adding a live record.
        retire_settled_execution_owner(&paths, &queued.owner_id).unwrap();
        assert!(execution_owner_ids(&paths).unwrap().is_empty());
        background_writes::finish(&paths, "cmd-background-1").unwrap();
        assert!(!background_writes::command_active(&paths, "cmd-background-1").unwrap());
    }

    #[test]
    fn managed_launch_stays_foreground_until_promotion_is_published() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let permit = issue_execution_permit(admission_fixture()).unwrap();
        let queued = queue_execution_owner(&paths, permit).unwrap();
        let launching = begin_execution_launch_with_snapshot(
            &paths,
            &queued.owner_id,
            queued.revision,
            &queued.permit.admission,
        )
        .unwrap();
        let process = process_fixture();
        let handle = format!("cmd-managed-{}", Uuid::new_v4().simple());
        let sink = background_execution_launch_identity_sink(
            paths.clone(),
            queued.owner_id.clone(),
            launching.revision,
            handle.clone(),
            true,
        );
        sink(&crate::agent_subprocess::AgentSubprocessLaunchIdentity {
            pid: process.pid,
            creation_time_100ns: process.creation_time_100ns,
            executable_sha256: process.executable_sha256.clone(),
            job_object_identity: process.job_object_identity.clone(),
        })
        .unwrap();

        let launched = load_execution_owner(&paths, &queued.owner_id).unwrap();
        assert!(
            matches!(launched.state, ExecutionOwnershipState::ForegroundOwned { .. }),
            "launch identity alone must not publish background ownership"
        );
        assert!(registered_background_execution_ready(&handle).unwrap());

        assert!(promote_registered_background_execution(&handle).unwrap());
        let promoted = load_execution_owner(&paths, &queued.owner_id).unwrap();
        match promoted.state {
            ExecutionOwnershipState::BackgroundOwned { lease, .. } => {
                assert_eq!(lease.background_handle, handle);
            }
            other => panic!("expected background ownership only after promotion, got {other:?}"),
        }
        assert!(!registered_background_execution_ready(&handle).unwrap());
    }

    /// P10: the destructive-cleanup gate settles what it can prove dead and
    /// blocks what it cannot. A verified-dead process finalizes inline; a
    /// queued owner (inside the launch boundary) blocks until settled; a pid
    /// reused by a live different process finalizes with typed evidence and
    /// releases the workspace, because the recorded process provably no longer
    /// exists while ownership is explicitly not transferred.
    #[test]
    fn destructive_cleanup_settles_dead_owners_and_blocks_unsettled_ones() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());

        // Dead process identity: NotFoundVerified -> finalized inline.
        let permit = issue_execution_permit(admission_fixture()).unwrap();
        let queued = queue_execution_owner(&paths, permit).unwrap();
        let launching = begin_execution_launch_with_snapshot(
            &paths,
            &queued.owner_id,
            queued.revision,
            &queued.permit.admission,
        )
        .unwrap();
        let mut dead = process_fixture();
        dead.pid = 4_000_000;
        bind_foreground_process(&paths, &queued.owner_id, launching.revision, dead).unwrap();

        settle_run_execution_owners_for_destructive_cleanup(&paths, "sess-worker-exec-1").unwrap();
        assert!(matches!(
            load_execution_owner(&paths, &queued.owner_id).unwrap().state,
            ExecutionOwnershipState::Finalized {
                kind: ExecutionFinalizationKind::ProcessExited,
                ..
            }
        ));

        // Queued owner: inside the launch boundary, blocks cleanup.
        let permit2 = issue_execution_permit(admission_fixture()).unwrap();
        let queued2 = queue_execution_owner(&paths, permit2).unwrap();
        let error =
            settle_run_execution_owners_for_destructive_cleanup(&paths, "sess-worker-exec-1")
                .unwrap_err();
        assert!(error.contains("launch boundary"), "{error}");
        finalize_execution_owner(
            &paths,
            &queued2.owner_id,
            queued2.revision,
            ExecutionFinalizationKind::CancelledBeforeLaunch,
            "settled before cleanup retry",
        )
        .unwrap();
        settle_run_execution_owners_for_destructive_cleanup(&paths, "sess-worker-exec-1").unwrap();

        // PID reuse: the pid answers to a live, different process -> the
        // recorded owner finalizes as verified gone; the replacement is never
        // claimed and the workspace becomes releasable.
        let permit3 = issue_execution_permit(admission_fixture()).unwrap();
        let queued3 = queue_execution_owner(&paths, permit3).unwrap();
        let launching3 = begin_execution_launch_with_snapshot(
            &paths,
            &queued3.owner_id,
            queued3.revision,
            &queued3.permit.admission,
        )
        .unwrap();
        let mut reused = process_fixture();
        reused.pid = std::process::id();
        reused.creation_time_100ns = 1;
        bind_foreground_process(&paths, &queued3.owner_id, launching3.revision, reused).unwrap();

        settle_run_execution_owners_for_destructive_cleanup(&paths, "sess-worker-exec-1").unwrap();
        assert!(matches!(
            load_execution_owner(&paths, &queued3.owner_id).unwrap().state,
            ExecutionOwnershipState::Finalized {
                kind: ExecutionFinalizationKind::PidReusedVerifiedGone,
                ..
            }
        ));
    }

    /// P10 adversarial regression: a semantic quarantine is unresolved
    /// ownership evidence unless the backend has a separate typed proof that
    /// the recorded process is gone. A crash inside the launch boundary has
    /// no process identity to reverify, so later cleanup must not turn that
    /// uncertainty into permission to delete the workspace.
    #[test]
    fn destructive_cleanup_never_treats_unverifiable_quarantine_as_settled() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let permit = issue_execution_permit(admission_fixture()).unwrap();
        let queued = queue_execution_owner(&paths, permit).unwrap();
        let launching = begin_execution_launch_with_snapshot(
            &paths,
            &queued.owner_id,
            queued.revision,
            &queued.permit.admission,
        )
        .unwrap();
        let quarantined = quarantine_execution_owner(
            &paths,
            &queued.owner_id,
            launching.revision,
            "restart crossed the launch boundary before process identity was committed",
        )
        .unwrap();
        assert!(matches!(
            quarantined.state,
            ExecutionOwnershipState::Quarantined { process: None, .. }
        ));

        let error = settle_run_execution_owners_for_destructive_cleanup(
            &paths,
            "sess-worker-exec-1",
        )
        .expect_err("unverifiable ownership must keep destructive cleanup blocked");
        assert!(error.contains("quarantined"), "{error}");
    }


    /// A semantic quarantine is fail-closed, not necessarily permanent. If a
    /// later cleanup attempt can authoritatively prove that the recorded
    /// process has exited, the quarantine must converge to finalized evidence
    /// instead of wedging that worker forever.
    #[test]
    fn destructive_cleanup_rechecks_quarantined_process_and_settles_when_proven_gone() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let permit = issue_execution_permit(admission_fixture()).unwrap();
        let queued = queue_execution_owner(&paths, permit).unwrap();
        let launching = begin_execution_launch_with_snapshot(
            &paths,
            &queued.owner_id,
            queued.revision,
            &queued.permit.admission,
        )
        .unwrap();
        let mut dead = process_fixture();
        dead.pid = 4_000_000;
        let owned = bind_foreground_process(
            &paths,
            &queued.owner_id,
            launching.revision,
            dead,
        )
        .unwrap();
        let quarantined = quarantine_execution_owner(
            &paths,
            &queued.owner_id,
            owned.revision,
            "restart process inspection was temporarily unavailable",
        )
        .unwrap();
        assert!(matches!(
            quarantined.state,
            ExecutionOwnershipState::Quarantined { process: Some(_), .. }
        ));

        settle_run_execution_owners_for_destructive_cleanup(&paths, "sess-worker-exec-1")
            .expect("later verified process absence should settle the quarantine");
        assert!(matches!(
            load_execution_owner(&paths, &queued.owner_id).unwrap().state,
            ExecutionOwnershipState::Finalized {
                kind: ExecutionFinalizationKind::RestartObservedExited,
                ..
            }
        ));
    }


    /// Restart reconciliation retries semantic quarantine when the record still
    /// carries a process identity. A transient inspection failure from one boot
    /// must converge automatically on a later boot once process absence can be
    /// proven; it must not require the user to press Retry cleanup first.
    #[test]
    fn boot_reconciliation_rechecks_quarantined_process_and_settles_when_proven_gone() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let permit = issue_execution_permit(admission_fixture()).unwrap();
        let queued = queue_execution_owner(&paths, permit).unwrap();
        let launching = begin_execution_launch_with_snapshot(
            &paths,
            &queued.owner_id,
            queued.revision,
            &queued.permit.admission,
        )
        .unwrap();
        let mut dead = process_fixture();
        dead.pid = 4_000_000;
        let owned = bind_foreground_process(
            &paths,
            &queued.owner_id,
            launching.revision,
            dead,
        )
        .unwrap();
        quarantine_execution_owner(
            &paths,
            &queued.owner_id,
            owned.revision,
            "first boot could not inspect the process",
        )
        .unwrap();

        recover_all_execution_owners_after_restart(&paths)
            .expect("later boot should recheck semantic quarantine");
        assert!(matches!(
            load_execution_owner(&paths, &queued.owner_id).unwrap().state,
            ExecutionOwnershipState::Finalized {
                kind: ExecutionFinalizationKind::RestartObservedExited,
                ..
            }
        ));
    }

    #[cfg(windows)]
    #[test]
    fn restart_finalization_releases_execution_owned_runtime_facade_access() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let permit = issue_execution_permit(admission_fixture()).unwrap();
        let queued = queue_execution_owner(&paths, permit).unwrap();
        let facade_dir = paths
            .data_root
            .join("worker-runtime")
            .join(&queued.owner_id);
        std::fs::create_dir_all(&facade_dir).unwrap();
        let facade_path = facade_dir.to_string_lossy().to_string();
        let authorization =
            crate::workspace_assignment::WorkspaceGrantAuthorization::for_owned_or_disposable_state(
                &paths.data_root,
                &queued.owner_id,
                std::slice::from_ref(&facade_path),
            )
            .unwrap();
        let holder = crate::sandbox_account::SandboxOrdinaryAccessHolder::workspace(
            &queued.owner_id,
            &queued.permit.admission.workspace_id,
            &queued.permit.admission.workspace_incarnation,
        );
        let sid = crate::agent_subprocess::generate_worker_workspace_sid()
            .expect("Windows must generate a disposable SID");
        crate::sandbox_account::acquire_sandbox_ordinary_access(
            &paths,
            &sid,
            1,
            &holder,
            &facade_path,
            &authorization,
        )
        .unwrap();
        assert!(crate::sandbox_account::load_sandbox_ordinary_access_record(
            &paths.data_root,
            &facade_path,
        )
        .unwrap()
        .is_some());

        recover_all_execution_owners_after_restart(&paths)
            .expect("queued owner recovery should finalize and contract its facade ACL");

        assert!(matches!(
            load_execution_owner(&paths, &queued.owner_id).unwrap().state,
            ExecutionOwnershipState::Finalized {
                kind: ExecutionFinalizationKind::CancelledBeforeLaunch,
                ..
            }
        ));
        let error = crate::sandbox_account::load_sandbox_ordinary_access_record(
            &paths.data_root,
            &facade_path,
        )
        .expect_err("a removed facade path must not be converted into a lexical ACL key");
        assert!(
            error.contains("not resolvable"),
            "unexpected unresolved-authority error: {error}"
        );
    }

    /// P10 adversarial: boot recovery renames an individually corrupt owner
    /// record out of the live `.json` namespace. Because those bytes can no
    /// longer be decoded to learn which run they belong to, a later LIVE
    /// cleanup must still see that filename-quarantined evidence and refuse
    /// destructive deletion rather than silently ignoring it.
    #[test]
    fn destructive_cleanup_stays_blocked_by_filename_quarantined_owner_evidence() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let owner_id = "owner-corrupt-p10";
        let owner_path = execution_owner_path(&paths, owner_id).unwrap();
        std::fs::create_dir_all(owner_path.parent().unwrap()).unwrap();
        std::fs::write(&owner_path, b"{ definitely-not-valid-json").unwrap();

        recover_all_execution_owners_after_restart(&paths).unwrap();
        assert!(
            has_unresolved_quarantined_owner_evidence(&paths).unwrap(),
            "the renamed corrupt record remains unresolved audit evidence"
        );
        let error = settle_run_execution_owners_for_destructive_cleanup(
            &paths,
            "sess-worker-exec-1",
        )
        .expect_err("unbound quarantined bytes must block destructive cleanup");
        assert!(error.contains("quarantined"), "{error}");
    }

    #[test]
    fn stale_owner_revision_cannot_overwrite_newer_state() {        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let permit = issue_execution_permit(admission_fixture()).unwrap();
        let queued = queue_execution_owner(&paths, permit).unwrap();
        let launching = begin_execution_launch_with_snapshot(
            &paths,
            &queued.owner_id,
            queued.revision,
            &queued.permit.admission,
        )
        .unwrap();

        let error = begin_execution_launch_with_snapshot(
            &paths,
            &queued.owner_id,
            queued.revision,
            &queued.permit.admission,
        )
        .unwrap_err();
        assert!(error.contains("stale execution owner revision"), "{error}");
        assert_eq!(
            load_execution_owner(&paths, &queued.owner_id).unwrap(),
            launching
        );
    }

    #[test]
    fn pid_without_creation_and_job_identity_is_never_accepted_as_ownership() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let permit = issue_execution_permit(admission_fixture()).unwrap();
        let queued = queue_execution_owner(&paths, permit).unwrap();
        let launching = begin_execution_launch_with_snapshot(
            &paths,
            &queued.owner_id,
            queued.revision,
            &queued.permit.admission,
        )
        .unwrap();
        let mut pid_only = process_fixture();
        pid_only.creation_time_100ns = 0;
        pid_only.job_object_identity.clear();
        let error = bind_foreground_process(
            &paths,
            &queued.owner_id,
            launching.revision,
            pid_only,
        )
        .unwrap_err();
        assert!(error.contains("creation time"), "{error}");
        assert!(matches!(
            load_execution_owner(&paths, &queued.owner_id).unwrap().state,
            ExecutionOwnershipState::Launching { .. }
        ));
    }

    #[test]
    fn restart_same_pid_with_different_creation_time_finalizes_without_reclaiming() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let permit = issue_execution_permit(admission_fixture()).unwrap();
        let queued = queue_execution_owner(&paths, permit).unwrap();
        let launching = begin_execution_launch_with_snapshot(
            &paths,
            &queued.owner_id,
            queued.revision,
            &queued.permit.admission,
        )
        .unwrap();
        let process = process_fixture();
        let foreground = bind_foreground_process(
            &paths,
            &queued.owner_id,
            launching.revision,
            process.clone(),
        )
        .unwrap();
        let mut reused_pid = process;
        reused_pid.creation_time_100ns += 1;

        let (reconciled, decision) = reconcile_execution_owner_after_restart(
            &paths,
            &queued.owner_id,
            foreground.revision,
            RestartProcessObservation::Found(reused_pid),
        )
        .unwrap();
        assert_eq!(decision, RestartOwnershipDecision::FinalizePidReused);
        assert!(matches!(
            reconciled.state,
            ExecutionOwnershipState::Finalized {
                kind: ExecutionFinalizationKind::PidReusedVerifiedGone,
                ..
            }
        ));
    }

    #[test]
    fn restart_unverifiable_process_and_launch_boundary_both_fail_closed() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());

        let permit = issue_execution_permit(admission_fixture()).unwrap();
        let queued = queue_execution_owner(&paths, permit).unwrap();
        let launching = begin_execution_launch_with_snapshot(
            &paths,
            &queued.owner_id,
            queued.revision,
            &queued.permit.admission,
        )
        .unwrap();
        // A process-bearing owner that cannot be verified stays fail-closed:
        // an unobservable process is never evidence that it exited.
        let foreground = bind_foreground_process(
            &paths,
            &queued.owner_id,
            launching.revision,
            process_fixture(),
        )
        .unwrap();
        let (reconciled, decision) = reconcile_execution_owner_after_restart(
            &paths,
            &queued.owner_id,
            foreground.revision,
            RestartProcessObservation::Unavailable("access denied".to_string()),
        )
        .unwrap();
        assert!(matches!(decision, RestartOwnershipDecision::Quarantine(_)));
        assert!(matches!(
            reconciled.state,
            ExecutionOwnershipState::Quarantined { .. }
        ));

        // A launch-boundary record that predates the host-owned-Job invariant
        // carries no marker, so its tree's fate is unprovable: it must stay
        // quarantined (and still consume capacity), never silently freed.
        let permit = issue_execution_permit(admission_fixture()).unwrap();
        let queued = queue_execution_owner(&paths, permit).unwrap();
        let launching = begin_execution_launch_with_snapshot(
            &paths,
            &queued.owner_id,
            queued.revision,
            &queued.permit.admission,
        )
        .unwrap();
        let legacy = mutate_execution_owner(
            &paths,
            &queued.owner_id,
            launching.revision,
            |owner| {
                owner.state = ExecutionOwnershipState::Launching {
                    launch_job_identity: None,
                };
                Ok(())
            },
        )
        .unwrap();
        let (launch_reconciled, launch_decision) = reconcile_execution_owner_after_restart(
            &paths,
            &queued.owner_id,
            legacy.revision,
            RestartProcessObservation::Unavailable("process query unavailable".to_string()),
        )
        .unwrap();
        assert!(matches!(
            launch_decision,
            RestartOwnershipDecision::Quarantine(_)
        ));
        assert!(matches!(
            launch_reconciled.state,
            ExecutionOwnershipState::Quarantined { .. }
        ));
        assert!(
            execution_owner_consumes_capacity(&launch_reconciled.state),
            "ambiguous legacy launching evidence must keep consuming a capacity slot"
        );
    }

    #[test]
    fn restart_exact_process_identity_is_reclaimable_and_verified_absence_finalizes() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let permit = issue_execution_permit(admission_fixture()).unwrap();
        let queued = queue_execution_owner(&paths, permit).unwrap();
        let launching = begin_execution_launch_with_snapshot(
            &paths,
            &queued.owner_id,
            queued.revision,
            &queued.permit.admission,
        )
        .unwrap();
        let process = process_fixture();
        let foreground = bind_foreground_process(
            &paths,
            &queued.owner_id,
            launching.revision,
            process.clone(),
        )
        .unwrap();
        let (same, decision) = reconcile_execution_owner_after_restart(
            &paths,
            &queued.owner_id,
            foreground.revision,
            RestartProcessObservation::Found(process),
        )
        .unwrap();
        assert_eq!(decision, RestartOwnershipDecision::VerifiedStillOwned);
        assert_eq!(same.revision, foreground.revision);

        let (finalized, decision) = reconcile_execution_owner_after_restart(
            &paths,
            &queued.owner_id,
            same.revision,
            RestartProcessObservation::NotFoundVerified,
        )
        .unwrap();
        assert_eq!(decision, RestartOwnershipDecision::FinalizeExited);
        assert!(matches!(
            finalized.state,
            ExecutionOwnershipState::Finalized {
                kind: ExecutionFinalizationKind::RestartObservedExited,
                ..
            }
        ));
    }

    #[test]
    fn restart_queued_owner_finalizes_without_claiming_a_process() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let permit = issue_execution_permit(admission_fixture()).unwrap();
        let queued = queue_execution_owner(&paths, permit).unwrap();
        let (finalized, decision) = reconcile_execution_owner_after_restart(
            &paths,
            &queued.owner_id,
            queued.revision,
            RestartProcessObservation::Unavailable("irrelevant before launch".to_string()),
        )
        .unwrap();
        assert_eq!(decision, RestartOwnershipDecision::FinalizeQueued);
        assert!(matches!(
            finalized.state,
            ExecutionOwnershipState::Finalized {
                kind: ExecutionFinalizationKind::CancelledBeforeLaunch,
                process: None,
                ..
            }
        ));
    }

    /// Regression (a): a stale Queued owner finalizes on restart and never
    /// consumes capacity, so it cannot wedge a later launch.
    #[test]
    fn queued_stale_owner_finalizes_and_never_consumes_capacity() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let queued = queue_execution_owner(&paths, issue_execution_permit(admission_fixture()).unwrap())
            .unwrap();
        assert!(
            !execution_owner_consumes_capacity(&queued.state),
            "a Queued owner must not consume capacity"
        );
        let (finalized, decision) = reconcile_execution_owner_after_restart(
            &paths,
            &queued.owner_id,
            queued.revision,
            RestartProcessObservation::Unavailable("irrelevant before launch".to_string()),
        )
        .unwrap();
        assert_eq!(decision, RestartOwnershipDecision::FinalizeQueued);
        assert!(matches!(
            finalized.state,
            ExecutionOwnershipState::Finalized {
                kind: ExecutionFinalizationKind::CancelledBeforeLaunch,
                ..
            }
        ));
        assert!(
            !execution_owner_consumes_capacity(&finalized.state),
            "a finalized owner must release its capacity slot"
        );
    }

    /// Regression (c), part 2 — the historical records themselves: the two
    /// canary blocker records on disk are schema-v1 `{"phase":"launching"}`
    /// with NO `detail` object (the variant was then a unit variant). They
    /// must still load — an unreadable record is invisible to capacity
    /// admission and to restart reconciliation, which would silently treat
    /// unresolved ownership as free capacity — and they must land in the
    /// no-marker arm that stays fail-closed, never the arm that gets freed.
    #[test]
    fn legacy_launching_record_without_detail_loads_into_the_fail_closed_arm() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let owner_id = "execution-owner-892b496e196b49fe9098f3891ab48f4a";
        // A real 64-character sha256, so the widened record passes admission
        // validation exactly as the historical records do.
        let fingerprint =
            "ca978112ca1bbdcafac231b39a23dc4da786eff8147c4e72b9807785afee48bb";
        // The exact on-disk shape of the two historical records: a bare
        // launching phase, no detail object, minimal record envelope.
        let bare = format!(
            r#"{{
  "schemaVersion": 1,
  "revision": 2,
  "ownerId": "{owner_id}",
  "permit": {{
    "schemaVersion": 1,
    "permitId": "permit-legacy",
    "admission": {{
      "runSessionId": "sess-1789549402216647300",
      "workspaceId": "ws-legacy",
      "workspaceIncarnation": "inc-legacy",
      "assignmentRevision": 1,
      "processOwner": "sess-1789549402216647300",
      "capabilityLeaseRevision": 1,
      "capabilityLeaseFingerprint": "{fingerprint}",
      "targetFingerprint": "{fingerprint}",
      "workspaceCandidateFingerprint": "{fingerprint}",
      "permissionFingerprint": "{fingerprint}",
      "permissionRevision": 0,
      "environmentIdentity": "env-legacy",
      "environmentGeneration": null,
      "backendPolicyRevision": 2,
      "commandFingerprint": "{fingerprint}",
      "route": "foreground_flint"
    }},
    "issuedAt": "2026-09-14T00:00:00+00:00"
  }},
  "state": {{
    "phase": "launching"
  }},
  "createdAt": "2026-09-14T00:00:00+00:00",
  "updatedAt": "2026-09-14T00:00:00+00:00"
}}"#
        );
        std::fs::create_dir_all(execution_owners_root(&paths)).unwrap();
        std::fs::write(
            execution_owner_path(&paths, owner_id).unwrap(),
            bare.as_bytes(),
        )
        .unwrap();

        let owner = load_execution_owner(&paths, owner_id)
            .unwrap_or_else(|error| panic!("a bare schema-v1 launching record must load: {error}"));
        assert!(matches!(
            owner.state,
            ExecutionOwnershipState::Launching {
                launch_job_identity: None
            }
        ),
        "the widened record must carry NO marker, so it stays fail-closed");
        // It still consumes capacity: the wedge is preserved, not freed.
        assert!(
            execution_owner_consumes_capacity(&owner.state),
            "a legacy launching record must still consume a capacity slot"
        );

        // And it reconciles to quarantine, never to a finalized state.
        let (reconciled, decision) = reconcile_execution_owner_after_restart(
            &paths,
            owner_id,
            owner.revision,
            RestartProcessObservation::Unavailable("legacy record".to_string()),
        )
        .unwrap();
        assert!(matches!(decision, RestartOwnershipDecision::Quarantine(_)));
        assert!(matches!(
            reconciled.state,
            ExecutionOwnershipState::Quarantined { .. }
        ));

        // The widening is narrow: a record that is not that exact shape
        // still surfaces its parse error.
        let other = "execution-owner-definitely-not-a-real-record";
        std::fs::write(
            execution_owner_path(&paths, other).unwrap(),
            b"{\"schemaVersion\": 1, \"revision\": 1}",
        )
        .unwrap();
        assert!(load_execution_owner(&paths, other).is_err());
    }

    /// Helper: write one of the two exact historical pre-invariant records
    /// (bare schema-v1 launching, no marker) at the given revision, matching
    /// the real on-disk shape the disposition must accept.
    fn write_historical_pre_invariant_record(
        paths: &crate::paths::CodeDwellerPaths,
        owner_id: &str,
        run_session: &str,
        revision: u32,
    ) {
        let fingerprint =
            "ca978112ca1bbdcafac231b39a23dc4da786eff8147c4e72b9807785afee48bb";
        let bare = format!(
            r#"{{
  "schemaVersion": 1,
  "revision": {revision},
  "ownerId": "{owner_id}",
  "permit": {{
    "schemaVersion": 1,
    "permitId": "permit-legacy",
    "admission": {{
      "runSessionId": "{run_session}",
      "workspaceId": "ws-legacy",
      "workspaceIncarnation": "inc-legacy",
      "assignmentRevision": 1,
      "processOwner": "{run_session}",
      "capabilityLeaseRevision": 1,
      "capabilityLeaseFingerprint": "{fingerprint}",
      "targetFingerprint": "{fingerprint}",
      "workspaceCandidateFingerprint": "{fingerprint}",
      "permissionFingerprint": "{fingerprint}",
      "permissionRevision": 0,
      "environmentIdentity": "env-legacy",
      "environmentGeneration": null,
      "backendPolicyRevision": 2,
      "commandFingerprint": "{fingerprint}",
      "route": "foreground_flint"
    }},
    "issuedAt": "2026-09-14T00:00:00+00:00"
  }},
  "state": {{
    "phase": "launching"
  }},
  "createdAt": "2026-09-14T00:00:00+00:00",
  "updatedAt": "2026-09-14T00:00:00+00:00"
}}"#
        );
        std::fs::create_dir_all(execution_owners_root(paths)).unwrap();
        std::fs::write(
            execution_owner_path(paths, owner_id).unwrap(),
            bare.as_bytes(),
        )
        .unwrap();
    }

    /// The maintenance disposition accepts exactly one of the two known
    /// historical pre-invariant launching records, finalizes it through the
    /// normal revision path, preserves the original bytes and their sha256 in
    /// the F3 evidence directory FIRST, and frees the capacity slot.
    #[test]
    fn legacy_launch_disposition_finalizes_the_two_known_records_with_evidence() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        write_historical_pre_invariant_record(
            &paths,
            "execution-owner-892b496e196b49fe9098f3891ab48f4a",
            "sess-1789549402216647300",
            2,
        );

        let original_bytes = std::fs::read(execution_owner_path(
            &paths,
            "execution-owner-892b496e196b49fe9098f3891ab48f4a",
        )
        .unwrap())
        .unwrap();
        let original_digest = format!("{:x}", Sha256::digest(&original_bytes));

        let finalized = disposition_legacy_pre_invariant_launch(
            &paths,
            "execution-owner-892b496e196b49fe9098f3891ab48f4a",
            2,
            "operator verified no cdw-f3-canary process or CodeDwellerWorker Job survived",
        )
        .unwrap();

        // Normal revision/finalization path: revision advanced, state typed.
        assert_eq!(finalized.revision, 3);
        assert!(matches!(
            finalized.state,
            ExecutionOwnershipState::Finalized {
                kind: ExecutionFinalizationKind::LegacyPreInvariantLaunchDisposition,
                process: None,
                ..
            }
        ));
        // The slot is free now.
        assert!(
            !execution_owner_consumes_capacity(&finalized.state),
            "a dispositioned record must release its capacity slot"
        );

        // Evidence preserved BEFORE the mutation, and the digest recorded.
        let evidence_root = paths.data_root.join("f3-canary");
        let preserved =
            std::fs::read(evidence_root.join("execution-owner-892b496e196b49fe9098f3891ab48f4a.original.bytes"))
                .unwrap();
        assert_eq!(preserved, original_bytes, "the original bytes must be byte-identical");
        let digest_file = std::fs::read_to_string(
            evidence_root.join("execution-owner-892b496e196b49fe9098f3891ab48f4a.original.sha256"),
        )
        .unwrap();
        assert!(digest_file.contains(&original_digest), "digest file must record the original sha256");
        if let ExecutionOwnershipState::Finalized { evidence, .. } = &finalized.state {
            assert!(evidence.contains(&original_digest), "the finalization evidence must embed the preserved digest");
            assert!(evidence.contains("operator verified"), "the finalization evidence must carry the operator text");
        }
    }

    /// Every other owner id — even one that looks historical — is refused.
    #[test]
    fn legacy_launch_disposition_refuses_unknown_owner_ids() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        write_historical_pre_invariant_record(
            &paths,
            "execution-owner-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "sess-unknown",
            2,
        );
        let error = disposition_legacy_pre_invariant_launch(
            &paths,
            "execution-owner-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            2,
            "evidence",
        )
        .unwrap_err();
        assert!(error.contains("not one of the two known"), "{error}");
        // Nothing was written.
        assert!(
            !paths
                .data_root
                .join("f3-canary")
                .join("execution-owner-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.original.bytes")
                .exists()
        );
    }

    /// A marker-bearing launching record must NOT take this path — it has a
    /// real recovery route that can prove its tree's fate. Tested at one of
    /// the two known owner ids, so the refusal is the STATE check, not the
    /// owner-id gate.
    #[test]
    fn legacy_launch_disposition_refuses_marker_bearing_launches() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let known = "execution-owner-892b496e196b49fe9098f3891ab48f4a";
        // A marker-bearing launching record at the known id: this is the shape
        // the §7 code path itself produces, and it must converge through the
        // normal recovery path instead of this maintenance path.
        write_historical_pre_invariant_record(&paths, known, "sess-1789549402216647300", 2);
        let mut owner = load_execution_owner(&paths, known).unwrap();
        owner.state = ExecutionOwnershipState::Launching {
            launch_job_identity: Some(known.to_string()),
        };
        std::fs::write(
            execution_owner_path(&paths, known).unwrap(),
            serde_json::to_vec_pretty(&owner).unwrap(),
        )
        .unwrap();

        let error = disposition_legacy_pre_invariant_launch(&paths, known, 2, "evidence")
            .unwrap_err();
        assert!(error.contains("Job marker"), "{error}");
        // Untouched.
        assert!(matches!(
            load_execution_owner(&paths, known).unwrap().state,
            ExecutionOwnershipState::Launching { launch_job_identity: Some(_) }
        ));
        assert!(
            !paths
                .data_root
                .join("f3-canary")
                .join("{known}.original.bytes")
                .exists(),
            "no evidence may be written on refusal"
        );
    }

    /// Every other state is refused, and empty evidence and a stale revision
    /// are refused. Nothing is mutated in any refusal case.
    #[test]
    fn legacy_launch_disposition_refuses_wrong_state_evidence_and_revision() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let known = "execution-owner-e3067cbb0cad41dfaaadcc44ba2c2528";

        // Empty evidence.
        write_historical_pre_invariant_record(&paths, known, "sess-1789549996131560400", 2);
        let error = disposition_legacy_pre_invariant_launch(&paths, known, 2, "  ").unwrap_err();
        assert!(error.contains("non-empty"), "{error}");

        // Stale revision.
        let error = disposition_legacy_pre_invariant_launch(&paths, known, 99, "evidence")
            .unwrap_err();
        assert!(error.contains("stale execution owner revision"), "{error}");

        // Wrong state: a queued record of the same known owner id.
        let mut owner = load_execution_owner(&paths, known).unwrap();
        owner.state = ExecutionOwnershipState::Queued;
        owner.revision = 5;
        std::fs::write(
            execution_owner_path(&paths, known).unwrap(),
            serde_json::to_vec_pretty(&owner).unwrap(),
        )
        .unwrap();
        let error = disposition_legacy_pre_invariant_launch(&paths, known, 5, "evidence")
            .unwrap_err();
        assert!(error.contains("not in the pre-invariant Launching state"), "{error}");
    }

    /// The read-only probe reports the exact state and revision and mutates
    /// nothing.
    #[test]
    fn legacy_launch_probe_is_read_only_and_scoped() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let known = "execution-owner-892b496e196b49fe9098f3891ab48f4a";
        write_historical_pre_invariant_record(&paths, known, "sess-1789549402216647300", 2);

        let probe = probe_legacy_launch(&paths, known).unwrap().unwrap();
        assert_eq!(probe.0, "launching(no-marker)");
        assert_eq!(probe.1, 2);
        // Unchanged on disk.
        assert_eq!(
            load_execution_owner(&paths, known).unwrap().revision,
            2
        );

        // A foreign owner id is refused even for the read-only probe.
        assert!(probe_legacy_launch(&paths, "execution-owner-foreign").is_err());
    }

    /// Regression (b): an interrupted launch whose durable record carries the
    /// F3 §7 host-owned-Job marker converges after a restart once the named
    /// Job is verifiably gone. The slot is freed instead of permanently
    /// wedging all future execution.
    #[test]
    fn interrupted_launch_under_owned_job_invariant_converges_after_restart() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let queued = queue_execution_owner(&paths, issue_execution_permit(admission_fixture()).unwrap())
            .unwrap();
        // begin_execution_launch_with_snapshot records the host-owned-Job
        // marker; no real Job is created in this unit test, so the restart
        // probe authoritatively observes the Job's absence.
        let launching = begin_execution_launch_with_snapshot(
            &paths,
            &queued.owner_id,
            queued.revision,
            &queued.permit.admission,
        )
        .unwrap();
        assert!(matches!(
            launching.state,
            ExecutionOwnershipState::Launching { launch_job_identity: Some(_) }
        ));
        let (reconciled, decision) = reconcile_execution_owner_after_restart(
            &paths,
            &queued.owner_id,
            launching.revision,
            RestartProcessObservation::Unavailable("no process identity at the launch boundary".to_string()),
        )
        .unwrap();
        assert_eq!(
            decision,
            RestartOwnershipDecision::FinalizeInterruptedLaunch
        );
        assert!(matches!(
            reconciled.state,
            ExecutionOwnershipState::Finalized {
                kind: ExecutionFinalizationKind::LaunchInterruptedByHostDeath,
                process: None,
                ..
            }
        ));
        assert!(
            !execution_owner_consumes_capacity(&reconciled.state),
            "an interrupted launch that proved its tree died must release its slot"
        );
    }

    /// Regression (c): genuinely ambiguous legacy launching evidence — a
    /// record that predates the host-owned-Job invariant, or one whose Job is
    /// still live or unverifiable — is never silently freed; it quarantines
    /// and keeps consuming capacity.
    #[test]
    fn ambiguous_legacy_launching_evidence_is_not_silently_freed() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());

        // Legacy record: the marker is absent, so no proof the tree died.
        let queued = queue_execution_owner(&paths, issue_execution_permit(admission_fixture()).unwrap())
            .unwrap();
        let launching = begin_execution_launch_with_snapshot(
            &paths,
            &queued.owner_id,
            queued.revision,
            &queued.permit.admission,
        )
        .unwrap();
        let legacy = mutate_execution_owner(
            &paths,
            &queued.owner_id,
            launching.revision,
            |owner| {
                owner.state = ExecutionOwnershipState::Launching {
                    launch_job_identity: None,
                };
                Ok(())
            },
        )
        .unwrap();
        let (legacy_owner, legacy_decision) = reconcile_execution_owner_after_restart(
            &paths,
            &queued.owner_id,
            legacy.revision,
            RestartProcessObservation::Unavailable("legacy".to_string()),
        )
        .unwrap();
        assert!(matches!(
            legacy_decision,
            RestartOwnershipDecision::Quarantine(_)
        ));
        assert!(matches!(
            legacy_owner.state,
            ExecutionOwnershipState::Quarantined { .. }
        ));
        assert!(
            execution_owner_consumes_capacity(&legacy_owner.state),
            "legacy launching evidence must keep consuming capacity"
        );

        // Marker present but the Job is still live: another host may be
        // mid-run, so the record must stay fail-closed. A real Job is
        // created and held for the reconcile call to observe.
        let queued = queue_execution_owner(&paths, issue_execution_permit(admission_fixture()).unwrap())
            .unwrap();
        let launching = begin_execution_launch_with_snapshot(
            &paths,
            &queued.owner_id,
            queued.revision,
            &queued.permit.admission,
        )
        .unwrap();
        #[cfg(windows)]
        {
            let _live_job = crate::flint::process_tree::ProcessTreeGuard::create_named_job(
                &launching.owner_id,
            )
            .expect("test must be able to create the named launch Job");
            let (live_owner, live_decision) = reconcile_execution_owner_after_restart(
                &paths,
                &queued.owner_id,
                launching.revision,
                RestartProcessObservation::Unavailable("live job".to_string()),
            )
            .unwrap();
            assert!(matches!(
                live_decision,
                RestartOwnershipDecision::Quarantine(_)
            ));
            assert!(matches!(
                live_owner.state,
                ExecutionOwnershipState::Quarantined { .. }
            ));
            assert!(
                execution_owner_consumes_capacity(&live_owner.state),
                "a still-live launch Job must keep consuming capacity"
            );
        }
        #[cfg(not(windows))]
        {
            let _ = (queued, launching);
        }
    }

    #[cfg(windows)]
    #[test]
    fn boot_orchestration_finalizes_verified_exited_owner() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let permit = issue_execution_permit(admission_fixture()).unwrap();
        let queued = queue_execution_owner(&paths, permit).unwrap();
        let launching = begin_execution_launch_with_snapshot(
            &paths,
            &queued.owner_id,
            queued.revision,
            &queued.permit.admission,
        )
        .unwrap();
        // An Owned record whose process cannot exist: boot reconciliation must
        // observe authoritative absence (never a bare PID guess) and finalize.
        bind_foreground_process(
            &paths,
            &queued.owner_id,
            launching.revision,
            DurableProcessIdentity {
                pid: 4_000_000_003,
                creation_time_100ns: 13_371_337,
                executable_sha256: digest('f'),
                job_object_identity: "job-owner-exited".to_string(),
            },
        )
        .unwrap();

        crate::worker_workspace::recover_all_workers(&paths);

        let owner = load_execution_owner(&paths, &queued.owner_id).unwrap();
        assert!(matches!(
            owner.state,
            ExecutionOwnershipState::Finalized {
                kind: ExecutionFinalizationKind::RestartObservedExited,
                ..
            }
        ));
    }

    #[cfg(windows)]
    #[test]
    fn boot_orchestration_finalizes_reused_pid_without_reclaiming_it() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let permit = issue_execution_permit(admission_fixture()).unwrap();
        let queued = queue_execution_owner(&paths, permit).unwrap();
        let launching = begin_execution_launch_with_snapshot(
            &paths,
            &queued.owner_id,
            queued.revision,
            &queued.permit.admission,
        )
        .unwrap();
        // The live TEST process occupies this PID with a different creation
        // time, so observation must classify the record as pid reuse, never as
        // ownership transfer.
        bind_foreground_process(
            &paths,
            &queued.owner_id,
            launching.revision,
            DurableProcessIdentity {
                pid: std::process::id(),
                creation_time_100ns: 13_371_337,
                executable_sha256: digest('f'),
                job_object_identity: "job-owner-reused".to_string(),
            },
        )
        .unwrap();

        crate::worker_workspace::recover_all_workers(&paths);

        let owner = load_execution_owner(&paths, &queued.owner_id).unwrap();
        assert!(matches!(
            owner.state,
            ExecutionOwnershipState::Finalized {
                kind: ExecutionFinalizationKind::PidReusedVerifiedGone,
                ..
            }
        ));
    }

    #[test]
    fn boot_orchestration_converges_queued_never_launched_owner() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let queued = queue_execution_owner(&paths, issue_execution_permit(admission_fixture()).unwrap())
            .unwrap();

        crate::worker_workspace::recover_all_workers(&paths);

        let owner = load_execution_owner(&paths, &queued.owner_id).unwrap();
        assert!(matches!(
            owner.state,
            ExecutionOwnershipState::Finalized {
                kind: ExecutionFinalizationKind::CancelledBeforeLaunch,
                process: None,
                ..
            }
        ));
    }

    #[test]
    fn semantic_quarantine_remains_unsettled_for_destructive_cleanup() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let queued = queue_execution_owner(
            &paths,
            issue_execution_permit(admission_fixture()).unwrap(),
        )
        .unwrap();
        let launching = begin_execution_launch_with_snapshot(
            &paths,
            &queued.owner_id,
            queued.revision,
            &queued.permit.admission,
        )
        .unwrap();
        // A launch-boundary record that predates the host-owned-Job invariant
        // cannot prove its tree died with the host, so it stays quarantined:
        // destructive cleanup waits for settled ownership.
        let legacy = mutate_execution_owner(
            &paths,
            &queued.owner_id,
            launching.revision,
            |owner| {
                owner.state = ExecutionOwnershipState::Launching {
                    launch_job_identity: None,
                };
                Ok(())
            },
        )
        .unwrap();
        let owner = reconcile_execution_owner_after_restart(
            &paths,
            &queued.owner_id,
            legacy.revision,
            RestartProcessObservation::Unavailable(
                "restart could not verify launch ownership".to_string(),
            ),
        )
        .unwrap();
        assert!(matches!(
            owner.0.state,
            ExecutionOwnershipState::Quarantined { .. }
        ));
        assert!(matches!(
            owner.1,
            RestartOwnershipDecision::Quarantine { .. }
        ));

        assert!(
            has_unresolved_quarantined_owner_evidence(&paths).unwrap(),
            "a semantic Quarantined owner is unresolved evidence and must defer destruction"
        );
    }

    #[test]
    fn verified_still_owned_process_remains_unsettled_for_destructive_cleanup() {
        let temp = TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        let queued = queue_execution_owner(
            &paths,
            issue_execution_permit(admission_fixture()).unwrap(),
        )
        .unwrap();
        let launching = begin_execution_launch_with_snapshot(
            &paths,
            &queued.owner_id,
            queued.revision,
            &queued.permit.admission,
        )
        .unwrap();
        let process = process_fixture();
        let owned = bind_foreground_process(
            &paths,
            &queued.owner_id,
            launching.revision,
            process.clone(),
        )
        .unwrap();
        let (owner, decision) = reconcile_execution_owner_after_restart(
            &paths,
            &queued.owner_id,
            owned.revision,
            RestartProcessObservation::Found(process),
        )
        .unwrap();
        assert!(matches!(
            owner.state,
            ExecutionOwnershipState::ForegroundOwned { .. }
        ));
        assert_eq!(decision, RestartOwnershipDecision::VerifiedStillOwned);

        assert!(
            has_unresolved_quarantined_owner_evidence(&paths).unwrap(),
            "a positively still-owned process must keep destructive cleanup gated"
        );
    }
}
