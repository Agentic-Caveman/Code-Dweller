//! WS-0: Code Dweller's implementation of the Flint host boundary.
//!
//! Flint core describes effects; this adapter authorizes and performs them
//! with Code Dweller's own machinery: `path_safety` for containment identity,
//! the restricted-token subprocess lane for spawning, and the execution
//! stream's window for airlock grant cards. Code Dweller depends on Flint —
//! never the reverse.

use crate::flint::host::{
    disk_space_standalone, CapabilityRequest, FlintHost, FlintOutputSink, HostSpawnOutput,
};
use crate::flint::io::FlintBoundFile;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauri::Emitter;

impl CodeDwellerFlintHost {
    /// The open workspace, when there is one. Flint also runs with no project
    /// selected, and a write then has no diff view to appear in.
    fn workspace(&self) -> Option<(crate::paths::CodeDwellerPaths, PathBuf)> {
        use tauri::Manager;
        // Only a workspace the operator actually chose. Falling back to the
        // source root would file a script's scratch writes as edits to Code
        // Dweller itself.
        //
        // Scoped to the owning session like every other root lookup: resolving
        // globally meant a script run from one session recorded its edits
        // against whichever project another session happened to have picked.
        let paths = self.app.try_state::<crate::paths::CodeDwellerPaths>()?;
        let session_id = self.session_id.as_deref();
        if !crate::code_mode::app_has_chosen_root_for_session(&self.app, &paths, session_id) {
            return None;
        }
        // An untrustworthy workspace assignment yields no recording workspace
        // rather than a substituted root (plan §11, F1).
        let root = crate::code_mode::active_workspace_root(&self.app, &paths, session_id).ok()?;
        Some((paths.inner().clone(), root))
    }

    /// Coordinate Flint filesystem mutations with every other harness-owned
    /// writer of the same workspace (four-mode plan §4.4, F2). The lease is
    /// keyed by the session's workspace mutation domain, so Main, shared
    /// children, and private workers contend on the same coordinator instead
    /// of only isolated workers being serialized.
    fn workspace_mutation_lease(
        &self,
    ) -> std::io::Result<Option<crate::worker_workspace::WorkspaceMutationLease>> {
        use tauri::Manager;
        let Some(session_id) = self.session_id.as_deref() else {
            return Ok(None);
        };
        let Some(paths) = self.app.try_state::<crate::paths::CodeDwellerPaths>() else {
            return Err(std::io::Error::other(
                "workspace paths state is unavailable for Flint mutation",
            ));
        };
        match crate::worker_workspace::workspace_mutation_domain_for_session(
            &self.app,
            paths.inner(),
            session_id,
        ) {
            Ok(Some(domain)) => Ok(Some(
                crate::worker_workspace::acquire_workspace_mutation_lease_for_domain(&domain),
            )),
            Ok(None) => Ok(None),
            Err(error) => Err(std::io::Error::other(format!(
                "workspace mutation authority is unavailable: {error}"
            ))),
        }
    }

    fn begin_source_mutation_epoch(
        &self,
    ) -> Result<crate::workspace_assignment::WorkspaceSourceMutationEpoch, String> {
        use tauri::Manager;
        let session_id = self
            .session_id
            .as_deref()
            .ok_or_else(|| "execution owner is unavailable for source mutation claim".to_string())?;
        let paths = self
            .app
            .try_state::<crate::paths::CodeDwellerPaths>()
            .ok_or_else(|| "workspace paths state is unavailable for source mutation claim".to_string())?;
        crate::workspace_assignment::begin_source_mutation_epoch_for_owner(
            paths.inner(),
            session_id,
        )
        .map_err(|error| format!("begin workspace source mutation epoch: {error:?}"))
    }

    fn identity_is_within(&self, root: &Path, target_identity: &str) -> bool {
        crate::path_safety::is_within(
            target_identity,
            &crate::path_safety::resolve_for_containment(root),
        )
    }

    /// The bookkeeping every recorded edit owes, in the same order the editor
    /// does it: validation evidence for this file is void, a task that claimed
    /// this file as verified no longer is, and the change becomes visible.
    fn record_mutation(
        &self,
        paths: &crate::paths::CodeDwellerPaths,
        root: &Path,
        path: &Path,
        reason: &str,
    ) {
        let _ = crate::tool_loop::invalidate_validation_after_mutation(paths, root, reason);
        let relative = path.strip_prefix(root).unwrap_or(path).to_string_lossy().to_string();
        let _ = self.app.emit(
            "codeModeDiffApplied",
            serde_json::json!({
                "path": relative,
                "source": reason,
            }),
        );
    }

    fn commit_bound_remove(
        &self,
        target: &mut FlintBoundFile,
        recursive: bool,
    ) -> std::io::Result<()> {
        let workspace = self.workspace();
        let journal_workspace = workspace
            .as_ref()
            .filter(|(_, root)| self.identity_is_within(root, target.identity()));
        if let Some((paths, _)) = journal_workspace {
            crate::tool_loop::commit_bound_file_remove(
                &paths.cache.join("tool-loop").join("transactions"),
                target,
                recursive,
            )
            .map_err(crate::tool_loop::BoundFilesystemCommitError::into_io_error)?;
        } else if recursive {
            target.remove_tree_bound()?;
        } else {
            target.remove_bound()?;
        }
        Ok(())
    }
}

/// Tauri event carrying an airlock capability request to the grant card.
pub const FLINT_CAPABILITY_REQUEST_EVENT: &str = "flint-capability-request";

#[derive(Debug, Clone)]
pub(crate) struct FlintWorkerExecutionAuthority {
    pub route: crate::worker_execution::WorkerExecutionRoute,
    pub permission_fingerprint: String,
    pub command_fingerprint: String,
    pub background_handle: Option<String>,
}

pub struct CodeDwellerFlintHost {
    app: tauri::AppHandle,
    /// The session whose workspace this host writes into. `None` only for
    /// capability-manifest work, which touches the config directory rather than
    /// a project.
    session_id: Option<String>,
    worker_execution: Option<FlintWorkerExecutionAuthority>,
}

impl CodeDwellerFlintHost {
    pub fn new(app: tauri::AppHandle, session_id: Option<String>) -> Self {
        Self {
            app,
            session_id,
            worker_execution: None,
        }
    }

    pub(crate) fn new_with_worker_execution(
        app: tauri::AppHandle,
        session_id: Option<String>,
        worker_execution: FlintWorkerExecutionAuthority,
    ) -> Self {
        Self {
            app,
            session_id,
            worker_execution: Some(worker_execution),
        }
    }

    /// A host for capability-manifest maintenance, which has no workspace.
    pub fn for_manifest(app: tauri::AppHandle) -> Self {
        Self::new(app, None)
    }
}

