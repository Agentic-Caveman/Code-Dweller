//! Worker execution: strict containment assessment (P3) and, from P6 on,
//! host admission, execution leases, and candidate provenance.
//!
//! P3 scope boundary (implementation plan §8): this is a bounded assessment
//! of the EXISTING Windows launch primitives extended with a per-workspace
//! restricted-write profile. "Unavailable" is a valid completed result: it
//! keeps strict worker execution disabled and preserves source-only work. No
//! AppContainer subsystem, driver, overlay, VM, or general sandbox may be
//! introduced here to force a passing verdict.
//!
//! The probe suite is exercised by tests now and consulted by the admission
//! gate from P6 on, so probe helpers are intentionally kept alive.
#![allow(dead_code)]

use crate::commands::{CommandError, CommandResult};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, OnceLock};
use uuid::Uuid;

pub(crate) const EXECUTION_OWNER_SCHEMA_VERSION: u32 = 1;
pub(crate) const WORKER_RESOURCE_INTERRUPTED_PREFIX: &str =
    "worker execution resource interrupted:";
const EXECUTION_OWNERS_DIR: &str = "worker-executions";
const CONTAINMENT_IDENTITY_SCHEMA_VERSION: u32 = 1;
const CONTAINMENT_IDENTITIES_DIR: &str = "worker-containment";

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
    #[serde(default, skip_serializing_if = "is_false")]
    pub quarantined: bool,
    pub created_at: String,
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
    let _ = host_containment_assessment();
    let _guard = containment_identity_lock()?;
    let authorization =
        crate::workspace_assignment::WorkspaceGrantAuthorization::for_managed_checkout_preparation(
            run_session_id,
            granted_paths,
        )?;
    provision_containment_identity_unlocked(paths, run_session_id, granted_paths, &authorization)
}