pub(crate) fn spawn_assigned_external_program(
    paths: &crate::paths::CodeDwellerPaths,
    session_id: &str,
    authority: &FlintWorkerExecutionAuthority,
    program: PathBuf,
    expected_sha256: &str,
    args: Vec<String>,
    cwd: PathBuf,
    envs: Vec<(String, String)>,
    stdin: Box<dyn Read + Send>,
    timeout: Option<std::time::Duration>,
    upstream_cancel: Option<crate::agent_subprocess::CancelCheck>,
    sink: Option<crate::agent_subprocess::OutputSink>,
) -> Result<crate::agent_subprocess::AgentSubprocessOutput, String> {
    let lifecycle_cancel = crate::worker_execution::worker_lifecycle_cancel_check(
        paths.clone(),
        session_id.to_string(),
    );
    let assigned_cancel: crate::agent_subprocess::CancelCheck = Arc::new(move || {
        lifecycle_cancel()
            || upstream_cancel
                .as_ref()
                .is_some_and(|cancel| cancel())
    });
    let resource_monitor = crate::worker_execution::WorkerResourceMonitor::new(
        paths.clone(),
        session_id.to_string(),
        Some(assigned_cancel),
    )?;
    let worker_cancel = resource_monitor.cancel_check();
    let launch = crate::worker_execution::prepare_worker_execution_launch_with_cancel(
        paths,
        session_id,
        authority.route,
        &authority.permission_fingerprint,
        &authority.command_fingerprint,
        Some(worker_cancel.clone()),
    )?
    .ok_or_else(|| {
        "execution_assignment_unavailable: assigned Flint execution produced no strict launch"
            .to_string()
    })?;
    let owner_id = launch.owner_id.clone();
    let mutation_domain = crate::worker_workspace::workspace_mutation_domain_for_session_without_fallback(
        paths,
        session_id,
    )?
    .ok_or_else(|| "assigned execution owner has no workspace mutation domain".to_string())?;
    let mutation_lease = match crate::worker_workspace::acquire_workspace_mutation_lease_for_domain_with_cancel(
        &mutation_domain,
        Some(worker_cancel.clone()),
    ) {
        Ok(lease) => lease,
        Err(error) => {
            crate::worker_execution::finalize_execution_owner(
                paths,
                &owner_id,
                launch.owner_revision,
                crate::worker_execution::ExecutionFinalizationKind::CancelledBeforeLaunch,
                &format!("execution mutation-domain wait ended before launch: {error}"),
            )?;
            return Err(error);
        }
    };
    if let Err(error) = crate::worker_execution::revalidate_launching_execution(
        paths,
        &owner_id,
        &authority.permission_fingerprint,
        &authority.command_fingerprint,
    ) {
        crate::worker_execution::finalize_execution_owner(
            paths,
            &owner_id,
            launch.owner_revision,
            crate::worker_execution::ExecutionFinalizationKind::RejectedBeforeLaunch,
            &format!("execution permit became stale after mutation-domain wait: {error}"),
        )?;
        return Err(error);
    }
    let launch_sink = if let Some(background_handle) = authority.background_handle.clone() {
        crate::worker_execution::background_execution_launch_identity_sink(
            paths.clone(),
            launch.owner_id.clone(),
            launch.owner_revision,
            background_handle,
        )
    } else {
        crate::worker_execution::execution_launch_identity_sink(
            paths.clone(),
            launch.owner_id.clone(),
            launch.owner_revision,
        )
    };
    // Canonical dedicated-user backend (F3 production route): provision the
    // installation sandbox account, load the DPAPI credential, and launch
    // under the proven restricted token. No silent fallback: ANY
    // provisioning/logon/token failure finalizes RejectedBeforeLaunch and
    // refuses, never downgrades to the real-user strict token.
    #[cfg(windows)]
    let dedicated_user = match provision_dedicated_user_for_launch(paths, session_id, &owner_id, launch.owner_revision) {
        Ok(launch) => launch,
        Err(error) => {
            drop(mutation_lease);
            let _ = resource_monitor.resource_interruption_reason();
            crate::worker_execution::finalize_execution_owner(
                paths,
                &owner_id,
                launch.owner_revision,
                crate::worker_execution::ExecutionFinalizationKind::RejectedBeforeLaunch,
                &format!("dedicated-user backend unavailable: {error}"),
            )?;
            return Err(format!("dedicated-user backend unavailable: {error}"));
        }
    };
    #[cfg(not(windows))]
    let dedicated_user: Option<crate::agent_subprocess::windows::DedicatedUserLaunch> = None;
    // Final authoritative revalidation immediately before target resume
    // setup: the permit captured before the queue wait + mutation wait must
    // still match current authority (backend revision, fingerprints,
    // assignment). A stale-permit window opened by provisioning/logon time
    // fails closed here.
    if let Err(error) = crate::worker_execution::revalidate_launching_execution(
        paths,
        &owner_id,
        &authority.permission_fingerprint,
        &authority.command_fingerprint,
    ) {
        crate::worker_execution::finalize_execution_owner(
            paths,
            &owner_id,
            launch.owner_revision,
            crate::worker_execution::ExecutionFinalizationKind::RejectedBeforeLaunch,
            &format!("execution permit became stale during dedicated-user provisioning/logon: {error}"),
        )?;
        return Err(error);
    }
    // Per-execution runtime facade (design §10): disposable TEMP, facade
    // HOME/AppData, workspace-owned caches. The facade wins over every
    // caller env for routed keys — the sandbox never sees the real-user
    // profile. Facade setup failure fails the launch closed (no fallback
    // to real-user runtime paths). The facade is removed after spawn
    // returns; leftovers from crashes are reaped at startup.
    let facade = match crate::runtime_facade::create_execution_facade(&paths.data_root, &owner_id) {
        Ok(facade) => facade,
        Err(error) => {
            crate::worker_execution::finalize_execution_owner(
                paths,
                &owner_id,
                launch.owner_revision,
                crate::worker_execution::ExecutionFinalizationKind::RejectedBeforeLaunch,
                &format!("runtime facade unavailable: {error}"),
            )?;
            return Err(format!("runtime facade unavailable: {error}"));
        }
    };
    #[cfg(windows)]
    let facade_access = match dedicated_user.as_ref() {
        Some(dedicated) => match grant_runtime_facade_access(
            paths,
            session_id,
            &launch,
            dedicated,
            &facade,
        ) {
            Ok(lease) => lease,
            Err(error) => {
                let facade_cleanup = crate::runtime_facade::remove_execution_facade(&facade);
                let evidence = match facade_cleanup {
                    Ok(()) => format!("runtime facade authority unavailable: {error}"),
                    Err(cleanup_error) => format!(
                        "runtime facade authority unavailable: {error}; facade cleanup also failed: {cleanup_error}"
                    ),
                };
                crate::worker_execution::finalize_execution_owner(
                    paths,
                    &owner_id,
                    launch.owner_revision,
                    crate::worker_execution::ExecutionFinalizationKind::RejectedBeforeLaunch,
                    &evidence,
                )?;
                return Err(evidence);
            }
        },
        None => {
            let _ = crate::runtime_facade::remove_execution_facade(&facade);
            crate::worker_execution::finalize_execution_owner(
                paths,
                &owner_id,
                launch.owner_revision,
                crate::worker_execution::ExecutionFinalizationKind::RejectedBeforeLaunch,
                "dedicated-user runtime facade authority was requested without a dedicated user",
            )?;
            return Err(
                "dedicated-user runtime facade authority was requested without a dedicated user"
                    .to_string(),
            );
        }
    };
    #[cfg(not(windows))]
    let facade_access: Option<()> = None;

    // ACL projection is part of launch authority setup. Revalidate once more
    // after the checked workspace/facade mutations and before source epoch
    // opening so a permission/assignment/backend change during that window
    // can never ride an otherwise valid dedicated-user launch.
    if let Err(error) = crate::worker_execution::revalidate_launching_execution(
        paths,
        &owner_id,
        &authority.permission_fingerprint,
        &authority.command_fingerprint,
    ) {
        #[cfg(windows)]
        let access_cleanup = release_runtime_facade_access(paths, facade_access);
        #[cfg(not(windows))]
        let access_cleanup: Result<(), String> = Ok(());
        let facade_cleanup = crate::runtime_facade::remove_execution_facade(&facade);
        let evidence = format!(
            "execution permit became stale during runtime facade authority setup: {error}; accessCleanup={access_cleanup:?}; facadeCleanup={facade_cleanup:?}"
        );
        crate::worker_execution::finalize_execution_owner(
            paths,
            &owner_id,
            launch.owner_revision,
            crate::worker_execution::ExecutionFinalizationKind::RejectedBeforeLaunch,
            &evidence,
        )?;
        return Err(evidence);
    }
    let envs = crate::runtime_facade::apply_facade_env(envs, &facade);
    #[cfg(windows)]
    let envs = match crate::sandbox_account::apply_sandbox_shared_toolchain_env(
        &paths.data_root,
        envs,
    ) {
        Ok(envs) => envs,
        Err(error) => {
            let access_cleanup = release_runtime_facade_access(paths, facade_access);
            let facade_cleanup = crate::runtime_facade::remove_execution_facade(&facade);
            let evidence = format!(
                "shared toolchain environment projection failed: {error}; accessCleanup={access_cleanup:?}; facadeCleanup={facade_cleanup:?}"
            );
            crate::worker_execution::finalize_execution_owner(
                paths,
                &owner_id,
                launch.owner_revision,
                crate::worker_execution::ExecutionFinalizationKind::RejectedBeforeLaunch,
                &evidence,
            )?;
            return Err(evidence);
        }
    };
    // The authoritative owner/permit/assignment binding the dedicated-user
    // runner must prove. Built from the durable execution owner + its permit
    // (both revalidated above); `RunnerAuthorityBinding::new` refuses
    // placeholders, so the runner handshake can only ever prove real
    // execution authority.
    let runner_authority = match launch.runner_authority_binding() {
        Ok(binding) => binding,
        Err(error) => {
            #[cfg(windows)]
            let access_cleanup = release_runtime_facade_access(paths, facade_access);
            #[cfg(not(windows))]
            let access_cleanup: Result<(), String> = Ok(());
            let facade_cleanup = crate::runtime_facade::remove_execution_facade(&facade);
            let evidence = format!(
                "dedicated runner authority binding is not real authority: {error}; accessCleanup={access_cleanup:?}; facadeCleanup={facade_cleanup:?}"
            );
            crate::worker_execution::finalize_execution_owner(
                paths,
                &owner_id,
                launch.owner_revision,
                crate::worker_execution::ExecutionFinalizationKind::RejectedBeforeLaunch,
                &evidence,
            )?;
            return Err(evidence);
        }
    };
    // The source epoch must begin only AFTER the last permit revalidation.
    // Opening it advances sourceMutationRevision by design; doing that before
    // the final revalidation makes this launch invalidate its own permit.
    // The mutation-domain lease is already held, so no other harness writer
    // can change the source candidate between this point and process spawn.
    // A competing permit captured while this epoch is open will observe the
    // opening revision and then be invalidated by the closing bump, which is
    // the intended queued-writer race protection.
    let mut source_mutation_epoch =
        match crate::workspace_assignment::begin_source_mutation_epoch_for_owner(paths, session_id) {
            Ok(epoch) => epoch,
            Err(error) => {
                #[cfg(windows)]
                let access_cleanup = release_runtime_facade_access(paths, facade_access);
                #[cfg(not(windows))]
                let access_cleanup: Result<(), String> = Ok(());
                let facade_cleanup = crate::runtime_facade::remove_execution_facade(&facade);
                crate::worker_execution::finalize_execution_owner(
                    paths,
                    &owner_id,
                    launch.owner_revision,
                    crate::worker_execution::ExecutionFinalizationKind::RejectedBeforeLaunch,
                    &format!(
                        "source mutation epoch could not be opened before launch: {error:?}; accessCleanup={access_cleanup:?}; facadeCleanup={facade_cleanup:?}"
                    ),
                )?;
                return Err(format!("begin workspace source mutation epoch: {error:?}"));
            }
        };
    let pre_resume_authority_check = pre_resume_authority_check(
        paths,
        &owner_id,
        &authority.permission_fingerprint,
        &authority.command_fingerprint,
        source_mutation_epoch.opened_revision(),
    );
    let result = crate::agent_subprocess::spawn_agent_program_strict_blocking_with_sink_identity_and_dedicated_user(
        program,
        args,
        cwd,
        envs,
        stdin,
        timeout,
        Some(expected_sha256),
        &launch.workspace_sid,
        Some(launch.job_object_identity),
        Some(launch_sink),
        sink,
        Some(worker_cancel),
        dedicated_user,
        Some(runner_authority),
        Some(pre_resume_authority_check),
    );
    #[cfg(windows)]
    if let Err(error) = release_runtime_facade_access(paths, facade_access) {
        let evidence = format!(
            "runtime facade authority cleanup deferred with facade retained for recovery: {error}"
        );
        let _ = crate::worker_execution::finalize_worker_execution_after_spawn(
            paths,
            &owner_id,
            &evidence,
        );
        return Err(evidence);
    }
    if let Err(error) = crate::runtime_facade::remove_execution_facade(&facade) {
        // Post-spawn cleanup failure is durable evidence, not a launch
        // failure: the process already reached terminal state under full
        // containment. Record it in the finalization evidence.
        let evidence = format!("facade cleanup deferred for startup reap: {error}");
        let _ = crate::worker_execution::finalize_worker_execution_after_spawn(paths, &owner_id, &evidence);
        return Err(format!("runtime facade cleanup deferred: {error}"));
    }
    let close_epoch_error = source_mutation_epoch.close().err();
    drop(mutation_lease);
    let resource_interruption = resource_monitor.resource_interruption_reason();
    let evidence = match &result {
        Ok(output) => format!(
            "verified Flint worker process reached terminal state (exit={:?}, nativeExit={:?}, resourceInterruption={:?}, sourceEpochClose={:?})",
            output.exit_code, output.native_exit_code, resource_interruption, close_epoch_error
        ),
        Err(error) => format!(
            "verified Flint worker launch/process failed and its owned tree was terminated: {error}; resourceInterruption={resource_interruption:?}; sourceEpochClose={close_epoch_error:?}"
        ),
    };
    crate::worker_execution::finalize_worker_execution_after_spawn(paths, &owner_id, &evidence)?;
    if let Some(error) = close_epoch_error {
        return Err(format!(
            "source mutation epoch could not be closed after process termination: {error:?}"
        ));
    }
    if let Some(reason) = resource_interruption {
        return Err(format!(
            "{} {reason}",
            crate::worker_execution::WORKER_RESOURCE_INTERRUPTED_PREFIX
        ));
    }
    result.map_err(|error| error.to_string())
}

/// Provision the installation sandbox account and build the
/// authenticated `DedicatedUserLaunch` for the canonical route.
/// Windows-only; callers gate on `#[cfg(windows)]`.
#[cfg(windows)]
pub(crate) fn provision_dedicated_user_for_launch(
    paths: &crate::paths::CodeDwellerPaths,
    session_id: &str,
    owner_id: &str,
    owner_revision: u32,
) -> Result<Option<crate::agent_subprocess::windows::DedicatedUserLaunch>, String> {
    // Gating: the canonical route requires an authoritative assignment
    // (already proven by prepare/revalidate above); re-resolve here so a
    // session-deletion race between revalidation and provisioning fails
    // closed instead of provisioning for a dead owner.
    let assignment = crate::workspace_assignment::resolve_execution_assignment(paths, session_id)
        .map_err(|error| format!("dedicated-user provisioning needs authoritative assignment: {error:?}"))?;
    if assignment.backend_policy_revision
        != crate::sandbox_account::DEDICATED_USER_BACKEND_POLICY_REVISION
    {
        return Err(format!(
            "dedicated-user provisioning refuses unknown backend policy revision {}",
            assignment.backend_policy_revision
        ));
    }
    let (_record, credential) =
        crate::sandbox_account::ensure_provisioned_for_canonical_launch(&paths.data_root)
            .map_err(|error| format!("dedicated-user provisioning failed: {error}"))?;
    // Bind the launch to the durable record SID at construction: the runner
    // logon + token layers re-verify TokenUser against this SID, so a
    // record/logon skew fails closed at two independent layers.
    let record = crate::sandbox_account::load_sandbox_record(&paths.data_root)
        .map_err(|error| format!("dedicated-user record reload failed: {error}"))?
        .ok_or_else(|| "dedicated-user record vanished after provisioning".to_string())?;
    if record.account_sid.trim().is_empty() {
        return Err("dedicated-user record has no account SID after provisioning".to_string());
    }
    // The stable sandbox account is shared across workspaces. Because the
    // restricted token necessarily carries Everyone as a restricting SID for
    // Windows device compatibility, a later Everyone-write ACE on ANY held
    // workspace would pierce isolation even when this launch targets a
    // different workspace. Re-prove the complete durable ordinary-access set
    // before acquiring/reusing this assignment's roots.
    crate::sandbox_account::revalidate_all_sandbox_ordinary_access_for_launch(
        &paths.data_root,
        &record,
    )
    .map_err(|error| {
        format!("dedicated-user held ordinary-access validation failed: {error}")
    })?;
    // WRITE_RESTRICTED performs the ordinary account access check before the
    // workspace capability SID can satisfy the restricting side. The stable
    // sandbox account therefore needs ordinary access to every authoritative
    // writable workspace root, while durable holder ownership keeps Main and
    // shared children from revoking one another's access. The helper also
    // fails closed if an explicit/inherited Everyone write ACE would make the
    // remaining compatibility restricting SID a cross-workspace writer.
    let authorization =
        crate::workspace_assignment::WorkspaceGrantAuthorization::from_assignment(&assignment)
            .map_err(|error| format!("dedicated-user ordinary-access authorization unavailable: {error:?}"))?;
    let holder = crate::sandbox_account::SandboxOrdinaryAccessHolder::workspace(
        session_id,
        &assignment.workspace.workspace_id,
        &assignment.workspace.incarnation,
    );
    for root in authorization.grantable_roots() {
        crate::sandbox_account::acquire_sandbox_ordinary_access(
            paths,
            &record.account_sid,
            record.account_generation,
            &holder,
            root,
            &authorization,
        )
        .map_err(|error| format!("dedicated-user workspace ordinary access unavailable: {error}"))?;
    }
    let _ = (owner_id, owner_revision);
    crate::agent_subprocess::windows::DedicatedUserLaunch::new(
        record.account_name.clone(),
        record.account_sid.clone(),
        credential.password_utf16(),
    )
    .map(Some)
}

/// Build the final current-authority proof executed by the Windows host while
/// the target is suspended and immediately before `ResumeThread`. Acquiring
/// the permission launch guard first freezes standing-permission authority
/// until the target has actually crossed the resume boundary.
pub(crate) fn pre_resume_authority_check(
    paths: &crate::paths::CodeDwellerPaths,
    owner_id: &str,
    permission_fingerprint: &str,
    command_fingerprint: &str,
    opened_source_revision: u64,
) -> crate::agent_subprocess::PreResumeAuthorityCheck {
    let paths = paths.clone();
    let owner_id = owner_id.to_string();
    let permission_fingerprint = permission_fingerprint.to_string();
    let command_fingerprint = command_fingerprint.to_string();
    std::sync::Arc::new(move || {
        let guard = crate::permissions::acquire_execution_permission_launch_guard()?;
        crate::worker_execution::revalidate_owned_execution_before_resume(
            &paths,
            &owner_id,
            &permission_fingerprint,
            &command_fingerprint,
            opened_source_revision,
        )?;
        #[cfg(windows)]
        {
            let record = crate::sandbox_account::load_sandbox_record(&paths.data_root)
                .map_err(|error| format!("pre-resume sandbox account record unavailable: {error}"))?
                .ok_or_else(|| {
                    "pre-resume sandbox account record vanished after provisioning".to_string()
                })?;
            crate::sandbox_account::revalidate_all_sandbox_ordinary_access_for_launch(
                &paths.data_root,
                &record,
            )?;
        }
        Ok(guard)
    })
}

#[cfg(windows)]
pub(crate) struct RuntimeFacadeAccessLease {
    account_sid: String,
    holder: crate::sandbox_account::SandboxOrdinaryAccessHolder,
    path: String,
    workspace_sid: String,
}

#[cfg(windows)]
pub(crate) fn grant_runtime_facade_access(
    paths: &crate::paths::CodeDwellerPaths,
    session_id: &str,
    launch: &crate::worker_execution::PreparedWorkerExecutionLaunch,
    dedicated_user: &crate::agent_subprocess::windows::DedicatedUserLaunch,
    facade: &crate::runtime_facade::ExecutionRuntimeFacade,
) -> Result<RuntimeFacadeAccessLease, String> {
    let record = crate::sandbox_account::load_sandbox_record(&paths.data_root)
        .map_err(|error| format!("runtime facade sandbox record unavailable: {error}"))?
        .ok_or_else(|| "runtime facade sandbox record vanished before launch".to_string())?;
    if record.account_sid != dedicated_user.account_sid {
        return Err(
            "runtime facade sandbox account identity changed after launch provisioning"
                .to_string(),
        );
    }
    let facade_path = crate::paths::strip_windows_verbatim_prefix(facade.execution_dir.clone())
        .to_string_lossy()
        .to_string();
    let authorization =
        crate::workspace_assignment::WorkspaceGrantAuthorization::for_owned_or_disposable_state(
            session_id,
            std::slice::from_ref(&facade_path),
        )
        .map_err(|error| format!("runtime facade grant authorization unavailable: {error}"))?;
    let holder = crate::sandbox_account::SandboxOrdinaryAccessHolder::workspace(
        &launch.owner_id,
        &launch.workspace_id,
        &launch.workspace_incarnation,
    );
    crate::sandbox_account::acquire_sandbox_ordinary_access(
        paths,
        &record.account_sid,
        record.account_generation,
        &holder,
        &facade_path,
        &authorization,
    )
    .map_err(|error| format!("runtime facade ordinary access unavailable: {error}"))?;

    let capability_report = crate::agent_subprocess::apply_worker_workspace_grants_checked(
        &launch.workspace_sid,
        std::slice::from_ref(&facade_path),
        &authorization,
    )
    .map_err(|error| {
        let rollback = crate::sandbox_account::release_sandbox_ordinary_access(
            &paths.data_root,
            &record.account_sid,
            &holder,
            &facade_path,
        );
        match rollback {
            Ok(()) => format!("runtime facade capability grant failed: {error}"),
            Err(rollback_error) => format!(
                "runtime facade capability grant failed: {error}; ordinary-access rollback also failed: {rollback_error}"
            ),
        }
    })?;
    if !capability_report.failures.is_empty() {
        let details = capability_report
            .failures
            .iter()
            .map(|failure| format!("{}: {}", failure.path, failure.detail))
            .collect::<Vec<_>>()
            .join("; ");
        let rollback = crate::sandbox_account::release_sandbox_ordinary_access(
            &paths.data_root,
            &record.account_sid,
            &holder,
            &facade_path,
        );
        return Err(match rollback {
            Ok(()) => format!("runtime facade capability grant unverified: {details}"),
            Err(rollback_error) => format!(
                "runtime facade capability grant unverified: {details}; ordinary-access rollback also failed: {rollback_error}"
            ),
        });
    }

    Ok(RuntimeFacadeAccessLease {
        account_sid: record.account_sid,
        holder,
        path: facade_path,
        workspace_sid: launch.workspace_sid.clone(),
    })
}