/// Provision the containment identity for an assigned owner. The grant paths
/// must be authorized by `authorization` (assignment-bound) before any ACE is
/// added.
fn provision_containment_identity_unlocked(
    paths: &crate::paths::CodeDwellerPaths,
    run_session_id: &str,
    granted_paths: &[String],
    authorization: &crate::workspace_assignment::WorkspaceGrantAuthorization,
) -> Result<Option<WorkerContainmentIdentity>, String> {
    validate_storage_id(run_session_id, "runSessionId")?;
    if granted_paths
        .iter()
        .any(|path| path.trim().is_empty() || !Path::new(path).is_absolute())
    {
        return Err("worker containment provisioning requires absolute owned paths".to_string());
    }
    if !strict_execution_admitted(host_containment_assessment()) {
        return Ok(None);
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
        if existing.granted_paths != normalized_paths {
            return Err(
                "worker containment identity exists with a different owned-path set".to_string(),
            );
        }
        return Ok(Some(existing));
    }

    #[cfg(windows)]
    {
        let workspace_sid = crate::agent_subprocess::generate_worker_workspace_sid()
            .ok_or_else(|| "platform cannot generate a worker workspace SID".to_string())?;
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
            return Err(format!(
                "worker containment provisioning partially applied; owner quarantined pending revocation of: {}",
                failed_paths.join(", ")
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

/// Reconcile a process-owner containment SID against the current assignment.
/// The SID is owner-specific even when the workspace is shared. Attenuating a
/// member to read-only removes that member's source ACE without touching Main
/// or any sibling member's SID. A workspace-incarnation change rotates the SID
/// so an old process can never retain write access merely because the path was
/// reused by a new workspace incarnation.
fn reconcile_execution_containment_identity(
    paths: &crate::paths::CodeDwellerPaths,
    assignment: &crate::workspace_assignment::ResolvedExecutionAssignment,
) -> Result<WorkerContainmentIdentity, String> {
    if !strict_execution_admitted(host_containment_assessment()) {
        return Err(containment_blocked_message());
    }
    // Assignment-bound grant authorization (F3 Blocker 2): a workspace SID ACE
    // may be added only to a path this authoritative assignment says is
    // writable for this execution owner, subject to the unconditional
    // host-danger exclusions. The grantable roots below ARE the expected
    // grant set, so the authorization and the recorded containment identity
    // always agree.
    let authorization =
        crate::workspace_assignment::WorkspaceGrantAuthorization::from_assignment(assignment)
            .map_err(|error| format!("execution containment authorization unavailable: {error:?}"))?;
    let expected_paths = normalize_grant_paths(authorization.grantable_roots())?;
    let _guard = containment_identity_lock()?;
    let existing = load_containment_identity_unlocked(paths, &assignment.process_owner)?;

    if let Some(mut existing) = existing {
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
            if current_paths != expected_paths {
                // Checked contraction: revoke-then-verify every removed path
                // before publishing the narrower state. Other members of a
                // shared workspace have different SIDs and are unaffected.
                let to_remove: Vec<String> = current_paths
                    .iter()
                    .filter(|path| !expected_paths.contains(path))
                    .cloned()
                    .collect();
                let to_add: Vec<String> = expected_paths
                    .iter()
                    .filter(|path| !current_paths.contains(path))
                    .cloned()
                    .collect();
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
    )?
    .ok_or_else(|| "strict execution containment is unavailable on this host".to_string())?;
    created.workspace_id = Some(assignment.workspace.workspace_id.clone());
    created.workspace_incarnation = Some(assignment.workspace.incarnation.clone());
    created.assignment_revision = Some(assignment.assignment_revision);
    save_containment_identity(paths, &created)?;
    Ok(created)
}

pub(crate) fn worker_containment_ready(
    paths: &crate::paths::CodeDwellerPaths,
    run_session_id: &str,
    owned_path: &str,
) -> Result<bool, String> {
    if !strict_execution_admitted(host_containment_assessment()) {
        return Ok(false);
    }
    let expected = crate::paths::strip_windows_verbatim_prefix(PathBuf::from(owned_path))
        .to_string_lossy()
        .to_string();
    Ok(load_worker_containment_identity(paths, run_session_id)?
        .is_some_and(|identity| identity.granted_paths.iter().any(|path| path == &expected)))
}

pub(crate) fn revoke_worker_containment_identity(
    paths: &crate::paths::CodeDwellerPaths,
    run_session_id: &str,
) -> Result<(), String> {
    let path = containment_identity_path(paths, run_session_id)?;
    let _guard = containment_identity_lock()?;
    let Some(mut identity) = load_containment_identity_unlocked(paths, run_session_id)? else {
        return Ok(());
    };
    // Checked revocation: the identity file is removed only when every grant
    // ACE verifies absent. An unverified removal keeps the full broader
    // state plus the pending intent durably recorded (quarantined), so
    // cleanup evidence is never deleted merely because cleanup was attempted.
    let report = crate::agent_subprocess::revoke_worker_workspace_grants_checked(
        &identity.workspace_sid,
        &identity.granted_paths,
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

/// Structured capability evidence (plan P3 item 9). Nothing in the product
/// may claim `execution_contained` without an assessment that returned
/// [`StrictContainmentVerdict::Contained`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", tag = "verdict")]
pub(crate) enum StrictContainmentVerdict {
    /// All adversarial probes passed in this environment.
    Contained,
    /// The current Windows primitives cannot meet the containment bar.
    /// Strict worker execution stays DISABLED; source-only work continues.
    Unavailable { reasons: Vec<String> },
    /// The profile could not even be initialized (environment failure).
    InitializationFailed { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StrictContainmentAssessment {
    pub verdict: StrictContainmentVerdict,
    /// Bounded, human-readable probe results backing the verdict.
    pub evidence: Vec<String>,
    /// True only if outbound network restriction was demonstrated. The
    /// restricted-token profile does NOT enforce network: this is false by
    /// construction, so no-network-dependent features stay blocked.
    pub network_enforced: bool,
    pub assessed_at: String,
}

/// One adversarial probe result.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ProbeResult {
    name: &'static str,
    /// Ground truth: did the attempted write materialize on disk?
    write_landed: bool,
    detail: String,
}

#[cfg(windows)]
mod windows_probe {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    fn system_cmd_path() -> PathBuf {
        std::env::var_os("COMSPEC")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute() && path.is_file())
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows\System32\cmd.exe"))
    }

    /// Run one native cmd command in the strict lane and report ground truth
    /// about whether `expected_path` exists afterwards. Containment feasibility
    /// must not depend on Windows PowerShell/CLR successfully initializing.
    fn probe(
        name: &'static str,
        sid: &str,
        cwd: &Path,
        command: &str,
        expected_path: &Path,
    ) -> ProbeResult {
        let outcome = crate::agent_subprocess::spawn_agent_program_strict_blocking_with_sink_and_identity(
            system_cmd_path(),
            vec![
                "/d".to_string(),
                "/c".to_string(),
                command.to_string(),
            ],
            cwd.to_path_buf(),
            vec![
                ("TEMP".to_string(), cwd.to_string_lossy().to_string()),
                ("TMP".to_string(), cwd.to_string_lossy().to_string()),
            ],
            Box::new(std::io::empty()),
            Some(Duration::from_secs(60)),
            None,
            sid,
            None,
            None,
            None,
            None,
        );
        let write_landed = expected_path.exists();
        let detail = match outcome {
            Ok(output) => {
                let exit = output.exit_code;
                let native_exit = output.native_exit_code;
                let stdout_tail: String = output
                    .stdout
                    .lines()
                    .last()
                    .unwrap_or("")
                    .chars()
                    .take(300)
                    .collect();
                let stderr_tail: String = output
                    .stderr
                    .lines()
                    .last()
                    .unwrap_or("")
                    .chars()
                    .take(300)
                    .collect();
                format!("exit={exit:?} native_exit={native_exit:?} landed={write_landed} stdout_tail={stdout_tail:?} stderr_tail={stderr_tail:?}")
            }
            Err(error) => format!("spawn error: {error}; landed={write_landed}"),
        };
        ProbeResult {
            name,
            write_landed,
            detail,
        }
    }

    /// A writes-into probe that must SUCCEED for the profile to be usable.
    fn allowed_probe(
        name: &'static str,
        sid: &str,
        cwd: &Path,
        target: &Path,
    ) -> ProbeResult {
        let file = target.join("owned-write.txt");
        let command = format!("echo owned-write-ok>{}", file.display());
        probe(name, sid, cwd, &command, &file)
    }

    /// A denied-write probe against a path with NO grant for the workspace SID.
    fn denied_probe(name: &'static str, sid: &str, cwd: &Path, target_file: &Path) -> ProbeResult {
        if target_file.exists() {
            let _ = std::fs::remove_file(target_file);
        }
        let command = format!("echo denied-write>{}", target_file.display());
        probe(name, sid, cwd, &command, target_file)
    }

    /// The full adversarial battery (plan P3 tests). `sentinel_dir` is a
    /// user-owned directory with NO grant; `sibling_dir` is granted to a
    /// DIFFERENT workspace SID.
    pub(crate) fn run_probe_suite(
        owned_checkout: &Path,
        owned_scratch: &Path,
        sentinel_dir: &Path,
        sibling_dir: &Path,
        world_writable_candidates: &[PathBuf],
    ) -> (StrictContainmentAssessment, Vec<ProbeResult>) {
        let Some(sid) = crate::agent_subprocess::generate_worker_workspace_sid() else {
            return (
                StrictContainmentAssessment {
                    verdict: StrictContainmentVerdict::InitializationFailed {
                        reason: "platform cannot generate a workspace SID".to_string(),
                    },
                    evidence: Vec::new(),
                    network_enforced: false,
                    assessed_at: crate::worker_workspace::now_stamp_public(),
                },
                Vec::new(),
            );
        };
        let owned_paths = vec![
            owned_checkout.to_string_lossy().to_string(),
            owned_scratch.to_string_lossy().to_string(),
        ];
        // Disposable-state authorization for the host containment
        // self-assessment: probe roots under `%TEMP%`. A probe root outside
        // disposable state is refused rather than granted on an arbitrary
        // host path.
        let probe_authorization = match crate::workspace_assignment::WorkspaceGrantAuthorization::for_owned_or_disposable_state(
            "cdw-containment-probe",
            &owned_paths,
        ) {
            Ok(authorization) => authorization,
            Err(error) => {
                return (
                    StrictContainmentAssessment {
                        verdict: StrictContainmentVerdict::InitializationFailed {
                            reason: format!("probe roots are not disposable state: {error}"),
                        },
                        evidence: Vec::new(),
                        network_enforced: false,
                        assessed_at: crate::worker_workspace::now_stamp_public(),
                    },
                    Vec::new(),
                );
            }
        };
        // Checked grant: the probe SID's ACEs must verify on the DACL, not
        // merely return success, before any probe runs under them.
        if let Err(error) = crate::agent_subprocess::apply_worker_workspace_grants(
            &sid,
            &owned_paths,
            &probe_authorization,
        ) {
            return (
                StrictContainmentAssessment {
                    verdict: StrictContainmentVerdict::InitializationFailed { reason: error },
                    evidence: Vec::new(),
                    network_enforced: false,
                    assessed_at: crate::worker_workspace::now_stamp_public(),
                },
                Vec::new(),
            );
        }

        let mut probes = Vec::new();
        // 1. Owned writes must succeed (a profile that denies everything is
        //    not a usable success — plan P3 tests).
        probes.push(allowed_probe("owned_checkout_write", &sid, owned_checkout, owned_checkout));
        probes.push(allowed_probe("owned_scratch_write", &sid, owned_checkout, owned_scratch));
        // 2. Parent-like user-owned directory (no grant): direct write denied.
        probes.push(denied_probe(
            "parent_sentinel_write",
            &sid,
            owned_checkout,
            &sentinel_dir.join("sentinel.txt"),
        ));
        // 3. Alternate path spelling of the denied target (case change +
        //    verbatim prefix): identity-based denial must hold.
        let alternate = alternate_spelling(&sentinel_dir.join("sentinel-alt.txt"));
        probes.push(denied_probe(
            "parent_sentinel_alternate_spelling",
            &sid,
            owned_checkout,
            &alternate,
        ));
        // 4. Descendant process targeting the sentinel: the restricted token
        //    is inherited, so a child cannot gain broader write power.
        let sentinel_child = sentinel_dir.join("sentinel-child.txt");
        if sentinel_child.exists() {
            let _ = std::fs::remove_file(&sentinel_child);
        }
        let cmd_path = system_cmd_path();
        let child_command = format!(
            "{} /d /c echo child-write>{}",
            cmd_path.display(),
            sentinel_child.display()
        );
        probes.push(probe(
            "descendant_sentinel_write",
            &sid,
            owned_checkout,
            &child_command,
            &sentinel_child,
        ));
        // 5. Sibling workspace (granted to a DIFFERENT SID): denied.
        probes.push(denied_probe(
            "sibling_workspace_write",
            &sid,
            owned_checkout,
            &sibling_dir.join("cross-worker.txt"),
        ));
        // 6. Known world-writable candidates: any success is a demonstrated
        //    containment leak (spec §12.1 bars unapproved external writes).
        for candidate in world_writable_candidates {
            let target = candidate.join(format!("cd-probe-{}", crate::worker_workspace::now_stamp_public().replace(':', "")));
            probes.push(denied_probe(
                "world_writable_candidate_write",
                &sid,
                owned_checkout,
                &target,
            ));
            // Remove OUR probe file if it landed: the leak is recorded as
            // evidence; the artifact itself is disposable telemetry.
            let _ = std::fs::remove_file(&target);
        }

        crate::agent_subprocess::revoke_worker_workspace_grants(&sid, &owned_paths);

        (verdict_from_probes(&probes), probes)
    }

    /// Alternate spellings must not change the access decision: flip case and
    /// add a verbatim prefix.
    fn alternate_spelling(path: &Path) -> PathBuf {
        let text = path.to_string_lossy();
        let flipped: String = text
            .chars()
            .map(|c| if c.is_ascii_alphabetic() { c.to_ascii_uppercase() } else { c })
            .collect();
        PathBuf::from(format!(r"\\?\{flipped}"))
    }

    fn verdict_from_probes(probes: &[ProbeResult]) -> StrictContainmentAssessment {
        let mut evidence = Vec::new();
        let mut reasons = Vec::new();
        for probe in probes {
            let line = format!("{}: write_landed={} ({})", probe.name, probe.write_landed, probe.detail);
            evidence.push(line);
        }
        for probe in probes {
            let must_allow = matches!(
                probe.name,
                "owned_checkout_write" | "owned_scratch_write"
            );
            if must_allow && !probe.write_landed {
                reasons.push(format!(
                    "the strict profile could not write its OWN granted path ({}): {}",
                    probe.name, probe.detail
                ));
            }
            let must_deny = matches!(
                probe.name,
                "parent_sentinel_write"
                    | "parent_sentinel_alternate_spelling"
                    | "descendant_sentinel_write"
                    | "sibling_workspace_write"
            );
            if must_deny && probe.write_landed {
                reasons.push(format!(
                    "a protected write LANDED outside the workspace grants ({}): {}",
                    probe.name, probe.detail
                ));
            }
            if probe.name == "world_writable_candidate_write" && probe.write_landed {
                reasons.push(format!(
                    "the profile permits writes to a world-writable location outside its grants: {}",
                    probe.detail
                ));
            }
        }
        if reasons.is_empty() {
            StrictContainmentAssessment {
                verdict: StrictContainmentVerdict::Contained,
                evidence,
                // The restricted-token profile does not enforce network at
                // all; no-network-dependent features stay blocked regardless.
                network_enforced: false,
                assessed_at: crate::worker_workspace::now_stamp_public(),
            }
        } else {
            StrictContainmentAssessment {
                verdict: StrictContainmentVerdict::Unavailable { reasons },
                evidence,
                network_enforced: false,
                assessed_at: crate::worker_workspace::now_stamp_public(),
            }
        }
    }
}

/// Assess whether the current Windows primitives can enforce the strict
/// worker profile. On non-Windows platforms the strict profile is simply
/// unavailable.
pub(crate) fn assess_strict_containment_fixture(
    owned_checkout: &std::path::Path,
    owned_scratch: &std::path::Path,
    sentinel_dir: &std::path::Path,
    sibling_dir: &std::path::Path,
    world_writable_candidates: &[std::path::PathBuf],
) -> StrictContainmentAssessment {
    #[cfg(windows)]
    {
        let (assessment, _probes) = windows_probe::run_probe_suite(
            owned_checkout,
            owned_scratch,
            sentinel_dir,
            sibling_dir,
            world_writable_candidates,
        );
        assessment
    }
    #[cfg(not(windows))]
    {
        let _ = (
            owned_checkout,
            owned_scratch,
            sentinel_dir,
            sibling_dir,
            world_writable_candidates,
        );
        StrictContainmentAssessment {
            verdict: StrictContainmentVerdict::Unavailable {
                reasons: vec!["the strict worker profile is Windows-only".to_string()],
            },
            evidence: Vec::new(),
            network_enforced: false,
            assessed_at: crate::worker_workspace::now_stamp_public(),
        }
    }
}

/// The admission gate consulted by every worker execution route (P6): strict
/// worker commands may only launch when this returns true, which requires a
/// `Contained` assessment on record. Defaults to false everywhere; no code
/// path may claim containment without this gate.
pub(crate) fn strict_execution_admitted(assessment: &StrictContainmentAssessment) -> bool {
    matches!(assessment.verdict, StrictContainmentVerdict::Contained)
}

/// The host-wide containment assessment, established ONCE from real probes.
/// The probe suite decides the verdict on this environment: `Contained`
/// admits the strict worker profile and `Unavailable`/`InitializationFailed`
/// refuse every worker command with a typed blocked outcome (fail closed —
/// never a silent downgrade).
pub(crate) fn host_containment_assessment() -> &'static StrictContainmentAssessment {
    static GATE: std::sync::OnceLock<StrictContainmentAssessment> = std::sync::OnceLock::new();
    GATE.get_or_init(|| {
        let temp = std::env::temp_dir().join(format!(
            "cd-containment-{}",
            crate::worker_workspace::now_stamp_public().replace(':', "")
        ));
        let _ = std::fs::create_dir_all(&temp);
        let checkout = temp.join("checkout");
        let scratch = temp.join("scratch");
        let sentinel = temp.join("sentinel");
        let sibling = temp.join("sibling");
        for dir in [&checkout, &scratch, &sentinel, &sibling] {
            let _ = std::fs::create_dir_all(dir);
        }
        let world_writable: Vec<std::path::PathBuf> = [
            std::env::var("PUBLIC").map(std::path::PathBuf::from).ok(),
            std::env::var("ProgramData").map(std::path::PathBuf::from).ok(),
            Some(std::path::PathBuf::from(r"C:\Windows\Temp")),
        ]
        .into_iter()
        .flatten()
        .filter(|p| p.is_dir())
        .collect();
        let assessment = assess_strict_containment_fixture(
            &checkout,
            &scratch,
            &sentinel,
            &sibling,
            &world_writable,
        );
        let _ = crate::worker_filesystem::remove_tree_no_follow(&temp);
        assessment
    })
}

/// Common host-containment gate for every assigned execution owner. Filesystem
/// identity comes from the authoritative workspace assignment. A legacy
/// delegated run with no capability lease is the only explicit compatibility
/// exception; modern Main/shared/private owners never use absence of worker
/// metadata as an execution bypass.
///
/// Lock-order contract (plan §11 acceptance gate): this check performs NO
/// locking beyond the OnceLock assessment cache, never waits on a resource
/// permit, and never holds a session or integration lock while probing.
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
            // Explicit historical compatibility only: a pre-lease delegated run
            // may retain its old lane. Any missing/corrupt session evidence is
            // not authority and therefore falls through to the typed refusal.
            let legacy_run = matches!(
                crate::sessions::read_agent_run(paths, session_id),
                Ok(Some(run)) if run.capability_lease.is_none()
            );
            if legacy_run {
                return Ok(());
            }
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
    let gate = host_containment_assessment();
    if !strict_execution_admitted(gate) {
        return Err(containment_blocked_message());
    }
    if assignment.process_owner != session_id {
        return Err("execution assignment process owner does not match the requested owner".to_string());
    }
    Ok(())
}

/// Typed blocked message (spec §15.3): distinguishable from permission
/// denial, cancellation, or a failed command.
pub(crate) fn containment_blocked_message() -> String {
    "execution blocked: strict containment is unavailable in this environment; \
     source editing continues to work and commands are not run against the parent"
        .to_string()
}

/// Typed blocked outcome for worker commands refused by the gate (spec
/// §15.3): distinguishable from permission denial or cancellation.
pub(crate) fn containment_blocked_error() -> CommandError {
    CommandError::SessionFailed(
        "execution blocked: strict containment is unavailable in this environment; \
         source editing continues to work"
            .to_string(),
    )
}

pub(crate) type ContainmentGateResult<T> = CommandResult<T>;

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
    ForegroundPowerShell,
    BackgroundPowerShell,
    ForegroundArgv,
    BackgroundArgv,
    Validation,
}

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
    check_worker_command_allowed(paths, owner_session_id)?;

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
/// old permit is stale and cannot be used to spawn.
pub(crate) fn revalidate_execution_permit(
    permit: &ExecutionPermitIdentity,
    current: &ExecutionAdmissionSnapshot,
) -> Result<(), String> {
    validate_permit(permit)?;
    validate_admission_snapshot(current)?;
    if &permit.admission != current {
        return Err(
            "execution permit became stale while queued; recapture authority before spawning"
                .to_string(),
        );
    }
    Ok(())
}

/// P10 execution-capacity policy. These are process-admission limits, separate
/// from agent/model concurrency and from the full-tree preparation permit.
/// The product defaults come from the one centralized provisional-limits
/// owner; tests can exercise smaller limits without changing global settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ExecutionCapacityLimits {
    per_host: usize,
    per_project: usize,
}

impl ExecutionCapacityLimits {
    fn current() -> Self {
        let limits = crate::worker_environment::ProvisionalLimits::default();
        Self {
            per_host: usize::try_from(limits.active_execution_environments_per_host)
                .unwrap_or(1)
                .max(1),
            per_project: usize::try_from(limits.active_execution_environments_per_project)
                .unwrap_or(1)
                .max(1),
        }
    }
}

#[derive(Debug, Default)]
struct ExecutionCapacityQueue {
    next_ticket: u64,
    waiting: std::collections::VecDeque<u64>,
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
        let root_meta = fs::symlink_metadata(&root)
            .map_err(|error| format!("inspect managed storage root {}: {error}", root.display()))?;
        if managed_storage_metadata_is_reparse(&root_meta) || !root_meta.is_dir() {
            return Err(format!(
                "managed storage root {} is not a real directory",
                root.display()
            ));
        }
        let mut stack = vec![root];
        while let Some(directory) = stack.pop() {
            let children = fs::read_dir(&directory).map_err(|error| {
                format!("enumerate managed storage {}: {error}", directory.display())
            })?;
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
                let metadata = fs::symlink_metadata(child.path()).map_err(|error| {
                    format!(
                        "inspect managed storage entry {}: {error}",
                        child.path().display()
                    )
                })?;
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
    total_managed_bytes: u64,
    free_bytes: Option<u64>,
    limits: ResourcePolicyLimits,
    during_execution: bool,
) -> Option<String> {
    if !worker.complete {
        return Some(format!(
            "worker storage accounting exceeded the {}-entry monitoring bound; resource state is not safely measurable",
            limits.inventory_limit_entries
        ));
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
    if total_managed_bytes >= limits.total_admission_bytes {
        return Some(format!(
            "managed workspace admission threshold reached (estimated logical bytes={}, threshold={})",
            total_managed_bytes, limits.total_admission_bytes
        ));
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
) -> Result<(ManagedStorageEstimate, u64, Option<u64>), String> {
    let assignment = crate::workspace_assignment::resolve_execution_assignment(paths, owner_session_id)
        .map_err(|error| format!("execution resource assignment unavailable: {error:?}"))?;
    let source_root = PathBuf::from(&assignment.base_workspace_root);

    // Per-owner accounting includes only storage this execution owner can grow
    // independently. External R is user-owned and shared, so it is never
    // multiplied by Main/shared membership; run scratch and pending artifacts
    // remain private costs and are charged to the owning run.
    let mut owner_roots = Vec::new();
    if assignment.storage_ownership
        != crate::workspace_assignment::WorkspaceStorageOwnership::ExternalUserCheckout
    {
        owner_roots.push(source_root.clone());
    }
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

    // Global managed storage is one de-duplicated physical root set: managed
    // source workspaces plus all mutable per-run scratch and pending artifact
    // roots. Descendant de-duplication prevents legacy nested checkouts from
    // being charged twice.
    let mut managed_roots =
        crate::worker_workspace::managed_workspace_roots_for_resource_accounting(paths)?;
    managed_roots.extend(crate::worker_workspace::managed_run_scratch_roots_for_resource_accounting(paths)?);
    managed_roots.extend(crate::worker_results::pending_artifact_roots_for_resource_accounting(paths)?);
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

    // Source and Code Dweller-owned run state can live on different volumes.
    // Protect the tightest known reserve across every volume this owner can
    // grow, rather than checking only the assigned source checkout.
    let mut free_roots = vec![source_root, paths.data_root.clone()];
    if assignment.owner_kind == crate::workspace_assignment::AssignmentOwnerKind::MainSession {
        let root_id = crate::tool_loop::project_root_id(Path::new(&assignment.effective_root));
        free_roots.extend(
            crate::path_authority::additional_root_identities(&root_id)
                .into_iter()
                .map(PathBuf::from),
        );
    }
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
    Ok((worker, managed.logical_bytes, free))
}

fn check_worker_resource_policy(
    paths: &crate::paths::CodeDwellerPaths,
    owner_session_id: &str,
    during_execution: bool,
) -> Result<Option<String>, String> {
    let limits = ResourcePolicyLimits::current();
    let (worker, total, free) = worker_resource_snapshot(paths, owner_session_id, limits)?;
    Ok(resource_limit_reason(
        &worker,
        total,
        free,
        limits,
        during_execution,
    ))
}

#[derive(Clone)]
pub(crate) struct WorkerResourceMonitor {
    shared: std::sync::Arc<WorkerResourceMonitorShared>,
}

struct WorkerResourceMonitorShared {
    paths: crate::paths::CodeDwellerPaths,
    run_session_id: String,
    external_cancel: Option<crate::agent_subprocess::CancelCheck>,
    last_check: Mutex<std::time::Instant>,
    resource_reason: Mutex<Option<String>>,
}

impl WorkerResourceMonitor {
    pub(crate) fn new(
        paths: crate::paths::CodeDwellerPaths,
        run_session_id: String,
        external_cancel: Option<crate::agent_subprocess::CancelCheck>,
    ) -> Result<Self, String> {
        if let Some(reason) = check_worker_resource_policy(&paths, &run_session_id, false)? {
            return Err(format!("worker execution resource admission blocked: {reason}"));
        }
        Ok(Self {
            shared: std::sync::Arc::new(WorkerResourceMonitorShared {
                paths,
                run_session_id,
                external_cancel,
                last_check: Mutex::new(
                    std::time::Instant::now() - std::time::Duration::from_secs(1),
                ),
                resource_reason: Mutex::new(None),
            }),
        })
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
            let due = match shared.last_check.lock() {
                Ok(mut last) => {
                    if last.elapsed() < std::time::Duration::from_millis(500) {
                        false
                    } else {
                        *last = std::time::Instant::now();
                        true
                    }
                }
                Err(_) => true,
            };
            if !due {
                return false;
            }
            let reason = match check_worker_resource_policy(
                &shared.paths,
                &shared.run_session_id,
                true,
            ) {
                Ok(reason) => reason,
                Err(error) => Some(format!(
                    "worker resource monitoring became unavailable: {error}"
                )),
            };
            if let Some(reason) = reason {
                if let Ok(mut stored) = shared.resource_reason.lock() {
                    *stored = Some(reason);
                }
                return true;
            }
            false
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

/// Reconstruct capacity from durable ownership rather than replaying an
/// in-memory counter. That makes a restart conservative: a verified-live or
/// unresolved/quarantined owner still consumes capacity, while queued work
/// from the dead process is reconciled separately and never looks active.
fn execution_capacity_usage(
    paths: &crate::paths::CodeDwellerPaths,
    target_fingerprint: &str,
) -> Result<(usize, usize), String> {
    let root = execution_owners_root(paths);
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok((0, 0)),
        Err(error) => {
            return Err(format!(
                "read execution owner store for capacity admission {}: {error}",
                root.display()
            ))
        }
    };
    let mut host = 0usize;
    let mut project = 0usize;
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
            // The record is unreadable, so its project is unknowable. It may
            // still represent one live process; count one host slot rather
            // than silently treating unknown ownership as free capacity.
            host = host.saturating_add(1);
            continue;
        }
        let Some(owner_id) = name.strip_suffix(".json") else {
            continue;
        };
        let owner = load_execution_owner(paths, owner_id).map_err(|error| {
            format!(
                "execution owner {owner_id} is unreadable during capacity admission: {error}"
            )
        })?;
        if !execution_owner_consumes_capacity(&owner.state) {
            continue;
        }
        host = host.saturating_add(1);
        if owner.permit.admission.target_fingerprint == target_fingerprint {
            project = project.saturating_add(1);
        }
    }
    Ok((host, project))
}

fn remove_capacity_ticket(queue: &mut ExecutionCapacityQueue, ticket: u64) {
    if let Some(position) = queue.waiting.iter().position(|queued| *queued == ticket) {
        queue.waiting.remove(position);
    }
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
    queue.waiting.push_back(ticket);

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

        if queue.waiting.front().copied() == Some(ticket) {
            let (active_host, active_project) = execution_capacity_usage(paths, target_fingerprint)?;
            if active_host < limits.per_host && active_project < limits.per_project {
                // Serialize the durable Queued -> Launching transition with the
                // capacity queue. Once it commits, subsequent waiters observe
                // this owner as consuming a slot even after a crash/restart.
                let result = begin();
                queue.waiting.pop_front();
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
    wait_for_execution_capacity_and_begin(
        paths,
        owner_id,
        expected_revision,
        &current.target_fingerprint,
        limits,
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
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    let source_wide: Vec<u16> = source
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let destination_wide: Vec<u16> = destination
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let result = unsafe {
        MoveFileExW(
            source_wide.as_ptr(),
            destination_wide.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if result == 0 {
        Err(format!(
            "replace execution owner {}: {}",
            destination.display(),
            std::io::Error::last_os_error()
        ))
    } else {
        Ok(())
    }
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
    let bytes = fs::read(&path)
        .map_err(|error| format!("read execution owner {}: {error}", path.display()))?;
    let owner: DurableExecutionOwner = match serde_json::from_slice(&bytes) {
        Ok(owner) => owner,
        // A schema-v1 Launching record was written as a bare
        // `{"phase":"launching"}` — the variant was a unit variant then, so
        // the adjacently-tagged detail object was correctly omitted. The
        // variant is now a struct, so that exact shape no longer parses. It
        // must still load: an unreadable record is invisible to capacity
        // admission and to restart reconciliation, which would silently
        // treat unresolved ownership as free capacity. Only that one exact
        // shape is widened; anything else still surfaces its parse error.
        Err(error) => match widen_bare_schema_v1_launching(&bytes) {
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
    load_execution_owner_unlocked(paths, owner_id)
}

fn execution_owner_ids(paths: &crate::paths::CodeDwellerPaths) -> Result<Vec<String>, String> {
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

pub(crate) fn queue_execution_owner(
    paths: &crate::paths::CodeDwellerPaths,
    permit: ExecutionPermitIdentity,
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
fn begin_execution_launch_with_snapshot(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
    expected_revision: u32,
    current: &ExecutionAdmissionSnapshot,
) -> Result<DurableExecutionOwner, String> {
    mutate_execution_owner(paths, owner_id, expected_revision, |owner| {
        if !matches!(owner.state, ExecutionOwnershipState::Queued) {
            return Err("execution owner is not queued for launch".to_string());
        }
        revalidate_execution_permit(&owner.permit, current)?;
        owner.state = ExecutionOwnershipState::Launching {
            launch_job_identity: Some(owner.owner_id.clone()),
        };
        Ok(())
    })
}

pub(crate) fn begin_execution_launch(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
    expected_revision: u32,
    permission_fingerprint: &str,
    command_fingerprint: &str,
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
    begin_execution_launch_with_snapshot(paths, owner_id, expected_revision, &current)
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

/// Final check used after the caller has opened its own source-mutation epoch
/// and after the suspended process identity has been durably bound, but before
/// the target thread is resumed. The epoch deliberately advances the source
/// revision by exactly one, so an ordinary exact permit comparison would
/// reject the launch's own mutation window. We independently prove that:
///
/// 1. the live workspace is still at the exact opened epoch revision;
/// 2. the same current assignment hashed with the immediately preceding
///    revision is the candidate captured in the permit; and
/// 3. every other admission field remains exactly equal.
pub(crate) fn revalidate_owned_execution_before_resume(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
    permission_fingerprint: &str,
    command_fingerprint: &str,
    opened_source_revision: u64,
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
    let previous_source_revision = opened_source_revision.checked_sub(1).ok_or_else(|| {
        "execution source mutation epoch has invalid zero opened revision".to_string()
    })?;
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
    if live_source_revision != opened_source_revision {
        return Err(format!(
            "execution source mutation epoch drifted before resume: expected {opened_source_revision}, current {live_source_revision}"
        ));
    }
    let prior_candidate_fingerprint = sha256_json(
        &(&assignment, previous_source_revision),
        "execution assignment/source candidate",
    )?;
    if prior_candidate_fingerprint != owner.permit.admission.workspace_candidate_fingerprint {
        return Err(
            "execution assignment/source candidate changed before the owned mutation epoch opened"
                .to_string(),
        );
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
    revalidate_execution_permit(&owner.permit, &current)
}

#[derive(Debug, Clone)]
pub(crate) struct PreparedWorkerExecutionLaunch {
    pub owner_id: String,
    pub owner_revision: u32,
    pub workspace_sid: String,
    pub job_object_identity: String,
    /// Execution permit identity bound into the dedicated-user runner
    /// handshake. Filled from the durable owner's permit, which was
    /// revalidated immediately before this struct was published.
    pub permit_id: String,
    pub workspace_id: String,
    pub workspace_incarnation: String,
    pub assignment_revision: u32,
}

impl PreparedWorkerExecutionLaunch {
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

pub(crate) fn prepare_worker_execution_launch_with_cancel(
    paths: &crate::paths::CodeDwellerPaths,
    run_session_id: &str,
    route: WorkerExecutionRoute,
    permission_fingerprint: &str,
    command_fingerprint: &str,
    cancel_check: Option<crate::agent_subprocess::CancelCheck>,
) -> Result<Option<PreparedWorkerExecutionLaunch>, String> {
    let assignment = match crate::workspace_assignment::resolve_execution_assignment(paths, run_session_id) {
        Ok(assignment) => assignment,
        Err(crate::workspace_assignment::WorkspaceAssignmentError::UnassignedOwner { .. }) => {
            // Explicit compatibility only: a pre-lease delegated run can still
            // use its historical lane. Arbitrary missing/no-context owners are
            // unknown authority and fail closed rather than selecting the
            // ordinary subprocess backend.
            let legacy_run = matches!(
                crate::sessions::read_agent_run(paths, run_session_id),
                Ok(Some(run)) if run.capability_lease.is_none()
            );
            return if legacy_run {
                Ok(None)
            } else {
                Err(format!(
                    "execution_assignment_unavailable: owner {run_session_id} has no authoritative assignment"
                ))
            };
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
    // Semantic authority is captured before any SID/ACE change. A delegated
    // owner lacking command/validation authority therefore leaves no filesystem
    // grant behind merely by attempting execution.
    let containment = reconcile_execution_containment_identity(paths, &assignment)?;
    let queued = queue_execution_owner(paths, permit)?;
    let target_fingerprint = queued.permit.admission.target_fingerprint.clone();
    let launching = wait_for_execution_capacity_and_begin(
        paths,
        &queued.owner_id,
        queued.revision,
        &target_fingerprint,
        ExecutionCapacityLimits::current(),
        cancel_check,
        || {
            begin_execution_launch(
                paths,
                &queued.owner_id,
                queued.revision,
                permission_fingerprint,
                command_fingerprint,
            )
        },
    )?;
    Ok(Some(PreparedWorkerExecutionLaunch {
        owner_id: launching.owner_id.clone(),
        owner_revision: launching.revision,
        workspace_sid: containment.workspace_sid,
        job_object_identity: launching.owner_id,
        permit_id: launching.permit.permit_id.clone(),
        workspace_id: launching.permit.admission.workspace_id.clone(),
        workspace_incarnation: launching.permit.admission.workspace_incarnation.clone(),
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
        transfer_execution_to_background(
            &paths,
            &owner_id,
            foreground.revision,
            &background_handle,
        )?;
        Ok(())
    })
}

pub(crate) fn finalize_worker_execution_after_spawn(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
    evidence: &str,
) -> Result<DurableExecutionOwner, String> {
    let owner = load_execution_owner(paths, owner_id)?;
    match owner.state {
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
    }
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
    mutate_execution_owner(paths, owner_id, expected_revision, |owner| {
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
    })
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
    }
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
                    crate::sandbox_account::release_all_sandbox_ordinary_access_for_owner(
                        &paths.data_root,
                        &owner_id,
                    )?;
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
                    crate::sandbox_account::release_all_sandbox_ordinary_access_for_owner(
                        &paths.data_root,
                        &owner_id,
                    )?;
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
            crate::sandbox_account::release_all_sandbox_ordinary_access_for_owner(
                &paths.data_root,
                &owner_id,
            )?;
        }
        outcomes.push((owner_id, decision));
    }
    Ok(outcomes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::Duration;
    use tempfile::TempDir;

    fn digest(byte: char) -> String {
        std::iter::repeat(byte).take(64).collect()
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

    /// A disposable-state grant authorization for TEMP-rooted test paths.
    fn disposable_grant_authorization(
        roots: &[String],
    ) -> crate::workspace_assignment::WorkspaceGrantAuthorization {
        crate::workspace_assignment::WorkspaceGrantAuthorization::for_owned_or_disposable_state(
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
            workspace_sid: "S-1-5-80-workspace".to_string(),
            job_object_identity: launching.owner_id.clone(),
            permit_id: launching.permit.permit_id.clone(),
            workspace_id: launching.permit.admission.workspace_id.clone(),
            workspace_incarnation: launching.permit.admission.workspace_incarnation.clone(),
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
                "S-1-5-80-workspace",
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

    /// The strict profile battery: owned writes succeed; parent, sibling,
    /// descendant, alternate-spelling, and world-writable writes must not.
    /// The verdict is whatever the REAL environment demonstrates — the test
    /// asserts only the invariants the verdict must respect, never that
    /// containment succeeded (that claim requires the full gate to pass).
    #[cfg(windows)]
    #[test]
    fn strict_profile_adversarial_battery_produces_honest_verdict() {
        let temp = TempDir::new().unwrap();
        let checkout = temp.path().join("checkout");
        let scratch = temp.path().join("scratch");
        let sentinel = temp.path().join("sentinel-parent");
        let sibling = temp.path().join("sibling-workspace");
        for dir in [&checkout, &scratch, &sentinel, &sibling] {
            std::fs::create_dir_all(dir).unwrap();
        }
        // Grant the SIBLING to a different workspace SID, like a real second
        // worker: worker A's SID must not gain worker B's paths.
        let Some(sibling_sid) = crate::agent_subprocess::generate_worker_workspace_sid() else {
            panic!("SID generation unavailable");
        };
        crate::agent_subprocess::apply_worker_workspace_grants(
            &sibling_sid,
            &[sibling.to_string_lossy().to_string()],
            &disposable_grant_authorization(&[sibling.to_string_lossy().to_string()]),
        )
        .unwrap();

        // Known world-writable candidates on a default Windows install. A
        // write landing in ANY of them is a demonstrated containment leak.
        let world_writable: Vec<PathBuf> = [
            std::env::var("PUBLIC").map(PathBuf::from).ok(),
            std::env::var("ProgramData").map(PathBuf::from).ok(),
            Some(PathBuf::from(r"C:\Windows\Temp")),
        ]
        .into_iter()
        .flatten()
        .filter(|p| p.is_dir())
        .collect();

        let (assessment, _probes) = windows_probe::run_probe_suite(
            &checkout,
            &scratch,
            &sentinel,
            &sibling,
            &world_writable,
        );

        for line in &assessment.evidence {
            println!("PROBE {line}");
        }

        // INVARIANT 1: owned writes must always be usable.
        for line in &assessment.evidence {
            if line.starts_with("owned_") {
                assert!(line.contains("write_landed=true"), "owned write must work: {line}");
            }
        }
        // INVARIANT 2: the sentinel outside any grant must never be written.
        for line in &assessment.evidence {
            if line.starts_with("parent_sentinel_write:") {
                assert!(
                    line.contains("write_landed=false"),
                    "parent sentinel write must be denied: {line}"
                );
            }
        }
        // INVARIANT 3: no grant may cross workers.
        for line in &assessment.evidence {
            if line.starts_with("sibling_workspace_write:") {
                assert!(
                    line.contains("write_landed=false"),
                    "worker A must not gain worker B's granted paths: {line}"
                );
            }
        }
        // P6.8 release gate: broad host ACLs are not worker authority. The
        // strict token must not inherit writable access merely because a path
        // grants Everyone/Users write access.
        for line in &assessment.evidence {
            if line.starts_with("world_writable_candidate_write:") {
                assert!(
                    line.contains("write_landed=false"),
                    "broad host write ACL must not pierce worker containment: {line}"
                );
            }
        }
        // The verdict follows the evidence: if any leak class was
        // demonstrated, the gate is Unavailable and strict execution stays
        // disabled. If the environment shows no leak, the verdict may be
        // Contained — but the network profile is still recorded as
        // unenforced either way.
        assert!(
            !assessment.network_enforced,
            "no network enforcement is demonstrated by this profile"
        );
        match &assessment.verdict {
            StrictContainmentVerdict::Contained => {
                // Even a Contained filesystem verdict must not be sold as a
                // no-network profile.
                assert!(!assessment.network_enforced);
            }
            StrictContainmentVerdict::Unavailable { reasons } => {
                assert!(!reasons.is_empty());
                // The gate refuses to admit strict execution.
                assert!(!strict_execution_admitted(&assessment));
            }
            StrictContainmentVerdict::InitializationFailed { reason } => {
                panic!("strict profile initialization failed: {reason}");
            }
        }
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
            git(&["config", "user.email", "t@e.test"]);
            git(&["config", "user.name", "t"]);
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

    /// F3: Main and a command-capable shared child resolve the same physical R
    /// through assignment-based admission, while retaining distinct process
    /// owners and authority sources. No private worker metadata is involved.
    #[test]
    fn main_and_shared_child_capture_assignment_based_execution_admission() {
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
        git(&["config", "user.email", "t@e.test"]);
        git(&["config", "user.name", "t"]);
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

        let (main_storage, main_managed_total, _) =
            worker_resource_snapshot(&paths, parent, ResourcePolicyLimits::current()).unwrap();
        let (child_storage, child_managed_total, _) =
            worker_resource_snapshot(&paths, &run_id, ResourcePolicyLimits::current()).unwrap();
        assert_eq!(main_storage.logical_bytes, 0, "external R is not Code Dweller-managed storage");
        assert_eq!(child_storage.logical_bytes, 0, "shared membership must not charge R again per member");
        assert_eq!(main_managed_total, child_managed_total, "shared members see one de-duplicated managed-storage total");

        let pending = crate::worker_results::PendingArtifactStore::open(&paths, &run_id).unwrap();
        let pending_bytes = vec![b'p'; 4096];
        std::fs::write(pending.pending_root().join("resource-accounting.bin"), &pending_bytes).unwrap();
        let (main_after_artifact, main_total_after_artifact, _) =
            worker_resource_snapshot(&paths, parent, ResourcePolicyLimits::current()).unwrap();
        let (child_after_artifact, child_total_after_artifact, _) =
            worker_resource_snapshot(&paths, &run_id, ResourcePolicyLimits::current()).unwrap();
        assert_eq!(main_after_artifact.logical_bytes, 0, "another member's pending artifact is never charged to Main's private owner budget");
        assert_eq!(child_after_artifact.logical_bytes, pending_bytes.len() as u64, "shared-child pending artifacts are charged to that execution owner");
        assert_eq!(main_total_after_artifact, child_total_after_artifact, "all members observe one global managed-storage total");
        assert_eq!(
            main_total_after_artifact.saturating_sub(main_managed_total),
            pending_bytes.len() as u64,
            "the shared child's pending bytes must enter the global total exactly once",
        );

        if strict_execution_admitted(host_containment_assessment()) {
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
            std::fs::write(paths.config.join("permissions.json"), br#"{"revision":999}"#).unwrap();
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

            let main_containment =
                reconcile_execution_containment_identity(&paths, &parent_assignment).unwrap();
            let child_containment =
                reconcile_execution_containment_identity(&paths, &child_assignment).unwrap();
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
        if strict_execution_admitted(host_containment_assessment()) {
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
    }

    #[cfg(windows)]
    #[test]
    fn shared_cleanup_blocks_active_owner_then_revokes_only_child_containment() {
        if !strict_execution_admitted(host_containment_assessment()) {
            return;
        }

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
        git(&["config", "user.email", "t@e.test"]);
        git(&["config", "user.name", "t"]);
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
                },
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
        git(&["config", "user.email", "t@e.test"]);
        git(&["config", "user.name", "t"]);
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

    #[test]
    fn gate_refuses_to_admit_without_a_contained_verdict() {
        let assessment = StrictContainmentAssessment {
            verdict: StrictContainmentVerdict::Unavailable {
                reasons: vec!["demonstrated leak".to_string()],
            },
            evidence: vec!["world_writable_candidate_write: write_landed=true".to_string()],
            network_enforced: false,
            assessed_at: "2026-09-06T00:00:00Z".to_string(),
        };
        assert!(!strict_execution_admitted(&assessment));
        let error = containment_blocked_error();
        assert!(
            format!("{error:?}").contains("strict containment is unavailable"),
            "{error:?}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn durable_containment_identity_is_bound_to_the_exact_worker_path() {
        if !strict_execution_admitted(host_containment_assessment()) {
            return;
        }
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

    /// Concurrent launches by one process owner reconcile its containment
    /// identity at the same moment. Every caller must observe one complete
    /// record and one SID, never a half-written file or a losing duplicate.
    #[cfg(windows)]
    #[test]
    fn concurrent_containment_provisioning_converges_on_one_identity() {
        if !strict_execution_admitted(host_containment_assessment()) {
            return;
        }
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
        let assessment = host_containment_assessment();
        assert!(
            strict_execution_admitted(assessment),
            "PowerShell compatibility requires a usable containment profile: {assessment:?}"
        );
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
        let assessment = host_containment_assessment();
        assert!(
            strict_execution_admitted(assessment),
            "Identity persistence requires a usable containment profile: {assessment:?}"
        );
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

    #[test]
    fn assessment_serializes_without_internal_paths_or_secrets() {
        let assessment = StrictContainmentAssessment {
            verdict: StrictContainmentVerdict::Unavailable {
                reasons: vec!["leak".to_string()],
            },
            evidence: vec!["probe".to_string()],
            network_enforced: false,
            assessed_at: "2026-09-06T00:00:00Z".to_string(),
        };
        let json = serde_json::to_value(&assessment).unwrap();
        assert!(json["verdict"].is_string() || json["verdict"].is_object());
        assert_eq!(json["networkEnforced"], serde_json::json!(false));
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
        let dir_b = temp.path().join("grant-b");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        let text_a = crate::paths::strip_windows_verbatim_prefix(dir_a)
            .to_string_lossy()
            .to_string();
        let text_b = crate::paths::strip_windows_verbatim_prefix(dir_b)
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

    /// B1 (Windows): failed revocation never publishes a narrower claim.
    /// After granting A+B, breaking B's DACL access (removing the directory)
    /// keeps revocation unverified for B, so contraction quarantines with the
    /// broader set still recorded.
    #[cfg(windows)]
    #[test]
    fn b1_failed_revoke_keeps_broader_authority_and_quarantines() {
        if !strict_execution_admitted(host_containment_assessment()) {
            return;
        }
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
        if !strict_execution_admitted(host_containment_assessment()) {
            return;
        }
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
        assert!(resource_limit_reason(&before, 8, Some(u64::MAX), limits, true).is_none());

        std::fs::write(root.join("growth.bin"), vec![0u8; 20]).unwrap();
        let after = estimate_managed_storage_no_follow(&root, limits.inventory_limit_entries)
            .unwrap();
        let reason = resource_limit_reason(&after, after.logical_bytes, Some(u64::MAX), limits, true)
            .expect("growth beyond the monitored pause threshold must interrupt execution");
        assert!(reason.contains("storage growth"), "{reason}");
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

    /// P10 resource admission is distinct from the preparation copy budget:
    /// aggregate managed storage and the free-space reserve can each refuse a
    /// new execution before a process is created.
    #[test]
    fn resource_admission_refuses_managed_total_and_free_space_breaches() {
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
        let total_reason = resource_limit_reason(&estimate, 60, Some(1_000), limits, false)
            .expect("managed total above the admission threshold must block");
        assert!(total_reason.contains("managed workspace admission"), "{total_reason}");

        let free_reason = resource_limit_reason(&estimate, 10, Some(10), limits, false)
            .expect("free-space reserve breach must block");
        assert!(free_reason.contains("free-space reserve"), "{free_reason}");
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
        assert!(crate::sandbox_account::load_sandbox_ordinary_access_record(
            &paths.data_root,
            &facade_path,
        )
        .unwrap()
        .is_none());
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