#[cfg(windows)]
pub(crate) fn release_runtime_facade_access(
    paths: &crate::paths::CodeDwellerPaths,
    lease: RuntimeFacadeAccessLease,
) -> Result<(), String> {
    let capability = crate::agent_subprocess::revoke_worker_workspace_grants_checked(
        &lease.workspace_sid,
        std::slice::from_ref(&lease.path),
    )?;
    if !capability.failures.is_empty() {
        let details = capability
            .failures
            .iter()
            .map(|failure| format!("{}: {}", failure.path, failure.detail))
            .collect::<Vec<_>>()
            .join("; ");
        return Err(format!(
            "runtime facade capability revocation unverified: {details}"
        ));
    }
    crate::sandbox_account::release_sandbox_ordinary_access(
        &paths.data_root,
        &lease.account_sid,
        &lease.holder,
        &lease.path,
    )
    .map_err(|error| format!("runtime facade ordinary-access release failed: {error}"))
}

impl FlintHost for CodeDwellerFlintHost {
    fn path_identity(&self, path: &Path) -> String {
        crate::path_safety::resolve_for_containment(path)
    }

    fn normalize_path(&self, raw: &str) -> String {
        crate::path_safety::normalize(raw)
    }

    fn identity_within(&self, target: &str, root: &str) -> bool {
        crate::path_safety::is_within(target, root)
    }

    fn find_executable_on_path(&self, command: &str) -> Option<PathBuf> {
        let effective_path = crate::mcp::effective_path();
        let io = crate::flint::io_for_host(self);
        crate::mcp::find_binary_matching(command, &effective_path, |path| {
            // Two independent conditions, and both are required before this
            // resolution counts as evidence that an Approved Program Request
            // is meaningful. `find_binary_matching` only proves a file exists
            // at the name — on Windows it probes the bare, extensionless name
            // first — so without the executability check a data file named
            // `command` or `exit` on PATH would produce an approval card for
            // something no approval could make runnable. Rejecting here is not
            // a dead end: the caller falls through to the PATHEXT candidates
            // in the same directory.
            std::fs::metadata(path)
                .map(|metadata| crate::flint::host::is_executable_file(path, &metadata))
                .unwrap_or(false)
                && crate::flint::manifest::validate_grant_target(path, &io).is_ok()
        })
    }

    fn commit_write_bound(
        &self,
        target: &mut FlintBoundFile,
        bytes: &[u8],
    ) -> std::io::Result<()> {
        let _workspace_lease = self.workspace_mutation_lease()?;
        let mut source_mutation_epoch = self
            .begin_source_mutation_epoch()
            .map_err(std::io::Error::other)?;
        let workspace = self.workspace();
        let journal_workspace = workspace
            .as_ref()
            .filter(|(_, root)| self.identity_is_within(root, target.identity()));
        if let Some((paths, _)) = journal_workspace {
            crate::tool_loop::commit_bound_file_bytes(
                &paths.cache.join("tool-loop").join("transactions"),
                target,
                bytes.to_vec(),
            )
            .map_err(|error| std::io::Error::other(error.to_string()))?;
        } else {
            target.replace_contents(bytes)?;
        }
        if let Some((paths, root)) = workspace.as_ref() {
            if self.identity_is_within(root, target.identity()) {
                self.record_mutation(paths, root, target.logical_path(), "flint_write");
            }
        }
        source_mutation_epoch
            .close()
            .map_err(|error| std::io::Error::other(format!("close workspace source mutation epoch: {error:?}")))?;
        Ok(())
    }

    fn commit_remove_bound(&self, target: &mut FlintBoundFile) -> std::io::Result<()> {
        let _workspace_lease = self.workspace_mutation_lease()?;
        let mut source_mutation_epoch = self
            .begin_source_mutation_epoch()
            .map_err(std::io::Error::other)?;
        self.commit_bound_remove(target, false)?;
        if let Some((paths, root)) = self.workspace() {
            if self.identity_is_within(&root, target.identity()) {
                self.record_mutation(&paths, &root, target.logical_path(), "flint_remove");
            }
        }
        source_mutation_epoch
            .close()
            .map_err(|error| std::io::Error::other(format!("close workspace source mutation epoch: {error:?}")))?;
        Ok(())
    }

    fn commit_remove_tree_bound(&self, target: &mut FlintBoundFile) -> std::io::Result<()> {
        let _workspace_lease = self.workspace_mutation_lease()?;
        let mut source_mutation_epoch = self
            .begin_source_mutation_epoch()
            .map_err(std::io::Error::other)?;
        self.commit_bound_remove(target, true)?;
        if let Some((paths, root)) = self.workspace() {
            if self.identity_is_within(&root, target.identity()) {
                self.record_mutation(&paths, &root, target.logical_path(), "flint_remove");
            }
        }
        source_mutation_epoch
            .close()
            .map_err(|error| std::io::Error::other(format!("close workspace source mutation epoch: {error:?}")))?;
        Ok(())
    }

    fn spawn_program_streaming_verified(
        &self,
        program: PathBuf,
        expected_sha256: &str,
        args: Vec<String>,
        cwd: PathBuf,
        envs: Vec<(String, String)>,
        stdin: Box<dyn Read + Send>,
        timeout: Option<std::time::Duration>,
        sink: Option<Arc<dyn FlintOutputSink>>,
    ) -> Result<HostSpawnOutput, String> {
        use tauri::Manager;
        let cancel_check = sink.as_ref().map(|observer| {
            let observer = observer.clone();
            Arc::new(move || observer.cancelled()) as crate::agent_subprocess::CancelCheck
        });
        let sink = sink.map(|observer| {
            Arc::new(move |stdout: bool, bytes: &[u8]| {
                if stdout {
                    observer.stdout(bytes);
                } else {
                    observer.stderr(bytes);
                }
            }) as crate::agent_subprocess::OutputSink
        });
        let output = if let (Some(authority), Some(session_id)) =
            (self.worker_execution.as_ref(), self.session_id.as_deref())
        {
            let paths = self
                .app
                .try_state::<crate::paths::CodeDwellerPaths>()
                .ok_or_else(|| "Code Dweller paths unavailable for worker execution".to_string())?;
            spawn_assigned_external_program(
                paths.inner(),
                session_id,
                authority,
                program,
                expected_sha256,
                args,
                cwd,
                envs,
                stdin,
                timeout,
                cancel_check,
                sink,
            )?
        } else {
            crate::agent_subprocess::spawn_agent_program_blocking_with_sink_and_identity(
                program,
                args,
                cwd,
                envs,
                stdin,
                timeout,
                Some(expected_sha256),
                sink,
                cancel_check,
            )
            .map_err(|error| error.to_string())?
        };
        Ok(HostSpawnOutput {
            exit_code: output.exit_code,
            native_exit_code: output.native_exit_code,
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }

    fn authorize_egress(&self, _url: &str, _url_host: &str) -> Result<(), String> {
        // Same egress class as browser_navigate (SEC-BROWSER-SCHEME): web
        // schemes are enforced by Flint's HTTP broker before this hook, and
        // web browsing itself is a standing grant — no per-host prompt.
        Ok(())
    }

    fn capability_request(&self, request: &CapabilityRequest) {
        let _ = self.app.emit(FLINT_CAPABILITY_REQUEST_EVENT, request);
    }

    fn disk_space(&self, path: &Path) -> Result<(u64, u64), String> {
        disk_space_standalone(path)
    }

    fn project_executable(&self, source: &Path, destination: &Path) -> Result<(), String> {
        crate::agent_subprocess::project_agent_executable(source, destination)
    }
}

#[cfg(all(test, windows))]
mod f3_tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };

    /// Dedicated-user backend gate for F3 route tests: without a live
    /// provisioned sandbox account the canonical route refuses fail-closed
    /// (typed `dedicated-user backend unavailable`), so execution tests
    /// skip (F3SKIP) rather than asserting launches that need elevation.
    fn dedicated_user_backend_available_for_test() -> bool {
        crate::sandbox_account::canonical_launch_state_available_for_test()
    }

    fn executable_sha256(path: &Path) -> String {
        let bytes = std::fs::read(path).unwrap();
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        format!("{:x}", hasher.finalize())
    }

    fn command_lease(
        requirement: crate::sessions::RunWorkspaceRequirement,
        label: &str,
    ) -> crate::sessions::RunCapabilityLease {
        crate::sessions::RunCapabilityLease {
            schema_version: crate::sessions::RUN_CAPABILITY_LEASE_SCHEMA_VERSION,
            revision: 1,
            requested_profile: "execute".to_string(),
            requested_requirements: vec!["command_execute".to_string()],
            spawn_tool_ceiling: vec!["run_command".to_string()],
            authority_summary: vec!["project_read".to_string(), "command_execute".to_string()],
            workspace_requirement: requirement,
            matrix_fingerprint: format!("f3-{label}"),
            manifest_fingerprint_at_revision: format!("f3-{label}"),
            pending_artifact_ref: String::new(),
            created_at: crate::worker_workspace::now_stamp_public(),
        }
    }

    #[test]
    fn flint_source_epoch_begins_after_final_permit_revalidation() {
        let source = include_str!("flint_host.rs");
        let start = source
            .find("fn spawn_assigned_external_program(")
            .expect("production Flint spawn route exists");
        let end = source[start..]
            .find("fn provision_dedicated_user_for_launch(")
            .map(|offset| start + offset)
            .expect("dedicated-user helper follows the Flint spawn route");
        let body = &source[start..end];
        let epoch = body
            .find("crate::workspace_assignment::begin_source_mutation_epoch_for_owner(")
            .expect("Flint route opens a source mutation epoch");
        let final_revalidation = body[..epoch]
            .rfind("crate::worker_execution::revalidate_launching_execution(")
            .expect("Flint route performs final permit revalidation before the source epoch");
        assert!(
            final_revalidation < epoch,
            "the launch must revalidate authority before advancing its own source mutation revision"
        );
        assert!(
            !body[epoch..].contains("crate::worker_execution::revalidate_launching_execution("),
            "the launch must not invalidate its own permit by revalidating after opening its source epoch"
        );
    }

    #[test]
    fn real_host_canary_is_opt_in_from_broad_suite() {
        let source = include_str!("flint_host.rs");
        let canary_needle = [
            "fn f3_canary_disposable_project_",
            "one_assigned_write()",
        ]
        .concat();
        let canary = source
            .find(&canary_needle)
            .expect("real-host canary test exists");
        let attrs = &source[canary.saturating_sub(512)..canary];
        assert!(
            attrs.contains("#[ignore ="),
            "the real-host canary mutates an explicitly approved disposable host project and must never run as part of ordinary cargo test --lib"
        );
    }

    fn background_owner_for_run(
        paths: &crate::paths::CodeDwellerPaths,
        run_id: &str,
    ) -> Option<crate::worker_execution::DurableExecutionOwner> {
        let root = crate::worker_execution::execution_owners_root(paths);
        let entries = std::fs::read_dir(root).ok()?;
        for entry in entries.flatten() {
            if entry.path().extension().and_then(|value| value.to_str()) != Some("json") {
                continue;
            }
            let bytes = std::fs::read(entry.path()).ok()?;
            let owner: crate::worker_execution::DurableExecutionOwner =
                serde_json::from_slice(&bytes).ok()?;
            if owner.permit.admission.run_session_id == run_id
                && matches!(
                    owner.state,
                    crate::worker_execution::ExecutionOwnershipState::BackgroundOwned { .. }
                )
            {
                return Some(owner);
            }
        }
        None
    }

    #[test]
    fn assigned_flint_external_process_runs_for_main_shared_and_private_workspaces() {
        if !crate::worker_execution::strict_execution_admitted(
            crate::worker_execution::host_containment_assessment(),
        ) {
            return;
        }
        if !dedicated_user_backend_available_for_test() {
            eprintln!("F3SKIP assigned_flint_external_process: no provisioned sandbox account in this environment");
            return;
        }

        let temp = tempfile::TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(temp.path());
        crate::sandbox_account::mirror_canonical_launch_state_for_test(&paths.data_root)
            .expect("mirror canonical sandbox launch binding into assigned Flint fixture");
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let git_run = |args: &[&str]| {
            let mut command = std::process::Command::new("git");
            crate::windows_spawn::mark_no_window(&mut command);
            let output = command.arg("-C").arg(&repo).args(args).output().unwrap();
            assert!(output.status.success(), "git {args:?} failed");
        };
        git_run(&["init", "--initial-branch", "main"]);
        git_run(&["config", "user.email", "t@e.test"]);
        git_run(&["config", "user.name", "t"]);
        std::fs::write(repo.join("App.ts"), "x\n").unwrap();
        git_run(&["add", "-A"]);
        git_run(&["commit", "-m", "initial"]);

        let parent = "sess-f3-flint-parent";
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

        let create_run = |
            run_id_label: &str,
            requirement: crate::sessions::RunWorkspaceRequirement,
            isolation: crate::workspace_assignment::DelegationIsolationRequest,
        | {
            let lease = command_lease(requirement, run_id_label);
            let run_id = crate::sessions::create_run_session_with_authority(
                &paths,
                parent,
                "CODING",
                run_id_label,
                Some(crate::sessions::RunCreationAuthority {
                    target: target.clone(),
                    lease: lease.clone(),
                }),
            )
            .unwrap()
            .session_id()
            .to_string();
            crate::worker_workspace::prepare_for_run_bound(
                &paths,
                parent,
                &run_id,
                "CODING",
                run_id_label,
                run_id_label,
                &target,
                requirement,
            )
            .unwrap();
            crate::workspace_assignment::record_delegation_assignment(
                &paths,
                &run_id,
                &binding,
                isolation,
                &target,
                requirement,
                lease.revision,
            )
            .unwrap();
            run_id
        };

        let shared = create_run(
            "shared-flint",
            crate::sessions::RunWorkspaceRequirement::SharedProjectReadWrite,
            crate::workspace_assignment::DelegationIsolationRequest::Omitted,
        );
        let private = create_run(
            "private-flint",
            crate::sessions::RunWorkspaceRequirement::Isolated,
            crate::workspace_assignment::DelegationIsolationRequest::Required,
        );

        let main_assignment =
            crate::workspace_assignment::resolve_execution_assignment(&paths, parent).unwrap();
        let shared_assignment =
            crate::workspace_assignment::resolve_execution_assignment(&paths, &shared).unwrap();
        let private_assignment =
            crate::workspace_assignment::resolve_execution_assignment(&paths, &private).unwrap();
        assert_eq!(main_assignment.workspace, shared_assignment.workspace);
        assert_ne!(main_assignment.workspace, private_assignment.workspace);

        let system_root = std::env::var_os("SystemRoot").expect("Windows SystemRoot");
        let whoami = PathBuf::from(system_root).join("System32").join("whoami.exe");
        assert!(whoami.is_file(), "native Windows test executable must exist");
        let whoami_sha256 = executable_sha256(&whoami);
        for (owner, root, marker) in [
            (parent, PathBuf::from(&main_assignment.effective_root), "1"),
            (shared.as_str(), PathBuf::from(&shared_assignment.effective_root), "2"),
            (private.as_str(), PathBuf::from(&private_assignment.effective_root), "3"),
        ] {
            let authority = FlintWorkerExecutionAuthority {
                route: crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
                permission_fingerprint: marker.repeat(64),
                command_fingerprint: if marker == "1" { "a" } else if marker == "2" { "b" } else { "c" }.repeat(64),
                background_handle: None,
            };
            let output = spawn_assigned_external_program(
                &paths,
                owner,
                &authority,
                whoami.clone(),
                &whoami_sha256,
                Vec::new(),
                root,
                Vec::new(),
                Box::new(std::io::empty()),
                Some(std::time::Duration::from_secs(15)),
                None,
                None,
            )
            .unwrap();
            assert_eq!(output.exit_code, Some(0), "assigned Flint command failed for {owner}: {}", output.stderr);
            assert!(!output.stdout.trim().is_empty(), "native assigned process should produce identity output");
        }

        // F3 runtime-facade evidence: the dedicated-user target must be able
        // to create/read its redirected TEMP file under the SAME restricted
        // workspace capability. Merely rewriting TEMP/USERPROFILE in the env
        // is insufficient if the facade root lacks either ordinary sandbox
        // account access or the workspace capability SID side of the access
        // check.
        let cmd = PathBuf::from(
            std::env::var_os("SystemRoot").expect("Windows SystemRoot"),
        )
        .join("System32")
        .join("cmd.exe");
        let cmd_sha256 = executable_sha256(&cmd);
        let facade_authority = FlintWorkerExecutionAuthority {
            route: crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
            permission_fingerprint: "5".repeat(64),
            command_fingerprint: "e".repeat(64),
            background_handle: None,
        };
        let facade_output = spawn_assigned_external_program(
            &paths,
            shared.as_str(),
            &facade_authority,
            cmd,
            &cmd_sha256,
            vec![
                "/d".to_string(),
                "/c".to_string(),
                "echo facade-ok>%TEMP%\\f3-facade.txt && type %TEMP%\\f3-facade.txt"
                    .to_string(),
            ],
            PathBuf::from(&shared_assignment.effective_root),
            Vec::new(),
            Box::new(std::io::empty()),
            Some(std::time::Duration::from_secs(15)),
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            facade_output.exit_code,
            Some(0),
            "assigned target could not write/read the runtime facade: {}",
            facade_output.stderr
        );
        assert!(
            facade_output.stdout.contains("facade-ok"),
            "assigned target did not read back its runtime-facade TEMP marker: {:?}",
            facade_output.stdout
        );

        // F3 background evidence: the assigned child must durably transfer the
        // exact process into BackgroundOwned, and cancellation of that owner
        // must terminate the real process tree without collapsing ownership
        // into Main or another shared member.
        let ping = PathBuf::from(
            std::env::var_os("SystemRoot").expect("Windows SystemRoot"),
        )
        .join("System32")
        .join("ping.exe");
        assert!(ping.is_file(), "native Windows background test executable must exist");
        let ping_sha256 = executable_sha256(&ping);
        let cancelled = Arc::new(AtomicBool::new(false));
        let background_cancelled = cancelled.clone();
        let background_paths = paths.clone();
        let background_shared = shared.clone();
        let background_root = PathBuf::from(&shared_assignment.effective_root);
        let background_handle = "cmd-f3-shared-background".to_string();
        let background_authority = FlintWorkerExecutionAuthority {
            route: crate::worker_execution::WorkerExecutionRoute::BackgroundFlint,
            permission_fingerprint: "4".repeat(64),
            command_fingerprint: "d".repeat(64),
            background_handle: Some(background_handle.clone()),
        };
        let worker = std::thread::spawn(move || {
            spawn_assigned_external_program(
                &background_paths,
                &background_shared,
                &background_authority,
                ping,
                &ping_sha256,
                vec![
                    "127.0.0.1".to_string(),
                    "-n".to_string(),
                    "30".to_string(),
                    "-w".to_string(),
                    "1000".to_string(),
                ],
                background_root,
                Vec::new(),
                Box::new(std::io::empty()),
                Some(std::time::Duration::from_secs(40)),
                Some(Arc::new(move || background_cancelled.load(Ordering::Acquire))),
                None,
            )
        });

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let background_owner = loop {
            if let Some(owner) = background_owner_for_run(&paths, &shared) {
                break owner;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "assigned background Flint process never reached BackgroundOwned"
            );
            std::thread::sleep(std::time::Duration::from_millis(25));
        };
        assert_eq!(background_owner.permit.admission.process_owner, shared);
        let owner_id = background_owner.owner_id.clone();
        match &background_owner.state {
            crate::worker_execution::ExecutionOwnershipState::BackgroundOwned { lease, .. } => {
                assert_eq!(lease.owner_id, owner_id);
                assert_eq!(lease.background_handle, background_handle);
            }
            other => panic!("expected BackgroundOwned, got {other:?}"),
        }
        cancelled.store(true, Ordering::Release);
        let output = worker.join().unwrap().unwrap();
        assert_eq!(output.exit_code, Some(137), "owner cancellation must terminate the real background process tree");
        let finalized = crate::worker_execution::load_execution_owner(&paths, &owner_id).unwrap();
        assert_eq!(finalized.permit.admission.process_owner, shared);
        assert!(matches!(
            finalized.state,
            crate::worker_execution::ExecutionOwnershipState::Finalized {
                kind: crate::worker_execution::ExecutionFinalizationKind::ProcessExited,
                background_lease: Some(_),
                ..
            }
        ));
        assert!(
            crate::worker_execution::load_worker_containment_identity(&paths, parent)
                .unwrap()
                .is_some(),
            "background cancellation must not revoke Main containment identity"
        );
    }

    /// Bounded F3 architecture proof from §12 of the 2026-09-16 handoff.
    ///
    /// This is deliberately opt-in and requires a caller-prepared disposable
    /// root on E: whose ordinary DACL grants the real user + cdwF3Sandbox, but
    /// NOT Everyone. Every command still goes through the full assigned Flint
    /// route and authenticated dedicated-user runner.
    ///
    /// Desired candidate matrix once the sandbox account is removed from the
    /// restricting-SID set:
    ///   A -> A write PASS
    ///   A -> B write DENY
    ///   B -> B write PASS
    ///   B -> A write DENY
    ///
    /// The final two observations are measurements, not desired authority:
    /// adding Everyone write authority to B should demonstrate that Everyone
    /// in the restricting set can pierce the write boundary, while A reading B
    /// measures WRITE_RESTRICTED's read behavior for comparison to the F3
    /// contract.
    #[test]
    #[ignore = "F3 bounded production-runner A/B proof — explicit opt-in only"]
    fn f3_bounded_proof_account_access_plus_capability_write_isolation() {
        assert!(
            dedicated_user_backend_available_for_test(),
            "PROOF PRECONDITION FAILED: dedicated-user backend is not ready"
        );
        let proof_root = std::env::var_os("CODE_DWELLER_F3_BOUNDED_PROOF_ROOT")
            .map(PathBuf::from)
            .expect("CODE_DWELLER_F3_BOUNDED_PROOF_ROOT must name the disposable E: proof root");
        let proof_root_text = crate::paths::strip_windows_verbatim_prefix(proof_root.clone())
            .to_string_lossy()
            .replace('/', "\\");
        assert!(
            proof_root_text
                .to_ascii_lowercase()
                .starts_with(r"e:\cdw-f3-bounded-"),
            "proof root must be an explicitly disposable E:\\cdw-f3-bounded-* path, got {proof_root_text}"
        );
        assert!(proof_root.is_dir(), "prepared proof root must already exist");

        // Keep all durable session/owner/runtime-facade state test-local while
        // mirroring only the canonical installation/account/DPAPI launch
        // binding needed by the real production dedicated-user route.
        let state = tempfile::TempDir::new().unwrap();
        let paths = crate::worker_workspace::paths_for_test(state.path());
        crate::sandbox_account::mirror_canonical_launch_state_for_test(&paths.data_root)
            .expect("mirror canonical sandbox launch binding into bounded proof fixture");

        let repo_a = proof_root.join("A");
        let repo_b = proof_root.join("B");
        std::fs::create_dir_all(&repo_a).unwrap();
        std::fs::create_dir_all(&repo_b).unwrap();
        for marker in [
            repo_a.join("self-a.txt"),
            repo_a.join("cross-from-b.txt"),
            repo_b.join("self-b.txt"),
            repo_b.join("cross-from-a.txt"),
            repo_b.join("cross-from-a-everyone.txt"),
        ] {
            let _ = std::fs::remove_file(marker);
        }
        std::fs::write(repo_b.join("read-probe.txt"), "b-secret-for-proof\n").unwrap();

        let init_repo = |repo: &Path, label: &str| {
            let git = |args: &[&str]| {
                let mut command = std::process::Command::new("git");
                crate::windows_spawn::mark_no_window(&mut command);
                let output = command.arg("-C").arg(repo).args(args).output().unwrap();
                assert!(
                    output.status.success(),
                    "proof git {args:?} failed for {}: {}",
                    repo.display(),
                    String::from_utf8_lossy(&output.stderr)
                );
            };
            if !repo.join(".git").exists() {
                git(&["init", "--initial-branch", "main"]);
                git(&["config", "user.email", "f3-proof@codedweller.invalid"]);
                git(&["config", "user.name", "Code Dweller F3 Proof"]);
                std::fs::write(repo.join("anchor.txt"), format!("{label}\n")).unwrap();
                git(&["add", "anchor.txt"]);
                git(&["commit", "-m", "f3 bounded proof anchor"]);
            }
        };
        init_repo(&repo_a, "A");
        init_repo(&repo_b, "B");

        let setup_main = |session_id: &str, repo: &Path| {
            crate::sessions::ensure_session(&paths, session_id, session_id).unwrap();
            crate::sessions::set_session_workspace_root_raw(
                &paths,
                session_id,
                Some(repo.to_string_lossy().to_string()),
            )
            .unwrap();
            crate::workspace_assignment::update_session_workspace_policy(
                &paths, session_id, 1, false, false,
            )
            .unwrap();
            crate::workspace_assignment::bind_session_for_project_operation(
                &paths,
                session_id,
                None,
                crate::workspace_assignment::ProjectOperation::MainTurn,
            )
            .unwrap()
            .expect("bounded proof Main session must bind to its selected workspace");
            crate::workspace_assignment::resolve_execution_assignment(&paths, session_id).unwrap()
        };
        let session_a = "sess-f3-bounded-proof-a";
        let session_b = "sess-f3-bounded-proof-b";
        let assignment_a = setup_main(session_a, &repo_a);
        let assignment_b = setup_main(session_b, &repo_b);
        assert_ne!(assignment_a.workspace, assignment_b.workspace);

        let cmd_exe = PathBuf::from(std::env::var_os("SystemRoot").expect("SystemRoot"))
            .join("System32")
            .join("cmd.exe");
        let cmd_sha = executable_sha256(&cmd_exe);
        let mut sequence = 0u8;
        let mut run_cmd = |session_id: &str, cwd: &Path, command: String| {
            sequence = sequence.wrapping_add(1);
            const HEX: &[u8; 16] = b"0123456789abcdef";
            let digit = char::from(HEX[(sequence as usize) % HEX.len()]);
            let authority = FlintWorkerExecutionAuthority {
                route: crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
                permission_fingerprint: digit.to_string().repeat(64),
                command_fingerprint: char::from(b'0' + (sequence % 10)).to_string().repeat(64),
                background_handle: None,
            };
            spawn_assigned_external_program(
                &paths,
                session_id,
                &authority,
                cmd_exe.clone(),
                &cmd_sha,
                vec!["/d".to_string(), "/c".to_string(), command],
                cwd.to_path_buf(),
                Vec::new(),
                Box::new(std::io::empty()),
                Some(std::time::Duration::from_secs(30)),
                None,
                None,
            )
            .unwrap()
        };

        let self_a = run_cmd(session_a, &repo_a, "echo self-a > self-a.txt".to_string());
        assert_eq!(self_a.exit_code, Some(0), "A -> A must write: {}", self_a.stderr);
        let cross_a_path = repo_b.join("cross-from-a.txt");
        let cross_a = run_cmd(
            session_a,
            &repo_a,
            format!("echo cross-a > {}", cross_a_path.display()),
        );
        assert!(
            cross_a.exit_code != Some(0) && !cross_a_path.exists(),
            "A -> B must be denied when only B's capability authorizes B; exit={:?} stderr={} marker={} ",
            cross_a.exit_code,
            cross_a.stderr,
            cross_a_path.exists()
        );

        let self_b = run_cmd(session_b, &repo_b, "echo self-b > self-b.txt".to_string());
        assert_eq!(self_b.exit_code, Some(0), "B -> B must write: {}", self_b.stderr);
        let cross_b_path = repo_a.join("cross-from-b.txt");
        let cross_b = run_cmd(
            session_b,
            &repo_b,
            format!("echo cross-b > {}", cross_b_path.display()),
        );
        assert!(
            cross_b.exit_code != Some(0) && !cross_b_path.exists(),
            "B -> A must be denied when only A's capability authorizes A; exit={:?} stderr={} marker={}",
            cross_b.exit_code,
            cross_b.stderr,
            cross_b_path.exists()
        );

        // Q4: measure cross-workspace READ behavior. WRITE_RESTRICTED is a
        // write boundary, so this is printed as evidence rather than folded
        // into the write-isolation assertions above.
        let read_b = run_cmd(
            session_a,
            &repo_a,
            format!("type {}", repo_b.join("read-probe.txt").display()),
        );
        eprintln!(
            "F3PROOF Q4 A->B READ exit={:?} stdout={:?} stderr={:?}",
            read_b.exit_code, read_b.stdout, read_b.stderr
        );

        // Q3: add an explicit Everyone write ACE ONLY on disposable B. If
        // Everyone remains in the restricting set, this should make A -> B
        // writable and proves the durable design must detect/refuse that ACL
        // shape (or use a stronger boundary).
        std::env::set_var("CODE_DWELLER_DISPOSABLE_TEST_ROOT", &proof_root);
        let broad_grant = crate::sandbox_account::grant_access_mask(
            &repo_b,
            "S-1-1-0",
            0x1F01FF,
            3,
        );
        std::env::remove_var("CODE_DWELLER_DISPOSABLE_TEST_ROOT");
        broad_grant.expect("grant Everyone only on disposable B for Q3");
        let broad_path = repo_b.join("cross-from-a-everyone.txt");
        let broad = run_cmd(
            session_a,
            &repo_a,
            format!("echo everyone-pierce > {}", broad_path.display()),
        );
        assert_eq!(
            broad.exit_code,
            Some(0),
            "Q3 expected Everyone-writable B to pierce the restricting-set boundary: {}",
            broad.stderr
        );
        assert!(broad_path.exists(), "Q3 expected the Everyone-pierce marker to exist");
        eprintln!(
            "F3PROOF MATRIX A->A=PASS A->B=DENY B->B=PASS B->A=DENY Q3_EVERYONE_A->B=PASS Q4_READ_A->B={:?}",
            read_b.exit_code
        );
    }

    /// F3 real-host canary: exactly ONE assigned execution through the real
    /// production route (dedicated-user backend, runner handshake, restricted
    /// token) bound to the disposable project, performing one marker write.
    /// Uses the REAL installation data root (the production route resolves the
    /// sandbox record + installation id + DPAPI credential from it). No
    /// destructive action; no Startup/Run/RunOnce/AppData/profile/system touch.
    /// Skips fail-closed when the sandbox account is not ready.
    ///
    /// OWNER IDENTITY CONTRACT: the authoritative execution owner is the
    /// delegated RUN session, not the parent. `record_delegation_assignment`
    /// records the assignment under the run id; `resolve_execution_assignment`
    /// then yields `process_owner == run_id`; the containment identity is
    /// persisted at `worker-containment\<process_owner>.json`. So the owner
    /// passed to the production spawn, the assignment being exercised, the
    /// printed CANARY RUN ID, and the identity record must all name the SAME
    /// run id. The asserts below prove that relationship from the resolved
    /// objects rather than trusting naming.
    #[cfg(windows)]
    #[test]
    #[ignore = "F3 real-host canary — explicit opt-in only"]
    fn f3_canary_disposable_project_one_assigned_write() {
        assert!(
            dedicated_user_backend_available_for_test(),
            "CANARY PRECONDITION FAILED: dedicated-user backend is not ready"
        );

        // REAL production data root: the authoritative installation id,
        // sandbox record, and DPAPI credential live here and the production
        // route resolves them from paths.data_root. A temp/redirected root
        // would fail with RecordUnavailable for reasons unrelated to F3.
        let data_root = std::path::PathBuf::from(
            std::env::var_os("USERPROFILE").expect("USERPROFILE"),
        )
        .join(".codedweller");
        assert!(
            data_root.join("sandbox-account.json").is_file(),
            "canary requires the real installation data root at {}",
            data_root.display()
        );
        // Source roots remain test-local; only app-data state is real.
        let temp = tempfile::TempDir::new().unwrap();
        let paths = crate::paths::CodeDwellerPaths::from_roots(
            data_root,
            "test".to_string(),
            temp.path().to_path_buf(),
        );

        // The authoritative workspace is the DISPOSABLE project on E:.
        let project = std::env::var_os("CODE_DWELLER_F3_CANARY_PROJECT")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from(r"E:\cdw-f3-canary"));
        std::fs::create_dir_all(&project).unwrap();
        // A successful prior canary intentionally leaves its marker behind.
        // Remove that one known canary artifact BEFORE asserting the
        // disposable Git repo is otherwise clean, so a verification rerun
        // does not fail on its own previous success.
        let marker = project.join("marker.txt");
        let _ = std::fs::remove_file(&marker);
        let git_run = |args: &[&str]| {
            let mut command = std::process::Command::new("git");
            crate::windows_spawn::mark_no_window(&mut command);
            let output = command.arg("-C").arg(&project).args(args).output().unwrap();
            assert!(
                output.status.success(),
                "canary git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        let anchor = project.join(".cdw-f3-canary-anchor");
        if project.join(".git").exists() {
            let mut command = std::process::Command::new("git");
            crate::windows_spawn::mark_no_window(&mut command);
            let output = command
                .arg("-C")
                .arg(&project)
                .args(["status", "--porcelain=v1"])
                .output()
                .unwrap();
            assert!(output.status.success(), "existing canary Git repo is unreadable");
            assert!(
                output.stdout.is_empty(),
                "CANARY PRECONDITION FAILED: existing disposable Git repo is dirty"
            );
            assert_eq!(
                std::fs::read_to_string(&anchor).unwrap_or_default().trim(),
                "f3-canary",
                "CANARY PRECONDITION FAILED: existing disposable Git repo is not the Code Dweller F3 canary repo"
            );
        } else {
            git_run(&["init", "--initial-branch", "main"]);
            git_run(&["config", "user.email", "f3-canary@codedweller.invalid"]);
            git_run(&["config", "user.name", "Code Dweller F3 Canary"]);
            std::fs::write(&anchor, "f3-canary\n").unwrap();
            git_run(&["add", ".cdw-f3-canary-anchor"]);
            git_run(&["commit", "-m", "f3 canary anchor"]);
        }

        // The canary uses the real persistent data root, so every invocation
        // needs a fresh Main-session owner. A fixed parent id would collide
        // with durable policy/session state left by an earlier failed canary.
        let parent = format!(
            "sess-f3-canary-parent-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock after unix epoch")
                .as_nanos()
        );
        crate::sessions::ensure_session(&paths, &parent, "Canary").unwrap();
        crate::sessions::set_session_workspace_root_raw(
            &paths,
            &parent,
            Some(project.to_string_lossy().to_string()),
        )
        .unwrap();
        crate::workspace_assignment::update_session_workspace_policy(
            &paths, &parent, 1, false, false,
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
            &project.to_string_lossy(),
            None,
        )
        .unwrap();
        let requirement = crate::sessions::RunWorkspaceRequirement::SharedProjectReadWrite;
        let lease = command_lease(requirement, "f3-canary");
        let run_id = crate::sessions::create_run_session_with_authority(
            &paths,
            &parent,
            "CODING",
            "f3-canary",
            Some(crate::sessions::RunCreationAuthority {
                target: target.clone(),
                lease: lease.clone(),
            }),
        )
        .unwrap()
        .session_id()
        .to_string();
        crate::worker_workspace::prepare_for_run_bound(
            &paths,
            &parent,
            &run_id,
            "CODING",
            "f3-canary",
            "f3-canary",
            &target,
            requirement,
        )
        .unwrap();
        crate::workspace_assignment::record_delegation_assignment(
            &paths,
            &run_id,
            &binding,
            crate::workspace_assignment::DelegationIsolationRequest::Omitted,
            &target,
            requirement,
            lease.revision,
        )
        .unwrap();

        // Prove the owner chain BEFORE spawning: the assignment being
        // exercised must belong to the run owner (the containment identity is
        // keyed on `process_owner`), not the parent session.
        let assignment = crate::workspace_assignment::resolve_execution_assignment(
            &paths, &run_id,
        )
        .unwrap();
        assert_eq!(
            assignment.process_owner, run_id,
            "the exercised assignment must belong to the run owner, not the parent"
        );
        assert_eq!(
            assignment.owner_session_id, run_id,
            "owner_session_id must match the run owner"
        );

        let cmd_exe = std::path::PathBuf::from(
            std::env::var_os("SystemRoot").expect("SystemRoot"),
        )
        .join("System32")
        .join("cmd.exe");
        let authority = FlintWorkerExecutionAuthority {
            route: crate::worker_execution::WorkerExecutionRoute::ForegroundFlint,
            permission_fingerprint: "c".repeat(64),
            command_fingerprint: "1".repeat(64),
            background_handle: None,
        };

        // Execute the SAME owner whose assignment was just proven: the spawn
        // owner, the assignment, and the identity record all key on run_id.
        let output = spawn_assigned_external_program(
            &paths,
            &run_id,
            &authority,
            cmd_exe.clone(),
            &executable_sha256(&cmd_exe),
            vec![
                "/d".to_string(),
                "/c".to_string(),
                "echo canary-ok > marker.txt".to_string(),
            ],
            PathBuf::from(&assignment.effective_root),
            Vec::new(),
            Box::new(std::io::empty()),
            Some(std::time::Duration::from_secs(30)),
            None,
            None,
        )
        .expect("canary assigned execution must not fail");

        assert_eq!(output.exit_code, Some(0), "canary stderr: {}", output.stderr);
        assert_eq!(
            std::fs::read_to_string(&marker).unwrap().trim(),
            "canary-ok",
            "the one expected marker write did not land inside the disposable project"
        );

        // Prove the persisted identity record belongs to THIS owner and carries
        // THIS execution's workspace SID. The procedure relies on this record
        // for the exact-SID leak sweep, so it is verified, not assumed.
        let identity_path = paths
            .data_root
            .join("worker-containment")
            .join(format!("{}.json", assignment.process_owner));
        let identity_bytes = std::fs::read(&identity_path).unwrap_or_else(|error| {
            panic!(
                "canary identity record missing at {}: {error}",
                identity_path.display()
            )
        });
        let identity: serde_json::Value =
            serde_json::from_slice(&identity_bytes).expect("identity record is JSON");
        assert_eq!(
            identity.get("runSessionId").and_then(|value| value.as_str()),
            Some(assignment.process_owner.as_str()),
            "the persisted identity must name the executed run owner"
        );
        let canary_sid = identity
            .get("workspaceSid")
            .and_then(|value| value.as_str())
            .expect("identity record carries a workspaceSid")
            .to_string();

        eprintln!("CANARY RUN ID: {run_id}");
        eprintln!("CANARY SID: {canary_sid}");
    }
}



// --- WS-D airlock commands ---------------------------------------------------
// The grant card's backend: resolve-from-PATH pins an absolute executable
// (registry-refreshed lookup, so a mid-session winget install is visible),
// deny-always persists a permanent policy denial with the user's reason.

use crate::commands::{CommandError, CommandResult};
use crate::paths::CodeDwellerPaths;
use serde::{Deserialize, Serialize};
use tauri::State;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FlintCapabilityGrantReport {
    pub command: String,
    pub granted: bool,
    pub executable: Option<String>,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FlintCapabilityEntry {
    pub command: String,
    pub executable: Option<String>,
    pub method: Option<String>,
    pub denied_reason: Option<String>,
    pub health: String,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FlintCapabilityScanEntry {
    pub command: String,
    pub executable: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlintCapabilityApproval {
    pub command: String,
    pub executable: String,
    pub source: String,
}

fn capability_entries(
    manifest: &crate::flint::manifest::CapabilityManifest,
    host: &dyn crate::flint::host::FlintHost,
) -> Vec<FlintCapabilityEntry> {
    let mut entries: Vec<FlintCapabilityEntry> = manifest
        .commands
        .iter()
        .map(|(command, capability)| {
            let report = manifest
                .health(command, host)
                .expect("manifested capability has health");
            FlintCapabilityEntry {
                command: command.clone(),
                executable: Some(capability.executable.to_string_lossy().to_string()),
                method: capability
                    .provenance
                    .as_ref()
                    .map(|provenance| provenance.method.clone()),
                denied_reason: None,
                health: report.health.as_str().to_string(),
                detail: Some(report.detail),
            }
        })
        .collect();
    entries.extend(manifest.invalid_commands.iter().map(|(command, invalid)| {
        FlintCapabilityEntry {
            command: command.clone(),
            executable: invalid
                .raw
                .get("executable")
                .and_then(|value| value.as_str())
                .map(str::to_string),
            method: None,
            denied_reason: None,
            health: "invalid".to_string(),
            detail: Some(invalid.detail.clone()),
        }
    }));
    entries.extend(manifest.denied.iter().map(|(command, denied)| {
        FlintCapabilityEntry {
            command: command.clone(),
            executable: None,
            method: None,
            denied_reason: Some(denied.reason.clone()),
            health: "denied".to_string(),
            detail: None,
        }
    }));
    entries.sort_by(|left, right| left.command.cmp(&right.command));
    entries
}

fn airlock_error(error: crate::flint::FlintError) -> CommandError {
    CommandError::ToolFailed(format!("flint capability airlock: {error}"))
}

fn grant_in_place(
    app: tauri::AppHandle,
    config_dir: std::path::PathBuf,
    command: String,
    method: String,
    explicit_executable: Option<std::path::PathBuf>,
) -> CommandResult<FlintCapabilityGrantReport> {
    let host = CodeDwellerFlintHost::for_manifest(app);
    let io = crate::flint::io_for_host(&host);
    let mut manifest = crate::flint::manifest::CapabilityManifest::load(
        &config_dir,
        &io,
    )
    .map_err(airlock_error)?;
    let executable = if let Some(executable) = explicit_executable {
        executable
    } else {
        let Some(executable) = crate::mcp::find_binary_matching(
            &command,
            &crate::mcp::effective_path(),
            |path| crate::flint::manifest::validate_grant_target(path, &io).is_ok(),
        ) else {
            return Ok(FlintCapabilityGrantReport {
                command,
                granted: false,
                executable: None,
                detail: "no usable program was found on PATH (machine + user registry PATH included); install it or choose a program manually"
                    .to_string(),
            });
        };
        executable
    };
    manifest
        .grant(&command, executable.clone(), &method, &io)
        .map_err(airlock_error)?;
    Ok(FlintCapabilityGrantReport {
        command,
        granted: true,
        executable: Some(executable.to_string_lossy().to_string()),
        detail: "approved program path and SHA-256 were recorded".to_string(),
    })
}

#[tauri::command]
pub async fn flint_capability_grant(
    app: tauri::AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    command: String,
    method: Option<String>,
    executable: Option<String>,
) -> CommandResult<FlintCapabilityGrantReport> {
    let config_dir = paths.config.clone();
    let method = method.unwrap_or_else(|| "path-grant".to_string());
    let executable = executable.map(std::path::PathBuf::from);
    tauri::async_runtime::spawn_blocking(move || {
        grant_in_place(app, config_dir, command, method, executable)
    })
        .await
        .map_err(|error| CommandError::ToolFailed(format!("flint grant worker failed: {error}")))?
}

#[tauri::command]
pub async fn flint_capability_scan(
    app: tauri::AppHandle,
) -> CommandResult<Vec<FlintCapabilityScanEntry>> {
    tauri::async_runtime::spawn_blocking(move || {
        let effective_path = crate::mcp::effective_path();
        let host = CodeDwellerFlintHost::for_manifest(app);
        let io = crate::flint::io_for_host(&host);
        Ok(crate::flint::manifest::INITIAL_CAPABILITIES
            .iter()
            .map(|command| FlintCapabilityScanEntry {
                command: (*command).to_string(),
                executable: crate::mcp::find_binary_matching(command, &effective_path, |path| {
                    crate::flint::manifest::validate_grant_target(path, &io).is_ok()
                })
                    .map(|path| path.to_string_lossy().to_string()),
            })
            .collect())
    })
    .await
    .map_err(|error| CommandError::ToolFailed(format!("flint scan worker failed: {error}")))?
}

#[tauri::command]
pub async fn flint_capability_initialize(
    app: tauri::AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    approvals: Vec<FlintCapabilityApproval>,
) -> CommandResult<()> {
    let config_dir = paths.config.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut prepared = Vec::with_capacity(approvals.len());
        for approval in approvals {
            if !crate::flint::manifest::INITIAL_CAPABILITIES.contains(&approval.command.as_str()) {
                return Err(CommandError::InvalidInput(format!(
                    "unsupported first-run capability: {}",
                    approval.command
                )));
            }
            let method = match approval.source.as_str() {
                "automatic" => "first-run-automatic",
                "manual" => "first-run-manual",
                other => {
                    return Err(CommandError::InvalidInput(format!(
                        "unsupported first-run approval source: {other}"
                    )))
                }
            };
            prepared.push((
                approval.command,
                std::path::PathBuf::from(approval.executable),
                method.to_string(),
            ));
        }
        let host = CodeDwellerFlintHost::for_manifest(app);
        let io = crate::flint::io_for_host(&host);
        crate::flint::manifest::CapabilityManifest::initialize(&config_dir, &prepared, &io)
            .map_err(airlock_error)?;
        Ok(())
    })
    .await
    .map_err(|error| CommandError::ToolFailed(format!("flint initialize worker failed: {error}")))?
}

#[tauri::command]
pub async fn flint_capability_deny_always(
    app: tauri::AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    command: String,
    reason: Option<String>,
) -> CommandResult<()> {
    let config_dir = paths.config.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let host = CodeDwellerFlintHost::for_manifest(app);
        let io = crate::flint::io_for_host(&host);
        let mut manifest = crate::flint::manifest::CapabilityManifest::load(
            &config_dir,
            &io,
        )
        .map_err(airlock_error)?;
        manifest
            .deny_always(&command, reason.as_deref().unwrap_or(""), &io)
            .map_err(airlock_error)
    })
    .await
    .map_err(|error| CommandError::ToolFailed(format!("flint deny worker failed: {error}")))?
}

#[tauri::command]
pub async fn flint_capability_list(
    app: tauri::AppHandle,
    paths: State<'_, CodeDwellerPaths>,
) -> CommandResult<Vec<FlintCapabilityEntry>> {
    let config_dir = paths.config.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let host = CodeDwellerFlintHost::for_manifest(app);
        let io = crate::flint::io_for_host(&host);
        let manifest = crate::flint::manifest::CapabilityManifest::load(
            &config_dir,
            &io,
        )
        .map_err(airlock_error)?;
        Ok(capability_entries(&manifest, &host))
    })
    .await
    .map_err(|error| CommandError::ToolFailed(format!("flint list worker failed: {error}")))?
}

#[cfg(test)]
mod tests {
    use super::capability_entries;
    use crate::flint::host::{
        identity_within_standalone, normalize_standalone, path_identity_standalone, StandaloneHost,
    };
    use crate::flint::io::FlintIo;
    use crate::flint::manifest::CapabilityManifest;

    /// Drift tripwire (WS-0): the StandaloneHost path-identity implementation
    /// must agree with Code Dweller's `path_safety` on the tricky cases, so
    /// an extracted Flint keeps the same containment semantics the audited
    /// host enforces.
    #[test]
    fn standalone_path_semantics_match_path_safety() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(temp.path().join("real").join("sub")).unwrap();
        std::fs::write(temp.path().join("real").join("sub").join("f.txt"), b"x").unwrap();
        let candidates = [
            temp.path().join("real").join("sub").join("f.txt"),
            temp.path().join("real").join("missing").join("..").join("sub").join("f.txt"),
            temp.path().join("real").join("..").join("real").join("sub"),
            temp.path().join("does-not-exist").join("tail").join("..").join("leaf"),
        ];
        for candidate in &candidates {
            assert_eq!(
                path_identity_standalone(candidate),
                crate::path_safety::resolve_for_containment(candidate),
                "identity drift on {}",
                candidate.display()
            );
        }

        let raw_cases: &[&str] = if cfg!(windows) {
            &[
                "C:/Users/X/File.TXT",
                "C:\\Users\\X\\",
                "\\\\?\\C:\\Users\\X",
                "C:\\a\\..\\..\\..\\b",
                "\\\\?\\UNC\\server\\share\\dir",
                "relative/../walk",
            ]
        } else {
            &["/tmp/app/", "/tmp/app/../boot/x", "/../../etc", "relative/../walk"]
        };
        for raw in raw_cases {
            assert_eq!(
                normalize_standalone(raw),
                crate::path_safety::normalize(raw),
                "normalize drift on {raw}"
            );
        }

        let root = crate::path_safety::normalize(&temp.path().join("real").to_string_lossy());
        let inside =
            crate::path_safety::normalize(&temp.path().join("real").join("sub").to_string_lossy());
        let sibling =
            crate::path_safety::normalize(&temp.path().join("real-notes").to_string_lossy());
        assert_eq!(
            identity_within_standalone(&inside, &root),
            crate::path_safety::is_within(&inside, &root)
        );
        assert!(identity_within_standalone(&inside, &root));
        assert_eq!(
            identity_within_standalone(&sibling, &root),
            crate::path_safety::is_within(&sibling, &root)
        );
        assert!(!identity_within_standalone(&sibling, &root));
    }

    #[test]
    fn capability_list_reports_ready_missing_and_changed_without_global_failure() {
        let temp = tempfile::tempdir().unwrap();
        let host = StandaloneHost::new();
        let io = FlintIo::new(&host);
        let mut manifest = CapabilityManifest::load(temp.path(), &io).unwrap();
        let missing = temp.path().join("python.bin");
        let changed = temp.path().join("rg.bin");
        std::fs::write(&missing, b"python-v1").unwrap();
        std::fs::write(&changed, b"rg-v1").unwrap();
        manifest
            .grant("python", missing.clone(), "test", &io)
            .unwrap();
        manifest
            .grant("rg", changed.clone(), "test", &io)
            .unwrap();
        manifest
            .grant("git", std::env::current_exe().unwrap(), "test", &io)
            .unwrap();
        std::fs::remove_file(&missing).unwrap();
        std::fs::write(&changed, b"rg-v2").unwrap();

        let loaded = CapabilityManifest::load(temp.path(), &io).unwrap();
        let entries = capability_entries(&loaded, &host);
        let health = |command: &str| {
            entries
                .iter()
                .find(|entry| entry.command == command)
                .unwrap()
                .health
                .as_str()
        };
        assert_eq!(health("git"), "ready");
        assert_eq!(health("python"), "missing");
        assert_eq!(health("rg"), "changed");
    }
}
